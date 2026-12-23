//! The viewer over the window: pictures, videos and documents of the chat. Videos play through ffmpeg: raw
//! frames over a pipe into a short queue, shown by a clock (`Play`); a second ffmpeg plays the sound. PDFs become pages
//! (pdftoppm, in the runtime dir), text files are shown as text; the rest opens in another app on Enter.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, sync_channel};
use std::time::{Duration, Instant};

use luneo_kit::Cx;
use luneo_kit::images::Fit;
use luneo_kit::textedit::wrap_by;
use luneo_kit::window::keyboard::Keysym;
use luneo_render::theme::Theme;
use luneo_render::{Canvas, Rgba};

use crate::media::File;
use crate::model::{self, Msg};
use crate::pop::{Pop, PopHit};
use crate::{Chats, Hit, centred, fit, icon, ui};

/// Renderer key of the playing video's frame (top bits clear: not a raw or glyph key).
const FRAME: u64 = 0x3c57_4156_4945_5700;
/// PDF pages rendered at most, and their long side in pixels.
const MAX_PAGES: u32 = 40;
const PAGE_PX: u32 = 1600;
/// Text files shown up to this size; longer lines are cut.
const MAX_TEXT: u64 = 512 * 1024;
const MAX_LINE: usize = 4000;
const SEEK: f64 = 10.0;
/// From starting the sound's ffmpeg until it is heard (measured: 70 to 110 ms).
const SOUND_LEAD: Duration = Duration::from_millis(85);
/// Frames waiting for their time: this many bytes, but 3 to 8 frames.
const QUEUE: usize = 24 << 20;
/// A frame this close to its time is shown with the picture being drawn now.
const EARLY: f64 = 0.004;
const WHITE: Rgba = Rgba(255, 255, 255, 255);
const GREY: Rgba = Rgba(255, 255, 255, 150);

static SEQ: AtomicU64 = AtomicU64::new(1);

enum Doc {
    Pages { dir: PathBuf, files: Vec<PathBuf>, total: u32, page: usize },
    Text { lines: Vec<String>, top: usize },
    /// No preview, and why.
    Outside(String),
}

/// A playing video. Frame `n` belongs at `n / fps` after the start: ffmpeg delivers them in bursts, so
/// showing each as it comes stutters. A full queue makes ffmpeg wait, nothing else paces it.
struct Play {
    seq: u64,
    /// The clock's run: a new one after each pause, so the timer of an old one ends.
    run: u64,
    child: Child,
    sound: Option<Child>,
    size: (u32, u32),
    fps: f64,
    frames: Receiver<Vec<u8>>,
    next: Option<Vec<u8>>,
    /// Number of the frame that comes next.
    n: u64,
    /// Where in the video frame 0 is.
    from: f64,
    /// ffmpeg delivered its last frame.
    done: bool,
}

impl Play {
    /// Seconds from position `at` until the next frame's time; none while there is no frame. Of several
    /// late ones only the newest stays, also while the window isn't drawn.
    fn wait(&mut self, at: f64) -> Option<f64> {
        loop {
            let wait = self.from + self.n as f64 / self.fps - at;
            if self.next.is_some() && wait + 1.0 / self.fps > EARLY {
                return Some(wait);
            }
            match self.frames.try_recv() {
                Ok(f) => {
                    if self.next.replace(f).is_some() {
                        self.n += 1;
                    }
                }
                Err(e) => {
                    self.done |= e == TryRecvError::Disconnected;
                    return self.next.as_ref().map(|_| wait);
                }
            }
        }
    }

    /// The frame to show at `at`.
    fn take(&mut self, at: f64) -> Option<Vec<u8>> {
        self.wait(at).filter(|w| *w <= EARLY)?;
        self.n += 1;
        self.next.take()
    }
}

