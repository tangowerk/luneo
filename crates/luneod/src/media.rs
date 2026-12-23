//! Media players over MPRIS (M8b): media keys go to the player that started playing last, the
//! OSD shows artist, title and cover, the info panel has a media row.
//!
//! Own private session-bus connection: players are found with ListNames and followed through
//! NameOwnerChanged (arg0namespace `org.mpris.MediaPlayer2`) and their PropertiesChanged
//! signals (accepted only from the player's unique name).

use std::cell::RefCell;
use std::os::fd::{AsFd, BorrowedFd, RawFd};
use std::rc::Rc;
use std::time::{Duration, Instant};

use calloop::generic::Generic;
use calloop::{Interest, Mode, PostAction};
use dbus::arg::{PropMap, RefArg, prop_cast};
use dbus::blocking::LocalConnection;
use dbus::channel::{MatchingReceiver, Sender};
use dbus::message::MatchRule;
use dbus::{Message, MessageType};
use serde_json::{Value as Json, json};

use crate::app::App;
use crate::osd::{OsdKind, OsdState};

const PREFIX: &str = "org.mpris.MediaPlayer2.";
/// playerctld shows the active player a second time under its own name: not a player of its own.
const MIRROR: &str = "org.mpris.MediaPlayer2.playerctld";
const PATH: &str = "/org/mpris/MediaPlayer2";
const PLAYER: &str = "org.mpris.MediaPlayer2.Player";
const PROPS: &str = "org.freedesktop.DBus.Properties";
const CALL_TIMEOUT: Duration = Duration::from_millis(500);
/// After a media key, changes of that player (new track) update the OSD for this long.
const FOLLOW: Duration = Duration::from_secs(3);

#[derive(Clone, Debug, Default)]
pub struct Player {
    /// Bus name (`org.mpris.MediaPlayer2.spotify`).
    pub name: String,
    /// Unique name of its owner (signals come from it).
    owner: String,
    /// Process id of the bus name's owner (finds its PipeWire stream for the visualizer).
    pub pid: Option<u32>,
    pub status: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub art: String,
    /// MPRIS LoopStatus (None, Track, Playlist); None: the player doesn't offer it.
    pub loop_status: Option<String>,
    /// Order of the last start of playback (higher: later).
    stamp: u64,
    /// Track length (µs, 0: unknown) and the position (µs) at `pos_at`: MPRIS doesn't signal the
    /// position as it moves, so it runs on from the last reading while playing.
    pub length: u64,
    pos: u64,
    pos_at: Option<Instant>,
    /// The player's own volume (0–1), if it has one.
    pub volume: Option<f64>,
    pub can_seek: bool,
}

impl Player {
    pub fn playing(&self) -> bool {
        self.status == "Playing"
    }

    /// The position now (µs).
    pub fn position(&self) -> u64 {
        let run = match (self.playing(), self.pos_at) {
            (true, Some(at)) => at.elapsed().as_micros() as u64,
            _ => 0,
        };
        let p = self.pos + run;
        if self.length > 0 { p.min(self.length) } else { p }
    }

    fn set_position(&mut self, us: u64) {
        self.pos = us;
        self.pos_at = Some(Instant::now());
    }

    /// Short name for display: the part after the prefix, without instance suffix.
    pub fn short(&self) -> &str {
        let s = self.name.strip_prefix(PREFIX).unwrap_or(&self.name);
        s.split(".instance").next().unwrap_or(s)
    }
}

/// What the OSD and the panel show of the active player.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct View {
    pub title: String,
    pub artist: String,
    pub player: String,
    pub playing: bool,
    /// Image key of the cover (local files only).
    pub cover: Option<u64>,
    /// Repeat state when the player offers one: "None", "Playlist" or "Track".
    pub repeat: Option<String>,
}

