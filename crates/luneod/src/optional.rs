//! luneo's features (docs/apps.md), called apps in the code. One is programs of its own plus an `app.toml`; luneod reads that at its
//! start and offers the app's entries, actions, settings and timers without knowing any app. While an app is off
//! nothing of it runs or shows. What changes while it lives comes from `publish.json` in the app's state folder.

mod answer;
mod host;
mod inside;
pub mod link;
mod migrate;
mod windows;

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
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
pub use answer::{answers, run_for};
pub use host::{State, clicked, ipc, replied};
use host::{Toast, toast};
pub use inside::{gone_action, gone_call, gone_command, gone_mode, gone_page, gone_section, mask, part};
pub use migrate::migrate;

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
    /// The window's program, which is its app_id too. None: the app shows itself elsewhere.
    #[serde(default)]
    pub window: Option<String>,
    /// The section of luneo.toml it works from: with entries there it is on where `[app.ID] on` is missing.
    #[serde(default)]
    used_by: Option<String>,
    /// The program behind it: listens on its socket, runs only while needed.
    #[serde(default)]
    service: Option<String>,
    /// The service runs for as long as the app is on, not only on demand.
    #[serde(default)]
    always: bool,
    /// The service is started by luneod itself and talks to it through that pipe only: for what no other program may ask
    /// for (stream.rs). Its `send` actions go there too.
    #[serde(default)]
    child: bool,
    /// Only on when the user said so: its folder doesn't turn it on (it opens ports).
    #[serde(default)]
    explicit: bool,
    /// More programs of the app, which its service starts.
    #[serde(default)]
    programs: Vec<String>,
    /// The name `panel.show`, the hot corners and key binds knew its view by, when that isn't the id.
    #[serde(default)]
    mode: Option<String>,
    /// Words that search in it from the panel (`music moebius`).
    #[serde(default)]
    find: Option<Finder>,
    /// Its code is still a part of luneod: what of luneod belongs to it.
    #[serde(default)]
    inside: Option<inside::Inside>,
    /// It was a part of luneo before it became an app: it stays on for those who used luneo then (migrate.rs).
    #[serde(default)]
    core: bool,
    /// Its section of luneo.toml before it became an app: moved to `[app.ID]` once.
    #[serde(default)]
    was: Option<migrate::Was>,
    /// Its folder beneath `$XDG_STATE_HOME/luneo`, when that isn't the id.
    #[serde(default)]
    data: Option<String>,
    /// About people: agents can't change its settings.
    #[serde(default)]
    pub private: bool,
    /// Default key binds, as in assets/binds.toml; only there while the app is on.
    #[serde(default, rename = "bind")]
    binds: Vec<toml::Table>,
    #[serde(default, rename = "action")]
    pub actions: Vec<Action>,
    #[serde(default, rename = "setting")]
    pub settings: Vec<Setting>,
    #[serde(default, rename = "timer")]
    timers: Vec<AppTimer>,
    /// Programs that are coding agents.
    #[serde(default, rename = "agent")]
    agents: Vec<Agent>,
}

/// A coding agent: luneo knows it by its program, in a terminal and behind a connection, also while its sessions
/// aren't followed.
#[derive(Deserialize, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Agent {
    /// The program, and the word in the search (`claude luneo`).
    command: String,
    label: String,
    /// Names its own package may give its icon.
    #[serde(default)]
    icons: Vec<String>,
}

impl Agent {
    pub fn all() -> impl Iterator<Item = &'static Agent> {
        all().iter().flat_map(|m| &m.agents)
    }

    pub fn command(&self) -> &str {
        &self.command
    }

    pub fn label(&self) -> &str {
        &self.label
    }

    pub fn icon_names(&self) -> &[String] {
        &self.icons
    }

    pub fn parse(s: &str) -> Option<&'static Agent> {
        let s = s.trim();
        Agent::all().find(|a| a.command.eq_ignore_ascii_case(s) || a.label.eq_ignore_ascii_case(s))
    }

    /// The program, if installed (PATH or ~/.local/bin).
    pub fn program(&self) -> Option<PathBuf> {
        let p = crate::spawn::find(&self.command);
        p.is_file().then_some(p)
    }
}

