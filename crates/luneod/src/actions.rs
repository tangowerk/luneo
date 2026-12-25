//! Action registry: every user-visible change goes through here (CLI, keybinds, later search,
//! AI and MCP). Each action declares its class; reversible ones return their inverse, which the
//! journal keeps for `undo`; irreversible ones need `confirm`. Every action supports `dry_run`.

use luneo_proto::{ActionInfo, Call, Class, Error, RunResult, code};
use schemars::JsonSchema;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value as Json, json};

use crate::app::App;
use crate::audio::{Level, Target};
use crate::osd::{OsdKind, OsdState};
use crate::{config, daemon, ipc, items, search, spawn, status, ui};

mod agents;
mod ai;
mod apps;
mod audio;
mod bluetooth;
mod capture;
mod settings;
mod dictate;
mod display;
mod media;
mod network;
mod notify;
mod panel;
mod pip;
mod stage;
mod system;
mod window;
pub use stage::stands;

pub struct Outcome {
    /// Human-readable effect, e.g. "volume 40 → 45".
    pub effect: String,
    /// None: nothing changed (or nothing to undo).
    pub inverse: Option<Call>,
    /// Coalescing key for the journal (default: the action name).
    pub key: Option<String>,
    pub state: Json,
}

type RunFn = fn(&mut App, Json, bool) -> Result<Outcome, Error>;

pub struct Def {
    pub name: &'static str,
    pub class: Class,
    pub summary: &'static str,
    schema: fn() -> Json,
    run: RunFn,
    /// Whether a guest luneod (`LUNEO_GUEST=1`, scripts/wm-guest.sh) may run it: it acts on the guest's own compositor,
    /// config, state, session bus and agents only. Everything else would reach the real system (audio, Bluetooth,
    /// network, drives, media, power and session, lock, brightness, default apps, agent sessions …) and is refused in
    /// a guest before it runs, from every caller, unless a guest test fake stands in ([`guest_fake`]). Not a sandbox:
    /// programs a guest starts run as the user without confinement; only commands naming pkexec/sudo/doas/su or a
    /// systemctl/loginctl power verb are refused (spawn::guest_line_gate).
    guest: bool,
}

impl Def {
    /// An action of a feature: crate::optional knows its parameters and runs it.
    pub(crate) fn of_app(name: &'static str, class: Class, summary: &'static str) -> Def {
        let run: RunFn = |_, _, _| Err(failed("runs through crate::optional"));
        Def { name, class, summary, schema: || Json::Null, run, guest: false }
    }

    fn exec(&self, app: &mut App, params: Json, dry: bool) -> Result<Outcome, Error> {
        match crate::optional::action(self.name) {
            Some((_, m, a)) => crate::optional::run(app, m, a, params, dry).map(|effect| Outcome { effect, inverse: None, key: None, state: Json::Null }),
            None => (self.run)(app, params, dry),
        }
    }
}

fn schema<T: JsonSchema>() -> Json {
    let mut s = serde_json::to_value(schemars::schema_for!(T)).unwrap_or(Json::Null);
    if let Some(o) = s.as_object_mut() {
        o.remove("$schema");
        o.remove("title");
    }
    s
}

fn params<T: DeserializeOwned>(v: Json) -> Result<T, Error> {
    let v = if v.is_null() { json!({}) } else { v };
    serde_json::from_value(v).map_err(|e| Error::new(code::INVALID_PARAMS, e.to_string()))
}

fn failed(e: impl Into<String>) -> Error {
    Error::new(code::FAILED, e)
}

fn call(name: &str, params: Json) -> Call {
    Call { name: name.into(), params }
}

/// Every action of luneo itself, by area (actions/AREA.rs).
const AREAS: &[&[Def]] = &[
    agents::ACTIONS,
    ai::ACTIONS,
    apps::ACTIONS,
    audio::ACTIONS,
    bluetooth::ACTIONS,
    capture::ACTIONS,
    settings::ACTIONS,
    dictate::ACTIONS,
    display::ACTIONS,
    media::ACTIONS,
    network::ACTIONS,
    notify::ACTIONS,
    panel::ACTIONS,
    system::ACTIONS,
    window::ACTIONS,
];