pub struct Media {
    conn: LocalConnection,
    inbox: Rc<RefCell<Vec<Message>>>,
    pub players: Vec<Player>,
    stamps: u64,
    /// Player whose changes refresh the OSD until the instant.
    follow: Option<(String, Instant)>,
    /// Cover URLs asked for (http(s), B-009; each once per run).
    asked: std::collections::HashSet<String>,
    /// Position requests on the way: reply serial → player name.
    pos_asks: std::collections::HashMap<u32, String>,
    /// The progress tick runs (while a player plays).
    ticking: bool,
}

/// Where the active player is in its track, for the music page and the frame's progress line.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Progress {
    /// Seconds.
    pub position: f64,
    /// Seconds (0: unknown, e.g. a live stream).
    pub length: f64,
    pub playing: bool,
    pub volume: Option<f64>,
    pub can_seek: bool,
}

struct Fd(RawFd);
impl AsFd for Fd {
    fn as_fd(&self) -> BorrowedFd<'_> {
        // SAFETY: the fd belongs to the connection, which outlives the source.
        unsafe { BorrowedFd::borrow_raw(self.0) }
    }
}

pub fn start(app: &mut App) {
    if app.core.media.is_some() {
        return;
    }
    let conn = match dbus::channel::Channel::get_private(dbus::channel::BusType::Session) {
        Ok(mut ch) => {
            ch.set_watch_enabled(true);
            LocalConnection::from(ch)
        }
        Err(e) => {
            eprintln!("luneod: session bus: {e}; media keys off");
            return;
        }
    };
    let inbox = Rc::new(RefCell::new(Vec::new()));
    let ib = inbox.clone();
    conn.start_receive(
        MatchRule::new(),
        Box::new(move |m, _| {
            ib.borrow_mut().push(m);
            true
        }),
    );
    for rule in [
        "type='signal',sender='org.freedesktop.DBus',interface='org.freedesktop.DBus',member='NameOwnerChanged',arg0namespace='org.mpris.MediaPlayer2'",
        "type='signal',interface='org.freedesktop.DBus.Properties',member='PropertiesChanged',path='/org/mpris/MediaPlayer2',arg0='org.mpris.MediaPlayer2.Player'",
        "type='signal',interface='org.mpris.MediaPlayer2.Player',member='Seeked',path='/org/mpris/MediaPlayer2'",
    ] {
        if let Err(e) = conn.add_match_no_cb(rule) {
            eprintln!("luneod: media match: {e}");
        }
    }
    let fd = conn.channel().watch().fd;
    let mut m = Media {
        conn,
        inbox,
        players: Vec::new(),
        stamps: 0,
        follow: None,
        asked: Default::default(),
        pos_asks: Default::default(),
        ticking: false,
    };
    let names: Vec<String> = m
        .conn
        .with_proxy("org.freedesktop.DBus", "/org/freedesktop/DBus", CALL_TIMEOUT)
        .method_call("org.freedesktop.DBus", "ListNames", ())
        .map(|(v,): (Vec<String>,)| v)
        .unwrap_or_default();
    for n in names.into_iter().filter(|n| n.starts_with(PREFIX)) {
        add_player(&mut m, &n);
    }
    let res = app.handle().insert_source(Generic::new(Fd(fd), Interest::READ, Mode::Level), |_, _, app: &mut App| {
        let Some(m) = &app.core.media else { return Ok(PostAction::Remove) };
        if m.conn.channel().read_write(Some(Duration::ZERO)).is_err() {
            eprintln!("luneod: session bus connection lost; media keys off");
            app.core.media = None;
            return Ok(PostAction::Remove);
        }
        pump(app);
        Ok(PostAction::Continue)
    });
    if let Err(e) = res {
        eprintln!("luneod: media source: {e}");
        return;
    }
    app.core.media = Some(m);
    pump(app);
    tick(app);
    let arts: Vec<String> = app.core.media.as_ref().map(|m| m.players.iter().map(|p| p.art.clone()).collect()).unwrap_or_default();
    for a in arts {
        fetch_cover(app, &a);
    }
}

