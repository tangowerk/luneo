//! Music (B-100): a small YouTube player in the panel. Typing in the music mode searches YouTube
//! with yt-dlp (in a thread, 500 ms after the last key); Enter plays the picked track and the
//! ones after it with mpv, audio only. mpv-mpris makes the player show in the panel's media row
//! and react to the media keys. Needs `yt-dlp` and `mpv` (+ `mpv-mpris`), see
//! docs/system-requirements.md.
//!
//! YouTube serves a stream address only some seconds after it was requested: yt-dlp's
//! `available_at` says ~6.5 s (mpv's ytdl hook sleeps until then), a request before gets HTTP
//! 403, and in practice the address often works right after yt-dlp returns, at the latest ~4.5 s
//! after the request (measured 2026-12-10). luneo therefore resolves the first results and the
//! selected one while the list is shown ([`prefetch`]) and tries the address every 250 ms until
//! it is served: Enter then plays at once, or as soon as YouTube serves it.

use std::collections::{HashMap, HashSet};
use std::process::Stdio;
use std::time::{Duration, Instant};

use calloop::RegistrationToken;
use calloop::channel::{Channel, Event, Sender};
use calloop::timer::{TimeoutAction, Timer};
use serde::Serialize;
use serde_json::{Value as Json, json};

use crate::app::App;

const RESULTS: usize = 15;
const DEBOUNCE: Duration = Duration::from_millis(500);
/// Results resolved ahead as soon as they are shown.
const PREFETCH_TOP: usize = 3;
/// yt-dlp runs resolving ahead at most at once.
const PREFETCH_MAX: usize = 4;
/// A resolved address is used this long (YouTube's expire after about 6 h).
const STREAM_FRESH: Duration = Duration::from_secs(30 * 60);
/// Longest wait for a resolution that runs while Enter was pressed; then mpv resolves itself.
/// Long on purpose: YouTube's wait differs per video and request (8–31 s measured), and mpv
/// starting over would wait again. A failed resolution hands over to mpv at once.
const RESOLVE_WAIT: Duration = Duration::from_secs(45);
/// Interval of the tries whether YouTube serves an address yet.
const TRY_EVERY: Duration = Duration::from_millis(250);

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

/// A track's audio stream resolved ahead.
#[derive(Clone, Debug)]
struct Stream {
    url: String,
    user_agent: String,
    /// Unix seconds before which YouTube refuses the address (0: none).
    available_at: u64,
    at: Instant,
}

type Resolved = (String, Result<Stream, String>);

/// A play that waits for its first track's stream (resolving, or not yet available).
struct Pending {
    tracks: Vec<Track>,
    volume: Option<u8>,
    timer: Option<RegistrationToken>,
}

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
    /// Streams resolved ahead, by track id.
    streams: HashMap<String, Stream>,
    /// Track ids being resolved.
    resolving: HashSet<String>,
    rtx: Option<Sender<Resolved>>,
    /// A play waiting for its stream ("Starting …" in the panel).
    pending: Option<Pending>,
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
    let out = crate::spawn::command("yt-dlp")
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
            let top: Vec<Track> = v.iter().take(PREFETCH_TOP).cloned().collect();
            m.results = v;
            m.error = None;
            for t in &top {
                prefetch(app, t);
            }
        }
        Err(e) => {
            m.query = q;
            m.results.clear();
            m.error = Some(e);
        }
    }
    crate::palette::music_changed(app);
}

/// Resolves `t`'s audio stream ahead (a selected or top result), unless it is resolved, being
/// resolved, or a channel / playlist (mpv resolves those itself).
pub fn prefetch(app: &mut App, t: &Track) {
    let m = &app.ui.music;
    if t.is_channel()
        || t.is_playlist()
        || m.resolving.contains(&t.id)
        || m.resolving.len() >= PREFETCH_MAX
        || m.streams.get(&t.id).is_some_and(|s| s.at.elapsed() < STREAM_FRESH)
    {
        return;
    }
    let Some(tx) = resolve_sender(app) else { return };
    app.ui.music.resolving.insert(t.id.clone());
    let (id, url) = (t.id.clone(), t.url());
    std::thread::spawn(move || {
        let r = resolve_blocking(&url);
        let _ = tx.send((id, r));
    });
}

