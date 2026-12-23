//! Podcasts: `luneo-pod` (apps/podcasts/service) keeps and plays them, `luneo-podcasts` (apps/podcasts/window) is the window.
//! luneod opens the window, looks for new episodes once an hour by a short run of luneo-pod and tells of them,
//! and shows what plays. What it knows comes from `index.json`, which luneo-pod writes.

use std::cell::RefCell;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use calloop::timer::{TimeoutAction, Timer};
use luneo_proto::{Error, code};
use serde::Deserialize;
use serde_json::{Value as Json, json};

use crate::app::App;

/// The window's app_id.
pub const APP_ID: &str = "luneo-podcasts";
const SERVICE: &str = "luneo-pod";
/// The first look after luneod's start: the network is up by then.
const FIRST: Duration = Duration::from_secs(150);
/// More new episodes than this at once (after a holiday) end in one notification for the rest.
const TOASTS: usize = 6;

#[derive(Deserialize, Default, Clone, Debug)]
#[serde(default)]
pub struct Feed {
    pub id: i64,
    pub title: String,
    pub new: i64,
}

#[derive(Deserialize, Default, Clone, Debug)]
#[serde(default)]
pub struct Episode {
    pub id: i64,
    pub feed: i64,
    pub title: String,
    pub podcast: String,
    pub cover: String,
    pub secs: i64,
    pub pos: f64,
    /// mpv's process, for what plays now.
    pub pid: u32,
    pub paused: bool,
}

#[derive(Deserialize, Default, Clone, Debug)]
#[serde(default)]
pub struct Index {
    pub feeds: Vec<Feed>,
    pub resume: Option<Episode>,
    pub now: Option<Episode>,
}

#[derive(Default)]
pub struct State {
    /// Notifications by number: the episode (None: "and 5 more") and its podcast.
    toasts: HashMap<u32, (Option<i64>, i64)>,
    checking: bool,
}

/// What luneo-pod wrote last (read again only when the file changed).
pub fn index() -> Index {
    thread_local! {
        static SEEN: RefCell<(Option<SystemTime>, Index)> = RefCell::new(Default::default());
    }
    let p = luneo_proto::pod_dir().join("index.json");
    let at = std::fs::metadata(&p).and_then(|m| m.modified()).ok();
    SEEN.with(|s| {
        let mut s = s.borrow_mut();
        if s.0 != at {
            let read = std::fs::read(&p).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
            *s = (at, read);
        }
        s.1.clone()
    })
}

/// The episode to go on with, while none plays (one left by a crashed service counts as none).
pub fn resumable() -> Option<Episode> {
    let ix = index();
    let playing = ix.now.is_some_and(|n| !n.paused && std::path::Path::new(&format!("/proc/{}", n.pid)).exists());
    ix.resume.filter(|_| !playing)
}

/// The episode that process `pid` plays.
pub fn plays(pid: Option<u32>) -> Option<Episode> {
    let pid = pid?;
    index().now.filter(|n| n.pid == pid)
}

fn bin(name: &str) -> PathBuf {
    let beside = std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.join(name))).filter(|p| p.exists());
    beside.unwrap_or_else(|| PathBuf::from(name))
}

/// Sends the service a command, starting it when it isn't there. Off the loop; an error goes to the journal.
fn tell(v: Json) {
    let run = move || -> Result<(), String> {
        let sock = luneo_proto::pod_socket()?;
        let mut s = UnixStream::connect(&sock);
        if s.is_err() {
            luneo_proto::pod_start()?;
            for _ in 0..100 {
                s = UnixStream::connect(&sock);
                if s.is_ok() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(30));
            }
        }
        let e = |e: std::io::Error| e.to_string();
        let mut s = s.map_err(e)?;
        s.set_read_timeout(Some(Duration::from_secs(8))).map_err(e)?;
        writeln!(s, "{v}").map_err(e)?;
        // Until the answer: the service shouldn't think nobody is there.
        for l in BufReader::new(s).lines() {
            let r: Json = serde_json::from_str(&l.map_err(e)?).unwrap_or_default();
            if r["ev"] == "reply" {
                return if r["ok"] == true { Ok(()) } else { Err(r["error"].as_str().unwrap_or("no answer").into()) };
            }
        }
        Err("no answer".into())
    };
    let _ = std::thread::Builder::new().name("luneo-pod-tell".into()).spawn(move || {
        if let Err(e) = run() {
            eprintln!("luneod: podcasts: {e}");
        }
    });
}

/// Plays episode `id`, or goes on with the last one.
pub fn play(id: Option<i64>) {
    tell(match id {
        Some(id) => json!({ "cmd": "play", "id": id }),
        None => json!({ "cmd": "resume" }),
    });
}

/// Shows the window (at podcast `feed`, or at what plays): the open one, else a new one.
pub fn open(app: &mut App, feed: Option<i64>, now: bool) {
    if crate::palette::is_open(app) {
        crate::card::close(app);
    }
    // A window that is there hears it through the service; a new one gets it as arguments.
    if crate::wmc::recent_window(&app.core.wm, |a| a == APP_ID).is_some() && (feed.is_some() || now) {
        tell(json!({ "cmd": "show", "feed": feed, "now": now }));
    }
    let args = match feed {
        Some(f) => format!("--feed {f}"),
        None if now => "--now".into(),
        None => String::new(),
    };
    crate::wmc::open_own(app, APP_ID, &args);
}