#[derive(Default)]
pub struct View {
    pub id: String,
    kind: String,
    path: Option<PathBuf>,
    error: Option<String>,
    play: Option<Play>,
    paused: bool,
    ended: bool,
    /// Seconds played before `since`.
    pos: f64,
    since: Option<Instant>,
    dur: f64,
    src: Option<(u32, u32)>,
    sound: bool,
    fps: f64,
    frame: Option<(u32, u32)>,
    /// Start at this position once a frame placed the picture.
    from: Option<f64>,
    rect: [f32; 4],
    bar: [f32; 4],
    doc: Option<Doc>,
    rows: usize,
    wrapped: (f32, HashMap<usize, Vec<String>>),
    /// The preparation it waits for.
    seq: u64,
}

struct Probe {
    dur: f64,
    src: Option<(u32, u32)>,
    sound: bool,
    fps: f64,
}

enum Ready {
    Video(Probe),
    Doc(Doc),
}

/// What the viewer shows (sound plays in the conversation).
pub fn showable(m: &Msg) -> bool {
    m.media && !m.deleted && matches!(m.kind.as_str(), "image" | "sticker" | "video" | "document")
}

/// ffprobe's frame rate ("30000/1001"), at most 60.
fn rate(s: &str) -> Option<f64> {
    let (a, b) = s.split_once('/')?;
    let f = a.parse::<f64>().ok()? / b.parse::<f64>().ok()?;
    (f.is_finite() && f > 0.0).then_some(f.clamp(1.0, 60.0))
}

fn kill(mut c: Child) {
    crate::media::signal(&c, libc::SIGKILL);
    let _ = c.wait();
}

fn probe(p: &Path) -> Probe {
    let out = luneo_proto::spawn::command("ffprobe")
        .args(["-v", "error", "-show_entries", "stream=codec_type,width,height,avg_frame_rate:stream_side_data=rotation:format=duration", "-of", "json"])
        .arg(p)
        .stdin(Stdio::null())
        .output();
    let j: serde_json::Value = out.ok().and_then(|o| serde_json::from_slice(&o.stdout).ok()).unwrap_or_default();
    let mut r = Probe { dur: j["format"]["duration"].as_str().and_then(|s| s.parse().ok()).unwrap_or(0.0), src: None, sound: false, fps: 30.0 };
    for s in j["streams"].as_array().into_iter().flatten() {
        match s["codec_type"].as_str() {
            Some("video") => {
                if let Some(f) = s["avg_frame_rate"].as_str().and_then(rate) {
                    r.fps = f;
                }
                let turned = s["side_data_list"].as_array().into_iter().flatten().any(|d| d["rotation"].as_i64().is_some_and(|r| r % 180 != 0));
                r.src = s["width"].as_u64().zip(s["height"].as_u64()).map(|(w, h)| if turned { (h as u32, w as u32) } else { (w as u32, h as u32) });
            }
            Some("audio") => r.sound = true,
            _ => {}
        }
    }
    r
}

fn drop_pages(d: &Doc) {
    if let Doc::Pages { dir, .. } = d {
        let _ = std::fs::remove_dir_all(dir);
        // The process's folder too once it is empty.
        if let Some(p) = dir.parent() {
            let _ = std::fs::remove_dir(p);
        }
    }
}

fn prepare_doc(path: &Path, name: &str, seq: u64) -> Doc {
    const TEXT: [&str; 10] = ["txt", "md", "csv", "log", "json", "xml", "yaml", "yml", "ini", "toml"];
    let ext = |s: &str| s.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
    let (pe, ne) = (ext(&path.to_string_lossy()), ext(name));
    if pe == "pdf" || ne == "pdf" {
        return render_pdf(path, seq).unwrap_or_else(Doc::Outside);
    }
    if pe == "txt" || TEXT.contains(&ne.as_str()) {
        let size = std::fs::metadata(path).map_or(0, |m| m.len());
        if size > MAX_TEXT {
            return Doc::Outside(format!("A text of {}: too long to show here", model::bytes(size)));
        }
        return match std::fs::read(path).map(String::from_utf8) {
            Ok(Ok(t)) => Doc::Text { lines: t.lines().map(|l| l.chars().take(MAX_LINE).collect::<String>().replace('\t', "    ")).collect(), top: 0 },
            _ => Doc::Outside("Not readable as text".into()),
        };
    }
    Doc::Outside(if ne.is_empty() { "No preview for this file".into() } else { format!("No preview for .{ne} files") })
}

