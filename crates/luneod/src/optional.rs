//! luneo's optional apps (docs/apps.md). An app is programs of its own plus an `app.toml`; luneod reads that at its
//! start and offers the app's entries, actions, settings and timers without knowing any app. While an app is off
//! nothing of it runs or shows. What changes while it lives comes from `publish.json` in the app's state folder.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::{OnceLock, RwLock};
use std::time::{Duration, SystemTime};

use calloop::timer::{TimeoutAction, Timer};
use luneo_proto::{Class, Error, apps as shared, code};
use serde::Deserialize;
use serde_json::{Value as Json, json};

use crate::app::App;

/// The first run of a timer after luneod's start: the network is up by then.
const FIRST: Duration = Duration::from_secs(150);
/// Shortest time between two runs of a timer.
const MIN_MINUTES: u64 = 15;

#[derive(Deserialize, Debug)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    api: u32,
    pub id: String,
    pub name: String,
    pub about: String,
    /// More words the search finds it by.
    #[serde(default)]
    pub words: String,
    pub glyph: String,
    /// The window's program, which is its app_id too.
    pub window: String,
    /// The program behind it: listens on its socket, runs only while needed.
    #[serde(default)]
    service: Option<String>,
    #[serde(default, rename = "action")]
    pub actions: Vec<Action>,
    #[serde(default, rename = "setting")]
    pub settings: Vec<Setting>,
    #[serde(default, rename = "timer")]
    timers: Vec<AppTimer>,
}

/// Exactly one of `window`, `send` and `run` says what it does.
#[derive(Deserialize, Debug)]
#[serde(deny_unknown_fields)]
pub struct Action {
    /// Without the app's id.
    pub name: String,
    #[serde(default = "read_only")]
    class: Class,
    summary: String,
    /// Opens the window; parameters become `--name value`, or a `show` command when it is open.
    #[serde(default)]
    window: bool,
    /// A command for the service, with the parameters.
    #[serde(default)]
    send: Option<String>,
    /// Runs the service's program once with these arguments; it prints toasts.
    #[serde(default)]
    run: Option<Vec<String>>,
    /// Whole numbers, all optional: name and what it is.
    #[serde(default)]
    params: BTreeMap<String, String>,
    /// Whether a test guest may run it (it touches nothing real).
    #[serde(default = "yes")]
    pub guest: bool,
}

/// `[app.ID] key` in luneo.toml.
#[derive(Deserialize, Debug)]
#[serde(deny_unknown_fields)]
pub struct Setting {
    pub key: String,
    pub label: String,
    pub about: String,
    /// On/off or a whole number.
    pub default: Json,
    /// Values Setup steps through, with their names (numbers).
    #[serde(default)]
    pub choices: Vec<(i64, String)>,
}

#[derive(Deserialize, Debug)]
#[serde(deny_unknown_fields)]
struct AppTimer {
    /// One of the app's `run` actions.
    action: String,
    /// The setting with the minutes between two runs (0: never).
    minutes: String,
}

fn read_only() -> Class {
    Class::ReadOnly
}

fn yes() -> bool {
    true
}

impl Action {
    /// Opens the window.
    pub fn opens(&self) -> bool {
        self.window
    }
}

impl Manifest {
    fn check(&self) -> Result<(), String> {
        let word = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
        if self.api != shared::API {
            return Err(format!("api {} (this luneo speaks {})", self.api, shared::API));
        }
        if !word(&self.id) {
            return Err(format!("id {:?}", self.id));
        }
        // Only luneo's own programs, never a path.
        for p in std::iter::once(&self.window).chain(&self.service) {
            if !p.strip_prefix("luneo-").is_some_and(word) {
                return Err(format!("program {p:?}"));
            }
        }
        for a in &self.actions {
            let kinds = a.window as u8 + a.send.is_some() as u8 + a.run.is_some() as u8;
            if !word(&a.name) || kinds != 1 || (self.service.is_none() && !a.window) || !a.params.keys().all(|k| word(k)) {
                return Err(format!("action {:?}", a.name));
            }
        }
        for s in &self.settings {
            if !word(&s.key) || s.key == "on" || !(s.default.is_boolean() || s.default.is_i64()) {
                return Err(format!("setting {:?}", s.key));
            }
        }
        for t in &self.timers {
            let runs = self.actions.iter().any(|a| a.name == t.action && a.run.is_some());
            if !runs || !self.settings.iter().any(|s| s.key == t.minutes && s.default.is_i64()) {
                return Err(format!("timer {:?}", t.action));
            }
        }
        Ok(())
    }

