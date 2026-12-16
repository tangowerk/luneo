//! Videos attached to a chat that WhatsApp would not take as a video (larger than
//! [`WA_VIDEO_MAX`]): the chip offers "shrink", Enter shrinks and then sends. One ffmpeg job at a
//! time through `capture::convert` (Kind::Chat); the results live in `~/.cache/luneo/whatsapp`
//! (removed after a day, at luneod's start).

use std::path::{Path, PathBuf};

use crate::app::App;
use crate::capture::convert::{self, WA_VIDEO_MAX};

/// The largest file luneo-wa sends at all (it reads the file into memory to encrypt it).
pub const FILE_MAX: u64 = 100 << 20;

#[derive(Default, Debug)]
pub struct Shrink {
    /// Waiting to be shrunk: (chat, file).
    queue: Vec<(String, PathBuf)>,
    /// Shrinking now.
    running: Option<(String, PathBuf)>,
    /// Chats whose attachments go out once their videos are shrunk (Enter was pressed).
    pub send_after: std::collections::HashSet<String>,
}

/// What a chip shows about its file.
#[derive(PartialEq, Debug)]
pub enum State {
    Fine,
    /// Too large to send: a video that can be shrunk (its size) …
    TooBig(u64),
    /// … or another file over [`FILE_MAX`].
    TooLarge(u64),
    Waiting,
    Running(u8),
}

pub fn cache_dir() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))?;
    Some(base.join("luneo/whatsapp"))
}

pub fn is_video(p: &Path) -> bool {
    let e = p.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    matches!(e.as_str(), "mp4" | "m4v" | "mov" | "mkv" | "webm" | "avi" | "wmv" | "flv" | "mpg" | "mpeg" | "ogv" | "3gp" | "ts" | "mts")
}

/// Pure rule: a video over WhatsApp's video limit is shrunk; any other file over [`FILE_MAX`] can't go.
pub fn verdict(video: bool, bytes: u64) -> State {
    if video && bytes > WA_VIDEO_MAX {
        State::TooBig(bytes)
    } else if bytes > FILE_MAX {
        State::TooLarge(bytes)
    } else {
        State::Fine
    }
}

pub fn state(app: &App, chat: &str, f: &Path) -> State {
    if app.ui.chats.shrink.running.as_ref().is_some_and(|(c, p)| c == chat && p == f) {
        return State::Running(convert::chat_progress(app, f).unwrap_or(0));
    }
    if app.ui.chats.shrink.queue.iter().any(|(c, p)| c == chat && p == f) {
        return State::Waiting;
    }
    verdict(is_video(f), std::fs::metadata(f).map_or(0, |m| m.len()))
}

/// Any attachment of `chat` that still has to be shrunk (or is being shrunk).
pub fn pending(app: &App, chat: &str) -> bool {
    let files = app.ui.chats.attach.get(chat).map_or(&[][..], |v| v.as_slice());
    files.iter().any(|f| matches!(state(app, chat, f), State::TooBig(_) | State::Waiting | State::Running(_)))
}

/// The first attachment of `chat` that can't go at all, as an error text.
pub fn blocked(app: &App, chat: &str) -> Option<String> {
    let files = app.ui.chats.attach.get(chat)?;
    files.iter().find_map(|f| match state(app, chat, f) {
        State::TooLarge(b) => Some(format!(
            "{} is {}: WhatsApp files go out up to {} MB",
            f.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
            convert::size_text(b),
            FILE_MAX >> 20
        )),
        _ => None,
    })
}

/// Shrinks `f` (attached to `chat`) when it is too big; queued behind a running job.
pub fn request(app: &mut App, chat: &str, f: &Path) {
    if matches!(state(app, chat, f), State::TooBig(_)) {
        app.ui.chats.suggest_error = None;
        app.ui.chats.shrink.queue.push((chat.to_string(), f.to_path_buf()));
        pump(app);
    }
}

/// Every too big video of `chat`, then sends its attachments.
pub fn shrink_then_send(app: &mut App, chat: &str) {
    let files = app.ui.chats.attach.get(chat).cloned().unwrap_or_default();
    for f in &files {
        request(app, chat, f);
    }
    app.ui.chats.shrink.send_after.insert(chat.to_string());
    app.ui.chats.suggest_error = None;
}

