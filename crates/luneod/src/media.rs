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
    pub status: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub art: String,
    /// MPRIS LoopStatus (None, Track, Playlist); None: the player doesn't offer it.
    pub loop_status: Option<String>,
    /// Order of the last start of playback (higher: later).
    stamp: u64,
}

impl Player {
    pub fn playing(&self) -> bool {
        self.status == "Playing"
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
    /// Cover downloads (http(s) art URLs, B-009): started on the first one.
    fetch: Option<std::sync::mpsc::Sender<String>>,
    /// URLs asked for (each once per run).
    asked: std::collections::HashSet<String>,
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
    ] {
        if let Err(e) = conn.add_match_no_cb(rule) {
            eprintln!("luneod: media match: {e}");
        }
    }
    let fd = conn.channel().watch().fd;
    let mut m = Media { conn, inbox, players: Vec::new(), stamps: 0, follow: None, fetch: None, asked: Default::default() };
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
    let arts: Vec<String> = app.core.media.as_ref().map(|m| m.players.iter().map(|p| p.art.clone()).collect()).unwrap_or_default();
    for a in arts {
        fetch_cover(app, &a);
    }
}

/// Reads a player's owner and state (blocking, short timeout).
fn add_player(m: &mut Media, name: &str) {
    let owner: Option<String> = m
        .conn
        .with_proxy("org.freedesktop.DBus", "/org/freedesktop/DBus", CALL_TIMEOUT)
        .method_call("org.freedesktop.DBus", "GetNameOwner", (name,))
        .map(|(o,): (String,)| o)
        .ok();
    let Some(owner) = owner else { return };
    let props: Option<PropMap> =
        m.conn.with_proxy(name, PATH, CALL_TIMEOUT).method_call(PROPS, "GetAll", (PLAYER,)).map(|(p,): (PropMap,)| p).ok();
    m.players.retain(|p| p.name != name);
    let mut p = Player { name: name.to_string(), owner, ..Default::default() };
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
        p.status = s.clone();
    }
    if let Some(s) = prop_cast::<String>(props, "LoopStatus") {
        p.loop_status = Some(s.clone());
    }
    if let Some(md) = prop_cast::<PropMap>(props, "Metadata") {
        let s = |k: &str| prop_cast::<String>(md, k).cloned().unwrap_or_default();
        p.title = s("xesam:title");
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
    if msg.msg_type() != MessageType::Signal {
        return;
    }
    let Some(m) = app.core.media.as_mut() else { return };
    let member = msg.member().map(|s| s.to_string()).unwrap_or_default();
    let sender = msg.sender().map(|s| s.to_string()).unwrap_or_default();
    let before = view_of(m);
    let mut changed_player: Option<String> = None;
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
            }
            changed_player = Some(p.name.clone());
        }
        _ => return,
    }
    let after = view_of(m);
    if let Some((_, _, art, _)) = &after {
        fetch_cover(app, art);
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

/// The player media keys go to: the one that started playing last (playing ones first).
fn active(m: &Media) -> Option<&Player> {
    m.players.iter().max_by_key(|p| (p.playing(), p.stamp, !p.title.is_empty()))
}

fn view_of(m: &Media) -> Option<(String, String, String, bool)> {
    active(m).map(|p| (p.title.clone(), p.artist.clone(), p.art.clone(), p.playing()))
}

/// The active player for display (None: no player).
pub fn view(app: &App) -> Option<View> {
    let p = active(app.core.media.as_ref()?)?;
    let cover = match p.art.strip_prefix("file://").filter(|f| f.starts_with('/')) {
        Some(f) => Some(app.images.file_fit(std::path::Path::new(&percent_decode(f)), crate::images::Fit::Cover)),
        None => Some(cover_path(&p.art)).filter(|c| is_remote(&p.art) && c.is_file()).map(|c| app.images.file_fit(&c, crate::images::Fit::Cover)),
    };
    Some(View { title: p.title.clone(), artist: p.artist.clone(), player: p.short().to_string(), playing: p.playing(), cover, repeat: p.loop_status.clone() })
}

// ---------------------------------------------------------------------------------------------
// Covers from http(s) (Spotify, YouTube thumbnails through mpv-mpris …)

/// Largest cover downloaded.
const COVER_MAX: u64 = 8 * 1024 * 1024;
/// Covers kept in the cache (the oldest go).
const COVER_KEEP: usize = 64;

fn is_remote(url: &str) -> bool {
    url.starts_with("https://") || url.starts_with("http://")
}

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

/// Starts the download of a remote cover that isn't cached (once per URL and run).
fn fetch_cover(app: &mut App, url: &str) {
    if !is_remote(url) || cover_path(url).is_file() {
        return;
    }
    let Some(m) = app.core.media.as_mut() else { return };
    if !m.asked.insert(url.to_string()) {
        return;
    }
    if m.fetch.is_none() {
        let (done_tx, done_rx) = calloop::channel::channel::<()>();
        let (tx, rx) = std::sync::mpsc::channel::<String>();
        let res = app.handle().insert_source(done_rx, |ev, _, app: &mut App| {
            if let calloop::channel::Event::Msg(()) = ev {
                crate::ui::media_changed(app);
            }
        });
        if let Err(e) = res {
            eprintln!("luneod: cover source: {e}");
            return;
        }
        let spawned = std::thread::Builder::new().name("luneo-covers".into()).spawn(move || {
            while let Ok(url) = rx.recv() {
                match download(&url) {
                    Ok(()) => {
                        let _ = done_tx.send(());
                    }
                    Err(e) => eprintln!("luneod: cover {url}: {e}"),
                }
            }
        });
        if let Err(e) = spawned {
            eprintln!("luneod: cover thread: {e}");
            return;
        }
        let Some(m) = app.core.media.as_mut() else { return };
        m.fetch = Some(tx);
    }
    if let Some(tx) = app.core.media.as_ref().and_then(|m| m.fetch.as_ref()) {
        let _ = tx.send(url.to_string());
    }
}

/// Downloads `url` into the cover cache (worker thread).
fn download(url: &str) -> Result<(), String> {
    use std::io::Read;
    use ureq::tls::{RootCerts, TlsConfig, TlsProvider};
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(15)))
        .user_agent(concat!("luneo/", env!("CARGO_PKG_VERSION")))
        .tls_config(TlsConfig::builder().provider(TlsProvider::NativeTls).root_certs(RootCerts::PlatformVerifier).build())
        .build()
        .into();
    let resp = agent.get(url).call().map_err(|e| e.to_string())?;
    let ctype = resp.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    if !ctype.is_empty() && !ctype.starts_with("image/") {
        return Err(format!("not an image ({ctype})"));
    }
    let mut data = Vec::new();
    resp.into_body().into_reader().take(COVER_MAX + 1).read_to_end(&mut data).map_err(|e| e.to_string())?;
    if data.len() as u64 > COVER_MAX {
        return Err("larger than 8 MB".into());
    }
    let dir = cover_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let path = cover_path(url);
    let tmp = path.with_extension("part");
    std::fs::write(&tmp, &data).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, &path).map_err(|e| e.to_string())?;
    // Keep the cache small: the oldest files go.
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