fn render_pdf(path: &Path, seq: u64) -> Result<Doc, String> {
    let info = luneo_proto::spawn::command("pdfinfo").arg(path).stderr(Stdio::null()).output().map_err(|_| "poppler (pdfinfo, pdftoppm) is not installed")?;
    let total: u32 = String::from_utf8_lossy(&info.stdout)
        .lines()
        .find_map(|l| l.strip_prefix("Pages:").and_then(|n| n.trim().parse().ok()))
        .ok_or("Not a readable PDF")?;
    let base = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    let dir = base.join(format!("luneo-docview-{}", std::process::id())).join(seq.to_string());
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let ok = luneo_proto::spawn::command("pdftoppm")
        .args(["-png", "-scale-to", &PAGE_PX.to_string(), "-f", "1", "-l", &total.clamp(1, MAX_PAGES).to_string()])
        .arg(path)
        .arg(dir.join("page"))
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir).map(|d| d.flatten().map(|e| e.path()).collect()).unwrap_or_default();
    files.sort();
    let empty = files.is_empty();
    let doc = Doc::Pages { dir, files, total, page: 0 };
    if !ok || empty {
        drop_pages(&doc);
        return Err("The PDF could not be rendered".into());
    }
    Ok(doc)
}

impl View {
    fn at(&self) -> f64 {
        let p = self.pos + self.since.filter(|_| !self.paused).map_or(0.0, |s| s.elapsed().as_secs_f64());
        if self.dur > 0.0 { p.min(self.dur) } else { p }
    }

    fn stop(&mut self) {
        if let Some(p) = self.play.take() {
            kill(p.child);
            p.sound.map(kill);
        }
    }

    pub fn close(&mut self, cx: &mut Cx<Chats>) {
        self.stop();
        if let Some(d) = &self.doc {
            drop_pages(d);
        }
        if let Some((w, h)) = self.frame.take() {
            cx.drop_image((FRAME, w, h));
        }
    }

    pub fn scroll(&mut self, dy: f32) {
        self.move_doc(if dy > 0.0 { Keysym::Down } else { Keysym::Up }, 3);
    }

    /// ↑/↓, PgUp/PgDn, Home/End in a document; `n`: lines per step.
    fn move_doc(&mut self, k: Keysym, n: usize) {
        let page_rows = self.rows.saturating_sub(1).max(1);
        match self.doc.as_mut() {
            Some(Doc::Pages { files, page, .. }) => {
                let last = files.len() - 1;
                *page = match k {
                    Keysym::Down | Keysym::Page_Down | Keysym::space => (*page + 1).min(last),
                    Keysym::Up | Keysym::Page_Up => page.saturating_sub(1),
                    Keysym::Home => 0,
                    Keysym::End => last,
                    _ => return,
                };
            }
            Some(Doc::Text { lines, top }) => {
                let max = lines.len().saturating_sub(self.rows.max(1));
                *top = match k {
                    Keysym::Down => (*top + n).min(max),
                    Keysym::Up => top.saturating_sub(n),
                    Keysym::Page_Down | Keysym::space => (*top + page_rows).min(max),
                    Keysym::Page_Up => top.saturating_sub(page_rows),
                    Keysym::Home => 0,
                    Keysym::End => max,
                    _ => return,
                };
            }
            _ => {}
        }
    }

