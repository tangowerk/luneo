//! The chats' media viewer (B-116): images, stickers, videos, voice messages and audio shown big in
//! the panel instead of an outside app. Videos and audio play through ffmpeg: frames at exactly the
//! drawn size come over a pipe (raw RGBA), the sound goes to PipeWire's pulse server. Documents: PDFs as
//! pages rendered by pdftoppm (poppler) into the runtime dir, text files as text; other types say so and
//! open in another app only on Enter.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::os::fd::{AsFd, AsRawFd};
use std::path::PathBuf;
use std::process::Stdio;
use std::time::{Duration, Instant};

use calloop::generic::Generic;
use calloop::timer::{TimeoutAction, Timer};
use calloop::{Interest, Mode as CMode, PostAction, RegistrationToken};
use smithay_client_toolkit::seat::keyboard::Keysym;

use crate::app::{App, KeyIn};
use crate::panel::{Hit, Hits, fit, ui};
use crate::theme::Theme;
use crate::whatsapp::Msg;
use luneo_render::{Canvas, Rgba};

/// Renderer key of the playing video's frame (top bits clear: not a raw or glyph key).
const FRAME_KEY: u64 = 0x3c57_4156_4945_5700;
/// Kinds the viewer shows.
const KINDS: [&str; 6] = ["image", "sticker", "video", "voice", "audio", "document"];
/// PDF pages rendered at most (the first ones), and their long side in pixels.
const MAX_PAGES: u32 = 40;
const PAGE_PX: u32 = 1600;
/// Text files shown up to this size; longer lines are cut for the view.
const MAX_TEXT: u64 = 512 * 1024;
const MAX_LINE: usize = 4000;

/// A document in the viewer.
#[derive(Debug, Clone)]
pub enum Doc {
    Rendering,
    /// Rendered PDF pages (files in `dir`, this render's own folder), the document's page count, the page shown.
    Pages { dir: PathBuf, files: Vec<PathBuf>, total: u32, page: usize },
    /// A text file's lines and the first line shown.
    Text { lines: Vec<String>, top: usize },
    /// No preview (why); Enter opens it in another app.
    Outside(String),
}
const SEEK: f64 = 10.0;

#[derive(Default)]
pub struct Viewer {
    pub chat: String,
    pub id: String,
    pub kind: String,
    pub path: Option<PathBuf>,
    pub error: Option<String>,
    play: Option<Play>,
    pub paused: bool,
    pub ended: bool,
    /// Seconds played before `since` (the last start or resume).
    pos: f64,
    since: Option<Instant>,
    pub dur: f64,
    /// Source size (ffprobe), for fitting the frames.
    src: Option<(u32, u32)>,
    has_audio: bool,
    /// The uploaded frame's physical size and its logical size on screen.
    frame: Option<(u32, u32)>,
    /// Media box (logical, card surface) and scale at the last paint; the progress bar.
    rect: Cell<[f32; 4]>,
    scale: Cell<f32>,
    bar: Cell<[f32; 4]>,
    /// The progress repaint timer (removed on close, so a quickly reopened viewer doesn't get two).
    tick: Option<calloop::RegistrationToken>,
    pub doc: Option<Doc>,
    /// Text lines that fit at the last paint (page keys move by this).
    text_rows: Cell<usize>,
    /// Text lines wrapped at the width of the last paint (by line index): each line is wrapped once.
    wrapped: RefCell<(f32, HashMap<usize, Vec<String>>)>,
    /// The document render this viewer waits for (a late one of an earlier viewer is thrown away).
    render: u64,
}

struct Play {
    pid: u32,
    token: Option<RegistrationToken>,
    buf: Vec<u8>,
    size: (u32, u32),
}

impl std::fmt::Debug for Viewer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Viewer").field("kind", &self.kind).field("playing", &self.play.as_ref().map(|p| p.pid)).finish()
    }
}

/// Footer hint while the viewer is open.
pub fn hint(app: &App) -> Option<String> {
    let v = app.ui.chats.viewer.as_ref()?;
    Some(if matches!(v.kind.as_str(), "video" | "voice" | "audio") {
        "space play/pause · shift+←/→ 10 s back/ahead · ←/→ previous/next · esc close".into()
    } else if v.kind == "document" {
        match v.doc {
            Some(Doc::Pages { .. }) => "↑/↓ pages · ←/→ previous/next · enter open in another app · esc close".into(),
            Some(Doc::Text { .. }) => "↑/↓ pgup/pgdn scroll · ←/→ previous/next · enter open in another app · esc close".into(),
            _ => "enter open in another app · ←/→ previous/next · esc close".into(),
        }
    } else {
        "←/→ previous/next · esc close".into()
    })
}