/// Like Enter would play `id`'s track: prefetch the track with this id from the results.
pub fn prefetch_id(app: &mut App, id: &str) {
    if let Some(t) = app.ui.music.results.iter().find(|t| t.id == id).cloned() {
        prefetch(app, &t);
    }
}

fn resolve_sender(app: &mut App) -> Option<Sender<Resolved>> {
    if let Some(tx) = &app.ui.music.rtx {
        return Some(tx.clone());
    }
    let (tx, rx): (Sender<Resolved>, Channel<Resolved>) = calloop::channel::channel();
    app.handle()
        .insert_source(rx, |ev, _, app: &mut App| {
            if let Event::Msg((id, r)) = ev {
                resolved(app, id, r);
            }
        })
        .ok()?;
    app.ui.music.rtx = Some(tx.clone());
    Some(tx)
}

fn resolve_blocking(url: &str) -> Result<Stream, String> {
    let out = crate::spawn::command("yt-dlp")
        .args(["--ignore-config", "--no-warnings", "--no-playlist", "-f", "bestaudio/best", "-J"])
        .arg(url)
        .stdin(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("yt-dlp: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(err.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("yt-dlp failed").trim().to_string());
    }
    let mut s = parse_stream(&String::from_utf8_lossy(&out.stdout))?;
    if s.available_at > 0 {
        wait_served(&mut s);
    }
    Ok(s)
}

/// Waits until YouTube serves the address (a one-byte range request succeeds), trying right
/// away (often served well before `available_at`) until 1 s after it. Served: `available_at` = 0.
fn wait_served(s: &mut Stream) {
    // A short timeout: a stalled try must not hold the start up (one hung ~20 s).
    let agent = crate::fetch::agent_with(Duration::from_secs(2));
    let started = Instant::now();
    while unix_now() <= s.available_at + 1 {
        let mut req = agent.get(&s.url).header("Range", "bytes=0-0");
        if !s.user_agent.is_empty() {
            req = req.header("User-Agent", &s.user_agent);
        }
        if req.call().is_ok() {
            s.available_at = 0;
            s.at = Instant::now();
            eprintln!("luneod: music: stream served after {} ms of tries", started.elapsed().as_millis());
            return;
        }
        std::thread::sleep(TRY_EVERY);
    }
}

/// yt-dlp's `-J` output for one format → the stream.
fn parse_stream(json: &str) -> Result<Stream, String> {
    let v: Json = serde_json::from_str(json).map_err(|e| format!("yt-dlp output: {e}"))?;
    let url = v.get("url").and_then(Json::as_str).filter(|u| u.starts_with("https://")).ok_or("yt-dlp output: no stream url")?;
    let user_agent = v.pointer("/http_headers/User-Agent").and_then(Json::as_str).unwrap_or("").to_string();
    let available_at = v.get("available_at").and_then(Json::as_u64).unwrap_or(0);
    Ok(Stream { url: url.to_string(), user_agent, available_at, at: Instant::now() })
}

fn resolved(app: &mut App, id: String, r: Result<Stream, String>) {
    app.ui.music.resolving.remove(&id);
    match r {
        Ok(s) => {
            app.ui.music.streams.insert(id.clone(), s);
        }
        Err(e) => eprintln!("luneod: music: resolving {id} ahead failed: {e}"),
    }
    if app.ui.music.pending.as_ref().is_some_and(|p| p.tracks.first().is_some_and(|t| t.id == id)) {
        start_pending(app);
    }
}

fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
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

/// Plays `tracks` (the picked one first) with mpv, replacing what plays. A first track resolved
/// ahead plays its stream at once (or as soon as YouTube hands it out); one still resolving is
/// waited for up to [`RESOLVE_WAIT`].
pub fn play(app: &mut App, tracks: Vec<Track>, volume: Option<u8>) -> Result<String, String> {
    let first = tracks.first().cloned().ok_or("nothing to play")?;
    stop(app);
    // Not resolved ahead (a click, the AI): resolve it now, the early tries still save time.
    prefetch(app, &first);
    let resolving = app.ui.music.resolving.contains(&first.id);
    let ready = app.ui.music.streams.get(&first.id).filter(|s| s.at.elapsed() < STREAM_FRESH).map(|s| s.available_at);
    let wait = match ready {
        Some(at) => Some(Duration::from_secs(at.saturating_sub(unix_now()))),
        None if resolving => Some(RESOLVE_WAIT),
        None => None,
    };
    if let Some(wait) = wait.filter(|w| !w.is_zero()) {
        // Waits for the stream: resolved() or the timer starts the player.
        let tk = app.handle().insert_source(Timer::from_duration(wait), |_, _, app: &mut App| {
            if let Some(p) = app.ui.music.pending.as_mut() {
                p.timer = None;
            }
            start_pending(app);
            TimeoutAction::Drop
        });
        app.ui.music.pending = Some(Pending { tracks, volume, timer: tk.ok() });
        crate::palette::music_changed(app);
        eprintln!("luneod: music: {} starts in up to {} ms (stream {})", first.id, wait.as_millis(), if ready.is_some() { "resolved" } else { "resolving" });
        return Ok(format!("starting {}", first.title));
    }
    spawn_player(app, tracks, volume)
}

/// Starts a waiting play: its stream is there and available, or the wait ran out.
fn start_pending(app: &mut App) {
    let Some(first) = app.ui.music.pending.as_ref().and_then(|p| p.tracks.first().cloned()) else { return };
    let wait = app.ui.music.streams.get(&first.id).map(|s| s.available_at.saturating_sub(unix_now()));
    let still_resolving = app.ui.music.resolving.contains(&first.id) && app.ui.music.pending.as_ref().is_some_and(|p| p.timer.is_some());
    // Resolved but not yet available, with the timer gone: wait the rest.
    if let Some(w) = wait.filter(|w| *w > 0) {
        if let Some(t) = app.ui.music.pending.as_mut().and_then(|p| p.timer.take()) {
            app.handle().remove(t);
        }
        let tk = app.handle().insert_source(Timer::from_duration(Duration::from_secs(w)), |_, _, app: &mut App| {
            if let Some(p) = app.ui.music.pending.as_mut() {
                p.timer = None;
            }
            start_pending(app);
            TimeoutAction::Drop
        });
        if let Some(p) = app.ui.music.pending.as_mut() {
            p.timer = tk.ok();
        }
        return;
    }
    if wait.is_none() && still_resolving {
        // Still resolving and the wait isn't over.
        return;
    }
    let Some(p) = app.ui.music.pending.take() else { return };
    if let Some(t) = p.timer {
        app.handle().remove(t);
    }
    if let Err(e) = spawn_player(app, p.tracks, p.volume) {
        eprintln!("luneod: music: {e}");
        crate::palette::music_changed(app);
    }
}

/// Starts mpv for `tracks` now.
fn spawn_player(app: &mut App, tracks: Vec<Track>, volume: Option<u8>) -> Result<String, String> {
    let first = tracks.first().cloned().ok_or("nothing to play")?;
    // In its own scope: a restart of luneod (update) doesn't stop the music. systemd-run --scope
    // execs mpv in its own process, so the pid stays mpv's.
    let unit = format!("luneo-music-{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis()));
    // No `$` expansion by systemd-run: titles and URLs go through as they are.
    let mut argv = crate::spawn::systemd_run_scope();
    argv.push(format!("--unit={unit}"));
    argv.extend(["mpv", "--no-video", "--no-terminal", "--force-window=no", "--ytdl-format=bestaudio/best", PLAYLIST_END, TITLE_ARG].iter().map(|s| s.to_string()));
    // The music page's queue (jump to a track, take one out) talks to mpv through this socket.
    argv.push(format!("--input-ipc-server={}", ipc_path().display()));
    argv.extend(volume.map(|v| format!("--volume={v}")));
    // The first track's stream resolved ahead plays directly; its options only for that entry.
    let stream = app.ui.music.streams.get(&first.id).filter(|s| s.at.elapsed() < STREAM_FRESH && s.available_at <= unix_now()).cloned();
    eprintln!("luneod: music: playing {} ({})", first.id, if stream.is_some() { "stream resolved ahead" } else { "mpv resolves" });
    for (i, t) in tracks.iter().enumerate() {
        match stream.as_ref().filter(|_| i == 0) {
            Some(s) => {
                argv.push("--{".into());
                argv.push(format!("--force-media-title={}", t.title));
                if !s.user_agent.is_empty() {
                    argv.push(format!("--user-agent={}", s.user_agent));
                }
                argv.push(s.url.clone());
                argv.push("--}".into());
            }
            None => argv.push(t.url()),
        }
    }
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
                save(app);
                crate::palette::music_changed(app);
            }
        })),
    )
    .map_err(|e| if e.contains("No such file") { "mpv isn't installed".to_string() } else { e })?;
    me.set(pid);
    app.ui.music.player = Some((pid, tracks));
    save(app);
    crate::palette::music_changed(app);
    Ok(match volume {
        Some(v) => format!("playing {} at {v} %", first.title),
        None => format!("playing {}", first.title),
    })
}