    fn start(&mut self, cx: &mut Cx<Chats>, from: f64) {
        self.stop();
        let Some(path) = &self.path else { return };
        let Some((sw, sh)) = self.src else {
            self.error = Some("nothing to play".into());
            return;
        };
        // At most the drawn size; smaller videos are scaled up by the GPU.
        let k = ((self.rect[2] / sw as f32).min(self.rect[3] / sh as f32) * cx.scale()).min(1.0);
        let even = |v: f32| (v.round() as u32 & !1).max(2);
        let size = (even(sw as f32 * k), even(sh as f32 * k));
        let filter = format!("fps={},scale={}:{},format=rgba", self.fps, size.0, size.1);
        let mut cmd = luneo_proto::spawn::command("ffmpeg");
        cmd.args(["-nostdin", "-hide_banner", "-loglevel", "error", "-ss", &format!("{from:.2}"), "-i"]).arg(path);
        cmd.args(["-map", "0:v:0", "-vf", &filter, "-f", "rawvideo", "pipe:1"]);
        let mut child = match cmd.stdin(Stdio::null()).stdout(Stdio::piped()).spawn() {
            Ok(c) => c,
            Err(e) => {
                self.error = Some(format!("ffmpeg: {e}"));
                return;
            }
        };
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let n = (size.0 * size.1 * 4) as usize;
        let (put, frames) = sync_channel((QUEUE / n).clamp(3, 8));
        if let Some(mut out) = child.stdout.take() {
            let tx = cx.sender();
            let _ = std::thread::Builder::new().name("luneo-video".into()).spawn(move || {
                let mut first = true;
                loop {
                    let mut buf = vec![0u8; n];
                    if out.read_exact(&mut buf).is_err() || put.send(buf).is_err() {
                        break;
                    }
                    if std::mem::take(&mut first) && tx.send(Box::new(move |a: &mut Chats, cx| a.view_runs(cx, seq))).is_err() {
                        return;
                    }
                }
                drop(put);
                if first {
                    // Not one frame: the end, or nothing ffmpeg can play.
                    let _ = tx.send(Box::new(move |a: &mut Chats, cx| a.view_runs(cx, seq)));
                }
            });
        }
        self.play = Some(Play { seq, run: 0, child, sound: None, size, fps: self.fps, frames, next: None, n: 0, from, done: false });
        self.pos = from;
        // The clock starts with the first frame (`view_runs`).
        self.since = None;
        self.paused = false;
        self.ended = false;
    }

    /// Starts the clock at `pos`, with the sound.
    fn run(&mut self, cx: &Cx<Chats>) {
        let (Some(p), Some(path)) = (self.play.as_mut(), &self.path) else { return };
        let mut start = Instant::now();
        if self.sound {
            let mut cmd = luneo_proto::spawn::command("ffmpeg");
            cmd.args(["-nostdin", "-hide_banner", "-loglevel", "error", "-ss", &format!("{:.2}", self.pos), "-i"]).arg(path);
            cmd.args(["-map", "0:a:0", "-f", "pulse", "Chats"]).stdin(Stdio::null()).stdout(Stdio::null());
            if let Some(old) = std::mem::replace(&mut p.sound, cmd.spawn().ok()) {
                kill(old);
            }
            start += SOUND_LEAD;
        }
        self.since = Some(start);
        p.run = SEQ.fetch_add(1, Ordering::Relaxed);
        pump(cx, p.run, Duration::ZERO);
    }

    fn end(&mut self) {
        self.stop();
        self.ended = true;
        self.paused = false;
        self.since = None;
        self.pos = self.dur;
    }

    fn toggle(&mut self, cx: &mut Cx<Chats>) {
        let at = self.at();
        let Some(p) = self.play.as_mut() else {
            if self.path.is_some() && self.kind == "video" {
                self.start(cx, if self.ended { 0.0 } else { at });
            }
            return;
        };
        self.paused = !self.paused;
        if self.paused {
            // The sound starts anew at this place; the picture's ffmpeg waits at its full queue.
            if let Some(s) = p.sound.take() {
                kill(s);
            }
            self.pos = at;
            self.since = None;
        } else {
            self.run(cx);
        }
    }

    fn seek(&mut self, cx: &mut Cx<Chats>, to: f64) {
        if self.path.is_some() && self.kind == "video" {
            self.start(cx, to.clamp(0.0, (self.dur - 0.5).max(0.0)));
        }
    }
}

