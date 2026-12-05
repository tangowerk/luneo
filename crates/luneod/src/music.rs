//! Music (B-100): a small YouTube player in the panel. Typing in the music mode searches YouTube
//! with yt-dlp (in a thread, 500 ms after the last key); Enter plays the picked track and the
//! ones after it with mpv, audio only. mpv-mpris makes the player show in the panel's media row
//! and react to the media keys. Needs `yt-dlp` and `mpv` (+ `mpv-mpris`), see
//! docs/system-requirements.md.

use std::process::{Command, Stdio};
use std::time::Duration;

use calloop::RegistrationToken;
use calloop::channel::{Channel, Event, Sender};
use calloop::timer::{TimeoutAction, Timer};
use serde::Serialize;
use serde_json::{Value as Json, json};

use crate::app::App;

const RESULTS: usize = 15;
const DEBOUNCE: Duration = Duration::from_millis(500);

#[derive(Clone, Debug, Serialize, serde::Deserialize, schemars::JsonSchema, PartialEq)]
pub struct Track {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub channel: String,
    /// Seconds (0: unknown, e.g. a live stream).
    #[serde(default)]
    pub duration: u64,
}

impl Track {
    pub fn url(&self) -> String {
        format!("https://www.youtube.com/watch?v={}", self.id)
    }

    pub fn detail(&self) -> String {
        let d = if self.duration > 0 { format!("{}:{:02}", self.duration / 60, self.duration % 60) } else { "live".into() };
        if self.channel.is_empty() { d } else { format!("{} · {d}", self.channel) }
    }
}

type Found = (String, Result<Vec<Track>, String>);

#[derive(Default)]
pub struct State {
    /// The query the results belong to.
    pub query: String,
    pub results: Vec<Track>,
    /// A search running for this query.
    pub searching: Option<String>,
    pub error: Option<String>,
    timer: Option<RegistrationToken>,
    tx: Option<Sender<Found>>,
    /// The mpv process and what it plays (from the first track on).
    pub player: Option<(u32, Vec<Track>)>,
}

/// yt-dlp's flat search output → tracks.
pub fn parse(json: &str) -> Result<Vec<Track>, String> {
    let v: Json = serde_json::from_str(json).map_err(|e| format!("yt-dlp output: {e}"))?;
    let entries = v.get("entries").and_then(Json::as_array).ok_or("yt-dlp output: no entries")?;
    Ok(entries
        .iter()
        .filter_map(|e| {
            let id = e.get("id")?.as_str()?.to_string();
            let title = e.get("title")?.as_str()?.to_string();
            let channel = e.get("channel").or_else(|| e.get("uploader")).and_then(Json::as_str).unwrap_or("").to_string();
            let duration = e.get("duration").and_then(Json::as_f64).unwrap_or(0.0) as u64;
            Some(Track { id, title, channel, duration })
        })
        .collect())
}

fn search_blocking(q: &str) -> Result<Vec<Track>, String> {
    let out = Command::new("yt-dlp")
        .args(["--flat-playlist", "-J", "--no-warnings", "--ignore-config"])
        .arg(format!("ytsearch{RESULTS}:{q}"))
        .stdin(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| if e.kind() == std::io::ErrorKind::NotFound { "yt-dlp isn't installed".to_string() } else { format!("yt-dlp: {e}") })?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(err.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("yt-dlp failed").trim().to_string());
    }
    parse(&String::from_utf8_lossy(&out.stdout))
}

fn sender(app: &mut App) -> Option<Sender<Found>> {
    if let Some(tx) = &app.ui.music.tx {
        return Some(tx.clone());
    }
    let (tx, rx): (Sender<Found>, Channel<Found>) = calloop::channel::channel();
    app.handle()
        .insert_source(rx, |ev, _, app: &mut App| {
            if let Event::Msg((q, r)) = ev {
                found(app, q, r);
            }
        })
        .ok()?;
    app.ui.music.tx = Some(tx.clone());
    Some(tx)
}