    /// Checks the app's table in luneo.toml.
    fn check_table(&self, t: &toml::Table) -> Result<(), String> {
        for (k, v) in t {
            let fits = match self.settings.iter().find(|s| s.key == *k) {
                None if k == "on" => v.is_bool(),
                None => return Err(format!("app.{}.{k}: no such setting", self.id)),
                Some(s) if s.default.is_boolean() => v.is_bool(),
                Some(_) => v.as_integer().is_some_and(|n| n >= 0),
            };
            if !fits {
                return Err(format!("app.{}.{k}: wrong kind of value", self.id));
            }
        }
        Ok(())
    }
}

/// The app.toml files: of the source tree luneod was built in, else the installed ones (the user's first).
fn files() -> Vec<PathBuf> {
    let list = |d: &Path| -> Vec<PathBuf> {
        let mut v: Vec<PathBuf> = std::fs::read_dir(d).into_iter().flatten().flatten().map(|e| e.path()).collect();
        v.sort();
        v
    };
    let exe = std::env::current_exe().unwrap_or_default();
    if let Some(repo) = exe.ancestors().find(|a| a.file_name().is_some_and(|n| n == "target")).and_then(Path::parent) {
        let v: Vec<PathBuf> = list(&repo.join("apps")).into_iter().map(|d| d.join("app.toml")).filter(|f| f.is_file()).collect();
        if !v.is_empty() {
            return v;
        }
    }
    let dirs = luneo_proto::data_dirs();
    dirs.iter().flat_map(|d| list(&d.join("luneo/apps"))).filter(|f| f.extension().is_some_and(|e| e == "toml")).collect()
}

/// Every installed app, on or off.
pub fn all() -> &'static [Manifest] {
    static ALL: OnceLock<Vec<Manifest>> = OnceLock::new();
    ALL.get_or_init(|| {
        let mut v: Vec<Manifest> = Vec::new();
        for f in files() {
            let read = std::fs::read_to_string(&f).map_err(|e| e.to_string());
            match read.and_then(|t| toml::from_str::<Manifest>(&t).map_err(|e| e.to_string())).and_then(|m| m.check().map(|_| m)) {
                Ok(m) if v.iter().any(|o| o.id == m.id) => {}
                Ok(m) => v.push(m),
                Err(e) => eprintln!("luneod: {}: {}", f.display(), e.trim()),
            }
        }
        v.sort_by(|a, b| a.name.cmp(&b.name));
        v
    })
}

/// The ids of the apps that are on (as the running config says it).
static ON: RwLock<Vec<&'static str>> = RwLock::new(Vec::new());

pub fn is_on(id: &str) -> bool {
    ON.read().is_ok_and(|l| l.contains(&id))
}

/// The apps that are on.
pub fn on() -> impl Iterator<Item = &'static Manifest> {
    all().iter().filter(|m| is_on(&m.id))
}

/// `[app.ID] on`; without it an app is on where it was in use already.
fn wanted(cfg: &crate::config::Config, m: &Manifest) -> bool {
    match cfg.app.get(&m.id).and_then(|t| t.get("on")).and_then(toml::Value::as_bool) {
        Some(on) => on,
        None => shared::dir(&m.id).is_dir(),
    }
}

/// Checks `[app.…]`. Tables of apps that aren't installed stay as they are.
pub fn check_config(app: &BTreeMap<String, toml::Table>) -> Result<(), String> {
    all().iter().filter_map(|m| app.get(&m.id).map(|t| m.check_table(t))).collect()
}

/// A setting's value.
pub fn value(cfg: &crate::config::Config, m: &Manifest, s: &Setting) -> Json {
    match cfg.app.get(&m.id).and_then(|t| t.get(&s.key)) {
        Some(toml::Value::Boolean(b)) => json!(b),
        Some(toml::Value::Integer(n)) => json!(n),
        _ => s.default.clone(),
    }
}

