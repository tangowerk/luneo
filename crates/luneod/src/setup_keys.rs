
//! Setup → Keys (M12d, SPEC 2026-12-05): every key bind (luneo's defaults and the user's
//! `[[bind]]`), grouped by the modifier scheme (Super = frequent, +Shift = move/stronger, +Ctrl =
//! system and luneo, +Alt = apps), edited in a small form. A change goes through the `keys.bind`
//! action (journalled, `luneo undo`): user binds on a key combination replace luneo's defaults on
//! it, `unbind` turns a default off. Recording a combination asks luneo-wm for the next key
//! (luneo_wm_v1 v8 capture_next_key, A-11), so no bind fires and the panel never sees it.

use std::cell::Cell;

use luneo_render::Canvas;
use serde_json::{Map, Value as Json, json};
use smithay_client_toolkit::seat::keyboard::Keysym;
use toml::{Table, Value};

use crate::app::{App, KeyIn};
use crate::binds::norm_keys;
use crate::keymap::{self, Layout};
use crate::hits::{Hit, Hits};
use crate::setup::{DETAIL_H, ROW_H, SUB_H, fit, note, num_font, selection, ui, upper};
use crate::theme::Theme;

const GROUPS: [&str; 7] = [
    "Super · frequent actions",
    "Super + Shift · move, or the stronger variant",
    "Super + Ctrl · system and luneo",
    "Super + Alt · apps",
    "More modifiers",
    "Without Super",
    "Mouse",
];
/// Bind kinds: `luneo`, `exec`, `dsp` (a compositor command, the names Hyprland's dispatchers had).
const KINDS: [&str; 3] = ["luneo command", "shell command", "compositor command"];
/// Form lines: keys, kind, action, arguments, description, three toggles, buttons.
const F_KEYS: usize = 0;
const F_KIND: usize = 1;
const F_ACTION: usize = 2;
const F_ARGS: usize = 3;
const F_DESC: usize = 4;
const F_REPEAT: usize = 5;
const F_LOCKED: usize = 6;
const F_RELEASE: usize = 7;
const F_BUTTONS: usize = 8;
const FORM_ROW: f32 = 34.0;

#[derive(Clone, Copy, Debug, PartialEq)]
enum St {
    Default,
    Changed,
    Added,
    Off,
}

#[derive(Clone, Debug)]
struct Row {
    keys: String,
    norm: String,
    bind: Table,
    st: St,
    group: usize,
    conflict: bool,
    /// A compositor command luneo-wm has no counterpart for: the bind does nothing.
    unmapped: bool,
}

#[derive(Clone, Debug)]
struct Form {
    /// Keys of the bind being edited and its position among the binds on them; None: a new bind.
    orig: Option<(String, usize)>,
    keys: String,
    kind: usize,
    action: String,
    args: String,
    desc: String,
    repeating: bool,
    locked: bool,
    release: bool,
    /// Other options of the bind (mouse, non_consuming …), kept as they are.
    rest: Table,
    field: usize,
    button: usize,
    recording: bool,
}

#[derive(Default)]
pub struct Page {
    rows: Vec<Row>,
    layout: Option<Layout>,
    sel: usize,
    scroll: Cell<usize>,
    form: Option<Form>,
    error: Option<String>,
}

impl Page {
    pub fn form_closed(&self) -> bool {
        self.form.is_none()
    }
    pub fn reset_view(&mut self) {
        self.sel = 0;
        self.scroll.set(0);
    }
}

/// luneo.toml changed (an undo, an edit elsewhere): rebuild the rows if the page was loaded.
pub fn config_changed(app: &mut App) {
    if !app.ui.setup.keys.rows.is_empty() {
        load(app);
    }
}

// ---------------------------------------------------------------------------------------------
// Rows

fn split(keys: &str) -> (Vec<String>, String) {
    let mut parts: Vec<String> = keys.split('+').map(|p| p.trim().to_string()).filter(|p| !p.is_empty()).collect();
    let key = parts.pop().unwrap_or_default();
    let mods = parts.into_iter().map(|m| if m.eq_ignore_ascii_case("control") { "CTRL".into() } else { m.to_uppercase() }).collect();
    (mods, key)
}

fn group_of(keys: &str) -> usize {
    let (mods, key) = split(keys);
    let has = |m: &str| mods.iter().any(|x| x == m);
    if key.to_lowercase().starts_with("mouse") {
        6
    } else if !has("SUPER") {
        5
    } else {
        match mods.len() {
            1 => 0,
            2 if has("SHIFT") => 1,
            2 if has("CTRL") => 2,
            2 if has("ALT") => 3,
            _ => 4,
        }
    }
}

fn keys_of(b: &Table) -> String {
    b.get("keys").and_then(Value::as_str).unwrap_or_default().to_string()
}

fn is_unbind(b: &Table) -> bool {
    b.get("unbind").and_then(Value::as_bool) == Some(true)
}

/// What the keys (`code:N`) are called on the user's keyboard, when the layout is known.
pub fn labels<const N: usize>(app: &App, keys: [&str; N]) -> Option<[String; N]> {
    let layout = app.ui.setup.keys.layout.as_ref()?;
    let v = keys.map(|k| keymap::key_label(Some(layout), k));
    v.iter().all(|l| !l.starts_with("code:")).then_some(v)
}