/// Starts a search for `q` now (Enter, or the debounce ran out).
pub fn search_now(app: &mut App, q: &str) {
    let q = q.trim().to_string();
    if q.is_empty() || app.ui.music.searching.as_deref() == Some(q.as_str()) || (app.ui.music.query == q && app.ui.music.error.is_none()) {
        return;
    }
    let Some(tx) = sender(app) else { return };
    app.ui.music.searching = Some(q.clone());
    std::thread::spawn(move || {
        let r = search_blocking(&q);
        let _ = tx.send((q, r));
    });
}

fn found(app: &mut App, q: String, r: Result<Vec<Track>, String>) {
    let m = &mut app.ui.music;
    if m.searching.as_deref() == Some(q.as_str()) {
        m.searching = None;
    }
    match r {
        Ok(v) => {
            m.query = q;
            m.results = v;
            m.error = None;
        }
        Err(e) => {
            m.query = q;
            m.results.clear();
            m.error = Some(e);
        }
    }
    crate::palette::music_changed(app);
}

/// The query of the music mode changed: search once typing pauses.
pub fn query_changed(app: &mut App, q: &str) {
    if let Some(t) = app.ui.music.timer.take() {
        app.handle().remove(t);
    }
    let q = q.trim().to_string();
    if q.is_empty() || q == app.ui.music.query {
        return;
    }
    let tk = app.handle().insert_source(Timer::from_duration(DEBOUNCE), move |_, _, app: &mut App| {
        app.ui.music.timer = None;
        search_now(app, &q);
        TimeoutAction::Drop
    });
    app.ui.music.timer = tk.ok();
}

/// Plays `tracks` (the picked one first) with mpv, replacing what plays.
pub fn play(app: &mut App, tracks: Vec<Track>) -> Result<String, String> {
    let first = tracks.first().cloned().ok_or("nothing to play")?;
    stop(app);
    let mut argv: Vec<String> = ["mpv", "--no-video", "--no-terminal", "--force-window=no", "--ytdl-format=bestaudio/best", "--title=luneo music"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    argv.extend(tracks.iter().map(Track::url));
    let pid = crate::spawn::spawn(
        app,
        &argv,
        Some(Box::new(|app: &mut App, _code| {
            app.ui.music.player = None;
            crate::palette::music_changed(app);
        })),
    )
    .map_err(|e| if e.contains("No such file") { "mpv isn't installed".to_string() } else { e })?;
    app.ui.music.player = Some((pid, tracks));
    crate::palette::music_changed(app);
    Ok(format!("playing {}", first.title))
}

/// Stops the player (if any).
pub fn stop(app: &mut App) -> bool {
    let Some((pid, _)) = app.ui.music.player.take() else { return false };
    // SAFETY: plain kill(2) on the pid luneod started (reaped through its pidfd).
    unsafe {
        libc::kill(pid as libc::pid_t, libc::SIGTERM);
    }
    true
}

/// State for `introspect`.
pub fn state(app: &App) -> Json {
    let m = &app.ui.music;
    json!({
        "query": m.query,
        "results": m.results.len(),
        "searching": m.searching,
        "error": m.error,
        "playing": m.player.as_ref().map(|(pid, t)| json!({ "pid": pid, "first": t.first().map(|t| &t.title), "queued": t.len() })),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_flat_search() {
        let j = r#"{"entries":[{"id":"abc","title":"Song","channel":"Band","duration":215.0},{"id":"x"},{"id":"live1","title":"Radio","uploader":"Station","duration":null}]}"#;
        let v = parse(j).unwrap();
        assert_eq!(v.len(), 2);
        assert_eq!(v[0].detail(), "Band · 3:35");
        assert_eq!(v[1].detail(), "Station · live");
        assert_eq!(v[0].url(), "https://www.youtube.com/watch?v=abc");
    }
}