/// The chip of `f` was removed: it is no longer shrunk, a shrunk copy of ours goes.
pub fn forget(app: &mut App, chat: &str, f: &Path) {
    app.ui.chats.suggest_error = None;
    if cache_dir().is_some_and(|d| f.parent() == Some(d.as_path())) {
        let _ = std::fs::remove_file(f);
    }
    app.ui.chats.shrink.queue.retain(|(c, p)| !(c == chat && p == f));
    if app.ui.chats.shrink.running.as_ref().is_some_and(|(c, p)| c == chat && p == f) {
        convert::cancel_chat(app, f);
    }
    if !pending(app, chat) {
        app.ui.chats.shrink.send_after.remove(chat);
    }
}

/// Starts the next queued video when no conversion runs.
pub fn pump(app: &mut App) {
    while app.ui.chats.shrink.running.is_none() && !convert::busy(app) && !app.ui.chats.shrink.queue.is_empty() {
        let (chat, f) = app.ui.chats.shrink.queue.remove(0);
        app.ui.chats.shrink.running = Some((chat.clone(), f.clone()));
        if let Err(e) = convert::start_chat(app, &f, &chat) {
            app.ui.chats.shrink.running = None;
            failed(app, &chat, &e);
        }
    }
    crate::card::refresh(app);
}

/// The end of a shrink job (from `convert`): the attachment becomes the small video.
pub fn done(app: &mut App, chat: &str, src: &Path, res: Result<PathBuf, String>) {
    app.ui.chats.shrink.running = None;
    match res {
        Ok(out) => {
            let list = app.ui.chats.attach.entry(chat.to_string()).or_default();
            match list.iter().position(|p| p == src) {
                Some(i) => list[i] = out,
                None => {
                    let _ = std::fs::remove_file(&out);
                }
            }
            if app.ui.chats.shrink.send_after.contains(chat) && !pending(app, chat) {
                app.ui.chats.shrink.send_after.remove(chat);
                crate::chats::send_attachments(app, chat);
            }
        }
        Err(e) if e == "cancelled" => {}
        Err(e) => failed(app, chat, &e),
    }
    pump(app);
}

fn failed(app: &mut App, chat: &str, e: &str) {
    eprintln!("luneod: shrinking a video for WhatsApp failed: {e}");
    app.ui.chats.suggest_error = Some(format!("video not shrunk: {e}"));
    // Enter was pressed and the panel may be closed: say it where it is seen.
    if app.ui.chats.shrink.send_after.remove(chat) {
        crate::notify::notify(
            app,
            crate::notify::Request {
                app: "WhatsApp".into(),
                summary: "Video not sent".into(),
                body: crate::notify::markup::escape(&format!("shrinking failed: {e}")),
                icon: "dialog-warning".into(),
                ..Default::default()
            },
        );
    }
}

/// At luneod's start: shrunk videos older than a day go.
pub fn sweep() {
    let Some(dir) = cache_dir() else { return };
    let Ok(rd) = std::fs::read_dir(&dir) else { return };
    let day = std::time::Duration::from_secs(86_400);
    for e in rd.flatten() {
        let old = e.metadata().ok().filter(|m| m.is_file()).and_then(|m| m.modified().ok()).and_then(|t| t.elapsed().ok()).is_some_and(|a| a > day);
        if old {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verdicts() {
        assert_eq!(verdict(true, 10_000_000), State::Fine);
        assert_eq!(verdict(true, WA_VIDEO_MAX), State::Fine);
        assert_eq!(verdict(true, WA_VIDEO_MAX + 1), State::TooBig(WA_VIDEO_MAX + 1));
        assert_eq!(verdict(true, 500 << 20), State::TooBig(500 << 20));
        assert_eq!(verdict(false, 90 << 20), State::Fine);
        assert_eq!(verdict(false, FILE_MAX + 1), State::TooLarge(FILE_MAX + 1));
        assert!(is_video(Path::new("/home/user/a.MOV")) && !is_video(Path::new("/home/user/a.pdf")));
    }

    #[test]
    fn plans_fit_the_limit() {
        for secs in [5.0, 60.0, 300.0, 1200.0] {
            let (v, a, side) = convert::chat_plan(secs, 1.0).unwrap();
            let bytes = (v + a) as f64 * 1000.0 / 8.0 * secs;
            assert!(bytes < WA_VIDEO_MAX as f64 * 0.9, "{secs}: {bytes}");
            assert!([640, 960, 1280, 1920].contains(&side));
        }
        // Short clips get full HD, long ones a smaller picture; hours don't fit.
        assert_eq!(convert::chat_plan(60.0, 1.0).unwrap().2, 1920);
        assert!(convert::chat_plan(1500.0, 1.0).unwrap().2 < 1280);
        assert!(convert::chat_plan(4.0 * 3600.0, 1.0).is_none());
        assert!(convert::chat_max_minutes() > 30);
    }
}