/// `WORD some text` in the panel's search offers `action` with the text as `param`.
#[derive(Deserialize, Debug)]
#[serde(deny_unknown_fields)]
pub struct Finder {
    words: Vec<String>,
    pub label: String,
    pub action: String,
    pub param: String,
}

/// Exactly one of `window`, `send` and `run` says what it does.
#[derive(Deserialize, Debug)]
#[serde(deny_unknown_fields)]
pub struct Action {
    /// Without the app's id.
    pub name: String,
    #[serde(default = "acts")]
    class: Class,
    summary: String,
    /// Opens the window; parameters become `--name value`, or a `show` command when it is open.
    #[serde(default)]
    window: bool,
    /// A command for the service, with the parameters.
    #[serde(default)]
    send: Option<String>,
    /// Runs the service's program (without one the window's) once with these arguments; it prints toasts.
    #[serde(default)]
    run: Option<Vec<String>>,
    /// The program that runs, or the service, answers (answer.rs).
    #[serde(default)]
    answers: bool,
    #[serde(default)]
    params: BTreeMap<String, Param>,
    /// Parameters that are always the same.
    #[serde(default)]
    fixed: Params,
    /// Whether a test guest may run it (it touches nothing real).
    #[serde(default = "yes")]
    pub guest: bool,
}

/// What a parameter is: only a text for an optional whole number.
#[derive(Deserialize, Debug)]
#[serde(untagged, deny_unknown_fields)]
enum Param {
    Number(String),
    Full {
        about: String,
        #[serde(rename = "type")]
        kind: ParamKind,
        #[serde(default)]
        required: bool,
    },
}

/// `texts`: a list of texts, `json`: anything (the app checks it).
#[derive(Deserialize, Debug, Clone, Copy, PartialEq)]
#[serde(rename_all = "snake_case")]
enum ParamKind {
    Number,
    Text,
    Flag,
    Texts,
    Json,
}

impl Param {
    fn parts(&self) -> (&str, ParamKind, bool) {
        match self {
            Param::Number(about) => (about, ParamKind::Number, false),
            Param::Full { about, kind, required } => (about, *kind, *required),
        }
    }
}

impl ParamKind {
    fn fits(self, v: &Json) -> bool {
        match self {
            ParamKind::Number => v.is_i64(),
            ParamKind::Text => v.is_string(),
            ParamKind::Flag => v.is_boolean(),
            ParamKind::Texts => v.as_array().is_some_and(|a| a.iter().all(Json::is_string)),
            ParamKind::Json => true,
        }
    }

    fn schema(self) -> Json {
        match self {
            ParamKind::Number => json!({ "type": "integer" }),
            ParamKind::Text => json!({ "type": "string" }),
            ParamKind::Flag => json!({ "type": "boolean" }),
            ParamKind::Texts => json!({ "type": "array", "items": { "type": "string" } }),
            ParamKind::Json => json!({}),
        }
    }
}

/// `[app.ID] key` in luneo.toml, or with `action` a button.
#[derive(Deserialize, Debug)]
#[serde(deny_unknown_fields)]
pub struct Setting {
    pub key: String,
    pub label: String,
    pub about: String,
    /// On/off, a whole number or a text.
    #[serde(default)]
    pub default: Json,
    /// One of the app's actions: the row runs it instead of holding a value.
    #[serde(default)]
    pub action: Option<String>,
    /// Values Setup steps through, with their names (numbers or texts).
    #[serde(default)]
    pub choices: Vec<(Json, String)>,
}

#[derive(Deserialize, Debug)]
#[serde(deny_unknown_fields)]
struct AppTimer {
    /// One of the app's `run` actions.
    action: String,
    /// The setting with the minutes between two runs (0: never).
    minutes: String,
}