/// The queue of the running player on disk: mpv runs on through a luneod restart (update), and
/// the new luneod takes its queue over ([`restore`]).
fn queue_file() -> std::path::PathBuf {
    let base = std::env::var_os("XDG_STATE_HOME").map(std::path::PathBuf::from).unwrap_or_else(|| {
        std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/state")
    });
    base.join("luneo/music-queue.json")
}

fn save(app: &App) {
    let f = queue_file();
    let r = match &app.ui.music.player {
        Some((pid, tracks)) => {
            let _ = std::fs::create_dir_all(f.parent().unwrap_or(std::path::Path::new("/")));
            std::fs::write(&f, json!({ "pid": pid, "tracks": tracks }).to_string())
        }
        None => match std::fs::remove_file(&f) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            r => r,
        },
    };
    if let Err(e) = r {
        eprintln!("luneod: music queue {}: {e}", f.display());
    }
}

/// At start: a player luneo started before still runs: its queue comes back, and its end is
/// noticed (pidfd).
pub fn restore(app: &mut App) {
    let Ok(text) = std::fs::read_to_string(queue_file()) else { return };
    let Ok(v) = serde_json::from_str::<Json>(&text) else { return };
    let Some(pid) = v["pid"].as_u64().map(|p| p as u32) else { return };
    let Ok(tracks) = serde_json::from_value::<Vec<Track>>(v["tracks"].clone()) else { return };
    if !strays().contains(&(pid as i32)) {
        app.ui.music.player = None;
        save(app);
        return;
    }
    let Some(fd) = crate::spawn::pidfd(pid) else { return };
    let src = calloop::generic::Generic::new(fd, calloop::Interest::READ, calloop::Mode::Level);
    let _ = app.handle().insert_source(src, move |_, _, app: &mut App| {
        if app.ui.music.player.as_ref().is_some_and(|(p, _)| *p == pid) {
            app.ui.music.player = None;
            save(app);
            crate::palette::music_changed(app);
        }
        Ok(calloop::PostAction::Remove)
    });
    eprintln!("luneod: music: took over the running player ({} tracks)", tracks.len());
    app.ui.music.player = Some((pid, tracks));
}