/// The window's id while it has the keyboard.
pub fn focused(app: &App) -> Option<u32> {
    let st = &app.core.wm;
    st.windows.iter().find(|w| w.app_id == APP_ID && w.id == st.focus.0).map(|w| w.id)
}

/// Looks for new episodes from now on, every `[podcasts] check_minutes`.
pub fn start(app: &mut App) {
    let r = app.handle().insert_source(Timer::from_duration(FIRST), |_, _, app: &mut App| {
        let every = app.core.config.podcasts.check_minutes;
        if every > 0 {
            check(app);
        }
        // Off: looks again later whether it was turned on.
        TimeoutAction::ToDuration(Duration::from_secs(if every > 0 { every.max(15) as u64 * 60 } else { 3600 }))
    });
    if let Err(e) = r {
        eprintln!("luneod: podcasts: {e}");
    }
}

/// One look at all feeds; nothing runs without subscriptions.
pub fn check(app: &mut App) -> bool {
    if app.core.podcasts.checking || index().feeds.is_empty() {
        return false;
    }
    let (tx, rx) = calloop::channel::channel::<Vec<Episode>>();
    let src = app.handle().insert_source(rx, |ev, _, app: &mut App| match ev {
        calloop::channel::Event::Msg(v) => tell_new(app, v),
        calloop::channel::Event::Closed => app.core.podcasts.checking = false,
    });
    if src.is_err() {
        return false;
    }
    app.core.podcasts.checking = true;
    let thread = std::thread::Builder::new().name("luneo-pod-check".into()).spawn(move || {
        match crate::spawn::command(bin(SERVICE)).arg("--check").stdin(std::process::Stdio::null()).output() {
            Ok(o) => {
                for l in String::from_utf8_lossy(&o.stderr).lines() {
                    eprintln!("{l}");
                }
                let _ = tx.send(o.stdout.split(|b| *b == b'\n').filter_map(|l| serde_json::from_slice(l).ok()).collect());
            }
            Err(e) => eprintln!("luneod: {SERVICE} --check: {e}"),
        }
    });
    thread.is_ok()
}

fn tell_new(app: &mut App, new: Vec<Episode>) {
    if !app.core.config.podcasts.notify {
        return;
    }
    let esc = crate::notify::markup::escape;
    let one_left = new.len() == TOASTS + 1;
    let shown = if one_left { new.len() } else { new.len().min(TOASTS) };
    for e in &new[..shown] {
        let mut body = esc(&e.title);
        if e.secs >= 60 {
            body.push_str(&format!(" · {} min", e.secs / 60));
        }
        let nid = crate::notify::notify(
            app,
            crate::notify::Request {
                app: "Podcasts".into(),
                summary: e.podcast.clone(),
                body,
                actions: vec![("default".into(), "Open".into()), ("play".into(), "Play".into()), ("queue".into(), "Queue".into())],
                tag: Some(format!("podcast:{}", e.id)),
                icon: if e.cover.is_empty() { "podcast".into() } else { e.cover.clone() },
                ..Default::default()
            },
        );
        app.core.podcasts.toasts.insert(nid, (Some(e.id), e.feed));
    }
    if new.len() > shown {
        let names: std::collections::BTreeSet<&str> = new[shown..].iter().map(|e| e.podcast.as_str()).collect();
        let nid = crate::notify::notify(
            app,
            crate::notify::Request {
                app: "Podcasts".into(),
                summary: format!("{} more new episodes", new.len() - shown),
                body: esc(&names.into_iter().collect::<Vec<_>>().join(", ")),
                actions: vec![("default".into(), "Open".into())],
                icon: "podcast".into(),
                ..Default::default()
            },
        );
        app.core.podcasts.toasts.insert(nid, (None, 0));
    }
    // Long gone notifications are forgotten.
    if app.core.podcasts.toasts.len() > 200 {
        let min = app.core.podcasts.toasts.keys().copied().max().unwrap_or(0).saturating_sub(100);
        app.core.podcasts.toasts.retain(|n, _| *n > min);
    }
}

/// A click on one of the notifications above. False: not ours.
pub fn action(app: &mut App, nid: u32, key: &str) -> bool {
    let Some(&(ep, feed)) = app.core.podcasts.toasts.get(&nid) else { return false };
    match (key, ep) {
        ("play", Some(id)) => play(Some(id)),
        ("queue", Some(id)) => tell(json!({ "cmd": "enqueue", "id": id })),
        _ => open(app, (feed > 0).then_some(feed), false),
    }
    true
}

/// The `podcasts.…` methods of the window. None: answered later.
pub fn ipc(app: &mut App, client: u64, id: u64, method: &str) -> Option<Result<Json, Error>> {
    Some(match method {
        "podcasts.hello" => Ok(json!({ "theme": crate::capture::edit::theme_args(app) })),
        "podcasts.pick" => {
            let done = move |app: &mut App, paths: Vec<PathBuf>| {
                crate::ipc::reply(app, client, id, Ok(json!({ "files": paths })));
            };
            crate::filechooser::ask(app, "Import podcasts (OPML)", "Podcasts", false, Box::new(done));
            return None;
        }
        m => Err(Error::new(code::UNKNOWN_METHOD, format!("no method {m:?}"))),
    })
}