/// Reads a player's owner and state (blocking, short timeout).
fn add_player(m: &mut Media, name: &str) {
    if name == MIRROR {
        return;
    }
    let owner: Option<String> = m
        .conn
        .with_proxy("org.freedesktop.DBus", "/org/freedesktop/DBus", CALL_TIMEOUT)
        .method_call("org.freedesktop.DBus", "GetNameOwner", (name,))
        .map(|(o,): (String,)| o)
        .ok();
    let Some(owner) = owner else { return };
    let pid: Option<u32> = m
        .conn
        .with_proxy("org.freedesktop.DBus", "/org/freedesktop/DBus", CALL_TIMEOUT)
        .method_call("org.freedesktop.DBus", "GetConnectionUnixProcessID", (owner.as_str(),))
        .map(|(p,): (u32,)| p)
        .ok();
    let props: Option<PropMap> =
        m.conn.with_proxy(name, PATH, CALL_TIMEOUT).method_call(PROPS, "GetAll", (PLAYER,)).map(|(p,): (PropMap,)| p).ok();
    m.players.retain(|p| p.name != name);
    let mut p = Player { name: name.to_string(), owner, pid, ..Default::default() };
    if let Some(props) = props {
        apply(&mut p, &props);
    }
    if p.playing() {
        m.stamps += 1;
        p.stamp = m.stamps;
    }
    m.players.push(p);
}

fn apply(p: &mut Player, props: &PropMap) {
    if let Some(s) = prop_cast::<String>(props, "PlaybackStatus") {
        // The position so far stays; from here it runs on (or stands).
        let now = p.position();
        p.status = s.clone();
        p.set_position(now);
    }
    if let Some(v) = prop_cast::<f64>(props, "Volume") {
        p.volume = Some(*v);
    }
    if let Some(b) = prop_cast::<bool>(props, "CanSeek") {
        p.can_seek = *b;
    }
    if let Some(v) = props.get("Position").and_then(|v| v.0.as_i64()) {
        p.set_position(v.max(0) as u64);
    }
    if let Some(s) = prop_cast::<String>(props, "LoopStatus") {
        p.loop_status = Some(s.clone());
    }
    if let Some(md) = prop_cast::<PropMap>(props, "Metadata") {
        let s = |k: &str| prop_cast::<String>(md, k).cloned().unwrap_or_default();
        let title = s("xesam:title");
        if title != p.title && !props.contains_key("Position") {
            // A new track starts at 0 (the player's reply to the position request corrects it).
            p.set_position(0);
        }
        p.length = md.get("mpris:length").and_then(|v| v.0.as_i64().or_else(|| v.0.as_u64().map(|u| u as i64))).unwrap_or(0).max(0) as u64;
        p.title = title;
        p.album = s("xesam:album");
        p.art = s("mpris:artUrl");
        p.artist = match md.get("xesam:artist") {
            Some(v) => v
                .0
                .as_iter()
                .map(|it| {
                    it.flat_map(|a| match a.as_iter() {
                        Some(inner) => inner.filter_map(|x| x.as_str().map(str::to_string)).collect::<Vec<_>>(),
                        None => a.as_str().map(str::to_string).into_iter().collect(),
                    })
                    .collect::<Vec<_>>()
                    .join(", ")
                })
                .or_else(|| v.0.as_str().map(str::to_string))
                .unwrap_or_default(),
            None => String::new(),
        };
    }
}

fn pump(app: &mut App) {
    loop {
        let Some(m) = &app.core.media else { return };
        while let Ok(true) = m.conn.process(Duration::ZERO) {}
        let msgs = std::mem::take(&mut *m.inbox.borrow_mut());
        if msgs.is_empty() {
            m.conn.channel().flush();
            return;
        }
        for msg in msgs {
            handle(app, msg);
        }
    }
}