/// For introspect (no names or paths).
pub fn state(app: &App) -> serde_json::Value {
    let Some(v) = app.ui.chats.viewer.as_ref() else { return serde_json::Value::Null };
    serde_json::json!({
        "kind": v.kind, "loaded": v.path.is_some(), "error": v.error, "playing": v.play.is_some() && !v.paused,
        "paused": v.paused, "ended": v.ended, "frame": v.frame, "pos": position(v), "dur": v.dur,
        "doc": v.doc.as_ref().map(|d| match d {
            Doc::Rendering => serde_json::json!({ "rendering": true }),
            Doc::Pages { files, total, page, .. } => serde_json::json!({ "pages": files.len(), "total": total, "page": page }),
            Doc::Text { lines, top } => serde_json::json!({ "lines": lines.len(), "top": top }),
            Doc::Outside(why) => serde_json::json!({ "outside": why }),
        }),
    })
}

pub fn is_open(app: &App) -> bool {
    app.ui.chats.viewer.is_some()
}

fn showable(m: &Msg) -> bool {
    KINDS.contains(&m.kind.as_str()) && m.media && !m.deleted
}

/// Opens message `id` of the open chat in the viewer.
pub fn open(app: &mut App, chat: &str, id: &str) {
    let Some(m) = app.core.whatsapp.open.as_ref().and_then(|o| o.msgs.iter().find(|m| m.id == id)).cloned() else { return };
    if !showable(&m) {
        crate::whatsapp::open_media(app, chat, id);
        return;
    }
    close(app);
    app.ui.chats.viewer = Some(Viewer { chat: chat.to_string(), id: id.to_string(), kind: m.kind.clone(), dur: m.secs as f64, ..Default::default() });
    crate::whatsapp::fetch_media(app, chat, id);
    crate::card::refresh(app);
}

/// The download for the viewer arrived (or failed).
pub fn loaded(app: &mut App, id: &str, r: Result<PathBuf, String>) {
    let Some(v) = app.ui.chats.viewer.as_mut().filter(|v| v.id == id) else { return };
    match r {
        Ok(p) => {
            if matches!(v.kind.as_str(), "video" | "voice" | "audio") {
                probe(v, &p);
            }
            v.path = Some(p.clone());
            let kind = v.kind.clone();
            if kind == "document" {
                v.doc = Some(Doc::Rendering);
            }
            if matches!(kind.as_str(), "video" | "voice" | "audio") {
                start_when_placed(app, 0.0, 0);
            }
            if kind == "document" {
                let name = app.core.whatsapp.open.as_ref().and_then(|o| o.msgs.iter().find(|m| m.id == id)).map(|m| m.text.clone()).unwrap_or_default();
                static RENDERS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
                let seq = RENDERS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                if let Some(v) = app.ui.chats.viewer.as_mut() {
                    v.render = seq;
                }
                crate::files::background(app, move || prepare_doc(&p, &name, seq), move |app, d| {
                    match app.ui.chats.viewer.as_mut().filter(|v| v.render == seq) {
                        Some(v) => {
                            v.doc = Some(d);
                            crate::card::refresh(app);
                        }
                        // The viewer closed or moved on meanwhile: its pages go.
                        None => drop_pages(&d),
                    }
                });
            }
        }
        Err(e) => v.error = Some(e),
    }
    crate::card::refresh(app);
}

/// Where render `seq`'s pages go: the runtime dir (memory, gone at logout), one folder per luneod and render.
fn doc_dir(seq: u64) -> PathBuf {
    let base = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    base.join(format!("luneo-docview-{}", std::process::id())).join(seq.to_string())
}

/// Removes a document's rendered pages (viewer closed or moved on, or a render nobody waits for any more).
fn drop_pages(d: &Doc) {
    if let Doc::Pages { dir, .. } = d {
        let _ = std::fs::remove_dir_all(dir);
        // The luneod folder too once it is empty (fails while other renders have theirs in it).
        if let Some(parent) = dir.parent() {
            let _ = std::fs::remove_dir(parent);
        }
    }
}

/// Text file types by name, also when WhatsApp's mime type says nothing.
const TEXT_EXT: [&str; 10] = ["txt", "md", "csv", "log", "json", "xml", "yaml", "yml", "ini", "toml"];