/// Rebuilds the rows from luneo's defaults and the user's `[[bind]]`.
pub fn load(app: &mut App) {
    if app.ui.setup.keys.layout.is_none()
        && let Some(text) = app.keymap.as_deref()
    {
        app.ui.setup.keys.layout = Layout::compile(text);
    }
    let defaults = match crate::binds::bind_lists(app) {
        Ok((_, d)) => d,
        Err(e) => {
            app.ui.setup.keys.error = Some(e);
            return;
        }
    };
    let user: Vec<Table> = crate::binds::user(&app.core.config);
    let user_norms: Vec<String> = user.iter().map(|u| norm_keys(&keys_of(u))).collect();
    let mut rows = Vec::new();
    let mut done: Vec<String> = Vec::new();
    let push = |rows: &mut Vec<Row>, b: &Table, st: St| {
        let keys = keys_of(b);
        let unmapped = crate::wmc::unmapped_dsp(b).is_some();
        rows.push(Row { norm: norm_keys(&keys), group: group_of(&keys), keys, bind: b.clone(), st, conflict: false, unmapped });
    };
    for d in &defaults {
        let n = norm_keys(&keys_of(d));
        if !user_norms.contains(&n) {
            push(&mut rows, d, St::Default);
            continue;
        }
        if done.contains(&n) {
            continue;
        }
        done.push(n.clone());
        let mine: Vec<&Table> = user.iter().filter(|u| norm_keys(&keys_of(u)) == n).collect();
        if mine.iter().all(|u| is_unbind(u)) {
            for d2 in defaults.iter().filter(|d2| norm_keys(&keys_of(d2)) == n) {
                push(&mut rows, d2, St::Off);
            }
        } else {
            for u in mine.into_iter().filter(|u| !is_unbind(u)) {
                push(&mut rows, u, St::Changed);
            }
        }
    }
    let default_norms: Vec<String> = defaults.iter().map(|d| norm_keys(&keys_of(d))).collect();
    for u in user.iter().filter(|u| !is_unbind(u) && !default_norms.contains(&norm_keys(&keys_of(u)))) {
        push(&mut rows, u, St::Added);
    }
    // Conflicts: the same physical keys written differently (`code:20` and `ssharp`), or several
    // binds on keys the user set.
    let layout = app.ui.setup.keys.layout.as_ref();
    let ids: Vec<String> = rows
        .iter()
        .map(|r| {
            let (mut mods, key) = split(&r.keys);
            mods.sort();
            format!("{}+{}", mods.join("+"), keymap::key_id(layout, &key))
        })
        .collect();
    for i in 0..rows.len() {
        if rows[i].st == St::Off {
            continue;
        }
        rows[i].conflict = (0..rows.len()).any(|j| {
            j != i
                && rows[j].st != St::Off
                && ids[j] == ids[i]
                && (rows[j].norm != rows[i].norm || rows[i].st != St::Default || rows[j].st != St::Default)
        });
    }
    rows.sort_by_key(|r| r.group);
    let k = &mut app.ui.setup.keys;
    k.rows = rows;
    k.error = None;
}

fn query(app: &App) -> String {
    app.ui.search.open.as_ref().map(|p| p.query.trim().to_lowercase()).unwrap_or_default()
}

/// The text of a bind's action: `luneo panel`, `$ kitty`, `window.close { … }`.
fn action_text(b: &Table) -> String {
    if let Some(c) = b.get("luneo").and_then(Value::as_str) {
        format!("luneo {c}")
    } else if let Some(c) = b.get("exec").and_then(Value::as_str) {
        format!("$ {c}")
    } else if let Some(d) = b.get("dsp").and_then(Value::as_str) {
        match b.get("args") {
            Some(a) => format!("{d} {}", inline(a)),
            None => d.to_string(),
        }
    } else {
        String::new()
    }
}

fn inline(v: &Value) -> String {
    match v {
        Value::Table(t) => {
            let parts: Vec<String> = t.iter().map(|(k, v)| format!("{k} = {}", inline(v))).collect();
            format!("{{ {} }}", parts.join(", "))
        }
        Value::String(s) => Json::String(s.clone()).to_string(),
        Value::Integer(i) => i.to_string(),
        Value::Float(f) => f.to_string(),
        Value::Boolean(b) => b.to_string(),
        Value::Array(a) => format!("[{}]", a.iter().map(inline).collect::<Vec<_>>().join(", ")),
        Value::Datetime(d) => d.to_string(),
    }
}

fn title(b: &Table) -> String {
    match b.get("desc").and_then(Value::as_str).filter(|d| !d.is_empty()) {
        Some(d) => d.to_string(),
        None => action_text(b),
    }
}

fn caps(layout: Option<&Layout>, keys: &str) -> Vec<String> {
    let (mods, key) = split(keys);
    let mut out: Vec<String> = mods
        .iter()
        .map(|m| match m.as_str() {
            "SUPER" => "Super".to_string(),
            "SHIFT" => "Shift".into(),
            "CTRL" => "Ctrl".into(),
            "ALT" => "Alt".into(),
            m => m.to_string(),
        })
        .collect();
    if !key.is_empty() {
        out.push(keymap::key_label(layout, &key));
    }
    out
}

/// Visible list: None is the "Add a key bind" line, then row indices.
fn shown(app: &App) -> Vec<Option<usize>> {
    let k = &app.ui.setup.keys;
    let q = query(app);
    let words: Vec<&str> = q.split_whitespace().collect();
    let mut out = Vec::new();
    if words.is_empty() {
        out.push(None);
    }
    let layout = k.layout.as_ref();
    for (i, r) in k.rows.iter().enumerate() {
        if !words.is_empty() {
            let hay = format!("{} {} {} {}", title(&r.bind), action_text(&r.bind), r.keys, caps(layout, &r.keys).join(" ")).to_lowercase();
            if !words.iter().all(|w| hay.contains(w)) {
                continue;
            }
        }
        out.push(Some(i));
    }
    out
}

/// Navigation counts: changed combinations and all binds.
pub fn counts(app: &App) -> (usize, usize) {
    let k = &app.ui.setup.keys;
    let mut changed: Vec<&str> = k.rows.iter().filter(|r| r.st != St::Default).map(|r| r.norm.as_str()).collect();
    changed.dedup();
    (changed.len(), k.rows.len())
}

// ---------------------------------------------------------------------------------------------
// Changes

fn run(app: &mut App, changes: Vec<(String, Option<Vec<Json>>)>) -> Result<(), String> {
    let binds: Vec<Json> = changes.into_iter().map(|(k, e)| json!({ "keys": k, "entries": e })).collect();
    let call = luneo_proto::Call { name: "keys.bind".into(), params: json!({ "binds": binds }) };
    let r = crate::actions::run(app, call, false, false, true).map(|_| ()).map_err(|e| e.message);
    load(app);
    r
}

fn to_json(t: &Table) -> Json {
    serde_json::to_value(t).unwrap_or(Json::Null)
}

/// The defaults on `norm` as entries (to tell whether the user's entries are just the defaults).
fn defaults_on(app: &App, norm: &str) -> Vec<Json> {
    crate::binds::bind_lists(app)
        .map(|(_, d)| d.into_iter().filter(|b| norm_keys(&keys_of(b)) == norm).map(|b| entry(&b)).collect())
        .unwrap_or_default()
}