fn setting(app: &App, m: &Manifest, key: &str) -> Option<Json> {
    m.settings.iter().find(|s| s.key == key).map(|s| value(&app.core.config, m, s))
}

/// The app whose window has this app_id.
pub fn by_window(app_id: &str) -> Option<&'static Manifest> {
    all().iter().find(|m| m.window == app_id)
}

// ---------------------------------------------------------------------------------------------
// What an app publishes

/// `publish.json`.
#[derive(Deserialize, Default, Clone, Debug)]
#[serde(default)]
pub struct Published {
    /// Rows for the panel's search.
    pub entries: Vec<Entry>,
    playing: Option<Playing>,
    /// False: there is nothing a timer could do.
    timer: Option<bool>,
}

#[derive(Deserialize, Default, Clone, Debug)]
#[serde(default)]
pub struct Entry {
    pub key: String,
    pub title: String,
    pub detail: String,
    pub words: String,
    pub glyph: String,
    /// One of the app's actions.
    pub action: String,
    pub params: serde_json::Map<String, Json>,
    /// Only shown while the app plays nothing.
    idle: bool,
}

/// What the app plays: its media player is known by the process.
#[derive(Deserialize, Default, Clone, Debug)]
#[serde(default)]
pub struct Playing {
    pid: u32,
    pub title: String,
    pub artist: String,
    /// A file; empty: none.
    pub cover: String,
    paused: bool,
}

/// What app `m` published last (read again only when the file changed).
fn published(m: &'static Manifest) -> Published {
    type Seen = HashMap<&'static str, (Option<SystemTime>, Published)>;
    thread_local! {
        static SEEN: RefCell<Seen> = RefCell::new(Seen::new());
    }
    let p = shared::dir(&m.id).join("publish.json");
    let at = std::fs::metadata(&p).and_then(|m| m.modified()).ok();
    SEEN.with(|s| {
        let mut s = s.borrow_mut();
        let e = s.entry(&m.id).or_default();
        if e.0 != at {
            let read = std::fs::read(&p).ok().and_then(|b| serde_json::from_slice(&b).map_err(|e| eprintln!("luneod: {}: {e}", p.display())).ok());
            *e = (at, read.unwrap_or_default());
        }
        e.1.clone()
    })
}

/// The search rows of the apps that are on.
pub fn entries() -> Vec<(&'static Manifest, Entry)> {
    let mut v = Vec::new();
    for m in on() {
        let p = published(m);
        // One left behind by a crash plays nothing.
        let plays = p.playing.is_some_and(|n| !n.paused && Path::new(&format!("/proc/{}", n.pid)).exists());
        v.extend(p.entries.into_iter().filter(|e| !(e.idle && plays)).map(|e| (m, e)));
    }
    v
}

/// The app that plays through process `pid`, and what.
pub fn plays(pid: Option<u32>) -> Option<(&'static Manifest, Playing)> {
    let pid = pid?;
    on().find_map(|m| published(m).playing.filter(|n| n.pid == pid).map(|n| (m, n)))
}

// ---------------------------------------------------------------------------------------------
// Actions

/// The apps' actions as registry entries (`podcasts.play`), of all installed apps.
pub fn defs() -> &'static [(crate::actions::Def, &'static Manifest, &'static Action)] {
    static DEFS: OnceLock<Vec<(crate::actions::Def, &'static Manifest, &'static Action)>> = OnceLock::new();
    DEFS.get_or_init(|| {
        let each = |m: &'static Manifest| m.actions.iter().map(move |a| (m, a));
        all().iter().flat_map(each).map(|(m, a)| (crate::actions::Def::of_app(format!("{}.{}", m.id, a.name).leak(), a.class, &a.summary), m, a)).collect()
    })
}

pub fn action(name: &str) -> Option<&'static (crate::actions::Def, &'static Manifest, &'static Action)> {
    defs().iter().find(|d| d.0.name == name)
}

/// The parameters as a JSON schema.
pub fn schema(a: &Action) -> Json {
    let props: serde_json::Map<String, Json> =
        a.params.iter().map(|(k, what)| (k.clone(), json!({ "type": ["integer", "null"], "description": what }))).collect();
    json!({ "type": "object", "properties": props, "additionalProperties": false })
}

