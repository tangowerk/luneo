//! Files on their way out: chips over the input, pasted pictures, and videos too large for WhatsApp,
//! which are made smaller (ffmpeg) as soon as they are attached. Files over [`FILE_MAX`] can't go.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicI32, Ordering};
use std::time::Duration;

use luneo_kit::{Cx, Paste};
use luneo_render::Canvas;
use luneo_render::theme::Theme;
use serde_json::json;

use crate::{Chats, Hit, fit, icon, model, ui};

/// The largest file luneo-wa sends at all (it reads the file into memory to encrypt it).
const FILE_MAX: u64 = 100 << 20;
/// Larger videos aren't accepted as videos.
pub const VIDEO_MAX: u64 = 64_000_000;
/// Share of it a made-smaller video aims at: x264's average bitrate drifts a few percent.
const AIM: f64 = 0.88;

#[derive(Clone, PartialEq, Debug)]
enum State {
    Fine,
    TooLarge,
    /// Being made smaller: percent.
    Smaller(u8),
}

pub struct File {
    path: PathBuf,
    size: u64,
    state: State,
    /// ffmpeg's pid while it runs (−1: stop it).
    pid: Arc<AtomicI32>,
}

fn cache(sub: &str) -> PathBuf {
    let base = std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from);
    base.unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".cache")).join("luneo").join(sub)
}

/// A new file name in one of the cache folders.
pub fn cache_file(sub: &str, stem: &str, ext: &str) -> Result<PathBuf, String> {
    let dir = cache(sub);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis());
    Ok(dir.join(format!("{stem}-{ms}.{ext}")))
}