/// Asks for a redraw whenever a frame's time comes, and now and then for the progress.
fn pump(cx: &Cx<Chats>, run: u64, after: Duration) {
    cx.after(after, move |a: &mut Chats, cx| {
        let Some(Pop::View(v)) = a.pop.as_mut() else { return };
        let at = v.at();
        // Before its start the clock stands still.
        let early = v.since.map_or(Duration::ZERO, |s| s.saturating_duration_since(Instant::now()));
        let Some(p) = v.play.as_mut().filter(|p| p.run == run && !v.paused) else { return };
        let step = 1.0 / p.fps;
        let wait = match p.wait(at) {
            Some(w) if w <= EARLY => {
                cx.redraw();
                w + step
            }
            Some(w) => w,
            // The last frame stays while the sound goes on.
            None if p.done && at >= v.dur.min(p.from + p.n as f64 * step + if v.sound { f64::MAX } else { 0.0 }) => {
                v.end();
                return cx.redraw();
            }
            None if p.done => {
                cx.redraw();
                0.25
            }
            None => 0.008,
        };
        pump(cx, run, early + Duration::from_secs_f64(wait.clamp(0.003, 0.25)));
    });
}

impl Chats {
    pub fn view(&mut self, cx: &mut Cx<Self>, id: &str) {
        let Some(m) = self.msg(id).filter(|m| showable(m)).cloned() else { return };
        self.close_pop(cx);
        self.media.stop(cx);
        self.pop = Some(Pop::View(Box::new(View { id: id.into(), kind: m.kind.clone(), dur: m.secs as f64, ..Default::default() })));
        self.fetch(&m, true);
        self.view_loaded(cx, id);
    }

    /// The file of the message on show arrived (or was there already).
    pub fn view_loaded(&mut self, cx: &mut Cx<Self>, id: &str) {
        let name = self.msg(id).map(|m| m.text.clone()).unwrap_or_default();
        let Some(Pop::View(v)) = self.pop.as_mut().filter(|p| matches!(p, Pop::View(v) if v.id == id && v.path.is_none())) else { return };
        let p = match self.media.file(id) {
            Some(File::Ready(p)) => p.clone(),
            Some(File::Failed(e)) => return v.error = Some(e.clone()),
            _ => return,
        };
        v.path = Some(p.clone());
        let video = v.kind == "video";
        if !video && v.kind != "document" {
            return;
        }
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        v.seq = seq;
        cx.spawn(
            move || if video { Ready::Video(probe(&p)) } else { Ready::Doc(prepare_doc(&p, &name, seq)) },
            move |a, cx, r| {
                let v = match a.pop.as_mut() {
                    Some(Pop::View(v)) if v.seq == seq => v,
                    // Closed or moved on meanwhile.
                    _ => {
                        if let Ready::Doc(d) = &r {
                            drop_pages(d);
                        }
                        return;
                    }
                };
                match r {
                    Ready::Doc(d) => v.doc = Some(d),
                    Ready::Video(p) => {
                        (v.src, v.sound, v.fps) = (p.src, p.sound, p.fps);
                        if p.dur > 0.0 {
                            v.dur = p.dur;
                        }
                        v.from = Some(0.0);
                    }
                }
                cx.redraw();
            },
        );
    }

    /// The first frame is there (or there is none): the video runs.
    fn view_runs(&mut self, cx: &mut Cx<Self>, seq: u64) {
        let Some(Pop::View(v)) = self.pop.as_mut() else { return };
        let at = v.pos;
        let Some(p) = v.play.as_mut().filter(|p| p.seq == seq) else { return };
        cx.redraw();
        if p.wait(at).is_none() && p.done {
            v.end();
            if v.frame.is_none() {
                v.error = Some("ffmpeg can't play it".into());
            }
        } else if !v.paused {
            v.run(cx);
        }
    }

    /// Before a frame: starts what waits for its place, uploads the newest video picture.
    pub fn view_prepare(&mut self, cx: &mut Cx<Self>) {
        let Some(Pop::View(v)) = self.pop.as_mut() else { return };
        if v.from.is_some() {
            if v.rect[2] > 0.0 {
                let from = v.from.take().unwrap_or(0.0);
                v.start(cx, from);
            } else {
                cx.redraw();
            }
        }
        let at = v.at();
        let Some((px, size)) = v.play.as_mut().and_then(|p| Some((p.take(at)?, p.size))) else { return };
        if let Some((w, h)) = v.frame.filter(|f| *f != size) {
            cx.drop_image((FRAME, w, h));
        }
        if cx.put_image((FRAME, size.0, size.1), px) {
            v.frame = Some(size);
        }
    }