fn handle(app: &mut App, msg: Message) {
    if msg.msg_type() == MessageType::MethodReturn {
        let Some(m) = app.core.media.as_mut() else { return };
        let Some(name) = msg.get_reply_serial().and_then(|s| m.pos_asks.remove(&s)) else { return };
        let Ok(v) = msg.read1::<dbus::arg::Variant<Box<dyn RefArg>>>() else { return };
        if let (Some(us), Some(p)) = (v.0.as_i64(), m.players.iter_mut().find(|p| p.name == name)) {
            p.set_position(us.max(0) as u64);
            crate::ui::media_progress(app);
        }
        return;
    }
    if msg.msg_type() != MessageType::Signal {
        return;
    }
    let Some(m) = app.core.media.as_mut() else { return };
    let member = msg.member().map(|s| s.to_string()).unwrap_or_default();
    let sender = msg.sender().map(|s| s.to_string()).unwrap_or_default();
    let before = view_of(m);
    let mut changed_player: Option<String> = None;
    let mut progress = false;
    let mut started: Option<String> = None;
    match member.as_str() {
        "NameOwnerChanged" if sender == "org.freedesktop.DBus" => {
            let Ok((name, _old, new)) = msg.read3::<String, String, String>() else { return };
            if !name.starts_with(PREFIX) {
                return;
            }
            if new.is_empty() {
                m.players.retain(|p| p.name != name);
            } else {
                add_player(m, &name);
                if m.players.last().is_some_and(|p| p.name == name && p.playing()) {
                    started = Some(name);
                }
            }
        }
        "PropertiesChanged" => {
            let Ok((iface, props, _inv)) = msg.read3::<String, PropMap, Vec<String>>() else { return };
            if iface != PLAYER {
                return;
            }
            let stamps = &mut m.stamps;
            let Some(p) = m.players.iter_mut().find(|p| p.owner == sender) else { return };
            let was = p.playing();
            apply(p, &props);
            if p.playing() && !was {
                *stamps += 1;
                p.stamp = *stamps;
                started = Some(p.name.clone());
            }
            let name = p.name.clone();
            if props.contains_key("PlaybackStatus") || props.contains_key("Metadata") {
                ask_position(m, &name);
            }
            changed_player = Some(name);
            progress = props.contains_key("Volume") || props.contains_key("Position");
        }
        "Seeked" => {
            let Ok(us) = msg.read1::<i64>() else { return };
            let Some(p) = m.players.iter_mut().find(|p| p.owner == sender) else { return };
            p.set_position(us.max(0) as u64);
            crate::ui::media_progress(app);
            return;
        }
        _ => return,
    }
    if let Some(name) = started {
        one_voice(m, &name);
    }
    let after = view_of(m);
    if after.is_some()
        && let Some(art) = app.core.media.as_ref().and_then(active).map(|p| art_of(app, p))
    {
        fetch_cover(app, &art);
    }
    tick(app);
    if progress {
        crate::ui::media_progress(app);
    }
    let Some(m) = app.core.media.as_mut() else { return };
    let follow = matches!((&m.follow, &changed_player), (Some((n, until)), Some(c)) if n == c && Instant::now() < *until);
    if before != after {
        crate::ui::media_changed(app);
        if follow {
            show_osd(app);
        }
    }
}

/// Browsers also play short clips and page sounds: they don't stop a podcast.
fn is_browser(p: &Player) -> bool {
    let n = p.short().to_lowercase();
    ["firefox", "chrom", "brave", "vivaldi", "opera", "edge", "librewolf", "zen", "plasma-browser"].iter().any(|b| n.contains(b))
}