/// Off the event loop: renders a PDF's first pages or reads a text file.
fn prepare_doc(path: &std::path::Path, name: &str, seq: u64) -> Doc {
    let ext = |s: &str| s.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
    let (pe, ne) = (ext(&path.to_string_lossy()), ext(name));
    if pe == "pdf" || ne == "pdf" {
        return render_pdf(path, seq).unwrap_or_else(Doc::Outside);
    }
    if pe == "txt" || TEXT_EXT.contains(&ne.as_str()) {
        let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        if size > MAX_TEXT {
            return Doc::Outside(format!("a text of {} KB: too long to show here", size / 1024));
        }
        return match std::fs::read(path).map(String::from_utf8) {
            Ok(Ok(t)) => Doc::Text { lines: t.lines().map(text_line).collect(), top: 0 },
            _ => Doc::Outside("not readable as text".into()),
        };
    }
    Doc::Outside(if ne.is_empty() { "no preview for this file".into() } else { format!("no preview for .{ne} files") })
}

/// A text line for the view: tabs as spaces, cut after MAX_LINE characters.
fn text_line(l: &str) -> String {
    let mut s: String = l.chars().take(MAX_LINE).collect::<String>().replace('\t', "    ");
    if l.chars().nth(MAX_LINE).is_some() {
        s.push_str(" …");
    }
    s
}

fn render_pdf(path: &std::path::Path, seq: u64) -> Result<Doc, String> {
    let info = crate::spawn::command("pdfinfo").arg(path).stderr(Stdio::null()).output().map_err(|_| "pdftoppm/pdfinfo (poppler) is not installed".to_string())?;
    let total: u32 = String::from_utf8_lossy(&info.stdout)
        .lines()
        .find_map(|l| l.strip_prefix("Pages:").and_then(|n| n.trim().parse().ok()))
        .ok_or("not a readable PDF")?;
    let dir = doc_dir(seq);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let prefix = dir.join("page");
    let last = total.clamp(1, MAX_PAGES);
    let ok = crate::spawn::command("pdftoppm")
        .args(["-png", "-scale-to", &PAGE_PX.to_string(), "-f", "1", "-l", &last.to_string()])
        .arg(path)
        .arg(&prefix)
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    let own = |p: &PathBuf| p.extension().is_some_and(|e| e == "png") && p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("page-"));
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir).map(|d| d.flatten().map(|e| e.path()).filter(own).collect()).unwrap_or_default();
    files.sort();
    let doc = Doc::Pages { dir, files, total, page: 0 };
    if !ok || matches!(&doc, Doc::Pages { files, .. } if files.is_empty()) {
        drop_pages(&doc);
        return Err("the PDF could not be rendered".into());
    }
    Ok(doc)
}

/// ↑/↓, PgUp/PgDn, Home/End in a document: pages or text lines.
fn doc_move(app: &mut App, k: Keysym) -> bool {
    let Some(v) = app.ui.chats.viewer.as_mut() else { return false };
    let rows = v.text_rows.get().max(1);
    match v.doc.as_mut() {
        Some(Doc::Pages { files, page, .. }) => {
            let n = files.len();
            *page = match k {
                Keysym::Down | Keysym::Page_Down | Keysym::space => (*page + 1).min(n - 1),
                Keysym::Up | Keysym::Page_Up => page.saturating_sub(1),
                Keysym::Home => 0,
                Keysym::End => n - 1,
                _ => return false,
            };
        }
        Some(Doc::Text { lines, top }) => {
            let max = lines.len().saturating_sub(rows);
            *top = match k {
                Keysym::Down => (*top + 1).min(max),
                Keysym::Up => top.saturating_sub(1),
                Keysym::Page_Down | Keysym::space => (*top + rows.saturating_sub(1).max(1)).min(max),
                Keysym::Page_Up => top.saturating_sub(rows.saturating_sub(1).max(1)),
                Keysym::Home => 0,
                Keysym::End => max,
                _ => return false,
            };
        }
        _ => return false,
    }
    true
}

/// Duration, picture size and whether there is sound (ffprobe; a local file, a few ms).
fn probe(v: &mut Viewer, p: &std::path::Path) {
    let out = crate::spawn::command("ffprobe")
        .args(["-v", "error", "-show_entries", "stream=codec_type,width,height:format=duration", "-of", "json"])
        .arg(p)
        .stdin(Stdio::null())
        .output();
    let Ok(out) = out else { return };
    let Ok(j) = serde_json::from_slice::<serde_json::Value>(&out.stdout) else { return };
    if let Some(d) = j["format"]["duration"].as_str().and_then(|s| s.parse::<f64>().ok()) {
        v.dur = d;
    }
    for s in j["streams"].as_array().into_iter().flatten() {
        match s["codec_type"].as_str() {
            Some("video") => v.src = s["width"].as_u64().zip(s["height"].as_u64()).map(|(w, h)| (w as u32, h as u32)),
            Some("audio") => v.has_audio = true,
            _ => {}
        }
    }
}