fn acts() -> Class {
    Class::Acts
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
    pub fn has_service(&self) -> bool {
        self.service.is_some()
    }

    fn dir(&self) -> std::path::PathBuf {
        shared::dir(self.data.as_deref().unwrap_or(&self.id))
    }

    /// What `run` actions run.
    fn program(&self) -> Option<&str> {
        self.service.as_deref().or(self.window.as_deref())
    }

    fn check(&self) -> Result<(), String> {
        let word = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
        if self.api != shared::API {
            return Err(format!("api {} (this luneo speaks {})", self.api, shared::API));
        }
        if !word(&self.id) {
            return Err(format!("id {:?}", self.id));
        }
        // Only luneo's own programs, never a path.
        if self.data.as_ref().is_some_and(|d| !word(d)) {
            return Err(format!("data {:?}: one word", self.data));
        }
        for p in self.window.iter().chain(&self.service).chain(&self.programs) {
            if !p.strip_prefix("luneo-").is_some_and(word) {
                return Err(format!("program {p:?}"));
            }
        }
        for a in &self.actions {
            let kinds = a.window as u8 + a.send.is_some() as u8 + a.run.is_some() as u8;
            if !word(&a.name) || kinds != 1 || (a.window && self.window.is_none()) || (a.send.is_some() && self.service.is_none()) || (a.run.is_some() && self.program().is_none()) || (a.answers && a.window) || !a.params.keys().all(|k| word(k)) {
                return Err(format!("action {:?}", a.name));
            }
        }
        if let Some(f) = &self.find {
            let fits = |a: &&Action| a.name == f.action && a.params.get(&f.param).is_some_and(|p| p.parts().1 == ParamKind::Text);
            if !self.actions.iter().any(|a| fits(&a)) || f.words.is_empty() {
                return Err(format!("find: {:?} {:?}", f.action, f.param));
            }
        }
        for s in &self.settings {
            let kind = match &s.action {
                Some(a) => self.actions.iter().any(|x| x.name == *a) && s.default.is_null(),
                None => s.default.is_boolean() || s.default.is_i64() || s.default.is_string(),
            };
            let same = |c: &(Json, String)| std::mem::discriminant(&c.0) == std::mem::discriminant(&s.default);
            if !word(&s.key) || s.key == "on" || !kind || !s.choices.iter().all(same) {
                return Err(format!("setting {:?}", s.key));
            }
        }
        if let Some(a) = self.agents.iter().find(|a| !word(&a.command) || a.label.is_empty()) {
            return Err(format!("agent {:?}", a.command));
        }
        for b in &self.binds {
            let own = |v: &toml::Value| v.as_str().and_then(|c| c.strip_prefix(&format!("run {}.", self.id))).is_some();
            // Setup → Keys and the key list leave out what doesn't say what it does.
            if b.get("desc").and_then(toml::Value::as_str).is_none_or(str::is_empty) {
                return Err(format!("bind {:?}: desc", b.get("keys")));
            }
            if !b.get("luneo").is_some_and(own) || b.contains_key("exec") || b.contains_key("dsp") {
                return Err(format!("bind {:?}: only `luneo = \"run {}.…\"`", b.get("keys"), self.id));
            }
        }
        if self.used_by.as_deref().is_some_and(|s| s != "beam") {
            return Err("used_by: only \"beam\"".into());
        }
        if let Some(i) = &self.inside {
            i.check()?;
        }
        if self.child && (!self.always || self.actions.iter().any(|a| a.answers || a.run.is_some())) {
            return Err("child: a service with `always`, whose actions don't answer".into());
        }
        if self.always && self.service.is_none() {
            return Err("always without a service".into());
        }
        for t in &self.timers {
            let runs = self.actions.iter().any(|a| a.name == t.action && a.run.is_some() && !a.answers);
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
                Some(s) if s.action.is_some() => false,
                Some(s) if s.default.is_boolean() => v.is_bool(),
                Some(s) if s.default.is_string() => v.is_str(),
                Some(s) => v.as_integer().is_some_and(|n| n >= 0 || s.default.as_i64().is_some_and(|d| d < 0)),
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
static ON: RwLock<Option<Vec<&'static str>>> = RwLock::new(None);

/// Whether the config was read already.
pub fn known() -> bool {
    ON.read().is_ok_and(|l| l.is_some())
}

pub fn is_on(id: &str) -> bool {
    ON.read().is_ok_and(|l| l.as_ref().is_some_and(|l| l.contains(&id)))
}

/// The apps that are on.
pub fn on() -> impl Iterator<Item = &'static Manifest> {
    all().iter().filter(|m| is_on(&m.id))
}

/// `[app.ID] on`; without it an app is on where it was in use already. luneo-wm goes by the same rule for `[[beam]]`
/// (luneo_wmconf::beam_off).
fn wanted(cfg: &crate::config::Config, m: &Manifest) -> bool {
    match cfg.app.get(&m.id).and_then(|t| t.get("on")).and_then(toml::Value::as_bool) {
        Some(on) => on,
        None if m.used_by.is_some() => !cfg.beam.is_empty(),
        None => !m.explicit && m.dir().is_dir(),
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
        Some(toml::Value::String(t)) => json!(t),
        _ => s.default.clone(),
    }
}

fn setting(app: &App, m: &Manifest, key: &str) -> Option<Json> {
    m.settings.iter().find(|s| s.key == key).map(|s| value(&app.core.config, m, s))
}

/// Whether an app is on and its switch `key` too.
pub fn flag(app: &App, id: &str, key: &str) -> bool {
    on().find(|m| m.id == id).and_then(|m| setting(app, m, key)) == Some(json!(true))
}

/// The switch `key` of app `id`, as set or by default, also while the app is off.
pub fn switch(app: &App, id: &str, key: &str) -> bool {
    all().iter().find(|m| m.id == id).and_then(|m| setting(app, m, key)) == Some(json!(true))
}

/// Whether luneod's action `name` belongs to `m`, as one of its rows in Setup names it.
pub fn owns(m: &Manifest, name: &str) -> bool {
    m.inside.as_ref().is_some_and(|i| i.action(name))
}

/// The whole number `key` of app `id`, as set or by default.
pub fn number(app: &App, id: &str, key: &str) -> Option<u64> {
    all().iter().find(|m| m.id == id).and_then(|m| setting(app, m, key))?.as_u64()
}

/// The text `key` of app `id`, as set or by default.
pub fn text(app: &App, id: &str, key: &str) -> Option<String> {
    all().iter().find(|m| m.id == id).and_then(|m| setting(app, m, key))?.as_str().map(str::to_string)
}

pub fn settings_of(app: &App, id: &str) -> Json {
    all().iter().find(|m| m.id == id).map_or(Json::Null, |m| settings(&app.core.config, m))
}

/// All settings of an app with their values, as its programs get them.
fn settings(cfg: &crate::config::Config, m: &Manifest) -> Json {
    m.settings.iter().filter(|s| s.action.is_none()).map(|s| (s.key.clone(), value(cfg, m, s))).collect::<serde_json::Map<_, _>>().into()
}

/// Whether config key `key` lies in, or contains, the settings of an app about people.
pub fn private_key(key: &str) -> bool {
    let keys: Vec<String> = all().iter().filter(|m| m.private).map(|m| format!("app.{}", m.id)).collect();
    crate::config::key_touches(key, &keys.iter().map(String::as_str).collect::<Vec<_>>())
}

/// The default key binds of the apps that are on.
pub fn binds() -> impl Iterator<Item = &'static toml::Table> {
    on().flat_map(|m| &m.binds)
}

/// The app with a window of its own that shows what `panel.show` calls `mode`, on or off.
pub fn by_mode(mode: &str) -> Option<&'static Manifest> {
    all().iter().filter(|m| m.window.is_some()).find(|m| m.id == mode || m.mode.as_deref() == Some(mode))
}