/// mpv's control socket (one luneo player at a time).
fn ipc_path() -> std::path::PathBuf {
    let dir = std::env::var_os("XDG_RUNTIME_DIR").map_or_else(std::env::temp_dir, std::path::PathBuf::from);
    dir.join(if crate::guest() { "luneo-music-guest.sock" } else { "luneo-music.sock" })
}

/// Sends one command to luneo's mpv (no reply read: mpv's events arrive through MPRIS).
fn ipc(cmd: Json) -> Result<(), String> {
    use std::io::Write;
    let mut s = std::os::unix::net::UnixStream::connect(ipc_path()).map_err(|e| format!("player control: {e}"))?;
    s.set_write_timeout(Some(Duration::from_millis(200))).ok();
    s.write_all(format!("{}\n", json!({ "command": cmd })).as_bytes()).map_err(|e| format!("player control: {e}"))
}

/// The queue entry luneo's mpv plays now: its MPRIS title matched against the queue (mpv names
/// a YouTube entry by its URL until yt-dlp resolved it).
pub fn current(app: &App) -> Option<usize> {
    let (pid, tracks) = app.ui.music.player.as_ref()?;
    let title = crate::media::title_of_pid(app, *pid)?;
    tracks.iter().position(|t| !t.title.is_empty() && t.title == title).or_else(|| tracks.iter().position(|t| !t.id.is_empty() && title.contains(&t.id)))
}