/// Starts playback once a paint placed the media box (the frames are made at its size).
fn start_when_placed(app: &mut App, from: f64, tries: u32) {
    let Some(id) = app.ui.chats.viewer.as_ref().map(|v| v.id.clone()) else { return };
    let placed = app.ui.chats.viewer.as_ref().is_some_and(|v| v.rect.get()[2] > 0.0);
    if placed || tries > 20 {
        start(app, from);
        return;
    }
    crate::card::refresh(app);
    let _ = app.handle().insert_source(Timer::from_duration(Duration::from_millis(30)), move |_, _, app: &mut App| {
        // Only for the viewer it was meant for (closed and another one opened: that one starts itself).
        if app.ui.chats.viewer.as_ref().is_some_and(|v| v.id == id) {
            start_when_placed(app, from, tries + 1);
        }
        TimeoutAction::Drop
    });
}

/// The frame size for the box: the source's aspect, whole physical pixels, even.
fn frame_size(v: &Viewer) -> (u32, u32) {
    let [_, _, bw, bh] = v.rect.get();
    let s = v.scale.get().max(1.0);
    let (sw, sh) = v.src.unwrap_or((16, 9));
    let k = (bw / sw as f32).min(bh / sh as f32);
    let (w, h) = ((sw as f32 * k * s) as u32 & !1, (sh as f32 * k * s) as u32 & !1);
    (w.max(2), h.max(2))
}

fn start(app: &mut App, from: f64) {
    stop_play(app);
    let Some(v) = app.ui.chats.viewer.as_mut() else { return };
    let Some(path) = v.path.clone() else { return };
    let video = v.kind == "video" && v.src.is_some();
    let size = frame_size(v);
    let mut cmd = crate::spawn::command("ffmpeg");
    cmd.args(["-nostdin", "-hide_banner", "-loglevel", "error", "-ss", &format!("{from:.2}"), "-re", "-i"]).arg(&path);
    if video {
        cmd.args(["-map", "0:v:0", "-vf", &format!("scale={}:{},format=rgba", size.0, size.1), "-f", "rawvideo", "pipe:1"]);
    }
    if v.has_audio {
        cmd.args(["-map", "0:a:0", "-f", "pulse", "WhatsApp"]);
    }
    if !video && !v.has_audio {
        v.error = Some("nothing to play".into());
        return;
    }
    cmd.stdin(Stdio::null()).stdout(if video { Stdio::piped() } else { Stdio::null() }).stderr(Stdio::inherit());
    // SAFETY: only async-signal-safe calls between fork and exec (calloop's blocked mask isn't inherited).
    unsafe {
        use std::os::unix::process::CommandExt;
        cmd.pre_exec(|| {
            let mut set: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut set);
            libc::pthread_sigmask(libc::SIG_SETMASK, &set, std::ptr::null_mut());
            Ok(())
        });
    }
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            v.error = Some(format!("ffmpeg: {e}"));
            return;
        }
    };
    let pid = child.id();
    let mut token = None;
    if let Some(out) = child.stdout.take() {
        // SAFETY: fcntl on an fd we own.
        unsafe {
            let fd = out.as_raw_fd();
            let fl = libc::fcntl(fd, libc::F_GETFL);
            libc::fcntl(fd, libc::F_SETFL, fl | libc::O_NONBLOCK);
        }
        token = app
            .handle()
            .insert_source(Generic::new(out, Interest::READ, CMode::Level), move |_, out, app: &mut App| {
                let mut chunk = vec![0u8; 1 << 18];
                loop {
                    // SAFETY: read into a local buffer from the fd we own.
                    let n = unsafe { libc::read(out.as_fd().as_raw_fd(), chunk.as_mut_ptr() as *mut _, chunk.len()) };
                    if n > 0 {
                        if let Some(p) = app.ui.chats.viewer.as_mut().and_then(|v| v.play.as_mut()).filter(|p| p.pid == pid) {
                            p.buf.extend_from_slice(&chunk[..n as usize]);
                        }
                        continue;
                    }
                    frames(app, pid);
                    return Ok(if n == 0 { PostAction::Remove } else { PostAction::Continue });
                }
            })
            .ok();
    }
    crate::spawn::watch(app, child, Some(Box::new(move |app: &mut App, _| ended(app, pid))));
    let Some(v) = app.ui.chats.viewer.as_mut() else { return };
    v.play = Some(Play { pid, token, buf: Vec::new(), size });
    v.pos = from;
    v.since = Some(Instant::now());
    v.paused = false;
    v.ended = false;
    tick(app);
}