pub fn all() -> impl Iterator<Item = &'static Def> {
    AREAS.iter().flat_map(|a| a.iter())
}

pub fn find(name: &str) -> Option<&'static Def> {
    let name = luneo_proto::names::current(name);
    all().find(|d| d.name == name).or_else(|| crate::optional::action(name).map(|a| &a.0))
}

/// Every action, those of the features only while the app is on.
pub fn list() -> Vec<ActionInfo> {
    let apps = crate::optional::defs().iter().filter(|(_, m, _)| crate::optional::is_on(&m.id));
    let apps = apps.map(|(d, _, a)| ActionInfo { name: d.name.into(), class: d.class, summary: d.summary.into(), params: crate::optional::schema(a) });
    all()
        .filter(|d| !crate::optional::gone_action(d.name))
        .map(|d| ActionInfo { name: d.name.into(), class: d.class, summary: d.summary.into(), params: (d.schema)() })
        .chain(apps)
        .collect()
}

/// Whether a guest refuses action `name`: not guest-safe, no guest fake stands in for the real
/// system ([`guest_fake`]) and not let through by LUNEO_GUEST_ALLOW.
pub fn guest_refuses(name: &str) -> bool {
    let safe = all().any(|d| d.name == name && d.guest) || crate::optional::action(name).is_some_and(|(_, _, a)| a.guest);
    crate::guest() && !safe && !guest_fake(name) && !crate::guest_allowed(name)
}

/// Refused actions a guest may run while its test fake replaces the real thing.
fn guest_fake(name: &str) -> bool {
    let set = |v: &str| std::env::var_os(v).is_some_and(|v| !v.is_empty());
    match name {
        // A debug luneo-lock on the guest's display (W6/W7 lock tests).
        "system.lock" => set("LUNEO_LOCK_BIN"),
        // The fake sleep (LUNEO_GUEST_SLEEP): idle ends in sleepask's fake, never logind.
        "system.stay_awake" => crate::sleepask::is_fake(),
        // The WAV file stands in for the microphone (dictate::capture refuses the real one anyway).
        n if n.starts_with("dictation.") => set("LUNEO_DICTATE_FILE"),
        // A guest sees only its own Claude Code sessions (agents::dir reads its CLAUDE_CONFIG_DIR).
        "session.jump" | "session.mirror" => true,
        _ => false,
    }
}

fn guest_refusal(name: &str) -> Error {
    Error::new(code::UNAVAILABLE, format!("not on a guest desktop: {name} would reach the real system, not the guest"))
}

/// Runs an action. `journal`: record reversible changes (false while undoing).
pub fn run(app: &mut App, c: Call, dry_run: bool, confirm: bool, journal: bool) -> Result<RunResult, Error> {
    let c = Call::named(&c.name, c.params);
    let def = find(&c.name).ok_or_else(|| Error::new(code::UNKNOWN_ACTION, format!("unknown action {:?}", c.name)))?;
    if let Some(m) = crate::optional::gone_call(def.name, &c.params) {
        return Err(Error::new(code::UNAVAILABLE, format!("{} is switched off (Setup → Features)", m.name)));
    }
    if guest_refuses(def.name) {
        eprintln!("luneod: guest: refused {}", def.name);
        return Err(guest_refusal(def.name));
    }
    if def.class == Class::Irreversible && !dry_run && !confirm {
        let o = def.exec(app, c.params.clone(), true)?;
        return Err(Error::new(
            code::NEEDS_CONFIRMATION,
            format!("{} cannot be undone: {}. Repeat with confirm: true (CLI: --yes).", def.name, o.effect),
        ));
    }
    let o = def.exec(app, c.params.clone(), dry_run)?;
    let inverse = if def.class == Class::Reversible { o.inverse } else { None };
    if !dry_run {
        if journal && let Some(inv) = &inverse {
            let key = o.key.unwrap_or_else(|| def.name.to_string());
            app.core.journal.record(c.clone(), inv.clone(), key);
        }
        if def.class != Class::ReadOnly {
            ipc::broadcast(app, "action", json!({ "action": c, "effect": o.effect, "undo": !journal }));
        }
    }
    Ok(RunResult { action: c, dry_run, effect: o.effect, inverse, state: o.state })
}