/// A bind as an entry for `keys.bind` (without its keys).
fn entry(b: &Table) -> Json {
    let mut j = to_json(b);
    if let Json::Object(m) = &mut j {
        m.remove("keys");
    }
    j
}

/// Entries for `keys`: None when they equal luneo's defaults (keeps luneo.toml minimal).
fn minimal(app: &App, keys: &str, entries: Vec<Json>) -> Option<Vec<Json>> {
    let n = norm_keys(keys);
    let defs = defaults_on(app, &n);
    if !defs.is_empty() && defs == entries { None } else { Some(entries) }
}

/// The current binds on `norm` (not turned off), as entries.
fn live_on(app: &App, norm: &str) -> Vec<Json> {
    app.ui.setup.keys.rows.iter().filter(|r| r.norm == norm && r.st != St::Off).map(|r| entry(&r.bind)).collect()
}

/// Delete on a row: a user bind goes back to the default, a default is turned off.
fn reset(app: &mut App, i: usize) {
    let Some(r) = app.ui.setup.keys.rows.get(i).cloned() else { return };
    let change = match r.st {
        St::Default => (r.keys.clone(), Some(vec![json!({ "unbind": true })])),
        _ => (r.keys.clone(), None),
    };
    let msg = match r.st {
        St::Default => format!("{} turned off", title(&r.bind)),
        St::Off => format!("{} back on", title(&r.bind)),
        St::Changed => format!("{} back to luneo's default", caps_text(app, &r.keys)),
        St::Added => format!("{} removed", title(&r.bind)),
    };
    match run(app, vec![change]) {
        Ok(()) => note(app, &msg, false),
        Err(e) => note(app, &e, true),
    }
}

fn caps_text(app: &App, keys: &str) -> String {
    caps(app.ui.setup.keys.layout.as_ref(), keys).join("+")
}

// ---------------------------------------------------------------------------------------------
// Form

fn form_for(app: &App, row: Option<usize>) -> Form {
    let k = &app.ui.setup.keys;
    let Some(r) = row.and_then(|i| k.rows.get(i)) else {
        return Form {
            orig: None,
            keys: String::new(),
            kind: 0,
            action: String::new(),
            args: String::new(),
            desc: String::new(),
            repeating: false,
            locked: false,
            release: false,
            rest: Table::new(),
            field: F_KEYS,
            button: 0,
            recording: false,
        };
    };
    let b = &r.bind;
    let pos = k.rows.iter().filter(|x| x.norm == r.norm && x.st != St::Off).position(|x| std::ptr::eq(x, r)).unwrap_or(0);
    let (kind, action) = if let Some(c) = b.get("luneo").and_then(Value::as_str) {
        (0, c.to_string())
    } else if let Some(c) = b.get("exec").and_then(Value::as_str) {
        (1, c.to_string())
    } else {
        (2, b.get("dsp").and_then(Value::as_str).unwrap_or_default().to_string())
    };
    let flag = |n: &str| b.get(n).and_then(Value::as_bool).unwrap_or(false);
    let rest: Table = b
        .iter()
        .filter(|(k, _)| !["keys", "desc", "luneo", "exec", "dsp", "args", "repeating", "locked", "release", "unbind"].contains(&k.as_str()))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    Form {
        orig: Some((r.keys.clone(), pos)),
        keys: r.keys.clone(),
        kind,
        action,
        args: b.get("args").map(inline).unwrap_or_default(),
        desc: b.get("desc").and_then(Value::as_str).unwrap_or_default().to_string(),
        repeating: flag("repeating"),
        locked: flag("locked"),
        release: flag("release"),
        rest,
        field: F_KEYS,
        button: 0,
        recording: false,
    }
}

/// Parses the arguments field: a TOML value (`{ mode = "fullscreen" }`, `"3"`, `1`).
fn parse_args(s: &str) -> Result<Option<Json>, String> {
    let s = s.trim();
    if s.is_empty() {
        return Ok(None);
    }
    let t: Table = toml::from_str(&format!("v = {s}")).map_err(|_| format!("arguments: {s:?} is not a TOML value"))?;
    Ok(t.get("v").map(|v| serde_json::to_value(v).unwrap_or(Json::Null)))
}

fn form_entry(f: &Form) -> Result<Json, String> {
    let mut m = Map::new();
    if !f.desc.trim().is_empty() {
        m.insert("desc".into(), json!(f.desc.trim()));
    }
    let a = f.action.trim();
    if a.is_empty() {
        return Err("the action is empty".into());
    }
    m.insert(["luneo", "exec", "dsp"][f.kind].into(), json!(a));
    if f.kind == 2
        && let Some(v) = parse_args(&f.args)?
    {
        m.insert("args".into(), v);
    }
    for (n, on) in [("repeating", f.repeating), ("locked", f.locked), ("release", f.release)] {
        if on {
            m.insert(n.into(), json!(true));
        }
    }
    for (k, v) in &f.rest {
        m.insert(k.clone(), serde_json::to_value(v).unwrap_or(Json::Null));
    }
    Ok(Json::Object(m))
}

/// What the new keys would replace (titles of other binds on them).
fn replaces(app: &App, f: &Form) -> Vec<String> {
    let n = norm_keys(&f.keys);
    if n.is_empty() || f.orig.as_ref().is_some_and(|(k, _)| norm_keys(k) == n) {
        return Vec::new();
    }
    app.ui.setup.keys.rows.iter().filter(|r| r.norm == n && r.st != St::Off).map(|r| title(&r.bind)).collect()
}