    fn view_step(&mut self, cx: &mut Cx<Self>, d: i64) {
        let Some(Pop::View(v)) = &self.pop else { return };
        // Documents only open when asked for: stepping would load and render each one.
        let ids: Vec<&String> = self.msgs.iter().filter(|m| m.id == v.id || (showable(m) && m.kind != "document")).map(|m| &m.id).collect();
        let Some(i) = ids.iter().position(|i| **i == v.id) else { return };
        if let Some(id) = usize::try_from(i as i64 + d).ok().and_then(|j| ids.get(j)).map(|s| s.to_string()) {
            self.view(cx, &id);
        }
    }

    pub fn view_key(&mut self, cx: &mut Cx<Self>, k: Keysym) {
        let shift = cx.mods.shift;
        let ctrl = cx.mods.ctrl;
        let Some(Pop::View(v)) = self.pop.as_mut() else { return };
        let id = v.id.clone();
        match k {
            Keysym::Left | Keysym::Right if shift => {
                let to = v.at() + if k == Keysym::Left { -SEEK } else { SEEK };
                v.seek(cx, to);
            }
            Keysym::Left => self.view_step(cx, -1),
            Keysym::Right => self.view_step(cx, 1),
            Keysym::c if ctrl => self.copy_msg(cx, &id),
            Keysym::f => {
                self.close_pop(cx);
                self.forward(&id);
            }
            Keysym::space if v.kind == "video" => v.toggle(cx),
            Keysym::Return | Keysym::KP_Enter => self.open_outside(cx, &id),
            k => v.move_doc(k, 1),
        }
    }

    pub fn view_click(&mut self, cx: &mut Cx<Self>, h: PopHit, x: f32) {
        let Some(Pop::View(v)) = self.pop.as_mut() else { return };
        match h {
            PopHit::Prev => self.view_step(cx, -1),
            PopHit::Next => self.view_step(cx, 1),
            PopHit::Toggle => v.toggle(cx),
            PopHit::Seek => {
                let to = ((x - v.bar[0]) / v.bar[2].max(1.0)).clamp(0.0, 1.0) as f64 * v.dur;
                v.seek(cx, to);
            }
            PopHit::Outer => {
                let id = v.id.clone();
                self.open_outside(cx, &id);
            }
            _ => {}
        }
    }

    /// Hands a message's file to another app: only ever on the user's Enter or click.
    fn open_outside(&mut self, cx: &mut Cx<Self>, id: &str) {
        if let Some(File::Ready(p)) = self.media.file(id) {
            let p = p.clone().into_os_string();
            self.xdg_open(cx, p);
        }
    }
}