/// Complete frames in the buffer: the newest is shown, older ones are skipped.
fn frames(app: &mut App, pid: u32) {
    let Some(p) = app.ui.chats.viewer.as_mut().and_then(|v| v.play.as_mut()).filter(|p| p.pid == pid) else { return };
    let n = (p.size.0 * p.size.1 * 4) as usize;
    if p.buf.len() < n {
        return;
    }
    let whole = p.buf.len() / n * n;
    let px = p.buf[whole - n..whole].to_vec();
    p.buf.drain(..whole);
    let size = p.size;
    let v = app.ui.chats.viewer.as_mut().expect("viewer");
    let old = v.frame.replace(size);
    if let Some((w, h)) = old.filter(|o| *o != size) {
        app.drop_image((FRAME_KEY, w, h));
    }
    app.put_image((FRAME_KEY, size.0, size.1), px);
    app.pin_image((FRAME_KEY, size.0, size.1));
    crate::card::refresh_soon(app);
}

fn ended(app: &mut App, pid: u32) {
    let Some(v) = app.ui.chats.viewer.as_mut().filter(|v| v.play.as_ref().is_some_and(|p| p.pid == pid)) else { return };
    if let Some(t) = v.play.take().and_then(|p| p.token) {
        app.handle().remove(t);
    }
    let v = app.ui.chats.viewer.as_mut().expect("viewer");
    v.ended = true;
    v.paused = false;
    v.since = None;
    v.pos = v.dur;
    crate::card::refresh(app);
}

/// Repaints the progress a few times a second while something plays; stops the sound when the
/// chats aren't on screen any more.
fn tick(app: &mut App) {
    if app.ui.chats.viewer.as_ref().is_none_or(|v| v.tick.is_some()) {
        return;
    }
    let t = app
        .handle()
        .insert_source(Timer::from_duration(Duration::from_millis(250)), |_, _, app: &mut App| {
            if !crate::whatsapp::viewing_chats(app) {
                if let Some(v) = app.ui.chats.viewer.as_mut() {
                    v.tick = None;
                }
                close(app);
                return TimeoutAction::Drop;
            }
            let Some(v) = app.ui.chats.viewer.as_mut() else { return TimeoutAction::Drop };
            if v.play.is_none() || v.paused {
                v.tick = None;
                return TimeoutAction::Drop;
            }
            crate::card::refresh_soon(app);
            TimeoutAction::ToDuration(Duration::from_millis(250))
        })
        .ok();
    if let Some(v) = app.ui.chats.viewer.as_mut() {
        v.tick = t;
    }
}

fn stop_play(app: &mut App) {
    let Some(p) = app.ui.chats.viewer.as_mut().and_then(|v| v.play.take()) else { return };
    // SAFETY: signals to our own child.
    unsafe {
        libc::kill(p.pid as libc::pid_t, libc::SIGCONT);
        libc::kill(p.pid as libc::pid_t, libc::SIGTERM);
    }
    if let Some(t) = p.token {
        app.handle().remove(t);
    }
}

/// Closes the viewer (stops playback, frees the frame).
pub fn close(app: &mut App) {
    stop_play(app);
    if let Some(d) = app.ui.chats.viewer.as_ref().and_then(|v| v.doc.as_ref()) {
        drop_pages(d);
    }
    if let Some(t) = app.ui.chats.viewer.as_mut().and_then(|v| v.tick.take()) {
        app.handle().remove(t);
    }
    if let Some((w, h)) = app.ui.chats.viewer.take().and_then(|v| v.frame) {
        app.drop_image((FRAME_KEY, w, h));
    }
}

/// Seconds played.
fn position(v: &Viewer) -> f64 {
    let p = v.pos + v.since.filter(|_| !v.paused).map_or(0.0, |s| s.elapsed().as_secs_f64());
    if v.dur > 0.0 { p.min(v.dur) } else { p }
}

fn toggle(app: &mut App) {
    let Some(v) = app.ui.chats.viewer.as_mut() else { return };
    if v.ended || (v.play.is_none() && v.path.is_some()) {
        let from = if v.ended { 0.0 } else { v.pos };
        start(app, from);
        return;
    }
    let Some(pid) = v.play.as_ref().map(|p| p.pid) else { return };
    if v.paused {
        // SAFETY: signal to our own child.
        unsafe { libc::kill(pid as libc::pid_t, libc::SIGCONT) };
        v.paused = false;
        v.since = Some(Instant::now());
        tick(app);
    } else {
        v.pos = position(v);
        v.paused = true;
        // SAFETY: signal to our own child.
        unsafe { libc::kill(pid as libc::pid_t, libc::SIGSTOP) };
    }
}