thread_local! {
    /// True while `undo` runs a journal entry's inverse: only then are restore slots honoured.
    static UNDOING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(crate) fn undoing() -> bool {
    UNDOING.with(|u| u.get())
}

thread_local! {
    /// True while an action runs for an agent (MCP): focus changes are then the agent's, not the
    /// person's (luneo-wm focus_window_quiet).
    static AGENT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Runs `f` (an action call) for an agent, also when it unwinds.
pub fn by_agent<T>(f: impl FnOnce() -> T) -> T {
    struct Reset(bool);
    impl Drop for Reset {
        fn drop(&mut self) {
            AGENT.with(|u| u.set(self.0));
        }
    }
    let _reset = Reset(AGENT.with(|u| u.replace(true)));
    f()
}

/// Whether the action running now runs for an agent ([`by_agent`]).
pub fn for_agent() -> bool {
    AGENT.with(|u| u.get())
}

/// Runs `f` as an undo (slots honoured), also when it unwinds.
fn as_undo<T>(f: impl FnOnce() -> T) -> T {
    struct Reset(bool);
    impl Drop for Reset {
        fn drop(&mut self) {
            UNDOING.with(|u| u.set(self.0));
        }
    }
    let _reset = Reset(UNDOING.with(|u| u.replace(true)));
    f()
}

/// Runs the inverse of the newest journal entry and removes the entry. Entries of one group
/// (an AI request) are undone together, newest first; the result is the last inverse run with
/// all effects joined.
pub fn undo(app: &mut App, dry_run: bool) -> Result<RunResult, Error> {
    let n = app.core.journal.last_group_len();
    if n == 0 {
        return Err(Error::new(code::NOTHING_TO_UNDO, "nothing to undo"));
    }
    let entries: Vec<_> = app.core.journal.recent(n).iter().rev().cloned().collect();
    let mut effects = Vec::new();
    let mut last = None;
    for e in entries {
        let r = match as_undo(|| run(app, e.inverse, dry_run, true, false)) {
            Ok(r) => r,
            // The step can't be undone (its device or window is gone): it leaves the history, or every
            // later undo would stop at it and the older steps could never be reached.
            Err(mut err) => {
                if !dry_run {
                    app.core.journal.pop();
                    err.message = format!("{} (that step can't be undone and was dropped; undo again for the one before)", err.message);
                }
                return Err(err);
            }
        };
        if !dry_run {
            app.core.journal.pop();
        }
        effects.push(r.effect.clone());
        last = Some(r);
    }
    let mut r = last.expect("n > 0");
    r.effect = effects.join("; ");
    Ok(r)
}

/// Undo for one origin (a client such as luneodeck): only when the newest step is its own, so
/// it never reverts something done at the desk.
pub fn undo_of(app: &mut App, origin: &str, dry_run: bool) -> Result<RunResult, Error> {
    let last = app.core.journal.last().ok_or_else(|| Error::new(code::NOTHING_TO_UNDO, "nothing to undo"))?;
    if last.origin.as_deref() != Some(origin) {
        let whose = last.origin.as_deref().map_or("the user's".to_string(), |o| format!("{o}'s"));
        return Err(Error::new(code::NOTHING_TO_UNDO, format!("nothing of {origin} to undo: the newest step ({}) is {whose}", last.action.name)));
    }
    let prev = app.core.journal.origin().map(String::from);
    app.core.journal.set_origin(Some(origin.to_string()));
    let r = undo(app, dry_run);
    app.core.journal.set_origin(prev);
    r
}

// ---------------------------------------------------------------------------------------------
// Params

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Empty {}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct PanelParams {
    /// Output name; default: the focused monitor.
    output: Option<String>,
    /// What opens: all (default: the panel with search, often used apps, recent files and notifications),
    /// menu (the System menu: power, switches, audio, displays), the pickers clipboard (history), emoji or folder (a
    /// window's folder: window) as a small popup over the focused app, or a luneo app (its own
    /// window in the app list): themes, keys (key binds), setup, bluetooth, audio (outputs,
    /// inputs, apps with volume), network (Wi-Fi, wired, VPN), music (YouTube search and player;
    /// the query searches), chats or agents (the coding-agent sessions with their test monitors).
    mode: Option<String>,
    /// Setup page to open (mode setup, panel.show only; default desktop), by topic: Look effects, wmlook
    /// (windows: corners, fades); Apps & views views (one app, dual view, gaps), desktop (panel, notifications, hot
    /// corners), pip (picture-in-picture, zoom), wmrules (window rules), apps (default apps); Input keyboard, keys,
    /// wminput (touchpad, mouse); monitors; games (game mode); Power idle, power, battery; ai; optional (Features);
    /// System time, session (programs, drives), privacy, autostart, env, fingerprint, updates, system (check). A query searches
    /// every setting (the rows of luneo's own pages too: Enter opens the page on that row).
    page: Option<String>,
    /// Text put into the search (panel.show only), e.g. `< make it darker` for the AI.
    query: Option<String>,
    /// Run the query right away like Enter (panel.show only; `< …` and `> …` only).
    submit: Option<bool>,
    /// With a `>` query: run it in the background (Ctrl+Enter) instead of a terminal.
    background: Option<bool>,
    /// Mode folder (panel.show only): the app (0x…) whose project folder to pick (default the
    /// focused one).
    window: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct NotifyDndParams {
    /// true/false; absent toggles.
    on: Option<bool>,
}

/// New percent from value / delta / step (exactly one).
fn level(cur: u8, value: Option<u8>, delta: Option<i32>, step: Option<i32>, step_size: u8) -> Result<u8, Error> {
    let new = match (value, delta, step) {
        (Some(v), None, None) => v as i32,
        (None, Some(d), None) => cur as i32 + d,
        (None, None, Some(s)) => {
            // Snap to the step grid, so 37 +5 → 40, not 42.
            let st = step_size.max(1) as i32;
            if s > 0 { (cur as i32 / st + s) * st } else { ((cur as i32 + st - 1) / st + s) * st }
        }
        _ => return Err(Error::new(code::INVALID_PARAMS, "give exactly one of value, delta, step")),
    };
    Ok(new.clamp(0, 100) as u8)
}

fn config_change(app: &mut App, key: &str, value: Option<&Json>, slot: Option<&Json>, dry: bool) -> Result<Outcome, Error> {
    // Templates carry shell commands (`reload`): only a hand edit of luneo.toml sets them.
    if key == "template" || key.starts_with("template.") {
        return Err(Error::new(code::INVALID_PARAMS, "template entries can only be edited in luneo.toml by hand"));
    }
    let path = app.core.config_path.clone().unwrap_or_else(config::path);
    let text = config::read(&path).map_err(failed)?;
    let config::Edited { text: new_text, old, slot: old_slot } =
        config::edit_slot(&text, key, value, slot).map_err(|e| Error::new(code::INVALID_PARAMS, e))?;
    let cfg = config::Config::parse(&new_text).map_err(|e| Error::new(code::INVALID_PARAMS, e))?;
    settings::known_keymap(app, &cfg)?;
    let changed = new_text != text;
    if !dry && changed {
        config::write(&path, &new_text).map_err(failed)?;
        daemon::apply_config(app, cfg, new_text);
    }
    let show = |v: Option<&Json>| v.map_or("default".to_string(), |v| v.to_string());
    // The slot puts the old entry back where it was, comments and spelling included.
    let inverse = changed.then(|| match &old {
        Some(v) => call("config.set", json!({ "key": key, "value": v, "slot": old_slot })),
        None => call("config.unset", json!({ "key": key })),
    });
    Ok(Outcome {
        effect: format!("{key}: {} → {}", show(old.as_ref()), show(value)),
        inverse,
        key: Some(format!("config:{key}")),
        state: json!({ "key": key, "value": value }),
    })
}

fn wm_id(app: &App, address: &str) -> Result<u32, Error> {
    let hex = address.strip_prefix("0x").unwrap_or(address);
    let id = u32::from_str_radix(hex, 16).map_err(|_| Error::new(code::INVALID_PARAMS, format!("invalid window address {address:?}")))?;
    if !app.core.wm.windows.iter().any(|w| w.id == id) {
        return Err(failed(format!("no window {address}")));
    }
    Ok(id)
}

/// A feature's app is a window of its own; `mode` with its id opens it (`toggle`: or closes it).
fn panel_app(app: &mut App, p: &PanelParams, toggle: bool, dry: bool) -> Option<Result<Outcome, Error>> {
    let m = crate::optional::by_mode(p.mode.as_deref()?)?;
    Some(crate::optional::show(app, m, toggle, dry).map(|open| {
        let effect = format!("{} {}", m.name, if open { "opened" } else { "closed" });
        Outcome { effect, inverse: None, key: None, state: json!({ "open": open }) }
    }))
}

fn panel_mode(p: &PanelParams) -> Result<search::Mode, Error> {
    match p.mode.as_deref() {
        None => Ok(search::Mode::All),
        Some(m) => search::Mode::parse(m).ok_or_else(|| Error::new(code::INVALID_PARAMS, format!("mode: expected all, themes, clipboard, emoji, menu, keys, setup, bluetooth, audio, network, music, agents, folder or an app of Setup → Features, got {m:?}"))),
    }
}

fn panel_show(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: PanelParams = params(p)?;
    if let Some(r) = panel_app(app, &p, false, dry) {
        return r;
    }
    let mode = panel_mode(&p)?;
    let submit = p.submit.unwrap_or(false);
    let query = p.query.clone().unwrap_or_default();
    // Submit runs an AI request (`<`) or a shell command (`>`; over MCP only with the agent
    // grant, checked in ai/mcp.rs). Enter on anything else (power entries, a waiting
    // confirmation) needs real keys (key_press, under the agent grant).
    let t = query.trim_start();
    let shell = t.strip_prefix('>').is_some_and(|c| !c.trim().is_empty());
    if submit && !shell && t.strip_prefix('<').is_none_or(|q| q.trim().is_empty()) {
        return Err(Error::new(code::INVALID_PARAMS, "submit works only for AI requests (\"< …\") and shell commands (\"> …\"); press Enter with keyboard:press for other entries"));
    }
    if submit && mode != search::Mode::All {
        return Err(Error::new(code::INVALID_PARAMS, "submit needs mode all"));
    }
    if p.page.is_some() && mode != search::Mode::Setup {
        return Err(Error::new(code::INVALID_PARAMS, "page needs mode setup"));
    }
    if p.window.is_some() && mode != search::Mode::Folder {
        return Err(Error::new(code::INVALID_PARAMS, "window needs mode folder"));
    }
    let dir_for = match &p.window {
        Some(w) => Some(search::DirFor::WinFolder(wm_id(app, w)?)),
        None => None,
    };
    let page = p.page.clone().unwrap_or_else(|| "desktop".into());
    if mode == search::Mode::Setup && !crate::setup::has_page(&page) {
        return Err(Error::new(code::INVALID_PARAMS, format!("page {page:?}: no such setup page")));
    }
    if !dry {
        // An agent always lands on a known page (the user's last one may be a page where keys
        // act, e.g. Delete removes a fingerprint).
        if mode == search::Mode::Setup {
            crate::setup::preselect(app, &page);
        }
        crate::corners::explicit_open(app);
        if mode == search::Mode::Folder {
            let t = dir_for.unwrap_or(search::DirFor::WinFolder(app.core.wm.focus.0));
            search::open_folders(app, p.output, t);
        } else {
            search::open_mode(app, p.output, mode);
        }
        // Setup: text left in the field would hide the page asked for (typing searches).
        let fill = |app: &mut App| {
            if p.query.is_some() || mode == search::Mode::Setup {
                search::set_query(app, &query);
            }
            // The search over all settings builds its rows as the text changes (typing does this in panel).
            if mode == search::Mode::Setup {
                crate::setup::query_changed(app);
                crate::panel::refresh(app);
            }
        };
        if crate::pages::is_page(mode) {
            crate::pages::with(app, mode, fill);
        } else {
            fill(app);
        }
        if submit && shell {
            search::submit_shell(app, p.background.unwrap_or(false)).map_err(failed)?;
        } else if submit {
            search::submit_ai(app).map_err(failed)?;
        }
    }
    let effect = match (submit, p.query.is_some()) {
        (true, _) if shell => {
            let how = if p.background.unwrap_or(false) { "in the background" } else { "in a terminal" };
            format!("ran {:?} {how}", t.trim_start_matches('>').trim())
        }
        (true, _) => format!("panel opened, asked the AI {:?}", query.trim_start().trim_start_matches('<').trim()),
        (false, true) => format!("panel opened with {query:?}"),
        _ => "panel opened".into(),
    };
    Ok(Outcome { effect, inverse: None, key: None, state: Json::Null })
}

/// A toast's monitor asked by an agent: it must exist.
fn toast_output(app: &mut App, output: Option<&str>, dry: bool) -> Result<(), Error> {
    let Some(o) = output.map(str::trim).filter(|o| !o.is_empty()) else { return Ok(()) };
    if !app.core.wm.workspaces.iter().any(|w| w.output == o) {
        return Err(Error::new(code::INVALID_PARAMS, format!("no monitor {o:?}")));
    }
    if !dry {
        app.ui.toast_to = Some(o.to_string());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::settings::*;
    use super::window::leaves_fullscreen;
    use super::*;

    /// An action that only answers is free of every question and event: a new one is added here on purpose.
    #[test]
    fn only_these_change_nothing() {
        let mut v: Vec<&str> = all().filter(|d| d.class == Class::ReadOnly).map(|d| d.name).collect();
        v.extend(crate::optional::defs().iter().filter(|(d, _, _)| d.class == Class::ReadOnly).map(|(d, _, _)| d.name));
        v.sort();
        let want = [
            "app.list", "bluetooth.discover", "keyboard.binds", "music.search", "network.scan", "notify.list", "panel.rows", "printers.list",
            "printers.options", "session.list", "system.latency",
        ];
        assert_eq!(v, want);
    }

    #[test]
    fn old_names_lead_to_an_action() {
        for (old, new) in luneo_proto::names::OLD {
            assert!(!all().any(|d| d.name == *old), "{old} is in use again");
            assert_eq!(find(old).map(|d| d.name), Some(*new), "{old}");
        }
    }

    #[test]
    fn names_are_unique() {
        let mut seen = std::collections::HashSet::new();
        assert!(all().all(|d| seen.insert(d.name)), "an action's name is there twice");
    }

    #[test]
    fn real_system_areas_are_never_guest_safe() {
        const AREAS: [&str; 8] =
            ["audio.", "bluetooth.", "network.", "drive.", "media.", "system.", "session.", "dictation."];
        const NAMES: [&str; 4] = ["agent.limits", "monitor.brightness", "keyboard.backlight", "app.default"];
        // session.list: a guest sees only its own sessions. session.view: a luneod only knows the views its own callers
        // asked for, in a state folder of its own. The others stay on the guest's own screen and in its own journal.
        const OWN: [&str; 6] = ["session.list", "session.view", "system.latency", "system.screensaver", "system.undo", "system.zoom"];
        for d in all().filter(|d| d.guest && !OWN.contains(&d.name)) {
            assert!(!AREAS.iter().any(|a| d.name.starts_with(a)) && !NAMES.contains(&d.name), "{} reaches the real system", d.name);
        }
    }

    #[test]
    fn window_set_leaves_fullscreen_only_for_a_change() {
        assert!(!leaves_fullscreen("fullscreen", None, false, false), "floating: true on a floating fullscreen window");
        assert!(!leaves_fullscreen("maximized", Some("maximized"), false, false));
        assert!(leaves_fullscreen("maximized", None, false, true), "floating toggled");
        assert!(leaves_fullscreen("fullscreen", None, true, false), "a geometry");
        assert!(leaves_fullscreen("fullscreen", Some("maximized"), false, false));
        assert!(!leaves_fullscreen("off", None, true, true));
    }

    #[test]
    fn item_add_effect_names_the_button() {
        let d = |t: Json| serde_json::from_value::<items::Target>(t).unwrap().describe();
        assert_eq!(d(json!({ "command": "echo hi" })).unwrap(), "runs the command `echo hi`");
        assert_eq!(d(json!({ "open": "/tmp/x" })).unwrap(), "opens \"/tmp/x\"");
        assert_eq!(d(json!({ "run": ["audio.volume", { "value": 10 }] })).unwrap(), "runs audio.volume {\"value\":10}");
        assert_eq!(d(json!({ "workspace": 2 })), None);
        let then = items::Target::Command("x".into());
        let fold = items::Target::Expand { details: String::new(), label: String::new(), then: Box::new(then) };
        assert_eq!(fold.describe().unwrap(), "folds out, then runs the command `x`");
    }

    #[test]
    fn restore_slots_are_undo_only() {
        // Tools never see them.
        for s in [schema::<ConfigSetParams>(), schema::<KeyboardLayoutParams>()] {
            let t = s.to_string();
            assert!(!t.contains("slot"), "{t}");
        }
        // Honoured only inside undo, also after a panic in it.
        assert!(!undoing());
        assert!(as_undo(undoing));
        assert!(std::panic::catch_unwind(|| as_undo(|| panic!("x"))).is_err());
        assert!(!undoing());
    }

    #[test]
    fn quoted_strings_are_unwrapped() {
        assert_eq!(unquote(json!("\"ember\"")), json!("ember"));
        assert_eq!(unquote(json!("'glass'")), json!("glass"));
        assert_eq!(unquote(json!("ember")), json!("ember"));
        assert_eq!(unquote(json!("\"")), json!("\""));
        assert_eq!(unquote(json!(42)), json!(42));
    }

    #[test]
    fn steps_snap_to_grid() {
        assert_eq!(level(37, None, None, Some(1), 5).unwrap(), 40);
        assert_eq!(level(37, None, None, Some(-1), 5).unwrap(), 35);
        assert_eq!(level(40, None, None, Some(-1), 5).unwrap(), 35);
        assert_eq!(level(98, None, None, Some(1), 5).unwrap(), 100);
        assert_eq!(level(50, None, Some(-80), None, 5).unwrap(), 0);
        assert!(level(50, Some(1), Some(1), None, 5).is_err());
    }

    #[test]
    fn schemas_generate() {
        for a in list() {
            assert!(a.params.is_object(), "{}", a.name);
        }
    }
}

fn stay_awake(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: NotifyDndParams = params(p)?;
    let old = app.core.idle.stay_awake;
    let on = p.on.unwrap_or(!old);
    if !dry {
        crate::idle::set_stay_awake(app, on);
    }
    Ok(Outcome {
        effect: format!("stay awake {}", if on { "on" } else { "off" }),
        inverse: (on != old).then(|| call("system.stay_awake", json!({ "on": old }))),
        key: None,
        state: json!({ "stay_awake": on }),
    })
}

fn power(app: &mut App, p: Json, dry: bool, what: &str, method: &str) -> Result<Outcome, Error> {
    let _: Empty = params(p)?;
    if !dry {
        crate::lock::power(app, method).map_err(failed)?;
    }
    Ok(Outcome { effect: what.into(), inverse: None, key: None, state: Json::Null })
}

fn nightlight(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: NotifyDndParams = params(p)?;
    let on = p.on.unwrap_or(!app.core.config.display.nightlight);
    if on && !crate::system::nightlight_available(app) {
        return Err(Error::new(code::UNAVAILABLE, "nightlight needs luneo-wm's CTM control (another program may hold it)"));
    }
    let mut o = config_change(app, "display.nightlight", Some(&json!(on)), None, dry)?;
    o.effect = format!("nightlight {}", if on { "on" } else { "off" });
    Ok(o)
}