pub fn paint(a: &mut Chats, cx: &mut Cx<Chats>, c: &mut Canvas, t: &Theme, v: &mut View, win: [f32; 2]) {
    let [w, h] = win;
    c.rect(0.0, 0.0, w, h, Rgba(4, 4, 5, 240));
    let bf = ui(t, t.fs_body, false);
    let m = a.msg(&v.id).cloned().unwrap_or_default();
    let video = v.kind == "video";
    let side = if w < 700.0 { 12.0 } else { 64.0 };
    let foot = 52.0 + if video { 34.0 } else { 0.0 };
    let r = [side, 24.0, w - 2.0 * side, h - 24.0 - foot];
    v.rect = r;
    a.hits.push(r, Hit::Pop(PopHit::Panel));
    let mid = (r[0] + r[2] / 2.0, r[1] + r[3] / 2.0);
    let small = |a: &Chats, cx: &mut Cx<Chats>, c: &mut Canvas| {
        a.media.thumb(&v.id).map(|p| cx.images.file_fit(p, Fit::Contain)).is_some_and(|k| c.image(r[0], r[1], r[2], r[3], 0.0, k))
    };
    if let Some(e) = &v.error {
        centred(c, mid.0, mid.1, &format!("Can't show it: {e}"), bf, WHITE);
    } else if v.kind == "document" {
        document(a, cx, c, t, v, &m, r);
    } else if video {
        let drawn = v.frame.is_some_and(|(pw, ph)| {
            let k = (r[2] / pw as f32).min(r[3] / ph as f32);
            let (fw, fh) = (pw as f32 * k, ph as f32 * k);
            c.image_scaled(mid.0 - fw / 2.0, mid.1 - fh / 2.0, fw, fh, 0.0, FRAME, (pw, ph))
        });
        if !drawn && !small(a, cx, c) {
            centred(c, mid.0, mid.1, "loading …", bf, GREY);
        }
        a.hits.push(r, Hit::Pop(PopHit::Toggle));
    } else {
        let full = v.path.as_ref().map(|p| cx.images.file_fit(p, Fit::Contain));
        if full.is_none_or(|k| !c.image(r[0], r[1], r[2], r[3], 0.0, k)) && !small(a, cx, c) {
            centred(c, mid.0, mid.1, "loading …", bf, GREY);
        }
    }
    if video {
        let by = h - foot + 12.0;
        let g = if v.play.is_some() && !v.paused { "\u{f03e4}" } else { "\u{f040a}" };
        centred(c, r[0] + 14.0, by, g, icon(22.0), WHITE);
        a.hits.push([r[0], by - 16.0, 32.0, 32.0], Hit::Pop(PopHit::Toggle));
        let tm = format!("{} / {}", model::dur(v.at().floor()), model::dur(v.dur));
        let tw = c.measure(&tm, bf);
        c.text(r[0] + r[2] - tw, by, &tm, bf, GREY);
        let (bx, bw) = (r[0] + 42.0, r[2] - 42.0 - tw - 16.0);
        let k = if v.dur > 0.0 { (v.at() / v.dur) as f32 } else { 0.0 };
        c.rrect(bx, by - 2.0, bw, 4.0, 2.0, Rgba(255, 255, 255, 50));
        c.rrect(bx, by - 2.0, bw * k.clamp(0.0, 1.0), 4.0, 2.0, t.accent);
        v.bar = [bx, by, bw, 4.0];
        a.hits.push([bx, by - 12.0, bw, 24.0], Hit::Pop(PopHit::Seek));
    }
    // Arrows only where there is something.
    let ids: Vec<&Msg> = a.msgs.iter().filter(|m| m.id == v.id || (showable(m) && m.kind != "document")).collect();
    let i = ids.iter().position(|m| m.id == v.id).unwrap_or(0);
    let more = (i > 0, i + 1 < ids.len());
    let aw = side.max(44.0);
    if more.0 {
        centred(c, aw / 2.0, mid.1, "\u{f0141}", icon(30.0), WHITE);
        a.hits.push([0.0, mid.1 - 60.0, aw, 120.0], Hit::Pop(PopHit::Prev));
    }
    if more.1 {
        centred(c, w - aw / 2.0, mid.1, "\u{f0142}", icon(30.0), WHITE);
        a.hits.push([w - aw, mid.1 - 60.0, aw, 120.0], Hit::Pop(PopHit::Next));
    }
    // Who, when and the caption.
    let who = if m.mine { "You" } else if m.sender.is_empty() { a.chat().map_or("", |c| c.title()) } else { &m.sender };
    let mut s = format!("{who} · {} {}", model::day_label(m.ts, model::now()), model::hm(m.ts));
    if !m.text.is_empty() {
        s = format!("{s} · {}", m.text.replace('\n', " "));
    }
    let s = fit(c, &s, bf, w - 32.0);
    centred(c, w / 2.0, h - 24.0, &s, bf, GREY);
}