fn seek(app: &mut App, to: f64) {
    let Some(v) = app.ui.chats.viewer.as_ref() else { return };
    if v.path.is_none() || !matches!(v.kind.as_str(), "video" | "voice" | "audio") {
        return;
    }
    let to = to.clamp(0.0, (v.dur - 0.5).max(0.0));
    start(app, to);
}

/// The previous/next media message of the chat.
fn step(app: &mut App, dir: i64) {
    let Some(v) = app.ui.chats.viewer.as_ref() else { return };
    let (chat, id) = (v.chat.clone(), v.id.clone());
    let Some(o) = app.core.whatsapp.open.as_ref().filter(|o| o.chat == chat) else { return };
    // Documents only open when asked for (Enter on them): stepping would download and render each one.
    let media: Vec<&Msg> = o.msgs.iter().filter(|m| m.id == id || (showable(m) && m.kind != "document")).collect();
    let Some(i) = media.iter().position(|m| m.id == id) else { return };
    let j = i as i64 + dir;
    if j < 0 || j >= media.len() as i64 {
        return;
    }
    let next = media[j as usize].id.clone();
    open(app, &chat, &next);
}

/// Keys while the viewer is open (all of them stay here).
pub fn key(app: &mut App, k: &KeyIn) -> bool {
    match k.sym {
        Keysym::Escape => close(app),
        Keysym::Left | Keysym::Right if k.shift => {
            let d = if k.sym == Keysym::Left { -SEEK } else { SEEK };
            if let Some(p) = app.ui.chats.viewer.as_ref().map(position) {
                seek(app, p + d);
            }
        }
        Keysym::Left => step(app, -1),
        Keysym::Right => step(app, 1),
        // Documents: Enter hands the file to another app (the user's choice, never on its own).
        Keysym::Return | Keysym::KP_Enter if app.ui.chats.viewer.as_ref().is_some_and(|v| v.kind == "document") => {
            if let Some(v) = app.ui.chats.viewer.as_ref() {
                let (chat, id) = (v.chat.clone(), v.id.clone());
                crate::whatsapp::open_media(app, &chat, &id);
            }
        }
        // Documents don't play: other keys (space while rendering or without a preview) do nothing.
        s if app.ui.chats.viewer.as_ref().is_some_and(|v| v.kind == "document") => {
            doc_move(app, s);
        }
        Keysym::space | Keysym::Return | Keysym::KP_Enter => toggle(app),
        _ => {}
    }
    crate::card::refresh(app);
    true
}

pub fn click(app: &mut App, h: &Hit) {
    match h {
        Hit::ViewerClose => close(app),
        Hit::ViewerPrev => step(app, -1),
        Hit::ViewerNext => step(app, 1),
        Hit::ViewerPlay => toggle(app),
        Hit::ViewerSeek => {
            let x = app.pointer_at.as_ref().map_or(0.0, |p| p.x as f32);
            if let Some(v) = app.ui.chats.viewer.as_ref() {
                let [bx, _, bw, _] = v.bar.get();
                let f = ((x - bx) / bw.max(1.0)).clamp(0.0, 1.0) as f64;
                let to = f * v.dur;
                seek(app, to);
            }
        }
        _ => {}
    }
    crate::card::refresh(app);
}