/// What an app plays (a podcast) and music don't play at once: the player that just started pauses the other side.
fn one_voice(m: &Media, name: &str) {
    let Some(p) = m.players.iter().find(|p| p.name == name) else { return };
    let ours = crate::optional::plays(p.pid).is_some();
    if !ours && is_browser(p) {
        return;
    }
    for o in m.players.iter().filter(|o| o.name != name && o.playing()) {
        if (ours || crate::optional::plays(o.pid).is_some())
            && let Ok(msg) = Message::new_method_call(&o.name, PATH, PLAYER, "Pause")
        {
            let _ = m.conn.send(msg);
        }
    }
    m.conn.channel().flush();
}

/// Asks a player for its position (the reply arrives through the bus source).
fn ask_position(m: &mut Media, name: &str) {
    let Ok(msg) = Message::new_method_call(name, PATH, PROPS, "Get") else { return };
    let msg = msg.append2(PLAYER, "Position");
    if let Ok(serial) = m.conn.send(msg) {
        m.pos_asks.insert(serial, name.to_string());
        if m.pos_asks.len() > 32 {
            m.pos_asks.clear();
        }
    }
}

/// While a player plays, the progress moves: one tick a second refreshes what shows it.
fn tick(app: &mut App) {
    let Some(m) = app.core.media.as_mut() else { return };
    if m.ticking || !m.players.iter().any(Player::playing) {
        return;
    }
    m.ticking = true;
    let t = calloop::timer::Timer::from_duration(Duration::from_secs(1));
    let _ = app.handle().insert_source(t, |_, _, app: &mut App| {
        let Some(m) = app.core.media.as_mut() else { return calloop::timer::TimeoutAction::Drop };
        if !m.players.iter().any(Player::playing) {
            m.ticking = false;
            return calloop::timer::TimeoutAction::Drop;
        }
        crate::ui::media_progress(app);
        calloop::timer::TimeoutAction::ToDuration(Duration::from_secs(1))
    });
}

/// The queue track luneo's mpv plays, when `p` is that mpv.
fn luneo_track<'a>(app: &'a App, p: &Player) -> Option<&'a crate::music::Track> {
    let (pid, tracks) = app.ui.music.player.as_ref()?;
    if p.pid != Some(*pid) {
        return None;
    }
    crate::music::current(app).and_then(|i| tracks.get(i))
}

/// The player's cover URL, else YouTube's thumbnail of luneo's track (mpv gives none).
fn art_of(app: &App, p: &Player) -> String {
    if let Some((_, e)) = crate::optional::plays(p.pid) {
        return if e.cover.is_empty() { String::new() } else { format!("file://{}", e.cover) };
    }
    if !p.art.is_empty() {
        return p.art.clone();
    }
    luneo_track(app, p).filter(|t| !t.id.is_empty() && !t.is_channel()).map_or(String::new(), |t| format!("https://i.ytimg.com/vi/{}/mqdefault.jpg", t.id))
}

/// The title player process `pid` shows (luneo's mpv).
pub fn title_of_pid(app: &App, pid: u32) -> Option<String> {
    app.core.media.as_ref()?.players.iter().find(|p| p.pid == Some(pid)).map(|p| p.title.clone())
}

/// Whether the active player is luneo's own mpv.
pub fn active_is_luneo(app: &App) -> bool {
    let Some((pid, _)) = app.ui.music.player.as_ref() else { return false };
    app.core.media.as_ref().and_then(active).is_some_and(|p| p.pid == Some(*pid))
}

/// The active player's progress.
pub fn progress(app: &App) -> Option<Progress> {
    let p = active(app.core.media.as_ref()?)?;
    // Right after a track change mpv knows no length yet: luneo's queue does.
    let known = luneo_track(app, p).map_or(0.0, |t| t.duration as f64);
    let length = if p.length > 0 { p.length as f64 / 1e6 } else { known };
    Some(Progress {
        position: p.position() as f64 / 1e6,
        length,
        playing: p.playing(),
        volume: p.volume,
        can_seek: p.can_seek && p.length > 0,
    })
}

