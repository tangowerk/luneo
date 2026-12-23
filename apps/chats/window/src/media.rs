//! Pictures of the conversation and what plays in it. Pictures and voice messages in view are fetched by
//! luneo-wa (which decrypts them into its store); sound plays through ffmpeg into PipeWire's pulse server.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::time::{Duration, Instant};

use luneo_kit::Cx;
use serde_json::json;

use crate::Chats;
use crate::model::Msg;

/// Downloads at once.
const FETCH: usize = 4;
/// Repaint of a playing message's progress.
const TICK: Duration = Duration::from_millis(100);

pub enum File {
    Loading,
    Ready(PathBuf),
    Failed(String),
}

struct Play {
    id: String,
    child: Child,
    from: f64,
    since: Instant,
    /// Stopped at this position.
    paused: Option<f64>,
    secs: f64,
}

#[derive(Default)]
pub struct Media {
    files: HashMap<String, File>,
    thumbs: HashMap<String, Option<PathBuf>>,
    play: Option<Play>,
    /// Where a finished or stopped message continues.
    left: HashMap<String, f64>,
    /// Wave boxes of the last frame, for seeking by click.
    pub waves: HashMap<String, [f32; 4]>,
    /// Plays as soon as it is there.
    wanted: Option<String>,
}

impl Media {
    pub fn upload(&mut self, _: &mut Cx<Chats>) {
        self.waves.clear();
    }

    pub fn lost(&mut self) {
        self.files.retain(|_, f| matches!(f, File::Ready(_)));
        self.thumbs.retain(|_, t| t.is_some());
    }

    /// Nothing is being fetched.
    pub fn idle(&self) -> bool {
        !self.files.values().any(|f| matches!(f, File::Loading))
    }

    pub fn file(&self, id: &str) -> Option<&File> {
        self.files.get(id)
    }

    pub fn thumb(&self, id: &str) -> Option<&Path> {
        self.thumbs.get(id)?.as_deref()
    }

    pub fn playing(&self) -> bool {
        self.play.as_ref().is_some_and(|p| p.paused.is_none())
    }

    /// Position (seconds) and whether it runs, for the message `id`.
    pub fn at(&self, id: &str) -> (f64, bool) {
        match self.play.as_ref().filter(|p| p.id == id) {
            Some(p) => (p.paused.unwrap_or_else(|| p.from + p.since.elapsed().as_secs_f64()).min(p.secs.max(0.1)), p.paused.is_none()),
            None => (self.left.get(id).copied().unwrap_or(0.0), false),
        }
    }

    pub fn stop(&mut self, _: &mut Cx<Chats>) {
        if let Some(mut p) = self.play.take() {
            let at = p.paused.unwrap_or_else(|| p.from + p.since.elapsed().as_secs_f64());
            self.left.insert(p.id.clone(), if at + 0.3 >= p.secs { 0.0 } else { at });
            signal(&p.child, libc::SIGCONT);
            signal(&p.child, libc::SIGTERM);
            let _ = p.child.wait();
        }
    }
}

pub fn signal(c: &Child, s: i32) {
    // SAFETY: a signal to our own child, which isn't reaped yet.
    unsafe { libc::kill(c.id() as libc::pid_t, s) };
}

/// A WebP (stickers, some photos) as a PNG beside it; the image loader reads PNG and JPEG.
fn readable(p: PathBuf) -> Result<PathBuf, String> {
    let mut head = [0u8; 12];
    let ok = std::fs::File::open(&p).and_then(|mut f| std::io::Read::read_exact(&mut f, &mut head)).is_ok();
    if !ok || &head[..4] != b"RIFF" || &head[8..] != b"WEBP" {
        return Ok(p);
    }
    let png = p.with_extension("webp.png");
    if png.exists() {
        return Ok(png);
    }
    let tmp = p.with_extension(format!("tmp{}.png", std::process::id()));
    let done = luneo_proto::spawn::command("ffmpeg")
        .args(["-nostdin", "-loglevel", "error", "-y", "-i"])
        .arg(&p)
        .args(["-frames:v", "1"])
        .arg(&tmp)
        .status()
        .is_ok_and(|s| s.success());
    if done && std::fs::rename(&tmp, &png).is_ok() {
        return Ok(png);
    }
    let _ = std::fs::remove_file(&tmp);
    Err("can't show this picture".into())
}