/// Plays queue entry `i` now.
pub fn jump(app: &mut App, i: usize) -> Result<String, String> {
    let title = app.ui.music.player.as_ref().and_then(|(_, t)| t.get(i)).map(|t| t.title.clone()).ok_or("no such track in the queue")?;
    ipc(json!(["playlist-play-index", i]))?;
    ipc(json!(["set_property", "pause", false]))?;
    crate::palette::music_changed(app);
    Ok(format!("playing {title}"))
}

/// Takes queue entry `i` out (the one playing: the next one plays).
pub fn remove(app: &mut App, i: usize) -> Result<String, String> {
    let n = app.ui.music.player.as_ref().map_or(0, |(_, t)| t.len());
    if i >= n {
        return Err("no such track in the queue".into());
    }
    if n == 1 {
        stop(app);
        crate::palette::music_changed(app);
        return Ok("music stopped".into());
    }
    ipc(json!(["playlist-remove", i]))?;
    let title = match app.ui.music.player.as_mut() {
        Some((_, t)) => t.remove(i).title,
        None => String::new(),
    };
    save(app);
    crate::palette::music_changed(app);
    Ok(format!("removed {title}"))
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
    let mut had = app.ui.music.player.take().is_some();
    save(app);
    if let Some(p) = app.ui.music.pending.take() {
        if let Some(t) = p.timer {
            app.handle().remove(t);
        }
        had = true;
    }
    let pids = strays();
    for pid in &pids {
        // SAFETY: plain kill(2) on this user's mpv started with luneo's title argument.
        unsafe {
            libc::kill(*pid, libc::SIGTERM);
        }
    }
    had || !pids.is_empty()
}

/// Title of a play waiting for its stream.
pub fn starting(app: &App) -> Option<String> {
    app.ui.music.pending.as_ref().and_then(|p| p.tracks.first()).map(|t| t.title.clone())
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
        "starting": m.pending.as_ref().and_then(|p| p.tracks.first()).map(|t| &t.title),
        "resolved": m.streams.iter().filter(|(_, s)| s.at.elapsed() < STREAM_FRESH).map(|(id, s)| json!({ "id": id, "available_in_s": s.available_at.saturating_sub(unix_now()) })).collect::<Vec<_>>(),
        "resolving": m.resolving.iter().collect::<Vec<_>>(),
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

    #[test]
    fn parses_stream() {
        let j = r#"{"id":"abc","url":"https://rr1.googlevideo.com/videoplayback?x=1","available_at":1796864967,"http_headers":{"User-Agent":"Mozilla/5.0 X"}}"#;
        let s = parse_stream(j).unwrap();
        assert_eq!(s.available_at, 1796864967);
        assert_eq!(s.user_agent, "Mozilla/5.0 X");
        assert!(parse_stream(r#"{"id":"abc"}"#).is_err());
        assert_eq!(parse_stream(r#"{"url":"https://a/b"}"#).unwrap().available_at, 0);
    }
}