/// Moves the active player to `frac` (0–1) of its track.
pub fn seek_to(app: &mut App, frac: f64) -> Result<String, String> {
    let m = app.core.media.as_mut().ok_or("no session bus")?;
    let p = active(m).ok_or("no media player")?;
    if p.length == 0 || !p.can_seek {
        return Err("this track can't be sought".into());
    }
    let target = (frac.clamp(0.0, 1.0) * p.length as f64) as i64;
    let by = target - p.position() as i64;
    seek(app, by)
}

/// Moves the active player by `secs` (negative: back).
pub fn seek_by(app: &mut App, secs: f64) -> Result<String, String> {
    seek(app, (secs * 1e6) as i64)
}

fn seek(app: &mut App, by_us: i64) -> Result<String, String> {
    let m = app.core.media.as_mut().ok_or("no session bus")?;
    let name = active(m).ok_or("no media player")?.name.clone();
    let msg = Message::new_method_call(&name, PATH, PLAYER, "Seek").map_err(|e| e.to_string())?.append1(by_us);
    m.conn.send(msg).map_err(|_| "send failed".to_string())?;
    m.conn.channel().flush();
    // Shown at once; the player's Seeked signal confirms it.
    if let Some(p) = m.players.iter_mut().find(|p| p.name == name) {
        let to = (p.position() as i64 + by_us).max(0) as u64;
        let to = if p.length > 0 { to.min(p.length) } else { to };
        p.set_position(to);
    }
    let short = active(m).map(|p| p.short().to_string()).unwrap_or_default();
    crate::ui::media_progress(app);
    Ok(short)
}

/// Sets the active player's own volume (0–1).
pub fn set_volume(app: &mut App, v: f64) -> Result<String, String> {
    let m = app.core.media.as_mut().ok_or("no session bus")?;
    let p = active(m).ok_or("no media player")?;
    if p.volume.is_none() {
        return Err("this player has no volume of its own".into());
    }
    let name = p.name.clone();
    let v = v.clamp(0.0, 1.0);
    let msg = Message::new_method_call(&name, PATH, PROPS, "Set")
        .map_err(|e| e.to_string())?
        .append3(PLAYER, "Volume", dbus::arg::Variant(v));
    m.conn.send(msg).map_err(|_| "send failed".to_string())?;
    m.conn.channel().flush();
    if let Some(p) = m.players.iter_mut().find(|p| p.name == name) {
        p.volume = Some(v);
    }
    crate::ui::media_progress(app);
    Ok(format!("{} %", (v * 100.0).round()))
}

/// The player media keys go to: the one that started playing last (playing ones first).
fn active(m: &Media) -> Option<&Player> {
    m.players.iter().max_by_key(|p| (p.playing(), p.stamp, !p.title.is_empty()))
}

fn view_of(m: &Media) -> Option<(String, String, String, bool)> {
    active(m).map(|p| (p.title.clone(), p.artist.clone(), p.art.clone(), p.playing()))
}

/// Process id and short name of the active player while it plays (the visualizer listens to it).
pub fn playing_pid(app: &App) -> Option<(Option<u32>, String)> {
    active(app.core.media.as_ref()?).filter(|p| p.playing()).map(|p| (p.pid, p.short().to_string()))
}

/// Which track the active player is on (player, title, artist): the visualizer's landscape
/// starts afresh when it changes.
pub fn track_key(app: &App) -> Option<String> {
    active(app.core.media.as_ref()?).map(|p| format!("{}\u{1f}{}\u{1f}{}", p.name, p.title, p.artist))
}

