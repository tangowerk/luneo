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
    /// A channel hit of the search (YouTube channel ids: `UC` + 22 characters).
    pub fn is_channel(&self) -> bool {
        self.id.len() == 24 && self.id.starts_with("UC")
    }

    /// A playlist hit (ids `PL…`, `OL…`).
    fn is_playlist(&self) -> bool {
        self.id.len() > 20 && (self.id.starts_with("PL") || self.id.starts_with("OL"))
    }

    /// What mpv plays: a video, a playlist, or a channel's newest videos (a channel id isn't a
    /// video: mpv skipped it and played the next result instead, Take 7).
    pub fn url(&self) -> String {
        if self.is_channel() {
            format!("https://www.youtube.com/channel/{}/videos", self.id)
        } else if self.is_playlist() {
            format!("https://www.youtube.com/playlist?list={}", self.id)
        } else {
            format!("https://www.youtube.com/watch?v={}", self.id)
        }
    }

    pub fn detail(&self) -> String {
        let d = if self.is_channel() {
            "channel · newest videos".into()
        } else if self.is_playlist() {
            "playlist".into()
        } else if self.duration > 0 {
            format!("{}:{:02}", self.duration / 60, self.duration % 60)
        } else {
            "live".into()
        };
        if self.channel.is_empty() { d } else { format!("{} · {d}", self.channel) }
    }
}

type Found = (String, Result<Vec<Track>, String>);

/// Someone waiting for the results of a query (an MCP search).
pub type Waiter = Box<dyn FnOnce(&mut App, Result<Vec<Track>, String>)>;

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
    /// Callers waiting for a query's results.
    waiters: Vec<(String, Waiter)>,
}

/// Searches `q` and hands the results to `f` once they are there (at once when they are).
pub fn search_then(app: &mut App, q: &str, f: Waiter) {
    let q = q.trim().to_string();
    if q.is_empty() {
        return f(app, Err("query is empty".into()));
    }
    let m = &app.ui.music;
    if m.query == q && m.error.is_none() && m.searching.as_deref() != Some(q.as_str()) && !m.results.is_empty() {
        let r = m.results.clone();
        return f(app, Ok(r));
    }
    app.ui.music.waiters.push((q.clone(), f));
    // A finished search with an error for the same query runs again.
    if app.ui.music.query == q {
        app.ui.music.query.clear();
    }
    search_now(app, &q);
    if app.ui.music.searching.as_deref() != Some(q.as_str()) {
        let waiting: Vec<Waiter> = take_waiters(app, &q);
        for f in waiting {
            f(app, Err("could not start the search".into()));
        }
    }
}

fn take_waiters(app: &mut App, q: &str) -> Vec<Waiter> {
    let all = std::mem::take(&mut app.ui.music.waiters);
    let (mine, rest): (Vec<_>, Vec<_>) = all.into_iter().partition(|(wq, _)| wq == q);
    app.ui.music.waiters = rest;
    mine.into_iter().map(|(_, f)| f).collect()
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
    for f in take_waiters(app, &q) {
        f(app, r.clone());
    }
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
pub fn play(app: &mut App, tracks: Vec<Track>, volume: Option<u8>) -> Result<String, String> {
    let first = tracks.first().cloned().ok_or("nothing to play")?;
    stop(app);
    // In its own scope: a restart of luneod (update) doesn't stop the music. systemd-run --scope
    // execs mpv in its own process, so the pid stays mpv's.
    let unit = format!("luneo-music-{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis()));
    let mut argv: Vec<String> = vec!["systemd-run".into(), "--user".into(), "--scope".into(), "--quiet".into(), "--collect".into(), format!("--unit={unit}")];
    argv.extend(["mpv", "--no-video", "--no-terminal", "--force-window=no", "--ytdl-format=bestaudio/best", PLAYLIST_END, TITLE_ARG].iter().map(|s| s.to_string()));
    argv.extend(volume.map(|v| format!("--volume={v}")));
    argv.extend(tracks.iter().map(Track::url));
    // The callback needs the pid it belongs to: a stopped player exits after the next one started
    // and must not clear that one (it would then play on, untracked, next to the following one).
    let me = std::rc::Rc::new(std::cell::Cell::new(0u32));
    let mine = me.clone();
    let pid = crate::spawn::spawn(
        app,
        &argv,
        Some(Box::new(move |app: &mut App, _code| {
            if app.ui.music.player.as_ref().is_some_and(|(p, _)| *p == mine.get()) {
                app.ui.music.player = None;
                crate::palette::music_changed(app);
            }
        })),
    )
    .map_err(|e| if e.contains("No such file") { "mpv isn't installed".to_string() } else { e })?;
    me.set(pid);
    app.ui.music.player = Some((pid, tracks));
    crate::palette::music_changed(app);
    Ok(match volume {
        Some(v) => format!("playing {} at {v} %", first.title),
        None => format!("playing {}", first.title),
    })
}

/// A channel or playlist plays its first 25 videos (yt-dlp would resolve a whole channel first).
const PLAYLIST_END: &str = "--ytdl-raw-options-append=playlist-end=25";

/// Marks luneo's players in their command line (found again after a restart of luneod).
const TITLE_ARG: &str = "--title=luneo music";

/// mpv processes of this user started by luneo (also by an earlier luneod).
fn strays() -> Vec<i32> {
    let me = unsafe { libc::getuid() };
    let Ok(dir) = std::fs::read_dir("/proc") else { return Vec::new() };
    dir.flatten()
        .filter_map(|d| d.file_name().to_str()?.parse::<i32>().ok())
        .filter(|pid| {
            use std::os::unix::fs::MetadataExt;
            std::fs::metadata(format!("/proc/{pid}")).is_ok_and(|m| m.uid() == me)
                && std::fs::read(format!("/proc/{pid}/cmdline")).is_ok_and(|c| {
                    let args: Vec<&[u8]> = c.split(|b| *b == 0).collect();
                    args.first().is_some_and(|a| a.ends_with(b"mpv")) && args.contains(&TITLE_ARG.as_bytes())
                })
        })
        .collect()
}

/// Stops the player, and any other player luneo started that it lost track of.
pub fn stop(app: &mut App) -> bool {
    let had = app.ui.music.player.take().is_some();
    let pids = strays();
    for pid in &pids {
        // SAFETY: plain kill(2) on this user's mpv started with luneo's title argument.
        unsafe {
            libc::kill(*pid, libc::SIGTERM);
        }
    }
    had || !pids.is_empty()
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
        let ch = Track { id: "UCpiM1VjFQ5Ke7lW6LICmYzA".into(), title: "Moebius FM".into(), channel: String::new(), duration: 0 };
        assert_eq!(ch.url(), "https://www.youtube.com/channel/UCpiM1VjFQ5Ke7lW6LICmYzA/videos");
        assert_eq!(ch.detail(), "channel · newest videos");
    }
}