fn save(app: &mut App, f: &Form) -> Result<(), String> {
    if split(&f.keys).1.is_empty() {
        return Err("record the keys first".into());
    }
    let new = form_entry(f)?;
    let n = norm_keys(&f.keys);
    let mut changes: Vec<(String, Option<Vec<Json>>)> = Vec::new();
    match &f.orig {
        Some((ok, pos)) if norm_keys(ok) == n => {
            let mut list = live_on(app, &n);
            if *pos < list.len() {
                list[*pos] = new;
            } else {
                list.push(new);
            }
            changes.push((f.keys.clone(), minimal(app, &f.keys, list)));
        }
        Some((ok, pos)) => {
            changes.push((f.keys.clone(), minimal(app, &f.keys, vec![new])));
            let on = norm_keys(ok);
            let mut rest = live_on(app, &on);
            if *pos < rest.len() {
                rest.remove(*pos);
            }
            let has_default = !defaults_on(app, &on).is_empty();
            let old = if rest.is_empty() {
                has_default.then(|| vec![json!({ "unbind": true })])
            } else {
                minimal(app, ok, rest)
            };
            changes.push((ok.clone(), old));
        }
        None => changes.push((f.keys.clone(), minimal(app, &f.keys, vec![new]))),
    }
    run(app, changes)
}

/// A key combination is being recorded (F1 and Esc then belong to it).
pub fn recording(app: &App) -> bool {
    app.ui.setup.keys.form.as_ref().is_some_and(|f| f.recording)
}

fn record(app: &mut App, on: bool) {
    if let Some(f) = app.ui.setup.keys.form.as_mut() {
        if f.recording == on {
            return;
        }
        f.recording = on;
    }
    crate::wmc::capture_key(app, on);
}

/// luneo-wm's answer to record mode (`key_captured`, v8): the combination pressed, or keysym 0
/// when the capture ended without one (10 s, lock, another capture). Esc alone cancels, as on
/// Hyprland.
pub fn captured(app: &mut App, mods: u32, keysym: u32, code: u32) {
    if !recording(app) {
        // Recording already ended here (a wtype key reached the panel, Esc, the form closed).
        return;
    }
    let got = capture_outcome(app.ui.setup.keys.layout.as_ref(), mods, keysym, code);
    if got == Captured::Again {
        crate::wmc::capture_key(app, true);
        return;
    }
    if let Some(f) = app.ui.setup.keys.form.as_mut() {
        // luneo-wm's capture is over: nothing to cancel.
        f.recording = false;
        if let Captured::Keys(k) = &got {
            f.keys = k.clone();
            f.field = F_KIND;
        }
    }
    match got {
        Captured::Keys(k) => recorded_note(app, &k),
        Captured::Ended => note(app, "no key pressed: recording ended", false),
        Captured::Cancelled | Captured::Again => note(app, "", false),
    }
    crate::panel::refresh(app);
}

#[derive(Debug, PartialEq)]
enum Captured {
    /// The new combination.
    Keys(String),
    /// Esc alone: record mode ends unchanged.
    Cancelled,
    /// keysym 0: luneo-wm ended the capture without a key (10 s, lock, another capture).
    Ended,
    /// A key with neither a bindable name nor a code: wait for the next one.
    Again,
}

fn capture_outcome(layout: Option<&Layout>, mods: u32, keysym: u32, code: u32) -> Captured {
    if keysym == 0 {
        return Captured::Ended;
    }
    if keysym == Keysym::Escape.raw() && mods == 0 {
        return Captured::Cancelled;
    }
    captured_keys(layout, mods, keysym, code).map_or(Captured::Again, Captured::Keys)
}

/// The note after a combination was recorded: a warning when it is one of luneo-wm's own keys.
fn recorded_note(app: &mut App, keys: &str) {
    match taken_by_wm(app, keys) {
        Some(what) => note(app, &format!("{} is luneo-wm's own key ({what}): a bind on it never runs", caps_text(app, keys)), true),
        None => note(app, "", false),
    }
}

/// The key string of a captured combination (`mods` as luneo_wm_v1 bind's bits, `keysym` the
/// key's first-level keysym, `code` its XKB keycode, 0 from a test key): the same as recording
/// the key on Hyprland gives (by name, or `code:N` where Hyprland binds by code).
fn captured_keys(layout: Option<&Layout>, mods: u32, keysym: u32, code: u32) -> Option<String> {
    use luneo_wmconf::binds::{MOD_ALT, MOD_CTRL, MOD_SHIFT, MOD_SUPER};
    let ev_code = if code >= 8 { code - 8 } else { 0 };
    let key = keymap::bind_key(layout, ev_code, Keysym::new(keysym))?;
    let mut parts: Vec<&str> = Vec::new();
    for (bit, m) in [(MOD_SUPER, "SUPER"), (MOD_SHIFT, "SHIFT"), (MOD_CTRL, "CTRL"), (MOD_ALT, "ALT")] {
        if mods & bit != 0 {
            parts.push(m);
        }
    }
    parts.push(&key);
    Some(parts.join(" + "))
}

/// On luneo-wm: the description of luneo-wm's own key on `keys`, which takes it before any bind
/// (the key lookup leaves such binds out the same way, `luneo_wmconf::binds::intercepted`).
fn taken_by_wm(app: &App, keys: &str) -> Option<&'static str> {
    builtin_on(app.ui.setup.keys.layout.as_ref(), keys)
}

fn builtin_on(layout: Option<&Layout>, keys: &str) -> Option<&'static str> {
    let (mods, sym, code) = crate::wmc::parse_keys(keys)?;
    let sym = if sym == 0 { layout.and_then(|l| l.sym(code)).map_or(0, |s| s.raw()) } else { sym };
    luneo_wmconf::binds::intercepted(mods, sym, code).map(|b| b.desc)
}

/// The panel closed or setup left the page: end a running key capture.
pub fn closed(app: &mut App) {
    if app.ui.setup.keys.form.as_ref().is_some_and(|f| f.recording) {
        record(app, false);
    }
    app.ui.setup.keys.form = None;
}