/// What was sent more than a day ago goes.
pub fn sweep() {
    let day = Duration::from_secs(86_400);
    for d in ["pasted", "voice", "whatsapp"] {
        for e in std::fs::read_dir(cache(d)).into_iter().flatten().flatten() {
            let old = e.metadata().ok().filter(|m| m.is_file()).and_then(|m| m.modified().ok()).and_then(|t| t.elapsed().ok()).is_some_and(|a| a > day);
            if old {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
}

fn is_video(p: &Path) -> bool {
    let e = p.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    matches!(e.as_str(), "mp4" | "m4v" | "mov" | "mkv" | "webm" | "avi" | "wmv" | "flv" | "mpg" | "mpeg" | "ogv" | "3gp" | "ts" | "mts")
}

fn is_picture(p: &Path) -> bool {
    let e = p.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    matches!(e.as_str(), "png" | "jpg" | "jpeg")
}

/// Video and audio bitrate (kbit/s) and long side for a video of `secs`, both streams together
/// `factor` × [`AIM`] × [`VIDEO_MAX`]. None: too long to look like anything.
fn plan(secs: f64, factor: f64) -> Option<(u32, u32, u32)> {
    if secs <= 0.0 {
        return None;
    }
    let total = VIDEO_MAX as f64 * AIM * factor * 8.0 / 1000.0 / secs;
    let audio = if total >= 1500.0 { 96 } else if total >= 500.0 { 64 } else { 48 };
    // ~3 % for the MP4 container.
    let video = ((total - audio as f64) * 0.97).floor();
    if video < 120.0 {
        return None;
    }
    let side = match video as u32 {
        3000.. => 1920,
        1400.. => 1280,
        600.. => 960,
        _ => 640,
    };
    Some((video as u32, audio, side))
}

/// Makes `src` fit into [`VIDEO_MAX`]; runs on its own thread, `progress` gets percent.
fn smaller(src: &Path, pid: &AtomicI32, progress: impl Fn(u8)) -> Result<PathBuf, String> {
    let probe = luneo_proto::spawn::command("ffprobe")
        .args(["-v", "error", "-show_entries", "format=duration", "-of", "csv=p=0"])
        .arg(src)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("ffprobe: {e}"))?;
    let secs: f64 = String::from_utf8_lossy(&probe.stdout).trim().parse().map_err(|_| "not a readable video")?;
    let stem = src.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "video".into());
    let out = cache_file("whatsapp", &stem, "mp4")?;
    let mut factor = 1.0;
    loop {
        let (v, au, side) = plan(secs, factor).ok_or("too long to fit into 64 MB")?;
        let vf = format!("scale='min({side},iw)':'min({side},ih)':force_original_aspect_ratio=decrease:force_divisible_by=2");
        let mut child = luneo_proto::spawn::command("ffmpeg")
            .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-progress", "pipe:1", "-i"])
            .arg(src)
            .args(["-map", "0:v:0", "-map", "0:a:0?", "-fpsmax", "30", "-vf", &vf, "-c:v", "libx264", "-preset", "fast"])
            .args(["-b:v", &format!("{v}k"), "-maxrate", &format!("{}k", v * 3 / 2), "-bufsize", &format!("{}k", v * 2)])
            .args(["-pix_fmt", "yuv420p", "-c:a", "aac", "-ac", "2", "-b:a", &format!("{au}k"), "-movflags", "+faststart", "-f", "mp4", "-y"])
            .arg(&out)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()
            .map_err(|e| format!("ffmpeg: {e}"))?;
        // Removed before it started?
        if pid.compare_exchange(0, child.id() as i32, Ordering::SeqCst, Ordering::SeqCst).is_err() {
            let _ = child.kill();
        }
        for l in child.stdout.take().map(BufReader::new).into_iter().flat_map(|r| r.lines()).map_while(Result::ok) {
            if let Some(us) = l.strip_prefix("out_time_us=").and_then(|v| v.trim().parse::<i64>().ok()) {
                progress((us.max(0) as f64 / 1e4 / secs).min(99.0) as u8);
            }
        }
        let ok = child.wait().is_ok_and(|s| s.success());
        let stopped = pid.compare_exchange(child.id() as i32, 0, Ordering::SeqCst, Ordering::SeqCst).is_err();
        let size = std::fs::metadata(&out).map_or(0, |m| m.len());
        if ok && !stopped && size <= VIDEO_MAX {
            return Ok(out);
        }
        if !ok || stopped || factor < 0.6 {
            let _ = std::fs::remove_file(&out);
            return Err(if ok { "still too large".into() } else { "ffmpeg failed".into() });
        }
        factor *= (VIDEO_MAX as f64 * AIM / size as f64).min(0.9);
    }
}

impl File {
    fn drop_job(&self) {
        let p = self.pid.swap(-1, Ordering::SeqCst);
        if p > 0 {
            // SAFETY: our own ffmpeg; its thread reaps it only after taking the pid back out.
            unsafe { libc::kill(p, libc::SIGTERM) };
        }
    }
}

impl Chats {
    pub fn attach(&mut self, cx: &mut Cx<Self>, chat: &str, files: Vec<PathBuf>) {
        for path in files {
            let Ok(md) = std::fs::metadata(&path) else { continue };
            if !md.is_file() || self.files.get(chat).is_some_and(|l| l.iter().any(|f| f.path == path)) {
                continue;
            }
            let size = md.len();
            let big = is_video(&path) && size > VIDEO_MAX;
            let state = if big { State::Smaller(0) } else if size > FILE_MAX { State::TooLarge } else { State::Fine };
            let pid = Arc::new(AtomicI32::new(0));
            self.files.entry(chat.into()).or_default().push(File { path: path.clone(), size, state, pid: pid.clone() });
            if big {
                self.shrink(cx, chat, path, pid);
            }
        }
        self.note = None;
        cx.redraw();
    }

    fn shrink(&mut self, cx: &mut Cx<Self>, chat: &str, src: PathBuf, pid: Arc<AtomicI32>) {
        let (chat, tx) = (chat.to_string(), cx.sender());
        let (c2, s2) = (chat.clone(), src.clone());
        cx.spawn(
            move || {
                let last = std::cell::Cell::new(0);
                smaller(&src, &pid, |p| {
                    if last.replace(p) != p {
                        let (c, s) = (chat.clone(), src.clone());
                        let _ = tx.send(Box::new(move |a: &mut Chats, cx| {
                            if let Some(f) = a.files.get_mut(&c).and_then(|l| l.iter_mut().find(|f| f.path == s)) {
                                f.state = State::Smaller(p);
                                cx.redraw();
                            }
                        }));
                    }
                })
            },
            move |a, cx, r| {
                let f = a.files.get_mut(&c2).and_then(|l| l.iter_mut().find(|f| f.path == s2));
                match (f, r) {
                    (Some(f), Ok(out)) => {
                        f.size = std::fs::metadata(&out).map_or(0, |m| m.len());
                        f.path = out;
                        f.state = State::Fine;
                        if a.send_after.contains(&c2) {
                            a.send_files(cx, &c2);
                        }
                    }
                    (Some(f), Err(e)) => {
                        f.state = State::TooLarge;
                        a.send_after.remove(&c2);
                        a.note = Some(format!("The video can't be made smaller: {e}"));
                    }
                    (None, Ok(out)) => drop(std::fs::remove_file(out)),
                    (None, Err(_)) => {}
                }
                cx.redraw();
            },
        );
    }

    pub fn detach(&mut self, i: usize) {
        let Some(l) = self.files.get_mut(&self.open) else { return };
        if i < l.len() {
            let f = l.remove(i);
            f.drop_job();
            // A copy of ours goes, the user's own file stays.
            if ["whatsapp", "pasted"].iter().any(|d| f.path.parent() == Some(cache(d).as_path())) {
                let _ = std::fs::remove_file(&f.path);
            }
        }
        if l.is_empty() {
            self.files.remove(&self.open);
            self.send_after.remove(&self.open);
        }
        self.note = None;
    }

    pub fn drop_jobs(&self) {
        self.files.values().flatten().for_each(File::drop_job);
    }

    pub fn has_files(&self) -> bool {
        self.files.contains_key(&self.open)
    }

    /// Sends a chat's files, the text as the first one's caption; waits for videos still being made smaller.
    pub fn send_files(&mut self, cx: &mut Cx<Self>, chat: &str) {
        let Some(l) = self.files.get(chat) else { return };
        if let Some(f) = l.iter().find(|f| f.state == State::TooLarge) {
            let name = f.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            self.note = Some(format!("{name} is too large ({}): files go out up to {} MB", model::bytes(f.size), FILE_MAX >> 20));
            return;
        }
        if !self.wa.up() {
            self.note = Some("Not sent: WhatsApp isn't running".into());
            return;
        }
        if l.iter().any(|f| f.state != State::Fine) {
            self.send_after.insert(chat.into());
            return;
        }
        self.send_after.remove(chat);
        let open = self.open == chat;
        let mut caption = if open { self.write.text().trim().to_string() } else { self.drafts.get(chat).map(|d| d.text.trim().to_string()).unwrap_or_default() };
        // The first file is the answer.
        let mut quote = self.replies.remove(chat);
        for f in self.files.remove(chat).unwrap_or_default() {
            let q = quote.take();
            let (c2, p2, cap) = (chat.to_string(), f.path.clone(), caption.clone());
            let name = f.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let id = self.pending(chat, if caption.is_empty() { format!("📎 {name}") } else { format!("📎 {name}\n{caption}") }, q.clone());
            let v = json!({ "cmd": "send_file", "chat": chat, "path": f.path, "caption": caption, "quote": q.as_ref().map(|q| &q.id) });
            self.wa.ask(v, move |a, cx, v| {
                a.sent(&id);
                if v["ok"] != true {
                    a.not_answered(&c2, q);
                    // Back on the chips, the caption back in the input.
                    a.attach(cx, &c2, vec![p2]);
                    a.not_sent(&c2, &cap, &v);
                }
            });
            caption.clear();
        }
        if open {
            self.write.set("");
            self.keep_draft();
        } else if let Some(d) = self.drafts.remove(chat) {
            crate::link::tell(&mut self.wa, json!({ "cmd": "draft", "chat": chat, "text": "", "ai": d.ai }));
        }
        self.conv.to_newest();
        cx.redraw();
    }

    /// Pasted or dropped on the open chat.
    pub fn take(&mut self, cx: &mut Cx<Self>, p: Paste) {
        let chat = self.open.clone();
        match p {
            Paste::Files(f) if !chat.is_empty() => self.attach(cx, &chat, f),
            Paste::Picture(mime, data) if !chat.is_empty() => {
                let ext = mime.strip_prefix("image/").unwrap_or("png").replace("jpeg", "jpg");
                match cache_file("pasted", "pasted", &ext).and_then(|p| std::fs::write(&p, data).map(|_| p).map_err(|e| e.to_string())) {
                    Ok(p) => self.attach(cx, &chat, vec![p]),
                    Err(e) => self.note = Some(format!("Can't paste the picture: {e}")),
                }
            }
            Paste::Text(s) => {
                self.field().insert(&s);
                self.edited(cx, luneo_kit::input::Edit::Changed);
            }
            _ => {}
        }
        cx.redraw();
    }
}

pub const CHIP: f32 = 52.0;

/// The chips in one line from (x, y); returns nothing drawn for an empty list.
pub fn paint(a: &mut Chats, cx: &mut Cx<Chats>, c: &mut Canvas, t: &Theme, x: f32, y: f32, w: f32) {
    let Some(l) = a.files.get(&a.open) else { return };
    let waits = a.send_after.contains(&a.open);
    let bf = ui(t, 13.0, false);
    let sf = ui(t, t.fs_small, false);
    let cw = ((w - 8.0 * (l.len() as f32 - 1.0)) / l.len() as f32).clamp(64.0, 230.0);
    let mut px = x;
    for (i, f) in l.iter().enumerate() {
        // More than fit: the last place says how many.
        if px + cw * 2.0 + 8.0 > x + w && i + 1 < l.len() {
            c.text(px + 8.0, y + CHIP / 2.0, &format!("+{}", l.len() - i), bf, t.muted);
            break;
        }
        c.rrect(px, y, cw, CHIP, 10.0, t.surface_hi);
        if let State::Smaller(p) = f.state {
            c.rrect(px, y + CHIP - 3.0, cw * p as f32 / 100.0, 3.0, 1.5, t.accent);
        }
        let shown = is_picture(&f.path) && {
            let k = cx.images.file(&f.path);
            c.image(px + 6.0, y + 6.0, 40.0, 40.0, 7.0, k)
        };
        if !shown {
            crate::centred(c, px + 26.0, y + 26.0, if is_video(&f.path) { "\u{f0567}" } else { "\u{f0214}" }, icon(24.0), t.accent);
        }
        if cw > 110.0 {
            let name = f.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let name = fit(c, &name, bf, cw - 86.0);
            c.text(px + 54.0, y + 18.0, &name, bf, t.text);
            let (s, col) = match f.state {
                State::Fine => (model::bytes(f.size), t.muted),
                State::TooLarge => (format!("{} – too large", model::bytes(f.size)), t.warn),
                State::Smaller(p) if waits => (format!("sends at 100 % · {p} %"), t.accent),
                State::Smaller(p) => (format!("making it smaller · {p} %"), t.muted),
            };
            let s = fit(c, &s, sf, cw - 62.0);
            c.text(px + 54.0, y + 35.0, &s, sf, col);
        }
        c.text(px + cw - 24.0, y + 17.0, "\u{f0156}", icon(14.0), t.muted);
        a.hits.push([px + cw - 30.0, y, 30.0, 32.0], Hit::Detach(i));
        px += cw + 8.0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plans_fit_the_limit() {
        for secs in [5.0, 60.0, 300.0, 1200.0] {
            let (v, a, _) = plan(secs, 1.0).unwrap();
            assert!((v + a) as f64 * 1000.0 / 8.0 * secs < VIDEO_MAX as f64 * 0.9, "{secs}");
        }
        assert_eq!(plan(60.0, 1.0).unwrap().2, 1920);
        assert!(plan(1500.0, 1.0).unwrap().2 < 1280);
        assert!(plan(4.0 * 3600.0, 1.0).is_none());
    }

    #[test]
    fn kinds_by_name() {
        assert!(is_video(Path::new("/home/user/a.MOV")) && !is_video(Path::new("/home/user/a.pdf")));
        assert!(is_picture(Path::new("b.JPG")) && !is_picture(Path::new("b.webp")));
    }
}