fn paint_doc(c: &mut Canvas, t: &Theme, app: &App, v: &Viewer, [mx, my, mw, mh]: [f32; 4]) {
    let bf = ui(t, t.fs_body, false);
    let sf = ui(t, t.fs_small, false);
    let name = app.core.whatsapp.open.as_ref().and_then(|o| o.msgs.iter().find(|m| m.id == v.id)).map(|m| m.text.clone()).unwrap_or_default();
    let center = |c: &mut Canvas, s: &str, y: f32, f, col: Rgba| {
        let s = fit(c, s, f, mw - 40.0);
        let sw = c.measure(&s, f);
        c.text(mx + (mw - sw) / 2.0, y, &s, f, col);
    };
    match &v.doc {
        None | Some(Doc::Rendering) => center(c, "rendering …", my + mh / 2.0, bf, t.muted),
        Some(Doc::Pages { files, total, page, .. }) => {
            let foot = 26.0;
            let shown = files.get(*page).is_some_and(|p| c.image(mx, my, mw, mh - foot, 0.0, app.images.file_fit(p, crate::images::Fit::Contain)));
            if !shown {
                center(c, "loading …", my + mh / 2.0, bf, t.muted);
            }
            let more = if (files.len() as u32) < *total { format!(" (first {} shown)", files.len()) } else { String::new() };
            center(c, &format!("{name} · page {} of {total}{more}", page + 1), my + mh - 6.0, sf, t.muted);
        }
        Some(Doc::Text { lines, top }) => {
            // A sheet: lines from `top`, wrapped to the width, as many as fit.
            let (px, pw) = (mx + (mw - (mw).min(900.0)) / 2.0, mw.min(900.0));
            let mh = mh - 24.0;
            c.rrect(px, my, pw, mh, 6.0, t.surface);
            let lh = (t.fs_body * 1.45).round();
            let mut y = my + 18.0 + lh / 2.0;
            let bottom = my + mh - 12.0;
            let mut rows = 0;
            let mut wrapped = v.wrapped.borrow_mut();
            if wrapped.0 != pw {
                *wrapped = (pw, HashMap::new());
            }
            for (i, l) in lines.iter().enumerate().skip(*top) {
                let parts = wrapped.1.entry(i).or_insert_with(|| if l.is_empty() { vec![String::new()] } else { crate::chats::wrap_text(c, l, bf, pw - 40.0) });
                // A line that doesn't fit whole ends the sheet; the first one shows what fits (clipped).
                if rows > 0 && y + lh * (parts.len() as f32 - 1.0) > bottom {
                    break;
                }
                for part in parts.iter() {
                    if y > bottom {
                        break;
                    }
                    c.text(px + 20.0, y, part, bf, t.text);
                    y += lh;
                }
                rows += 1;
            }
            v.text_rows.set(rows);
            let pos = format!("{name} · lines {}–{} of {}", top + 1, top + rows, lines.len());
            let pw2 = c.measure(&pos, sf);
            c.text(px + pw - pw2 - 12.0, my + mh + 14.0, &pos, sf, t.faint);
        }
        Some(Doc::Outside(why)) => {
            let gf = ui(t, 64.0, false);
            let g = "📄";
            let gw = c.measure(g, gf);
            c.text(mx + (mw - gw) / 2.0, my + mh * 0.35, g, gf, t.text);
            center(c, &name, my + mh * 0.35 + 70.0, bf, t.text);
            center(c, &format!("{why} · enter opens it in another app"), my + mh * 0.35 + 100.0, sf, t.muted);
        }
    }
}

fn clock(s: f64) -> String {
    let s = s.max(0.0) as u64;
    format!("{}:{:02}", s / 60, s % 60)
}