/// The app whose window has this app_id.
pub fn by_window(app_id: &str) -> Option<&'static Manifest> {
    all().iter().find(|m| m.window.as_deref() == Some(app_id))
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
    /// A line on how it is, for Setup ("connected", "not linked").
    pub status: String,
    /// The status needs the user.
    pub warn: bool,
    /// Rows below it in Setup → Features.
    pub rows: Vec<Line>,
}

/// A row in Setup → Features: something the app found or holds (a paired device).
#[derive(Deserialize, Default, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct Line {
    pub label: String,
    pub about: String,
    pub value: String,
    /// One of the app's actions, on Enter; with `confirm` only after a yes in the approval popup.
    pub action: String,
    pub params: serde_json::Map<String, Json>,
    pub confirm: Option<Confirm>,
}

/// What luneo asks before a row's action runs.
#[derive(Deserialize, Default, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct Confirm {
    pub question: String,
    /// What it means, in a sentence.
    pub effect: String,
    /// The verb on the button ("forget").
    pub yes: String,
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

thread_local! {
    /// What apps handed over instead of writing `publish.json` (`app.publish`).
    static PUSHED: RefCell<HashMap<&'static str, Published>> = RefCell::new(HashMap::new());
}

fn push(app: &mut App, m: &'static Manifest, v: Published) {
    PUSHED.with(|p| p.borrow_mut().insert(&m.id, v));
    if crate::panel::is_open(app) {
        crate::panel::refresh_soon(app);
    }
    // Setup → Features shows the status.
    crate::pages::refresh_all(app);
}