/// Runs an app's action; the text says what it does.
pub fn run(app: &mut App, m: &'static Manifest, a: &'static Action, params: Json, dry: bool) -> Result<String, Error> {
    if !is_on(&m.id) {
        return Err(Error::new(code::UNAVAILABLE, format!("{} is switched off (Setup → Apps)", m.name)));
    }
    let bad = |e: String| Error::new(code::INVALID_PARAMS, e);
    let params = match params {
        Json::Object(o) => o,
        Json::Null => Default::default(),
        _ => return Err(bad("expected an object".into())),
    };
    let mut given: Vec<(String, i64)> = Vec::new();
    for (k, v) in params {
        match v.as_i64() {
            _ if !a.params.contains_key(&k) => return Err(bad(format!("unknown field `{k}`"))),
            Some(n) => given.push((k, n)),
            None if v.is_null() => {}
            None => return Err(bad(format!("{k}: expected a whole number"))),
        }
    }
    if a.window {
        if !dry {
            open(app, m, &given);
        }
        return Ok(format!("{} opened", m.name));
    }
    if let Some(cmd) = &a.send {
        if !dry {
            tell(app, m, command(cmd, &given));
        }
        return Ok(format!("{}: {}", m.name, a.name));
    }
    let runs = dry || run_once(app, m, a);
    Ok(format!("{}: {}", m.name, if runs { a.name.as_str() } else { "nothing to do, or it runs already" }))
}

fn command(cmd: &str, params: &[(String, i64)]) -> Json {
    let mut v = json!({ "cmd": cmd });
    for (k, n) in params {
        v[k] = json!(n);
    }
    v
}

/// Shows the window: the open one, else a new one.
fn open(app: &mut App, m: &'static Manifest, params: &[(String, i64)]) {
    if crate::palette::is_open(app) {
        crate::card::close(app);
    }
    // A window that is there hears it through the service; a new one gets it as arguments.
    if !params.is_empty() && m.service.is_some() && crate::wmc::recent_window(&app.core.wm, |a| a == m.window).is_some() {
        tell(app, m, command("show", params));
    }
    let args: Vec<String> = params.iter().map(|(k, n)| format!("--{k} {n}")).collect();
    crate::wmc::open_own(app, &m.window, &args.join(" "));
}