fn form_key(app: &mut App, k: &KeyIn) {
    let Some(mut f) = app.ui.setup.keys.form.take() else { return };
    let typed = k.text.as_deref().filter(|t| !t.is_empty() && !t.chars().any(char::is_control) && !k.ctrl && !k.alt && !k.logo);
    if f.recording {
        if k.sym == Keysym::Escape && !(k.ctrl || k.alt || k.shift || k.logo) {
            app.ui.setup.keys.form = Some(f);
            record(app, false);
            note(app, "", false);
            return;
        }
        let key = keymap::bind_key(app.ui.setup.keys.layout.as_ref(), k.code, k.sym);
        if let Some(key) = key {
            let mut parts: Vec<&str> = Vec::new();
            for (on, m) in [(k.logo, "SUPER"), (k.shift, "SHIFT"), (k.ctrl, "CTRL"), (k.alt, "ALT")] {
                if on {
                    parts.push(m);
                }
            }
            parts.push(&key);
            f.keys = parts.join(" + ");
            let keys = f.keys.clone();
            app.ui.setup.keys.form = Some(f);
            record(app, false);
            if let Some(f) = app.ui.setup.keys.form.as_mut() {
                f.field = F_KIND;
            }
            recorded_note(app, &keys);
            return;
        }
        app.ui.setup.keys.form = Some(f);
        return;
    }
    let text_field = matches!(f.field, F_ACTION | F_ARGS | F_DESC);
    let skip_args = f.kind != 2;
    let next = |i: usize, d: i64| -> usize {
        let mut j = i as i64;
        loop {
            j += d;
            if j < 0 || j as usize > F_BUTTONS {
                return i;
            }
            if !(skip_args && j as usize == F_ARGS) {
                return j as usize;
            }
        }
    };
    match k.sym {
        Keysym::Escape => {
            note(app, "", false);
            return;
        }
        Keysym::Down | Keysym::Tab => f.field = next(f.field, 1),
        Keysym::Up | Keysym::ISO_Left_Tab => f.field = next(f.field, -1),
        Keysym::Left | Keysym::Right if f.field == F_KIND => {
            f.kind = if k.sym == Keysym::Right { (f.kind + 1) % 3 } else { (f.kind + 2) % 3 };
        }
        Keysym::Left | Keysym::Right if f.field == F_BUTTONS => f.button = 1 - f.button.min(1),
        Keysym::Return | Keysym::KP_Enter if f.field == F_KEYS => {
            if f.rest.get("mouse").and_then(Value::as_bool) == Some(true) || split(&f.keys).1.to_lowercase().starts_with("mouse") {
                note(app, "mouse binds keep their button; change it in luneo.toml", true);
            } else {
                app.ui.setup.keys.form = Some(f);
                record(app, true);
                note(app, "", false);
                return;
            }
        }
        Keysym::space if matches!(f.field, F_REPEAT | F_LOCKED | F_RELEASE) => {
            let b = match f.field {
                F_REPEAT => &mut f.repeating,
                F_LOCKED => &mut f.locked,
                _ => &mut f.release,
            };
            *b = !*b;
        }
        Keysym::space if f.field == F_KIND => f.kind = (f.kind + 1) % 3,
        Keysym::Return | Keysym::KP_Enter if f.field == F_BUTTONS && f.button == 1 => {
            note(app, "", false);
            return;
        }
        Keysym::Return | Keysym::KP_Enter => match save(app, &f) {
            Ok(()) => {
                note(app, &format!("{} saved", caps_text(app, &f.keys)), false);
                // Show the saved bind even if the filter no longer matches it.
                if let Some(p) = app.ui.search.open.as_mut() {
                    p.query.clear();
                    p.cursor = 0;
                }
                select_keys(app, &f.keys);
                return;
            }
            Err(e) => note(app, &e, true),
        },
        Keysym::BackSpace if text_field => {
            field_text(&mut f).pop();
        }
        Keysym::u if k.ctrl && text_field => field_text(&mut f).clear(),
        _ => {
            if let Some(t) = typed.filter(|_| text_field) {
                field_text(&mut f).push_str(t);
            }
        }
    }
    app.ui.setup.keys.form = Some(f);
}

fn field_text(f: &mut Form) -> &mut String {
    match f.field {
        F_ARGS => &mut f.args,
        F_DESC => &mut f.desc,
        _ => &mut f.action,
    }
}

fn select_keys(app: &mut App, keys: &str) {
    let n = norm_keys(keys);
    let list = shown(app);
    let k = &mut app.ui.setup.keys;
    if let Some(p) = list.iter().position(|e| e.is_some_and(|i| k.rows[i].norm == n)) {
        k.sel = p;
    }
}

// ---------------------------------------------------------------------------------------------
// Input

/// Keys on the page (focus in the list). False: not handled (typing goes to the search, Tab /
/// ← to the navigation).
pub fn key(app: &mut App, k: &KeyIn) -> bool {
    if app.ui.setup.keys.form.is_some() {
        form_key(app, k);
        return true;
    }
    let list = shown(app);
    let kp = &mut app.ui.setup.keys;
    let n = list.len();
    match k.sym {
        Keysym::Down => kp.sel = (kp.sel + 1).min(n.saturating_sub(1)),
        Keysym::Up => kp.sel = kp.sel.saturating_sub(1),
        Keysym::Page_Down => kp.sel = (kp.sel + 12).min(n.saturating_sub(1)),
        Keysym::Page_Up => kp.sel = kp.sel.saturating_sub(12),
        Keysym::Home if !k.ctrl => kp.sel = 0,
        Keysym::Return | Keysym::KP_Enter => {
            let row = list.get(kp.sel).copied().flatten();
            let f = form_for(app, row);
            app.ui.setup.keys.form = Some(f);
            if row.is_none() {
                record(app, true);
            }
        }
        Keysym::Delete => {
            if let Some(Some(i)) = list.get(kp.sel) {
                reset(app, *i);
            }
        }
        _ => return false,
    }
    true
}

pub fn click(app: &mut App, hit: &Hit) {
    match *hit {
        Hit::SetupRow(r) => {
            let again = app.ui.setup.keys.sel == r && app.ui.setup.keys.form.is_none();
            app.ui.setup.keys.sel = r;
            if again {
                let list = shown(app);
                let row = list.get(r).copied().flatten();
                let f = form_for(app, row);
                app.ui.setup.keys.form = Some(f);
            }
        }
        Hit::SetupField(i) => {
            let Some(f) = app.ui.setup.keys.form.as_mut() else { return };
            if f.recording {
                return;
            }
            f.field = i.min(F_BUTTONS);
            let press = |sym| KeyIn { sym, text: None, ctrl: false, shift: false, alt: false, logo: false, code: 0 };
            let enter = press(Keysym::Return);
            match i {
                F_KEYS => form_key(app, &enter),
                F_KIND | F_REPEAT | F_LOCKED | F_RELEASE => form_key(app, &press(Keysym::space)),
                // Buttons: 8 save, 9 cancel.
                F_BUTTONS | 9 => {
                    if let Some(f) = app.ui.setup.keys.form.as_mut() {
                        f.field = F_BUTTONS;
                        f.button = i - F_BUTTONS;
                    }
                    form_key(app, &enter);
                }
                _ => {}
            }
        }
        _ => {}
    }
}