/// The active player for display (None: no player).
pub fn view(app: &App) -> Option<View> {
    let p = active(app.core.media.as_ref()?)?;
    let art = art_of(app, p);
    let ours = crate::optional::plays(p.pid);
    let cover = match art.strip_prefix("file://").filter(|f| f.starts_with('/')) {
        Some(f) => Some(app.images.file_fit(std::path::Path::new(&percent_decode(f)), crate::images::Fit::Cover)),
        None => Some(cover_path(&art))
            .filter(|c| (is_remote(&art) || is_data(&art)) && c.is_file())
            .map(|c| app.images.file_fit(&c, crate::images::Fit::Cover)),
    };
    // luneo's mpv names a YouTube track by its URL (watch?v=…) until yt-dlp has resolved it:
    // the search result already knows the title.
    let (mut title, mut artist) = (p.title.clone(), p.artist.clone());
    if (title.is_empty() || title.contains("watch?v=") || title.starts_with("http"))
        && let Some((_, tracks)) = &app.ui.music.player
        && let Some(t) = tracks.iter().find(|t| !t.id.is_empty() && (title.contains(&t.id) || p.title.is_empty() && tracks.len() == 1))
    {
        title = t.title.clone();
        if artist.is_empty() {
            artist = t.channel.clone();
        }
    }
    // mpv names no artist for a YouTube track: luneo's queue knows the channel.
    if artist.is_empty()
        && let Some(t) = luneo_track(app, p)
    {
        artist = t.channel.clone();
    }
    let mut player = p.short().to_string();
    if let Some((m, e)) = ours {
        (title, artist, player) = (e.title, e.artist, m.name.clone());
    }
    Some(View { title, artist, player, playing: p.playing(), cover, repeat: p.loop_status.clone() })
}

// ---------------------------------------------------------------------------------------------
// Covers from http(s) (Spotify, YouTube thumbnails through mpv-mpris …)

/// Largest cover downloaded.
const COVER_MAX: u64 = 8 * 1024 * 1024;
/// Covers kept in the cache (the oldest go).
const COVER_KEEP: usize = 64;

use crate::fetch::is_remote;

fn cover_dir() -> std::path::PathBuf {
    let base = std::env::var_os("XDG_CACHE_HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".cache"));
    base.join("luneo/covers")
}

/// Cache file of a cover URL (FNV-1a of the URL).
fn cover_path(url: &str) -> std::path::PathBuf {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in url.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    cover_dir().join(format!("{h:016x}"))
}

/// A cover inside the URL (mpv-mpris sends embedded covers of local files this way).
fn is_data(url: &str) -> bool {
    url.starts_with("data:image/") && url.contains(";base64,")
}

/// Starts the download of a remote cover that isn't cached (once per URL and run); an embedded
/// one (`data:`) is decoded into the cache at once.
fn fetch_cover(app: &mut App, url: &str) {
    if is_data(url) {
        if !cover_path(url).is_file()
            && let Some(data) = url.split_once(";base64,").and_then(|(_, b)| crate::clipboard::base64_decode(b))
            && data.len() as u64 <= COVER_MAX
            && let Err(e) = store_cover(url, &data)
        {
            eprintln!("luneod: embedded cover: {e}");
        }
        return;
    }
    if !is_remote(url) || cover_path(url).is_file() {
        return;
    }
    let Some(m) = app.core.media.as_mut() else { return };
    if !m.asked.insert(url.to_string()) {
        return;
    }
    let u = url.to_string();
    crate::fetch::image(app, url, COVER_MAX, move |app, res| match res.and_then(|data| store_cover(&u, &data)) {
        Ok(()) => crate::ui::media_changed(app),
        Err(e) => eprintln!("luneod: cover {u}: {e}"),
    });
}

/// Writes a downloaded cover into the cache; the oldest files beyond `COVER_KEEP` go.
fn store_cover(url: &str, data: &[u8]) -> Result<(), String> {
    let dir = cover_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let path = cover_path(url);
    let tmp = path.with_extension("part");
    std::fs::write(&tmp, data).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, &path).map_err(|e| e.to_string())?;
    if let Ok(rd) = std::fs::read_dir(&dir) {
        let mut files: Vec<(std::time::SystemTime, std::path::PathBuf)> =
            rd.flatten().filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path()))).collect();
        if files.len() > COVER_KEEP {
            files.sort();
            for (_, p) in &files[..files.len() - COVER_KEEP] {
                let _ = std::fs::remove_file(p);
            }
        }
    }
    Ok(())
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16)
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cmd {
    PlayPause,
    Next,
    Previous,
    /// Cycles the repeat mode: off → playlist → track → off (MPRIS LoopStatus).
    Repeat,
}