/// Sends the service a command, starting it when it isn't there. Off the loop; an error is shown.
fn tell(app: &mut App, m: &'static Manifest, v: Json) {
    let Some(service) = &m.service else { return };
    let run = move || -> Result<(), String> {
        let sock = shared::socket(service)?;
        let mut s = UnixStream::connect(&sock);
        if s.is_err() {
            shared::start(service)?;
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
    let (tx, rx) = calloop::channel::channel::<String>();
    let src = app.handle().insert_source(rx, move |ev, _, app: &mut App| {
        if let calloop::channel::Event::Msg(e) = ev {
            eprintln!("luneod: {}: {e}", m.id);
            crate::notify::notify(app, crate::notify::Request { app: m.name.clone(), summary: m.name.clone(), body: crate::notify::markup::escape(&e), ..Default::default() });
        }
    });
    if src.is_err() {
        return;
    }
    let _ = std::thread::Builder::new().name("app-tell".into()).spawn(move || {
        if let Err(e) = run() {
            let _ = tx.send(e);
        }
    });
}

/// Runs the service's program once and shows the toasts it prints. False: nothing to do, or it runs already.
fn run_once(app: &mut App, m: &'static Manifest, a: &'static Action) -> bool {
    let (Some(service), Some(args)) = (&m.service, &a.run) else { return false };
    if app.core.optional.running.contains(&*m.id) || published(m).timer == Some(false) {
        return false;
    }
    let (tx, rx) = calloop::channel::channel::<Toast>();
    let src = app.handle().insert_source(rx, move |ev, _, app: &mut App| match ev {
        calloop::channel::Event::Msg(t) => toast(app, m, t),
        calloop::channel::Event::Closed => {
            app.core.optional.running.remove(&*m.id);
        }
    });
    if src.is_err() {
        return false;
    }
    app.core.optional.running.insert(&m.id);
    let thread = std::thread::Builder::new().name("app-run".into()).spawn(move || {
        match crate::spawn::command(shared::program(service)).args(args).stdin(std::process::Stdio::null()).output() {
            Ok(o) => {
                for l in String::from_utf8_lossy(&o.stderr).lines() {
                    eprintln!("{l}");
                }
                for l in o.stdout.split(|b| *b == b'\n').filter(|l| !l.is_empty()) {
                    match serde_json::from_slice(l) {
                        Ok(t) => drop(tx.send(t)),
                        Err(e) => eprintln!("luneod: {service}: a line that is no toast: {e}"),
                    }
                }
            }
            Err(e) => eprintln!("luneod: {service}: {e}"),
        }
    });
    thread.is_ok()
}

// ---------------------------------------------------------------------------------------------
// Toasts

/// A line a `run` action prints.
#[derive(Deserialize, Debug)]
#[serde(deny_unknown_fields)]
struct Toast {
    /// A later one with the same tag replaces it.
    #[serde(default)]
    tag: Option<String>,
    title: String,
    #[serde(default)]
    body: String,
    /// Icon name or image file.
    #[serde(default)]
    icon: String,
    /// The first one is the click on the toast itself.
    #[serde(default)]
    buttons: Vec<Button>,
}

/// `send` goes to the service; `action` is one of the app's actions.
#[derive(Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields)]
struct Button {
    label: String,
    #[serde(default)]
    send: Option<Json>,
    #[serde(default)]
    action: Option<String>,
    #[serde(default)]
    params: Json,
}

#[derive(Default)]
pub struct State {
    /// Toasts by number: whose, and their buttons.
    toasts: HashMap<u32, (&'static str, Vec<Button>)>,
    /// Apps with a `run` action at work.
    running: HashSet<&'static str>,
}

fn toast(app: &mut App, m: &'static Manifest, t: Toast) {
    // Switched off meanwhile; or the app has a setting `notify` and it is off.
    if !is_on(&m.id) || setting(app, m, "notify") == Some(json!(false)) {
        return;
    }
    let key = |i: usize| if i == 0 { "default".to_string() } else { format!("b{i}") };
    let req = crate::notify::Request {
        app: m.name.clone(),
        summary: t.title,
        body: crate::notify::markup::escape(&t.body),
        actions: t.buttons.iter().enumerate().map(|(i, b)| (key(i), b.label.clone())).collect(),
        tag: t.tag.map(|x| format!("{}:{x}", m.id)),
        icon: t.icon,
        ..Default::default()
    };
    let nid = crate::notify::notify(app, req);
    let toasts = &mut app.core.optional.toasts;
    toasts.insert(nid, (&m.id, t.buttons));
    // Long gone notifications are forgotten.
    if toasts.len() > 200 {
        let min = toasts.keys().copied().max().unwrap_or(0).saturating_sub(100);
        toasts.retain(|n, _| *n > min);
    }
}

/// A click on one of the notifications above. False: not ours.
pub fn clicked(app: &mut App, nid: u32, key: &str) -> bool {
    let Some((id, buttons)) = app.core.optional.toasts.get(&nid) else { return false };
    let i = key.strip_prefix('b').and_then(|n| n.parse().ok()).unwrap_or(0usize);
    let (Some(b), Some(m)) = (buttons.get(i).cloned(), on().find(|m| m.id == *id)) else { return true };
    if let Some(v) = b.send {
        tell(app, m, v);
    } else if let Some(a) = b.action.and_then(|n| m.actions.iter().find(|a| a.name == n))
        && let Err(e) = run(app, m, a, b.params, false)
    {
        eprintln!("luneod: {}: {}", m.id, e.message);
    }
    true
}

// ---------------------------------------------------------------------------------------------
// On and off

/// The first look at the config: which apps are on, and their timers.
pub fn start(app: &mut App) {
    sync(app);
    for m in all() {
        for t in &m.timers {
            let Some(a) = m.actions.iter().find(|a| a.name == t.action) else { continue };
            let r = app.handle().insert_source(Timer::from_duration(FIRST), move |_, _, app: &mut App| {
                let every = setting(app, m, &t.minutes).and_then(|v| v.as_u64()).unwrap_or(0);
                let runs = every > 0 && is_on(&m.id);
                if runs {
                    run_once(app, m, a);
                }
                // Off: looks again later whether it was turned on.
                TimeoutAction::ToDuration(Duration::from_secs(60 * if runs { every.max(MIN_MINUTES) } else { 60 }))
            });
            if let Err(e) = r {
                eprintln!("luneod: {}: {e}", m.id);
            }
        }
    }
}

/// After a change of the config: what was switched off ends.
pub fn sync(app: &mut App) {
    let now: Vec<&'static str> = all().iter().filter(|m| wanted(&app.core.config, m)).map(|m| &*m.id).collect();
    let before = match ON.write() {
        Ok(mut l) => std::mem::replace(&mut *l, now.clone()),
        Err(_) => return,
    };
    for m in all().iter().filter(|m| before.contains(&&*m.id) && !now.contains(&&*m.id)) {
        let windows: Vec<u32> = app.core.wm.windows.iter().filter(|w| w.app_id == m.window).map(|w| w.id).collect();
        if let Some(wm) = &app.core.wm.wm {
            windows.iter().for_each(|w| wm.close_window(*w));
        }
        if let Some(service) = &m.service {
            // A window on its way out may have started it once more.
            let end = move || {
                shared::stop(service);
                std::thread::sleep(Duration::from_secs(4));
                if !is_on(&m.id) {
                    shared::stop(service);
                }
            };
            let _ = std::thread::Builder::new().name("app-stop".into()).spawn(end);
        }
    }
}

/// The `app.…` methods of the apps' windows. None: answered later.
pub fn ipc(app: &mut App, client: u64, id: u64, method: &str, params: Json) -> Option<Result<Json, Error>> {
    Some(match method {
        "app.hello" => Ok(json!({ "theme": crate::capture::edit::theme_args(app) })),
        "app.pick" => {
            let done = move |app: &mut App, paths: Vec<PathBuf>| {
                crate::ipc::reply(app, client, id, Ok(json!({ "files": paths })));
            };
            let text = |k: &str| params[k].as_str().unwrap_or("").to_string();
            crate::filechooser::ask(app, &text("title"), &text("app"), false, Box::new(done));
            return None;
        }
        m => Err(Error::new(code::UNKNOWN_METHOD, format!("no method {m:?}"))),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_app_of_the_tree_loads() {
        let ids: Vec<&str> = all().iter().map(|m| &*m.id).collect();
        let dirs = std::fs::read_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/../../apps")).unwrap().flatten().count();
        assert_eq!(ids.len(), dirs, "an app.toml is missing or refused: {ids:?}");
        assert!(ids.contains(&"podcasts"));
        for d in defs() {
            assert!(!crate::actions::ACTIONS.iter().any(|a| a.name == d.0.name), "{} exists twice", d.0.name);
        }
    }

    #[test]
    fn a_manifest_names_only_luneo_programs() {
        let m = |window: &str, api: u32| {
            let t = format!("api = {api}\nid = \"x\"\nname = \"X\"\nabout = \"\"\nglyph = \"x\"\nwindow = \"{window}\"");
            toml::from_str::<Manifest>(&t).unwrap().check()
        };
        assert!(m("luneo-x", 1).is_ok());
        assert!(m("luneo-x", 2).is_err());
        assert!(m("/tmp/luneo-x", 1).is_err());
        assert!(m("luneo-x; true", 1).is_err());
        assert!(m("sh", 1).is_err());
    }

    #[test]
    fn settings_are_checked() {
        let c = |t: &str| crate::config::Config::parse(t).map(|_| ());
        assert!(c("[app.podcasts]\non = true\nnotify = false\ncheck_minutes = 0").is_ok());
        assert!(c("[app.podcasts]\non = 1").is_err());
        assert!(c("[app.podcasts]\ncheck_minutes = -5").is_err());
        assert!(c("[app.podcasts]\nother = true").is_err());
        assert!(c("[app.notinstalled]\nwhatever = 3").is_ok());
    }
}