pub fn scroll(app: &mut App, delta: i64) {
    if app.ui.setup.keys.form.is_some() {
        return;
    }
    let n = shown(app).len();
    let k = &mut app.ui.setup.keys;
    k.sel = (k.sel as i64 + delta).clamp(0, n.saturating_sub(1) as i64) as usize;
}

pub fn query_changed(app: &mut App) {
    let k = &mut app.ui.setup.keys;
    k.sel = 0;
    k.scroll.set(0);
}

pub fn hint(app: &App) -> &'static str {
    match &app.ui.setup.keys.form {
        Some(f) if f.recording => "press the new key combination · esc cancels",
        Some(f) if matches!(f.field, F_ACTION | F_ARGS | F_DESC) => "type · ↑↓ field · enter save · esc cancel",
        Some(_) => "↑↓ field · ←→ change · space toggle · enter save · esc cancel",
        None => "↑↓ move · enter edit · del off / reset · type to filter · tab sections · esc back",
    }
}

pub fn state(app: &App) -> Json {
    let k = &app.ui.setup.keys;
    let list = shown(app);
    let sel = list.get(k.sel).copied().flatten().and_then(|i| k.rows.get(i)).map(|r| r.keys.clone());
    json!({
        "binds": k.rows.len(),
        "changed": counts(app).0,
        "unmapped": k.rows.iter().filter(|r| r.unmapped).map(|r| r.keys.clone()).collect::<Vec<_>>(),
        "conflicts": k.rows.iter().filter(|r| r.conflict).map(|r| r.keys.clone()).collect::<Vec<_>>(),
        "selected": sel,
        "form": k.form.as_ref().map(|f| json!({
            "keys": f.keys, "kind": KINDS[f.kind], "action": f.action, "args": f.args, "desc": f.desc,
            "field": f.field, "recording": f.recording,
        })),
        "keymap": k.layout.is_some(),
        "error": k.error,
    })
}

/// Snapshot variants: `keys` (the list) and `keys-edit` (the form on the first bind).
pub fn snapshot_state(app: &mut App, edit: bool) {
    load(app);
    let k = &mut app.ui.setup.keys;
    k.sel = 1;
    k.scroll.set(0);
    k.form = None;
    if edit {
        let list = shown(app);
        let row = list.get(1).copied().flatten();
        let mut f = form_for(app, row);
        f.field = F_ACTION;
        app.ui.setup.keys.form = Some(f);
    }
}

// ---------------------------------------------------------------------------------------------
// Paint

/// Key caps right-aligned to `right`; returns the left edge.
fn paint_caps(c: &mut Canvas, t: &Theme, caps: &[String], right: f32, cy: f32, dim: bool) -> f32 {
    let f = num_font(t, t.fs_small);
    let mut x = right;
    for cap in caps.iter().rev() {
        let w = c.measure(cap, f).max(10.0) + 14.0;
        x -= w;
        c.rrect(x, cy - 10.0, w, 20.0, t.radius.min(5.0), t.surface_2);
        c.border(x, cy - 10.0, w, 20.0, t.radius.min(5.0), 1.0, if dim { t.line } else { t.line_strong });
        let tw = c.measure(cap, f);
        c.text(x + (w - tw) / 2.0, cy, cap, f, if dim { t.faint } else { t.text });
        x -= 4.0;
    }
    x
}