impl Chats {
    /// Fetches a message's file unless it is there or on its way.
    pub fn fetch(&mut self, m: &Msg, now: bool) {
        if now && matches!(self.media.files.get(&m.id), Some(File::Failed(_))) {
            self.media.files.remove(&m.id);
        }
        let busy = self.media.files.values().filter(|f| matches!(f, File::Loading)).count();
        if self.media.files.contains_key(&m.id) || !m.media || (busy >= FETCH && !now) {
            return;
        }
        let id = m.id.clone();
        let picture = matches!(m.kind.as_str(), "image" | "sticker");
        let asked = self.wa.ask(json!({ "cmd": "media", "chat": m.chat, "id": m.id }), move |a, cx, v| {
            let r = match v["path"].as_str() {
                Some(p) if v["ok"] == true => Ok(PathBuf::from(p)),
                _ => Err(v["error"].as_str().unwrap_or("not available").to_string()),
            };
            match r {
                Ok(p) if picture => cx.spawn(move || readable(p), move |a: &mut Chats, cx, r| a.fetched(cx, id, r)),
                r => a.fetched(cx, id, r),
            }
        });
        if asked {
            self.media.files.insert(m.id.clone(), File::Loading);
        }
    }

    fn fetched(&mut self, cx: &mut Cx<Self>, id: String, r: Result<PathBuf, String>) {
        let ok = r.is_ok();
        self.media.files.insert(id.clone(), r.map_or_else(File::Failed, File::Ready));
        if self.media.wanted.as_ref() == Some(&id) {
            self.media.wanted = None;
            if ok {
                self.play(cx, &id);
            }
        }
        self.view_loaded(cx, &id);
        cx.redraw();
    }

    /// The small picture that came with a message, until the real one is there.
    pub fn fetch_thumb(&mut self, m: &Msg) {
        if !m.thumb || self.media.thumbs.contains_key(&m.id) {
            return;
        }
        let id = m.id.clone();
        let asked = self.wa.ask(json!({ "cmd": "thumb", "chat": m.chat, "id": m.id }), move |a, _, v| {
            a.media.thumbs.insert(id, v["path"].as_str().map(PathBuf::from));
        });
        if asked {
            self.media.thumbs.insert(m.id.clone(), None);
        }
    }

    /// Plays or pauses a voice message.
    pub fn play(&mut self, cx: &mut Cx<Self>, id: &str) {
        if let Some(p) = self.media.play.as_mut().filter(|p| p.id == id) {
            match p.paused.take() {
                Some(at) => {
                    p.from = at;
                    p.since = Instant::now();
                    signal(&p.child, libc::SIGCONT);
                    tick(cx);
                }
                None => {
                    p.paused = Some(p.from + p.since.elapsed().as_secs_f64());
                    signal(&p.child, libc::SIGSTOP);
                }
            }
            return;
        }
        let from = self.media.at(id).0;
        self.start(cx, id, from);
    }

    fn start(&mut self, cx: &mut Cx<Self>, id: &str, from: f64) {
        let Some(m) = self.msgs.iter().find(|m| m.id == id).cloned() else { return };
        self.media.stop(cx);
        self.note = None;
        let path = match self.media.files.get(id) {
            // luneod removes a voice message it has written down.
            Some(File::Ready(p)) if p.exists() => p.clone(),
            _ => {
                self.media.files.remove(id);
                self.media.left.insert(id.into(), from);
                self.media.wanted = Some(id.into());
                return self.fetch(&m, true);
            }
        };
        let child = luneo_proto::spawn::command("ffmpeg")
            .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-ss", &format!("{from:.2}"), "-re", "-i"])
            .arg(&path)
            .args(["-map", "0:a:0", "-f", "pulse", "Chats"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .spawn();
        match child {
            Ok(child) => {
                let secs = (m.secs as f64).max(1.0);
                self.media.play = Some(Play { id: id.into(), child, from, since: Instant::now(), paused: None, secs });
                tick(cx);
            }
            Err(e) => self.note = Some(format!("Can't play it: ffmpeg: {e}")),
        }
    }

    /// A click into the waveform: continues there.
    pub fn seek(&mut self, cx: &mut Cx<Self>, id: &str, x: f32) {
        let Some(r) = self.media.waves.get(id).copied() else { return };
        let secs = self.msgs.iter().find(|m| m.id == id).map_or(0.0, |m| m.secs as f64);
        self.start(cx, id, ((x - r[0]) / r[2]).clamp(0.0, 0.98) as f64 * secs);
    }
}

/// Repaints the progress while something plays; notices its end.
fn tick(cx: &mut Cx<Chats>) {
    cx.after(TICK, |a: &mut Chats, cx| {
        let Some(p) = a.media.play.as_mut().filter(|p| p.paused.is_none()) else { return };
        match p.child.try_wait() {
            Ok(None) => tick(cx),
            r => {
                let p = a.media.play.take().expect("playing");
                a.media.left.remove(&p.id);
                if r.is_ok_and(|s| s.is_some_and(|s| !s.success())) {
                    a.note = Some("Can't play this message".into());
                }
            }
        }
        cx.redraw();
    });
    cx.redraw();
}