fn document(a: &mut Chats, cx: &mut Cx<Chats>, c: &mut Canvas, t: &Theme, v: &mut View, m: &Msg, r: [f32; 4]) {
    let [x, y, w, h] = r;
    let bf = ui(t, t.fs_body, false);
    let sf = ui(t, t.fs_small, false);
    let mid = x + w / 2.0;
    match &v.doc {
        None => centred(c, mid, y + h / 2.0, "loading …", bf, GREY),
        Some(Doc::Pages { files, total, page, .. }) => {
            let k = cx.images.file_fit(&files[*page], Fit::Contain);
            if !c.image(x, y, w, h - 26.0, 0.0, k) {
                centred(c, mid, y + h / 2.0, "loading …", bf, GREY);
            }
            let cut = if (files.len() as u32) < *total { format!(" (first {} shown)", files.len()) } else { String::new() };
            centred(c, mid, y + h - 10.0, &format!("page {} of {total}{cut} · Enter opens it in another app", page + 1), sf, GREY);
        }
        Some(Doc::Text { lines, top }) => {
            let pw = w.min(900.0);
            let px = mid - pw / 2.0;
            let sheet = h - 26.0;
            c.rrect(px, y, pw, sheet, 8.0, t.surface);
            let lh = (t.fs_body * 1.45).round();
            if v.wrapped.0 != pw {
                v.wrapped = (pw, HashMap::new());
            }
            let (mut ly, mut rows) = (y + 18.0 + lh / 2.0, 0);
            for (i, l) in lines.iter().enumerate().skip(*top) {
                let parts = v.wrapped.1.entry(i).or_insert_with(|| {
                    let mut p: Vec<String> = wrap_by(l, pw - 40.0, |s| c.measure(s, bf)).into_iter().map(|(s, e)| l[s..e].to_string()).collect();
                    if p.is_empty() {
                        p.push(String::new());
                    }
                    p
                });
                if rows > 0 && ly + lh * (parts.len() as f32 - 0.5) > y + sheet - 12.0 {
                    break;
                }
                for p in parts.iter() {
                    if ly < y + sheet - 12.0 {
                        c.text(px + 20.0, ly, p, bf, t.text);
                    }
                    ly += lh;
                }
                rows += 1;
            }
            v.rows = rows;
            centred(c, mid, y + h - 10.0, &format!("lines {}–{} of {} · Enter opens it in another app", top + 1, top + rows, lines.len()), sf, GREY);
        }
        Some(Doc::Outside(why)) => {
            centred(c, mid, y + h * 0.38, "\u{f0214}", icon(64.0), t.accent);
            let name = fit(c, &m.text, bf, w);
            centred(c, mid, y + h * 0.38 + 60.0, &name, bf, WHITE);
            centred(c, mid, y + h * 0.38 + 84.0, why, sf, GREY);
            let s = "Open in another app";
            let bw = c.measure(s, bf) + 32.0;
            let by = y + h * 0.38 + 108.0;
            c.rrect(mid - bw / 2.0, by, bw, 34.0, 10.0, t.accent);
            centred(c, mid, by + 17.0, s, bf, t.on_accent);
            a.hits.push([mid - bw / 2.0, by, bw, 34.0], Hit::Pop(PopHit::Outer));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_wait_for_their_time_and_late_ones_are_skipped() {
        let (put, frames) = sync_channel(8);
        let child = std::process::Command::new("true").spawn().unwrap();
        let mut p = Play { seq: 1, run: 0, child, sound: None, size: (1, 1), fps: 10.0, frames, next: None, n: 0, from: 5.0, done: false };
        assert!(p.take(5.0).is_none() && !p.done);
        for i in 0..5 {
            put.send(vec![i]).unwrap();
        }
        assert_eq!(p.take(5.0), Some(vec![0]));
        assert_eq!(p.take(5.05), None);
        assert!((p.wait(5.05).unwrap() - 0.05).abs() < 1e-9);
        assert_eq!(p.take(5.31), Some(vec![3]), "1 and 2 were late");
        drop(put);
        assert_eq!(p.take(5.4), Some(vec![4]));
        assert!(p.take(9.0).is_none() && p.done);
        let _ = p.child.wait();
    }

    #[test]
    fn frame_rates() {
        assert_eq!(rate("30/1"), Some(30.0));
        assert!((rate("30000/1001").unwrap() - 29.97).abs() < 0.01);
        assert_eq!((rate("240/1"), rate("0/0"), rate("x")), (Some(60.0), None, None));
    }
}