impl Cmd {
    pub fn parse(s: &str) -> Option<Cmd> {
        match s {
            "play-pause" | "play_pause" | "toggle" | "play" | "pause" => Some(Cmd::PlayPause),
            "next" => Some(Cmd::Next),
            "previous" | "prev" => Some(Cmd::Previous),
            "repeat" | "loop" => Some(Cmd::Repeat),
            _ => None,
        }
    }

    fn method(self) -> &'static str {
        match self {
            Cmd::PlayPause => "PlayPause",
            Cmd::Next => "Next",
            Cmd::Previous => "Previous",
            Cmd::Repeat => "",
        }
    }
}

/// Sends `cmd` to the active player and shows the OSD. Returns the player's short name.
pub fn command(app: &mut App, cmd: Cmd, osd: bool) -> Result<String, String> {
    let m = app.core.media.as_mut().ok_or("no session bus")?;
    let p = active(m).ok_or("no media player")?.clone();
    if cmd == Cmd::Repeat {
        let cur = p.loop_status.clone().ok_or("this player has no repeat")?;
        let next = match cur.as_str() {
            "None" => "Playlist",
            "Playlist" => "Track",
            _ => "None",
        };
        let msg = Message::new_method_call(&p.name, PATH, PROPS, "Set")
            .map_err(|e| e.to_string())?
            .append3(PLAYER, "LoopStatus", dbus::arg::Variant(next.to_string()));
        m.conn.send(msg).map_err(|_| "send failed".to_string())?;
        m.conn.channel().flush();
        // Shown at once; the player's PropertiesChanged confirms it.
        if let Some(q) = m.players.iter_mut().find(|q| q.name == p.name) {
            q.loop_status = Some(next.to_string());
        }
        crate::ui::media_changed(app);
        return Ok(format!("{} repeat: {next}", p.short()));
    }
    let msg = Message::new_method_call(&p.name, PATH, PLAYER, cmd.method()).map_err(|e| e.to_string())?;
    m.conn.send(msg).map_err(|_| "send failed".to_string())?;
    m.conn.channel().flush();
    m.follow = Some((p.name.clone(), Instant::now() + FOLLOW));
    if cmd == Cmd::PlayPause
        && let Some(q) = m.players.iter_mut().find(|q| q.name == p.name)
    {
        // Shown at once; the player's own signal confirms it.
        let playing = q.playing();
        q.status = if playing { "Paused".into() } else { "Playing".into() };
        if !playing {
            m.stamps += 1;
            q.stamp = m.stamps;
        }
    }
    if osd {
        show_osd(app);
    }
    crate::ui::media_changed(app);
    Ok(p.short().to_string())
}

fn show_osd(app: &mut App) {
    let Some(v) = view(app) else { return };
    app.show_osd(OsdState { kind: OsdKind::Media, value: 0, muted: !v.playing });
}

pub fn state(app: &App) -> Json {
    let Some(m) = &app.core.media else { return Json::Null };
    json!({
        "active": active(m).map(|p| p.name.clone()),
        "players": m.players.iter().map(|p| json!({
            "name": p.name, "status": p.status, "title": p.title, "artist": p.artist, "art": p.art,
            "position": (p.position() as f64 / 1e5).round() / 10.0, "length": (p.length as f64 / 1e5).round() / 10.0,
            "volume": p.volume, "can_seek": p.can_seek,
        })).collect::<Vec<_>>(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode() {
        assert_eq!(percent_decode("/tmp/a%20b.png"), "/tmp/a b.png");
        assert_eq!(percent_decode("/x%zz"), "/x%zz");
    }
}