/// Paints the viewer over the whole chats area.
pub fn paint(c: &mut Canvas, t: &Theme, app: &App, x: f32, y: f32, w: f32, h: f32, hits: &mut Hits) {
    let Some(v) = app.ui.chats.viewer.as_ref() else { return };
    c.rect(x, y, w, h, Rgba(6, 6, 8, 255));
    // A click on the backdrop closes; everything under it is covered.
    hits.push(x, y, w, h, Hit::ViewerClose);
    let sf = ui(t, t.fs_small, false);
    let bf = ui(t, t.fs_body, false);
    let m = app.core.whatsapp.open.as_ref().and_then(|o| o.msgs.iter().find(|m| m.id == v.id));
    // Top line: who and when; keys on the right.
    if let Some(m) = m {
        let who = if m.mine { "You".to_string() } else { crate::whatsapp::chat_name(app, &m.sender).chars().take(40).collect() };
        let who = if who.is_empty() { crate::whatsapp::chat_name(app, &v.chat) } else { who };
        let when = crate::chats::when_long(m.ts);
        let head = fit(c, &format!("{who} · {when}"), bf, w * 0.5);
        c.text(x + 18.0, y + 20.0, &head, bf, t.text);
    }
    let playable = matches!(v.kind.as_str(), "video" | "voice" | "audio");

    let bar_h = if playable { 52.0 } else { 0.0 };
    let (mx, my, mw, mh) = (x + 56.0, y + 44.0, w - 112.0, h - 44.0 - bar_h - 16.0);
    v.rect.set([mx, my, mw, mh]);
    v.scale.set(c.scale());
    // Prev/next arrows at the sides (only where there is one).
    let media: Vec<&Msg> =
        app.core.whatsapp.open.as_ref().map(|o| o.msgs.iter().filter(|m| showable(m)).collect()).unwrap_or_default();
    let i = media.iter().position(|m| m.id == v.id);
    let af = ui(t, 28.0, false);
    if i.is_some_and(|i| i > 0) {
        c.text(x + 18.0, my + mh / 2.0, "‹", af, t.text);
        hits.push(x, my, 54.0, mh, Hit::ViewerPrev);
    }
    if i.is_some_and(|i| i + 1 < media.len()) {
        c.text(x + w - 34.0, my + mh / 2.0, "›", af, t.text);
        hits.push(x + w - 54.0, my, 54.0, mh, Hit::ViewerNext);
    }
    let center = |c: &mut Canvas, s: &str, col: Rgba| {
        let sw = c.measure(s, bf);
        c.text(mx + (mw - sw) / 2.0, my + mh / 2.0, s, bf, col);
    };
    if let Some(e) = &v.error {
        center(c, &format!("can't show it: {e}"), t.warn);
    } else if v.path.is_none() {
        // Meanwhile the thumbnail, if there is one.
        let w2 = &app.core.whatsapp;
        let shown = w2.full.get(&v.id).or(w2.thumbs.get(&v.id)).is_some_and(|p| {
            let k = app.images.file_fit(p, crate::images::Fit::Contain);
            c.image(mx, my, mw, mh, 0.0, k)
        });
        if !shown {
            center(c, "loading …", t.muted);
        }
    } else if let Some(p) = v.path.as_ref().filter(|_| matches!(v.kind.as_str(), "image" | "sticker")) {
        let k = app.images.file_fit(p, crate::images::Fit::Contain);
        if !c.image(mx, my, mw, mh, 0.0, k) {
            center(c, "loading …", t.muted);
        }
    } else if v.kind == "document" {
        paint_doc(c, t, app, v, [mx, my, mw, mh]);
    } else if v.kind == "video" {
        let drawn = v.frame.is_some_and(|(pw, ph)| {
            let s = c.scale();
            let (fw, fh) = (pw as f32 / s, ph as f32 / s);
            c.image(mx + (mw - fw) / 2.0, my + (mh - fh) / 2.0, fw, fh, 0.0, FRAME_KEY)
        });
        if !drawn {
            let thumb = app.core.whatsapp.thumbs.get(&v.id).is_some_and(|p| {
                let k = app.images.file_fit(p, crate::images::Fit::Contain);
                c.image(mx, my, mw, mh, 0.0, k)
            });
            if !thumb {
                center(c, "starting …", t.muted);
            }
        }
    } else {
        // Voice and audio: a big glyph, a voice message's text below.
        let gf = ui(t, 64.0, false);
        let g = if v.kind == "voice" { "🎤" } else { "🎵" };
        let gw = c.measure(g, gf);
        c.text(mx + (mw - gw) / 2.0, my + mh * 0.35, g, gf, t.text);
        if let Some(tr) = m.map(|m| m.transcript.as_str()).filter(|s| !s.is_empty()) {
            let lines = crate::chats::wrap_text(c, tr, bf, (mw * 0.7).min(720.0));
            let lh = (t.fs_body * 1.5).round();
            let mut ly = my + mh * 0.35 + 70.0;
            for l in lines.iter().take(((mh * 0.6) / lh) as usize) {
                let lw = c.measure(l, bf);
                c.text(mx + (mw - lw) / 2.0, ly, l, bf, t.text);
                ly += lh;
            }
        }
    }
    if playable {
        // Play/pause, time, the progress track.
        let by = y + h - bar_h;
        let pf = ui(t, 20.0, false);
        let g = if v.play.is_some() && !v.paused { "⏸" } else { "▶" };
        c.text(x + 24.0, by + bar_h / 2.0 - 4.0, g, pf, t.text);
        hits.push(x + 12.0, by, 44.0, bar_h - 8.0, Hit::ViewerPlay);
        let pos = position(v);
        let tm = format!("{} / {}", clock(pos), clock(v.dur));
        let tw = c.measure(&tm, sf);
        c.text(x + w - 20.0 - tw, by + bar_h / 2.0 - 4.0, &tm, sf, t.muted);
        let (tx, tw2) = (x + 64.0, w - 64.0 - 36.0 - tw);
        let ty = by + bar_h / 2.0 - 6.0;
        c.rrect(tx, ty, tw2, 4.0, 2.0, t.surface_hi);
        let f = if v.dur > 0.0 { (pos / v.dur) as f32 } else { 0.0 };
        c.rrect(tx, ty, tw2 * f.clamp(0.0, 1.0), 4.0, 2.0, t.accent);
        v.bar.set([tx, ty, tw2, 4.0]);
        hits.push(tx, ty - 10.0, tw2, 24.0, Hit::ViewerSeek);
    }
}