#[allow(clippy::too_many_arguments)]
pub fn paint(c: &mut Canvas, t: &Theme, app: &App, lx: f32, y: f32, lw: f32, h: f32, hits: &mut Hits) {
    let k = &app.ui.setup.keys;
    let bf = ui(t, t.fs_body, false);
    let lf = ui(t, t.fs_label, false);
    if let Some(e) = &k.error {
        c.text(lx + 20.0, y + 30.0, e, bf, t.warn);
        return;
    }
    if let Some(f) = &k.form {
        paint_form(c, t, app, f, lx, y, lw, h, hits);
        return;
    }
    let list_h = h - DETAIL_H;
    let list = shown(app);
    let layout = k.layout.as_ref();
    if list.is_empty() {
        c.text(lx + 20.0, y + 30.0, "No key bind matches", bf, t.muted);
        return;
    }
    let sel = k.sel.min(list.len() - 1);
    // Lines with group headings.
    let mut lines: Vec<(Option<usize>, usize)> = Vec::new(); // (heading group, list index)
    let mut last = None;
    for (li, e) in list.iter().enumerate() {
        if let Some(i) = e {
            let g = k.rows[*i].group;
            if last != Some(g) {
                lines.push((Some(g), li));
                last = Some(g);
            }
        }
        lines.push((None, li));
    }
    let height = |l: &(Option<usize>, usize)| if l.0.is_some() { SUB_H } else { ROW_H };
    let sel_line = lines.iter().position(|l| l.0.is_none() && l.1 == sel).unwrap_or(0);
    let mut first = k.scroll.get().min(lines.len().saturating_sub(1));
    if sel_line < first {
        first = sel_line.saturating_sub(1);
    }
    loop {
        let used: f32 = lines[first..=sel_line.max(first)].iter().map(height).sum();
        if used + 12.0 <= list_h || first >= sel_line {
            break;
        }
        first += 1;
    }
    k.scroll.set(first);
    let mut ry = y + 6.0;
    for l in &lines[first..] {
        if ry + height(l) > y + list_h - 4.0 {
            break;
        }
        if let Some(g) = l.0 {
            c.text(lx + 20.0, ry + SUB_H - 9.0, &upper(t, GROUPS[g]), lf, t.faint);
            ry += SUB_H;
            continue;
        }
        let li = l.1;
        let is_sel = li == sel;
        let cy = ry + ROW_H / 2.0;
        if is_sel {
            selection(c, t, lx, ry, lw, ROW_H);
        }
        hits.push(lx, ry, lw, ROW_H, Hit::SetupRow(li));
        match list[li] {
            None => {
                c.text(lx + 36.0, cy, "+  Add a key bind", ui(t, t.fs_body, is_sel), t.accent);
            }
            Some(i) => {
                let r = &k.rows[i];
                let off = r.st == St::Off;
                if r.st != St::Default {
                    let col = if off { t.faint } else { t.accent };
                    c.rrect(lx + 20.0, cy - 3.0, 6.0, 6.0, 3.0, col);
                }
                let mut right = paint_caps(c, t, &caps(layout, &r.keys), lx + lw - 20.0, cy, off) - 8.0;
                let sf = ui(t, t.fs_small, false);
                if off {
                    let w = c.measure("off", sf);
                    c.text(right - w, cy, "off", sf, t.faint);
                    right -= w + 10.0;
                } else if r.unmapped {
                    let w = c.measure("not on luneo-wm", sf);
                    c.text(right - w, cy, "not on luneo-wm", sf, t.warn);
                    right -= w + 10.0;
                } else if r.conflict {
                    let w = c.measure("⚠ same keys", sf);
                    c.text(right - w, cy, "⚠ same keys", sf, t.warn);
                    right -= w + 10.0;
                }
                let label = fit(c, &title(&r.bind), ui(t, t.fs_body, is_sel), right - lx - 48.0);
                c.text(lx + 36.0, cy, &label, ui(t, t.fs_body, is_sel), if off { t.faint } else { t.text });
            }
        }
        ry += ROW_H;
    }

    // Detail strip.
    let dy = y + list_h;
    c.rect(lx + 20.0, dy, lw - 40.0, t.border.max(1.0), t.line);
    let mf = num_font(t, t.fs_small);
    let df = ui(t, t.fs_body, false);
    match list.get(sel).copied().flatten().and_then(|i| k.rows.get(i)) {
        None => {
            c.text(lx + 20.0, dy + 24.0, "Record a key combination, then choose what it does.", df, t.text);
            c.text(lx + 20.0, dy + 50.0, "Keys already in use are replaced; luneo's binds can be turned off with del.", mf, t.faint);
        }
        Some(r) => {
            let right_w = 250.0;
            let a = fit(c, &action_text(&r.bind), num_font(t, t.fs_body), lw - 40.0 - right_w);
            c.text(lx + 20.0, dy + 24.0, &a, num_font(t, t.fs_body), t.text);
            let mut meta = vec![r.keys.clone()];
            for (n, label) in [("repeating", "repeats while held"), ("locked", "works on the lock screen"), ("release", "on release")] {
                if r.bind.get(n).and_then(Value::as_bool) == Some(true) {
                    meta.push(label.into());
                }
            }
            let meta = fit(c, &meta.join(" · "), mf, lw - 40.0 - right_w);
            c.text(lx + 20.0, dy + 50.0, &meta, mf, t.faint);
            let (s, col) = match r.st {
                St::Default => ("luneo default · del turns it off", t.muted),
                St::Changed => ("● changed · del resets", t.accent),
                St::Added => ("● added · del removes", t.accent),
                St::Off => ("○ off · del turns it on", t.muted),
            };
            let sw = c.measure(s, mf);
            c.text(lx + lw - 20.0 - sw, dy + 24.0, s, mf, col);
            if r.unmapped {
                let m = "not available on luneo-wm";
                let mw = c.measure(m, mf);
                c.text(lx + lw - 20.0 - mw, dy + 50.0, m, mf, t.warn);
            } else if r.conflict {
                let m = "another bind uses the same keys";
                let mw = c.measure(m, mf);
                c.text(lx + lw - 20.0 - mw, dy + 50.0, m, mf, t.warn);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_form(c: &mut Canvas, t: &Theme, app: &App, f: &Form, lx: f32, y: f32, lw: f32, _h: f32, hits: &mut Hits) {
    let layout = app.ui.setup.keys.layout.as_ref();
    let bf = ui(t, t.fs_body, false);
    let sf = ui(t, t.fs_small, false);
    let nf = num_font(t, t.fs_body);
    let lf = ui(t, t.fs_label, false);
    let head = if f.orig.is_some() { "Edit key bind" } else { "New key bind" };
    c.text(lx + 20.0, y + 22.0, &upper(t, head), lf, t.faint);
    let label_w = 250.0;
    let vx = lx + 20.0 + label_w;
    let vw = lw - 40.0 - label_w;
    let mut ry = y + 40.0;
    let fields: [(usize, &str); 8] = [
        (F_KEYS, "Keys"),
        (F_KIND, "Runs"),
        (F_ACTION, ["Command", "Command", "Dispatcher"][f.kind]),
        (F_ARGS, "Arguments"),
        (F_DESC, "Description"),
        (F_REPEAT, "Repeat while held"),
        (F_LOCKED, "Works on the lock screen"),
        (F_RELEASE, "On key release"),
    ];
    for (id, label) in fields {
        if id == F_ARGS && f.kind != 2 {
            continue;
        }
        let on = f.field == id;
        let cy = ry + FORM_ROW / 2.0;
        if on {
            selection(c, t, lx, ry, lw, FORM_ROW);
        }
        hits.push(lx, ry, lw, FORM_ROW, Hit::SetupField(id));
        c.text(lx + 36.0, cy, label, ui(t, t.fs_body, on), t.text);
        match id {
            F_KEYS => {
                if f.recording {
                    c.border(vx, cy - 13.0, vw, 26.0, t.radius.min(6.0), 1.0, t.accent);
                    c.text(vx + 12.0, cy, "Press the new combination …", bf, t.accent);
                } else if f.keys.is_empty() {
                    c.text(vx, cy, "enter to record", sf, t.faint);
                } else {
                    let caps = caps(layout, &f.keys);
                    let w: f32 = caps.iter().map(|s| c.measure(s, num_font(t, t.fs_small)).max(10.0) + 18.0).sum();
                    let end = paint_caps(c, t, &caps, vx + w, cy, false);
                    let _ = end;
                    c.text(vx + w + 14.0, cy, if on { "enter records new keys" } else { "" }, sf, t.faint);
                }
            }
            F_KIND => {
                let mut x = vx;
                for (i, k) in KINDS.iter().enumerate() {

                    let w = c.measure(k, sf) + 20.0;
                    if i == f.kind {
                        c.rrect(x, cy - 11.0, w, 22.0, t.radius_pill.min(11.0), t.accent);
                        c.text(x + 10.0, cy, k, sf, t.on_accent);
                    } else {
                        c.border(x, cy - 11.0, w, 22.0, t.radius_pill.min(11.0), 1.0, t.line_strong);
                        c.text(x + 10.0, cy, k, sf, t.muted);
                    }
                    x += w + 8.0;
                }
            }
            F_ACTION | F_ARGS | F_DESC => {
                let v = match id {
                    F_ACTION => &f.action,
                    F_ARGS => &f.args,
                    _ => &f.desc,
                };
                c.border(vx, cy - 13.0, vw, 26.0, t.radius.min(6.0), 1.0, if on { t.accent } else { t.line });
                let prefix = if id == F_ACTION { ["luneo ", "$ ", ""][f.kind] } else { "" };

                let mut tx = vx + 10.0;
                if !prefix.is_empty() {
                    tx += c.text(tx, cy, prefix, nf, t.faint);
                }
                let shown = fit(c, v, nf, vw - (tx - vx) - 20.0);
                let w = c.text(tx, cy, &shown, nf, t.text);
                if on {
                    c.rect(tx + w + 1.0, cy - t.fs_body * 0.65, 1.5, t.fs_body * 1.3, t.accent);
                }
                if v.is_empty() && !on {
                    let ph = match id {
                        F_ACTION => ["panel menu", "kitty", "window.close"][f.kind],
                        F_ARGS => "{ mode = \"fullscreen\" }",
                        _ => "shown in F1 and the search",
                    };
                    c.text(tx, cy, ph, sf, t.faint);
                }
            }
            _ => {
                let v = match id {
                    F_REPEAT => f.repeating,
                    F_LOCKED => f.locked,
                    _ => f.release,
                };
                let (tw, th) = (34.0, 16.0);
                c.border(vx, cy - th / 2.0, tw, th, t.radius.min(8.0), 1.0, if v { t.accent } else { t.line_strong });
                let kx = if v { vx + tw - 13.0 } else { vx + 3.0 };
                c.rrect(kx, cy - 5.0, 10.0, 10.0, t.radius.min(5.0), if v { t.accent } else { t.muted });
            }
        }
        ry += FORM_ROW;
    }
    // Replaced binds.
    ry += 6.0;
    let rep = replaces(app, f);
    if !rep.is_empty() {
        let m = format!("⚠ replaces: {}", rep.join(", "));
        let m = fit(c, &m, sf, lw - 72.0);
        c.text(lx + 36.0, ry + 10.0, &m, sf, t.warn);
        ry += 26.0;
    }
    // Buttons.
    let cy = ry + FORM_ROW / 2.0;
    let mut x = lx + 36.0;
    for (i, b) in ["Save", "Cancel"].iter().enumerate() {
        let w = c.measure(b, bf) + 32.0;
        let focus = f.field == F_BUTTONS && f.button == i;
        if i == 0 {
            c.rrect(x, cy - 14.0, w, 28.0, t.radius.min(8.0), if focus { t.accent } else { t.surface_hi });
            c.text(x + 16.0, cy, b, bf, if focus { t.on_accent } else { t.text });
        } else {
            c.border(x, cy - 14.0, w, 28.0, t.radius.min(8.0), 1.0, if focus { t.accent } else { t.line_strong });
            c.text(x + 16.0, cy, b, bf, t.text);
        }
        hits.push(x, cy - 14.0, w, 28.0, Hit::SetupField(F_BUTTONS + i));
        x += w + 10.0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn captured_keys_read_like_recorded_ones() {
        // Super+Shift+K from a real key (keysym lower case, XKB code 45) and from a test key.
        assert_eq!(capture_outcome(None, 65, 0x6b, 45), Captured::Keys("SUPER + SHIFT + K".into()));
        assert_eq!(capture_outcome(None, 65, 0x6b, 0), Captured::Keys("SUPER + SHIFT + K".into()));
        assert_eq!(capture_outcome(None, 4 | 8, 0x74, 28), Captured::Keys("CTRL + ALT + T".into()));
        assert_eq!(capture_outcome(None, 64, Keysym::Return.raw(), 36), Captured::Keys("SUPER + Return".into()));
        // German layout: ß by code (evdev 12), z where the layout has it, Shift+1 as 1.
        let de = crate::keymap::tests::german();
        assert_eq!(capture_outcome(Some(&de), 64, Keysym::ssharp.raw(), 20), Captured::Keys("SUPER + code:20".into()));
        assert_eq!(capture_outcome(Some(&de), 64, 0x7a, 29), Captured::Keys("SUPER + Z".into()));
        assert_eq!(capture_outcome(Some(&de), 65, 0x31, 10), Captured::Keys("SUPER + SHIFT + 1".into()));
    }

    #[test]
    fn capture_without_a_key_ends_and_esc_cancels() {
        assert_eq!(capture_outcome(None, 0, 0, 0), Captured::Ended);
        assert_eq!(capture_outcome(None, 0, Keysym::Escape.raw(), 9), Captured::Cancelled);
        // Esc with a modifier is a combination like any other.
        assert_eq!(capture_outcome(None, 65, Keysym::Escape.raw(), 9), Captured::Keys("SUPER + SHIFT + Escape".into()));
        // Punctuation from a test key (no code) has no bindable name: wait for the next key.
        assert_eq!(capture_outcome(None, 64, Keysym::ssharp.raw(), 0), Captured::Again);
    }

    #[test]
    fn luneo_wms_own_keys_are_flagged() {
        assert_eq!(builtin_on(None, "SUPER + 1"), Some("App in place 1"));
        assert_eq!(builtin_on(None, "SUPER + SHIFT + Escape"), Some("Leave the session"));
        assert!(builtin_on(None, "SUPER + SHIFT + K").is_none());
        // By code: Super+code:10 is Super+1 on a German layout; code:49 (the map) is free since B-199.
        let de = crate::keymap::tests::german();
        assert_eq!(builtin_on(Some(&de), "SUPER + code:10"), Some("App in place 1"));
        assert_eq!(builtin_on(Some(&de), "SUPER + code:49"), None);
    }
}