/// A line of a `child` service: `publish` or `toast`.
pub fn said(app: &mut App, id: &str, v: &Json) {
    let Some(m) = on().find(|m| m.id == id) else { return };
    let e = match v["event"].as_str() {
        Some("publish") => serde_json::from_value(v["publish"].clone()).map(|p| push(app, m, p)),
        _ => serde_json::from_value(v["toast"].clone()).map(|t| toast(app, m, t)),
    };
    if let Err(e) = e {
        eprintln!("luneod: {id}: {e}");
    }
}

/// For introspect and the system check: how each app that is on is doing.
pub fn state() -> Json {
    let one = |m: &'static Manifest| {
        let p = published(m);
        (m.id.clone(), json!({ "name": m.name, "status": p.status, "warn": p.warn, "entries": p.entries.len() }))
    };
    on().map(one).collect::<serde_json::Map<_, _>>().into()
}

/// What app `m` published last (read again only when the file changed).
pub fn published(m: &'static Manifest) -> Published {
    type Seen = HashMap<&'static str, (Option<SystemTime>, Published)>;
    thread_local! {
        static SEEN: RefCell<Seen> = RefCell::new(Seen::new());
    }
    if let Some(p) = PUSHED.with(|p| p.borrow().get(&*m.id).cloned()) {
        return p;
    }
    let p = m.dir().join("publish.json");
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

/// The apps that are on and search for what follows `word`.
pub fn finders(word: &str) -> impl Iterator<Item = (&'static Manifest, &'static Finder)> {
    on().filter_map(move |m| m.find.as_ref().filter(|f| f.words.iter().any(|w| w == word)).map(|f| (m, f)))
}

/// Whether an app plays something.
pub fn playing() -> bool {
    on().any(|m| published(m).playing.is_some())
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
    let mut props = serde_json::Map::new();
    let mut needed = Vec::new();
    for (k, p) in &a.params {
        let (about, kind, required) = p.parts();
        let mut s = kind.schema();
        s["description"] = json!(about);
        if required {
            needed.push(k);
        } else if s["type"].is_string() {
            s["type"] = json!([s["type"], "null"]);
        }
        props.insert(k.clone(), s);
    }
    let mut v = json!({ "type": "object", "properties": props, "additionalProperties": false });
    if !needed.is_empty() {
        v["required"] = json!(needed);
    }
    v
}

type Params = serde_json::Map<String, Json>;

/// Runs an app's action; the text says what it does.
pub fn run(app: &mut App, m: &'static Manifest, a: &'static Action, params: Json, dry: bool) -> Result<String, Error> {
    if !is_on(&m.id) {
        return Err(Error::new(code::UNAVAILABLE, format!("{} is switched off (Setup → Features)", m.name)));
    }
    let bad = |e: String| Error::new(code::INVALID_PARAMS, e);
    let mut params: Params = match params {
        Json::Object(o) => o,
        Json::Null => Default::default(),
        _ => return Err(bad("expected an object".into())),
    };
    params.retain(|_, v| !v.is_null());
    for (k, v) in &params {
        match a.params.get(k).map(|p| p.parts().1) {
            None => return Err(bad(format!("unknown field `{k}`"))),
            Some(kind) if !kind.fits(v) => return Err(bad(format!("{k}: expected {kind:?}").to_lowercase())),
            Some(_) => {}
        }
    }
    if let Some((k, _)) = a.params.iter().find(|(k, p)| p.parts().2 && !params.contains_key(*k)) {
        return Err(bad(format!("missing field `{k}`")));
    }
    params.extend(a.fixed.clone());
    if a.window {
        if !dry {
            open(app, m, &params);
        }
        return Ok(format!("{} opened", m.name));
    }
    if a.answers {
        let one = |(k, v): (&String, &Json)| format!(" {k}={}", v.as_str().map_or_else(|| v.to_string(), String::from));
        let what: String = params.iter().filter(|(k, _)| *k != "was").map(one).collect();
        if !dry {
            answer::start(app, m, a, params)?;
        }
        return Ok(format!("{}: {}{what}", m.name, a.name));
    }
    if let Some(cmd) = &a.send {
        if !dry {
            tell(app, m, command(cmd, &params));
        }
        return Ok(format!("{}: {}", m.name, a.name));
    }
    let runs = dry || run_once(app, m, a);
    Ok(format!("{}: {}", m.name, if runs { a.name.as_str() } else { "nothing to do, or it runs already" }))
}

fn command(cmd: &str, params: &Params) -> Json {
    let mut v = json!({ "cmd": cmd });
    for (k, n) in params {
        v[k] = n.clone();
    }
    v
}

/// Shows an app's window (`panel.show` with its mode, a hot corner); `toggle` closes one with the keyboard.
/// Says whether it is open then.
pub fn show(app: &mut App, m: &'static Manifest, toggle: bool, dry: bool) -> Result<bool, Error> {
    if !is_on(&m.id) {
        return Err(Error::new(code::UNAVAILABLE, format!("{} is switched off (Setup → Features)", m.name)));
    }
    let Some(window) = m.window.as_deref() else { return Err(Error::new(code::UNAVAILABLE, format!("{} has no window", m.name))) };
    let st = &app.core.wm;
    let front = st.windows.iter().find(|w| w.app_id == window && w.id == st.focus.0).map(|w| w.id).filter(|_| toggle);
    match front {
        _ if dry => {}
        Some(id) => {
            if let Some(wm) = &app.core.wm.wm {
                wm.close_window(id);
            }
        }
        None => open(app, m, &Params::new()),
    }
    Ok(front.is_none())
}

/// Shows the window: the open one, else a new one.
fn open(app: &mut App, m: &'static Manifest, params: &Params) {
    let Some(window) = m.window.as_deref() else { return };
    if crate::search::is_open(app) {
        crate::panel::close(app);
    }
    // A window that is there hears it through the service; a new one gets numbers as arguments. Texts (a chat's id)
    // never go into a command line: the service keeps them for the window that comes.
    let there = crate::wmc::recent_window(&app.core.wm, |a| a == window).is_some();
    if !params.is_empty() && m.service.is_some() && (there || !params.values().all(Json::is_i64)) {
        tell(app, m, command("show", params));
    }
    let args: Vec<String> = params.iter().filter(|(_, v)| v.is_i64()).map(|(k, n)| format!("--{k} {n}")).collect();
    // A window without a service hears it from its own program, started once more.
    if there && !args.is_empty() && m.service.is_none() {
        let mut argv = vec![shared::program(window).to_string_lossy().into_owned()];
        argv.extend(params.iter().filter(|(_, v)| v.is_i64()).flat_map(|(k, n)| [format!("--{k}"), n.to_string()]));
        if let Err(e) = crate::spawn::spawn(app, &argv, None) {
            eprintln!("luneod: {}: {e}", m.id);
        }
    }
    crate::wmc::open_own(app, window, &args.join(" "));
}

/// Something the user asked an app for failed.
fn complain(app: &mut App, m: &'static Manifest, e: &str) {
    eprintln!("luneod: {}: {e}", m.id);
    crate::notify::notify(app, crate::notify::Request { app: m.name.clone(), summary: m.name.clone(), body: crate::notify::markup::escape(e), ..Default::default() });
}

/// One command for the service and its answer; blocks. Starts the service when it isn't there.
fn ask_service(m: &'static Manifest, v: &Json, wait: Duration) -> Result<Json, String> {
    let service = m.service.as_deref().ok_or("no service")?;
    let sock = shared::socket(service)?;
    let mut s = UnixStream::connect(&sock);
    if s.is_err() {
        shared::start(service, m.always)?;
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
    s.set_read_timeout(Some(wait)).map_err(e)?;
    writeln!(s, "{v}").map_err(e)?;
    // Until the answer: the service shouldn't think nobody is there.
    for l in BufReader::new(s).lines() {
        let r: Json = serde_json::from_str(&l.map_err(e)?).unwrap_or_default();
        if r["ev"] == "reply" {
            return if r["ok"] == true { Ok(r) } else { Err(r["error"].as_str().unwrap_or("no answer").into()) };
        }
    }
    Err("no answer".into())
}

/// Sends the service a command, starting it when it isn't there. Off the loop; an error is shown.
fn tell(app: &mut App, m: &'static Manifest, v: Json) {
    if m.service.is_none() {
        return;
    }
    if m.child {
        return crate::stream::send(app, v);
    }
    let (tx, rx) = calloop::channel::channel::<String>();
    let src = app.handle().insert_source(rx, move |ev, _, app: &mut App| {
        if let calloop::channel::Event::Msg(e) = ev {
            complain(app, m, &e);
        }
    });
    if src.is_err() {
        return;
    }
    let _ = std::thread::Builder::new().name("app-tell".into()).spawn(move || {
        if let Err(e) = ask_service(m, &v, Duration::from_secs(8)) {
            let _ = tx.send(e);
        }
    });
}

/// Runs the service's program once and shows the toasts it prints. False: nothing to do, or it runs already.
fn run_once(app: &mut App, m: &'static Manifest, a: &'static Action) -> bool {
    let (Some(service), Some(args)) = (m.program(), &a.run) else { return false };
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
    app.core.optional.running.insert(&*m.id);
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

/// After a change of the config: what was switched off ends, what was switched on starts, and changed settings
/// reach the running service.
pub fn sync(app: &mut App) {
    let now: Vec<&'static str> = all().iter().filter(|m| wanted(&app.core.config, m)).map(|m| &*m.id).collect();
    // Not at luneod's start: everything starts by itself then.
    let up = known();
    let before = match ON.write() {
        Ok(mut l) => l.replace(now.clone()).unwrap_or_default(),
        Err(_) => return,
    };
    for m in all().iter().filter(|m| before.contains(&&*m.id) && !now.contains(&&*m.id)) {
        inside::switched(app, m, false);
        let windows: Vec<u32> = app.core.wm.windows.iter().filter(|w| m.window.as_deref() == Some(&*w.app_id)).map(|w| w.id).collect();
        if let Some(wm) = &app.core.wm.wm {
            windows.iter().for_each(|w| wm.close_window(*w));
        }
        if m.child {
            PUSHED.with(|p| p.borrow_mut().remove(&*m.id));
        } else if m.service.is_some() {
            // A window on its way out may have started it once more.
            let end = move || {
                let all = || m.service.iter().chain(&m.programs).for_each(|p| shared::stop(p));
                // The window goes first: it would start its service again.
                std::thread::sleep(Duration::from_millis(500));
                if is_on(&m.id) {
                    return;
                }
                all();
                std::thread::sleep(Duration::from_secs(4));
                if !is_on(&m.id) {
                    all();
                }
            };
            let _ = std::thread::Builder::new().name("app-stop".into()).spawn(end);
            PUSHED.with(|p| p.borrow_mut().remove(&*m.id));
        }
    }
    for m in on() {
        if up && !before.contains(&&*m.id) {
            inside::switched(app, m, true);
        }
        let Some(service) = m.service.as_ref().filter(|_| !m.child) else { continue };
        let set = settings(&app.core.config, m);
        let old = app.core.optional.settings.insert(&*m.id, set.clone());
        let fresh = !before.contains(&&*m.id);
        if fresh && m.always {
            let up = move || {
                if let Err(e) = shared::start(service, true) {
                    eprintln!("luneod: {service}: {e}");
                }
            };
            let _ = std::thread::Builder::new().name("app-start".into()).spawn(up);
        } else if !fresh && old.is_some_and(|o| o != set) {
            // Only one that runs; another reads them when it starts.
            let send = move || {
                if let Ok(mut s) = shared::socket(service).and_then(|p| UnixStream::connect(p).map_err(|e| e.to_string())) {
                    let _ = writeln!(s, "{}", json!({ "cmd": "settings", "settings": set }));
                }
            };
            let _ = std::thread::Builder::new().name("app-settings".into()).spawn(send);
        }
    }
    crate::guide::sync(app);
    crate::appinfo::notes::sync(app);
    crate::dictate::sync(app);
    crate::agents::sync(app);
    crate::ai::remember::publish(app);
    crate::pip::test_sync(app);
    crate::stream::sync(app);
    crate::ai::sync(app);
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
            assert!(!crate::actions::all().any(|a| a.name == d.0.name), "{} exists twice", d.0.name);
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
    fn an_app_may_have_no_window() {
        let m = |more: &str| {
            let t = format!("api = 1\nid = \"x\"\nname = \"X\"\nabout = \"\"\nglyph = \"x\"\n{more}");
            toml::from_str::<Manifest>(&t).unwrap().check()
        };
        assert!(m("").is_ok() && m("used_by = \"beam\"").is_ok() && m("used_by = \"other\"").is_err());
        assert!(m("[[action]]\nname = \"open\"\nsummary = \"\"\nwindow = true").is_err());
    }

    #[test]
    fn a_window_program_can_answer() {
        let m = |action: &str| {
            let t = format!("api = 1\nid = \"x\"\nname = \"X\"\nabout = \"\"\nglyph = \"x\"\nwindow = \"luneo-x\"\n[[action]]\nname = \"a\"\nsummary = \"\"\n{action}");
            toml::from_str::<Manifest>(&t).unwrap().check()
        };
        assert!(m("run = [\"--do\"]\nanswers = true").is_ok());
        assert!(m("window = true\nanswers = true").is_err());
        assert!(m("send = \"x\"").is_err(), "no service");
        assert!(m("window = true\n[find]\nwords = [\"x\"]\nlabel = \"\"\naction = \"a\"\nparam = \"q\"").is_err(), "no such parameter");
        assert!(answers("music.search") && action("music.play").is_some_and(|d| !d.2.guest), "a guest never plays on the real speakers");
        assert!(answers("printers.set") && !answers("printers.open") && !answers("podcasts.check"));
    }

    #[test]
    fn beam_is_on_with_a_receiver() {
        let on = |t: &str| wanted(&crate::config::Config::parse(t).unwrap(), all().iter().find(|m| m.id == "beam").unwrap());
        let tv = "[[beam]]\nname = \"tv\"\naddress = \"x\"\nmode = \"576i50\"\n";
        assert!(on(tv) && !on("") && on("[app.beam]\non = true"));
        assert!(!on(&format!("[app.beam]\non = false\n{tv}")));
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
