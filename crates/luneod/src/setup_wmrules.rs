//! Setup → luneo-wm → Window rules (W8, C-10): luneo-wm's `[[window_rule]]` entries (crates/wmconf):
//! a list with Space to switch a rule on or off, Delete to remove it, Enter to edit it in a form of
//! simple rows (name, app_id and title as whole-string regexes, workspace, output, fullscreen,
//! floating, size, Super keys, tearing, blur, enabled). A new rule can be filled from the focused or another open window.
//! Every change goes through the `wm.rules` action (journal, `luneo undo` puts a removed rule back
//! where it was); the rule is built as a `luneo_wmconf::WindowRule`, so a bad regex or size is an
//! inline error and nothing is written.

use std::cell::Cell;
use std::str::FromStr;

use luneo_render::Canvas;
use luneo_wmconf::{Match, Pattern, Size, SuperKeys, WindowRule};
use serde_json::{Value as Json, json};
use smithay_client_toolkit::seat::keyboard::Keysym;
use toml_edit::{DocumentMut, Item};

use crate::app::{App, KeyIn};
use crate::panel::{Hit, Hits};
use crate::setup::{DETAIL_H, ROW_H, SUB_H, fit, note, num_font, selection, ui, upper};
use crate::theme::Theme;

// ---------------------------------------------------------------------------------------------
// Writing luneo.toml

/// The keys of a rule as luneo.toml writes them: null values left out, checked as a
/// `luneo_wmconf::WindowRule` (regexes, size), `name` set to the rule's name.
fn rule_keys(name: &str, rule: &Json) -> Result<serde_json::Map<String, Json>, String> {
    let Json::Object(m) = rule else { return Err(format!("{name}: rule must be an object")) };
    let mut m: serde_json::Map<String, Json> = m.iter().filter(|(_, v)| !v.is_null()).map(|(k, v)| (k.clone(), v.clone())).collect();
    m.insert("name".into(), json!(name));
    serde_json::from_value::<WindowRule>(Json::Object(m.clone())).map_err(|e| format!("{name}: {e}"))?;
    Ok(m)
}

/// A new rule's table: name, enabled, match (inline), then the effects in the given order.
fn rule_table(m: &serde_json::Map<String, Json>) -> Result<toml_edit::Table, String> {
    let mut t = toml_edit::Table::new();
    let first = ["name", "enabled", "match"];
    for k in first.iter().filter(|k| m.contains_key(**k)) {
        t.insert(k, Item::Value(crate::config::from_json(&m[*k])?));
    }
    for (k, v) in m.iter().filter(|(k, _)| !first.contains(&k.as_str())) {
        t.insert(k, Item::Value(crate::config::from_json(v)?));
    }
    Ok(t)
}

/// Brings an existing rule's table to `m` in place: keys that are gone are removed, changed
/// values replaced (keeping their spacing and trailing comment), new keys appended; unchanged
/// keys, their order and every comment stay as they were.
fn sync_table(t: &mut toml_edit::Table, m: &serde_json::Map<String, Json>) -> Result<(), String> {
    let gone: Vec<String> = t.iter().map(|(k, _)| k.to_string()).filter(|k| !m.contains_key(k)).collect();
    for k in gone {
        t.remove(&k);
    }
    for (k, v) in m {
        if t.get(k).and_then(crate::config::item_json).as_ref() == Some(v) {
            continue;
        }
        // enabled = true is the default: a rule without the key keeps going without it.
        if k == "enabled" && *v == json!(true) && t.get(k).is_none() {
            continue;
        }
        let mut new = crate::config::from_json(v)?;
        match t.get_mut(k).and_then(Item::as_value_mut) {
            Some(old) => {
                *new.decor_mut() = old.decor().clone();
                *old = new;
            }
            None => {
                t.insert(k, Item::Value(new));
            }
        }
    }
    Ok(())
}

/// Moves every table at document position `from` or later one place on (room for an insert).
fn shift_positions(t: &mut toml_edit::Table, from: isize) {
    for (_, it) in t.iter_mut() {
        match it {
            Item::Table(s) => {
                if let Some(p) = s.position().filter(|p| *p >= from) {
                    s.set_position(Some(p + 1));
                }
                shift_positions(s, from);
            }
            Item::ArrayOfTables(a) => {
                for s in a.iter_mut() {
                    if let Some(p) = s.position().filter(|p| *p >= from) {
                        s.set_position(Some(p + 1));
                    }
                    shift_positions(s, from);
                }
            }
            _ => {}
        }
    }
}

/// One change of [`set_rules`]: the rule's exact name, the new rule as JSON (the keys of a
/// `[[window_rule]]` table; None removes it) and where a rule that isn't in the file yet goes
/// (None: at the end).
pub type Change = (String, Option<Json>, Option<usize>);

/// A rule's previous entry (JSON, None: it didn't exist) and its index.
pub type Old = (Option<Json>, Option<usize>);

/// Replaces, adds or removes `[[window_rule]]` entries by their exact name, keeping everything else
/// (comments, order). A rule that exists is edited in place (only the keys that differ); a new one
/// is inserted at its index (the inverse of a removal) or appended; removing a name that isn't
/// there is an error. Returns the new text and each rule's previous entry (JSON)
/// and index.
pub fn set_rules(text: &str, changes: &[Change]) -> Result<(String, Vec<Old>), String> {
    set_named(text, "window_rule", "window rule", changes, rule_keys)
}

/// [`set_rules`] for any array of tables whose entries are kept by their `name` key (`[[window_rule]]`,
/// `[[output]]`): `keys` checks an entry and gives the keys written (`name` included).
pub fn set_named(
    text: &str,
    section: &str,
    what: &str,
    changes: &[Change],
    keys: impl Fn(&str, &Json) -> Result<serde_json::Map<String, Json>, String>,
) -> Result<(String, Vec<Old>), String> {
    let mut doc: DocumentMut = text.parse().map_err(|e: toml_edit::TomlError| e.to_string())?;
    if doc.get(section).is_some_and(|i| i.as_array_of_tables().is_none()) {
        return Err(format!("{section} is not [[{section}]]"));
    }
    let mut olds = Vec::new();
    for (name, rule, at) in changes {
        let arr = doc.get(section).and_then(Item::as_array_of_tables);
        let pos = arr.and_then(|a| a.iter().position(|t| t.get("name").and_then(Item::as_str) == Some(name.as_str())));
        let old = pos.and_then(|i| arr?.get(i)).and_then(|t| crate::config::item_json(&Item::Table(t.clone())));
        let len = arr.map_or(0, |a| a.len());
        // Document position of the entry a new one goes in front of.
        let before = match (pos, at) {
            (None, Some(i)) if *i < len => arr.and_then(|a| a.get(*i)).and_then(|t| t.position()),
            _ => None,
        };
        olds.push((old, pos));
        let keys = rule.as_ref().map(|r| keys(name, r)).transpose()?;
        let Some(keys) = keys else {
            match (pos, doc.get_mut(section).and_then(Item::as_array_of_tables_mut)) {
                (Some(i), Some(a)) => {
                    a.remove(i);
                }
                _ => return Err(format!("there is no {what} named {name:?}")),
            }
            continue;
        };
        match pos {
            Some(i) => {
                let a = doc.get_mut(section).and_then(Item::as_array_of_tables_mut).expect("found above");
                sync_table(a.get_mut(i).expect("position"), &keys)?;
            }
            None => {
                let mut new = rule_table(&keys)?;
                let i = at.unwrap_or(len).min(len);
                match before {
                    Some(p) => {
                        shift_positions(doc.as_table_mut(), p);
                        new.set_position(Some(p));
                    }
                    None => new.set_position(Some(crate::config::edit::last_position(doc.as_table()) + 1)),
                }
                let a = doc.entry(section).or_insert(Item::ArrayOfTables(toml_edit::ArrayOfTables::new()));
                a.as_array_of_tables_mut().expect("checked").insert(i, new);
            }
        }
    }
    if doc.get(section).and_then(Item::as_array_of_tables).is_some_and(|a| a.is_empty()) {
        doc.remove(section);
    }
    Ok((doc.to_string(), olds))
}

// ---------------------------------------------------------------------------------------------
// Page state

#[derive(Clone, Copy, Debug, PartialEq)]
enum F {
    Name,
    AppId,
    Title,
    FromWindow,
    Workspace,
    Output,
    Fullscreen,
    Floating,
    Size,
    SuperKeys,
    Tearing,
    Blur,
    Enabled,
    Buttons,
}

const FIELDS: [F; 14] = [
    F::Name,
    F::AppId,
    F::Title,
    F::FromWindow,
    F::Workspace,
    F::Output,
    F::Fullscreen,
    F::Floating,
    F::Size,
    F::SuperKeys,
    F::Tearing,
    F::Blur,
    F::Enabled,
    F::Buttons,
];

/// The Super keys choices, in cycle order (W10b).
const SUPER: [Option<SuperKeys>; 3] = [None, Some(SuperKeys::Luneo), Some(SuperKeys::App)];

fn super_label(v: Option<SuperKeys>) -> &'static str {
    match v {
        None => "not set (luneo for games)",
        Some(SuperKeys::Luneo) => "luneo",
        Some(SuperKeys::App) => "the app",
    }
}

fn label(f: F) -> &'static str {
    match f {
        F::Name => "Name",
        F::AppId => "App id",
        F::Title => "Title",
        F::FromWindow => "Fill from window",
        F::Workspace => "Workspace",
        F::Output => "Output",
        F::Fullscreen => "Fullscreen",
        F::Floating => "Floating",
        F::Size => "Size",
        F::SuperKeys => "Super keys",
        F::Tearing => "Tearing",
        F::Blur => "Blur behind",
        F::Enabled => "Enabled",
        F::Buttons => "",
    }
}

fn is_text(f: F) -> bool {
    matches!(f, F::Name | F::AppId | F::Title | F::Workspace | F::Output | F::Size)
}

#[derive(Clone, Debug, Default)]
struct Form {
    /// Name of the edited rule; None: new.
    orig: Option<String>,
    name: String,
    app_id: String,
    title: String,
    workspace: String,
    output: String,
    size: String,
    fullscreen: Option<bool>,
    floating: Option<bool>,
    super_keys: Option<SuperKeys>,
    tearing: Option<bool>,
    blur: Option<bool>,
    enabled: bool,
    field: usize,
    /// Choice on the Fill from window line.
    pick: usize,
    button: usize,
    /// Open windows (app_id or class, title), the focused one first.
    windows: Vec<(String, String)>,
    workspaces: Vec<String>,
    outputs: Vec<String>,
    /// The field a save refused, and why.
    error: Option<(F, String)>,
}

impl Form {
    fn text(&mut self, f: F) -> Option<&mut String> {
        Some(match f {
            F::Name => &mut self.name,
            F::AppId => &mut self.app_id,
            F::Title => &mut self.title,
            F::Workspace => &mut self.workspace,
            F::Output => &mut self.output,
            F::Size => &mut self.size,
            _ => return None,
        })
    }
    fn value(&self, f: F) -> String {
        let tri = |v: Option<bool>| match v {
            None => "not set".to_string(),
            Some(true) => "yes".into(),
            Some(false) => "no".into(),
        };
        match f {
            F::Name => self.name.clone(),
            F::AppId => self.app_id.clone(),
            F::Title => self.title.clone(),
            F::Workspace => self.workspace.clone(),
            F::Output => self.output.clone(),
            F::Size => self.size.clone(),
            F::Fullscreen => tri(self.fullscreen),
            F::Floating => tri(self.floating),
            F::SuperKeys => super_label(self.super_keys).into(),
            F::Tearing => match self.tearing {
                None => "not set (Games page)".into(),
                v => tri(v),
            },
            F::Blur => tri(self.blur),
            F::Enabled => if self.enabled { "yes" } else { "no" }.into(),
            _ => String::new(),
        }
    }
}

#[derive(Default)]
pub struct Page {
    sel: usize,
    scroll: Cell<usize>,
    form: Option<Form>,
}

impl Page {
    pub fn reset_view(&mut self) {
        self.sel = 0;
        self.scroll.set(0);
        self.form = None;
    }
}

fn rules(app: &App) -> &[WindowRule] {
    &app.core.config.window_rule
}

pub fn form_open(app: &App) -> bool {
    app.ui.setup.wm.rules.form.is_some()
}

/// Navigation counts: (rules switched on, rules).
pub fn counts(app: &App) -> (usize, usize) {
    (rules(app).iter().filter(|r| r.enabled).count(), rules(app).len())
}

/// Search: the add line and each rule by name and summary (row 0 is the add line).
pub fn search(app: &App) -> Vec<crate::setup::SearchRow> {
    let mut v = vec![crate::setup::SearchRow { row: 0, label: "Add a window rule".into(), what: "luneo-wm: workspace, output, fullscreen per window".into() }];
    for (i, r) in rules(app).iter().enumerate() {
        v.push(crate::setup::SearchRow { row: i + 1, label: format!("Window rule {}", r.name), what: summary(r) });
    }
    v
}

pub fn select(app: &mut App, i: usize) {
    let n = rules(app).len();
    let p = &mut app.ui.setup.wm.rules;
    p.reset_view();
    p.sel = i.min(n);
}

/// "app_id ^kitty$ · title … → workspace games, output DP-2, fullscreen".
fn summary(r: &WindowRule) -> String {
    let mut m = Vec::new();
    if let Some(p) = &r.matches.app_id {
        m.push(format!("app_id {}", p.as_str()));
    }
    if let Some(p) = &r.matches.title {
        m.push(format!("title {}", p.as_str()));
    }
    let mut fx = Vec::new();
    if let Some(s) = &r.workspace {
        fx.push(format!("workspace {s}"));
    }
    if let Some(s) = &r.output {
        fx.push(format!("output {s}"));
    }
    for (k, v) in [("fullscreen", r.fullscreen), ("floating", r.floating)] {
        match v {
            Some(true) => fx.push(k.to_string()),
            Some(false) => fx.push(format!("not {k}")),
            None => {}
        }
    }
    if let Some(s) = r.size {
        fx.push(format!("size {s}"));
    }
    match r.super_keys {
        Some(SuperKeys::Luneo) => fx.push("Super keys luneo".into()),
        Some(SuperKeys::App) => fx.push("Super keys to the app".into()),
        None => {}
    }
    match r.tearing {
        Some(true) => fx.push("tearing".into()),
        Some(false) => fx.push("no tearing".into()),
        None => {}
    }
    if r.blur == Some(true) {
        fx.push("blur behind".into());
    }
    let fx = if fx.is_empty() { "no effect".to_string() } else { fx.join(", ") };
    format!("{} → {fx}", m.join(" · "))
}

// ---------------------------------------------------------------------------------------------
// Changes

/// Runs `wm.rules` with `changes` (name, rule or None, at).
fn run(app: &mut App, changes: Vec<(String, Option<&WindowRule>, Option<usize>)>) -> Result<(), String> {
    let mut list = Vec::new();
    for (name, rule, at) in changes {
        let rule = rule.map(serde_json::to_value).transpose().map_err(|e| e.to_string())?;
        list.push(json!({ "name": name, "rule": rule, "at": at }));
    }
    let call = luneo_proto::Call { name: "wm.rules".into(), params: json!({ "rules": list }) };
    crate::actions::run(app, call, false, false, true).map(|_| ()).map_err(|e| e.message)
}

/// The selected list line's rule index (line 0 is "Add").
fn selected_rule(app: &App) -> Option<usize> {
    app.ui.setup.wm.rules.sel.checked_sub(1).filter(|i| *i < rules(app).len())
}

fn toggle(app: &mut App, i: usize) {
    let Some(mut r) = rules(app).get(i).cloned() else { return };
    r.enabled = !r.enabled;
    match run(app, vec![(r.name.clone(), Some(&r), None)]) {
        Ok(()) => note(app, &format!("{}: {}", r.name, if r.enabled { "on" } else { "off" }), false),
        Err(e) => note(app, &e, true),
    }
}

fn delete(app: &mut App, i: usize) {
    let Some(name) = rules(app).get(i).map(|r| r.name.clone()) else { return };
    match run(app, vec![(name.clone(), None, None)]) {
        Ok(()) => {
            note(app, &format!("{name} removed · luneo undo brings it back"), false);
            let n = rules(app).len();
            let p = &mut app.ui.setup.wm.rules;
            p.sel = p.sel.min(n);
        }
        Err(e) => note(app, &e, true),
    }
}

// ---------------------------------------------------------------------------------------------
// Form

fn push_unique(v: &mut Vec<String>, s: &str) {
    if !s.is_empty() && !v.iter().any(|x| x == s) {
        v.push(s.to_string());
    }
}

/// Open windows, the focused one first.
fn windows(app: &App) -> Vec<(String, String)> {
    let st = &app.core.wm;
    let mut w: Vec<&crate::wmc::Window> = st.windows.iter().filter(|w| !w.app_id.is_empty()).collect();
    w.sort_by_key(|w| w.id != st.focus.0);
    w.into_iter().map(|w| (w.app_id.clone(), w.title.clone())).collect()
}

fn form_for(app: &App, i: Option<usize>) -> Form {
    let r = i.and_then(|i| rules(app).get(i));
    // A workspace's folder, or 1–9: that workspace of the monitor the window opens on.
    let mut workspaces = Vec::new();
    for ws in &app.core.wm.workspaces {
        push_unique(&mut workspaces, &ws.name);
    }
    for n in 1..=9 {
        push_unique(&mut workspaces, &n.to_string());
    }
    let mut outputs = Vec::new();
    for o in app.output_names() {
        push_unique(&mut outputs, &o);
    }
    for o in &app.core.config.output {
        push_unique(&mut outputs, &o.name);
    }
    for r in rules(app) {
        push_unique(&mut workspaces, r.workspace.as_deref().unwrap_or_default());
        push_unique(&mut outputs, r.output.as_deref().unwrap_or_default());
    }
    let pat = |p: &Option<Pattern>| p.as_ref().map(|p| p.as_str().to_string()).unwrap_or_default();
    Form {
        orig: r.map(|r| r.name.clone()),
        name: r.map(|r| r.name.clone()).unwrap_or_default(),
        app_id: r.map(|r| pat(&r.matches.app_id)).unwrap_or_default(),
        title: r.map(|r| pat(&r.matches.title)).unwrap_or_default(),
        workspace: r.and_then(|r| r.workspace.clone()).unwrap_or_default(),
        output: r.and_then(|r| r.output.clone()).unwrap_or_default(),
        size: r.and_then(|r| r.size).map(|s| s.to_string()).unwrap_or_default(),
        fullscreen: r.and_then(|r| r.fullscreen),
        floating: r.and_then(|r| r.floating),
        super_keys: r.and_then(|r| r.super_keys),
        tearing: r.and_then(|r| r.tearing),
        blur: r.and_then(|r| r.blur),
        enabled: r.is_none_or(|r| r.enabled),
        windows: windows(app),
        workspaces,
        outputs,
        ..Form::default()
    }
}

fn regex_escape(s: &str) -> String {
    let mut o = String::new();
    for c in s.chars() {
        if "\\.+*?()|[]{}^$".contains(c) {
            o.push('\\');
        }
        o.push(c);
    }
    o
}

/// A rule name from an app id: lower case, other characters as '-'.
fn name_of(app_id: &str) -> String {
    let n: String = app_id.to_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    let n = n.trim_matches('-').to_string();
    if n.is_empty() { "rule".into() } else { n }
}

/// The rule the form describes; the error names the field. `taken`: names of the other rules.
fn form_rule(f: &Form, taken: &[&str]) -> Result<WindowRule, (F, String)> {
    // The name as typed (rules are looked up by their exact name); only an empty one is refused.
    let name = f.name.as_str();
    if name.trim().is_empty() {
        return Err((F::Name, "the rule needs a name".into()));
    }
    if taken.contains(&name) {
        return Err((F::Name, format!("there is already a rule named {name}")));
    }
    // A regex is taken as typed: spaces may be part of it.
    let pat = |s: &str, f: F| -> Result<Option<Pattern>, (F, String)> {
        if s.trim().is_empty() {
            return Ok(None);
        }
        Pattern::new(s).map(Some).map_err(|e| (f, e))
    };
    let matches = Match { app_id: pat(&f.app_id, F::AppId)?, title: pat(&f.title, F::Title)? };
    if matches.app_id.is_none() && matches.title.is_none() {
        return Err((F::AppId, "give an app id or a title (otherwise the rule matches every window)".into()));
    }
    let opt = |s: &str| Some(s.trim().to_string()).filter(|s| !s.is_empty());
    let size = match f.size.trim() {
        "" => None,
        s => Some(Size::from_str(s).map_err(|e| (F::Size, e))?),
    };
    Ok(WindowRule {
        name: name.to_string(),
        enabled: f.enabled,
        matches,
        workspace: opt(&f.workspace),
        output: opt(&f.output),
        fullscreen: f.fullscreen,
        floating: f.floating,
        size,
        super_keys: f.super_keys,
        tearing: f.tearing,
        blur: f.blur,
    })
}

fn save(app: &mut App, f: &Form) -> Result<String, (F, String)> {
    let orig = f.orig.as_deref();
    let taken: Vec<&str> = rules(app).iter().map(|r| r.name.as_str()).filter(|n| Some(*n) != orig).collect();
    let rule = form_rule(f, &taken)?;
    // Where the old rule is now (the file may have changed while the form was open).
    let at = orig.and_then(|o| rules(app).iter().position(|r| r.name == o));
    let changes = match (orig, at) {
        // Renamed: the old name goes, the new one takes its place in the list.
        (Some(old), Some(i)) if old != rule.name => vec![(old.to_string(), None, None), (rule.name.clone(), Some(&rule), Some(i))],
        _ => vec![(rule.name.clone(), Some(&rule), None)],
    };
    run(app, changes).map_err(|e| (F::Buttons, e))?;
    Ok(rule.name)
}

/// The next value of a cycling field: workspace / output choices ("" first), yes / no / not set.
fn cycle(f: &mut Form, field: F, d: i64) {
    let step = |list: &[String], cur: &str| -> String {
        let all: Vec<&str> = std::iter::once("").chain(list.iter().map(String::as_str)).collect();
        let i = all.iter().position(|s| *s == cur.trim()).map_or(0, |i| i as i64);
        all[(i + d).rem_euclid(all.len() as i64) as usize].to_string()
    };
    let tri = |v: Option<bool>| -> Option<bool> {
        let all = [None, Some(true), Some(false)];
        let i = all.iter().position(|x| *x == v).unwrap_or(0) as i64;
        all[(i + d).rem_euclid(3) as usize]
    };
    match field {
        F::Workspace => f.workspace = step(&f.workspaces, &f.workspace),
        F::Output => f.output = step(&f.outputs, &f.output),
        F::Fullscreen => f.fullscreen = tri(f.fullscreen),
        F::Floating => f.floating = tri(f.floating),
        F::Tearing => f.tearing = tri(f.tearing),
        F::Blur => f.blur = tri(f.blur),
        F::SuperKeys => {
            let i = SUPER.iter().position(|x| *x == f.super_keys).unwrap_or(0) as i64;
            f.super_keys = SUPER[(i + d).rem_euclid(SUPER.len() as i64) as usize];
        }
        F::Enabled => f.enabled = !f.enabled,
        F::FromWindow if !f.windows.is_empty() => f.pick = (f.pick as i64 + d).rem_euclid(f.windows.len() as i64) as usize,
        F::Buttons => f.button = 1 - f.button.min(1),
        _ => {}
    }
}

fn fill_from_window(app: &mut App, f: &mut Form) {
    let Some((app_id, title)) = f.windows.get(f.pick).cloned() else {
        note(app, "no open windows", true);
        return;
    };
    f.app_id = format!("^{}$", regex_escape(&app_id));
    f.title = if title.is_empty() { String::new() } else { format!("^{}$", regex_escape(&title)) };
    if f.name.trim().is_empty() {
        let base = name_of(&app_id);
        let taken: Vec<&str> = rules(app).iter().map(|r| r.name.as_str()).collect();
        f.name = (1..).map(|n| if n == 1 { base.clone() } else { format!("{base}-{n}") }).find(|n| !taken.contains(&n.as_str())).unwrap_or(base);
    }
    f.error = None;
    note(app, "app id and title filled in: clear the title to match every window of the app", false);
}

fn form_key(app: &mut App, k: &KeyIn) {
    let Some(mut f) = app.ui.setup.wm.rules.form.take() else { return };
    let typed = k.text.as_deref().filter(|t| !t.is_empty() && !t.chars().any(char::is_control) && !k.ctrl && !k.alt);
    let field = FIELDS[f.field];
    match k.sym {
        Keysym::Escape => {
            note(app, "", false);
            return;
        }
        Keysym::Down | Keysym::Tab => f.field = (f.field + 1).min(FIELDS.len() - 1),
        Keysym::Up | Keysym::ISO_Left_Tab => f.field = f.field.saturating_sub(1),
        Keysym::Left | Keysym::Right if !matches!(field, F::Name | F::AppId | F::Title | F::Size) => {
            cycle(&mut f, field, if k.sym == Keysym::Right { 1 } else { -1 });
        }
        Keysym::space if matches!(field, F::Fullscreen | F::Floating | F::SuperKeys | F::Tearing | F::Blur | F::Enabled) => cycle(&mut f, field, 1),
        Keysym::Return | Keysym::KP_Enter if field == F::FromWindow => fill_from_window(app, &mut f),
        Keysym::Return | Keysym::KP_Enter if field == F::Buttons && f.button == 1 => {
            note(app, "", false);
            return;
        }
        Keysym::Return | Keysym::KP_Enter => match save(app, &f) {
            Ok(name) => {
                note(app, &format!("{name} saved"), false);
                let i = rules(app).iter().position(|r| r.name == name);
                let p = &mut app.ui.setup.wm.rules;
                p.sel = i.map_or(p.sel, |i| i + 1);
                return;
            }
            Err((at, e)) => {
                note(app, &e, true);
                if let Some(i) = FIELDS.iter().position(|x| *x == at).filter(|_| at != F::Buttons) {
                    f.field = i;
                }
                f.error = Some((at, e));
            }
        },
        Keysym::BackSpace if is_text(field) => {
            f.text(field).map(String::pop);
            f.error = None;
        }
        Keysym::u if k.ctrl && is_text(field) => {
            f.text(field).map(String::clear);
            f.error = None;
        }
        _ => match (typed, f.text(field)) {
            (Some(t), Some(s)) => {
                s.push_str(t);
                f.error = None;
            }
            _ => {
                app.ui.setup.wm.rules.form = Some(f);
                return;
            }
        },
    }
    app.ui.setup.wm.rules.form = Some(f);
}

// ---------------------------------------------------------------------------------------------
// Input

pub fn key(app: &mut App, k: &KeyIn) -> bool {
    if app.ui.setup.wm.rules.form.is_some() {
        form_key(app, k);
        return true;
    }
    let n = rules(app).len() + 1;
    let p = &mut app.ui.setup.wm.rules;
    match k.sym {
        Keysym::Down => p.sel = (p.sel + 1).min(n - 1),
        Keysym::Up => p.sel = p.sel.saturating_sub(1),
        Keysym::Page_Down => p.sel = (p.sel + 12).min(n - 1),
        Keysym::Page_Up => p.sel = p.sel.saturating_sub(12),
        Keysym::Return | Keysym::KP_Enter => {
            let f = form_for(app, selected_rule(app));
            app.ui.setup.wm.rules.form = Some(f);
        }
        Keysym::space => match selected_rule(app) {
            Some(i) => toggle(app, i),
            None => return false,
        },
        Keysym::Delete => match selected_rule(app) {
            Some(i) => delete(app, i),
            None => return false,
        },
        _ => return false,
    }
    true
}

/// ← on the page: a step back on a form's choice; false (back to the navigation) on the list.
pub fn left(app: &mut App) -> bool {
    if app.ui.setup.wm.rules.form.is_none() {
        return false;
    }
    let k = KeyIn { sym: Keysym::Left, text: None, ctrl: false, shift: false, alt: false, logo: false, code: 0 };
    form_key(app, &k);
    true
}

/// Form clicks: SetupField(field); buttons SetupField(1000 + b).
pub fn click(app: &mut App, hit: &Hit) {
    let enter = KeyIn { sym: Keysym::Return, text: None, ctrl: false, shift: false, alt: false, logo: false, code: 0 };
    match *hit {
        Hit::SetupRow(r) if app.ui.setup.wm.rules.form.is_none() => {
            let again = app.ui.setup.wm.rules.sel == r;
            app.ui.setup.wm.rules.sel = r;
            if again {
                let f = form_for(app, selected_rule(app));
                app.ui.setup.wm.rules.form = Some(f);
            }
        }
        Hit::SetupField(i) => {
            let Some(f) = app.ui.setup.wm.rules.form.as_mut() else { return };
            if i >= 1000 {
                f.field = FIELDS.len() - 1;
                f.button = i - 1000;
                form_key(app, &enter);
            } else if i < FIELDS.len() {
                let again = f.field == i;
                f.field = i;
                match FIELDS[i] {
                    F::FromWindow if again => form_key(app, &enter),
                    x if again && !is_text(x) => cycle(f, x, 1),
                    _ => {}
                }
            }
        }
        _ => {}
    }
}

pub fn scroll(app: &mut App, delta: i64) {
    if app.ui.setup.wm.rules.form.is_some() {
        return;
    }
    let n = rules(app).len() + 1;
    let p = &mut app.ui.setup.wm.rules;
    p.sel = (p.sel as i64 + delta).clamp(0, n as i64 - 1) as usize;
}

pub fn closed(app: &mut App) {
    app.ui.setup.wm.rules.form = None;
}

pub fn hint(app: &App) -> &'static str {
    match &app.ui.setup.wm.rules.form {
        Some(f) => match FIELDS[f.field] {
            F::FromWindow => "←→ choose a window · enter fill in · ↑↓ line · esc cancel",
            F::Workspace | F::Output => "←→ choose or type · ↑↓ line · enter save · esc cancel",
            F::Fullscreen | F::Floating | F::Enabled => "space or ←→ change · ↑↓ line · enter save · esc cancel",
            F::Tearing => "a fullscreen game that asks for it shows frames at once (may tear) · space or ←→ change",
            F::Blur => "the desktop background shows blurred where the window is translucent · space or ←→ change",
            F::SuperKeys => "who gets Super combinations while the app holds back shortcuts · space or ←→ change",
            F::Buttons => "←→ choose · enter · esc cancel",
            _ => "type · ↑↓ line · enter save · esc cancel",
        },
        None => "↑↓ move · enter edit · space on/off · del remove · tab sections",
    }
}

pub fn state(app: &App) -> Json {
    let p = &app.ui.setup.wm.rules;
    json!({
        "rules": rules(app).iter().map(|r| json!({ "name": r.name, "enabled": r.enabled, "summary": summary(r) })).collect::<Vec<_>>(),
        "selected": selected_rule(app).and_then(|i| rules(app).get(i)).map(|r| r.name.clone()),
        "form": p.form.as_ref().map(|f| json!({
            "field": label(FIELDS[f.field]),
            "editing": f.orig.clone(),
            "values": FIELDS.iter().filter(|x| !matches!(x, F::FromWindow | F::Buttons)).map(|x| (label(*x).to_string(), json!(f.value(*x)))).collect::<serde_json::Map<_, _>>(),
            "window": f.windows.get(f.pick).map(|(a, t)| format!("{a} — {t}")),
            "windows": f.windows.len(),
            "error": f.error.as_ref().map(|(x, e)| format!("{}: {e}", label(*x))),
        })),
    })
}

pub fn snapshot_state(app: &mut App, edit: bool) {
    let has = !rules(app).is_empty();
    let p = &mut app.ui.setup.wm.rules;
    p.reset_view();
    p.sel = if has { 1 } else { 0 };
    if edit {
        let mut f = form_for(app, has.then_some(0));
        f.field = 1;
        app.ui.setup.wm.rules.form = Some(f);
    }
}

// ---------------------------------------------------------------------------------------------
// Paint

#[allow(clippy::too_many_arguments)]
pub fn paint(c: &mut Canvas, t: &Theme, app: &App, lx: f32, y: f32, lw: f32, h: f32, hits: &mut Hits) {
    let p = &app.ui.setup.wm.rules;
    if let Some(f) = &p.form {
        return paint_form(c, t, f, lx, y, lw, h, hits);
    }
    let bf = ui(t, t.fs_body, false);
    let sf = ui(t, t.fs_small, false);
    let nf = num_font(t, t.fs_small);
    let list = rules(app);
    let n = list.len() + 1;
    let list_h = h - DETAIL_H;
    let sel = p.sel.min(n - 1);
    let rows_fit = ((list_h - 12.0) / ROW_H).max(1.0) as usize;
    let mut first = p.scroll.get();
    if sel < first {
        first = sel;
    } else if sel >= first + rows_fit {
        first = sel + 1 - rows_fit;
    }
    p.scroll.set(first);
    let mut ry = y + 6.0;
    for li in (0..n).skip(first).take(rows_fit) {
        let is_sel = li == sel;
        let cy = ry + ROW_H / 2.0;
        if is_sel {
            selection(c, t, lx, ry, lw, ROW_H);
        }
        hits.push(lx, ry, lw, ROW_H, Hit::SetupRow(li));
        match li.checked_sub(1).and_then(|i| list.get(i)) {
            None => {
                c.text(lx + 36.0, cy, "+  Add a window rule", ui(t, t.fs_body, is_sel), t.accent);
            }
            Some(r) => {
                let off = !r.enabled;
                c.rrect(lx + 20.0, cy - 3.0, 6.0, 6.0, 3.0, if off { t.faint } else { t.accent });
                let mut right = lx + lw - 20.0;
                if off {
                    let ow = c.measure("off", sf);
                    c.text(right - ow, cy, "off", sf, t.faint);
                    right -= ow + 12.0;
                }
                let name_f = ui(t, t.fs_body, is_sel);
                let name_w = c.measure(&r.name, name_f).min(lw * 0.35);
                let sm = fit(c, &summary(r), nf, right - (lx + 36.0 + name_w + 24.0));
                let sw = c.measure(&sm, nf);
                c.text(right - sw, cy, &sm, nf, if off { t.faint } else { t.muted });
                let tl = fit(c, &r.name, name_f, name_w);
                c.text(lx + 36.0, cy, &tl, name_f, if off { t.faint } else { t.text });
            }
        }
        ry += ROW_H;
    }
    let dy = y + list_h;
    c.rect(lx + 20.0, dy, lw - 40.0, t.border.max(1.0), t.line);
    let (l1, l2) = match sel.checked_sub(1).and_then(|i| list.get(i)) {
        None => (
            "Rules match windows by app id and title (regexes over the whole text) when they open.".to_string(),
            "The first enabled rule that sets an effect decides it · rules apply in list order".to_string(),
        ),
        Some(r) => (summary(r), format!("{} · enter edit · space {} · del remove (luneo undo brings it back)", r.name, if r.enabled { "off" } else { "on" })),
    };
    let l1 = fit(c, &l1, num_font(t, t.fs_body), lw - 40.0);
    c.text(lx + 20.0, dy + 24.0, &l1, num_font(t, t.fs_body), t.text);
    let l2 = fit(c, &l2, sf, lw - 40.0);
    c.text(lx + 20.0, dy + 50.0, &l2, sf, t.faint);
    let _ = bf;
}

#[allow(clippy::too_many_arguments)]
fn paint_form(c: &mut Canvas, t: &Theme, f: &Form, lx: f32, y: f32, lw: f32, h: f32, hits: &mut Hits) {
    let bf = ui(t, t.fs_body, false);
    let sf = ui(t, t.fs_small, false);
    let nf = num_font(t, t.fs_body);
    let lf = ui(t, t.fs_label, false);
    let head = if f.orig.is_some() { "Edit window rule" } else { "New window rule" };
    c.text(lx + 20.0, y + 22.0, &upper(t, head), lf, t.faint);
    let row_h = 30.0;
    let label_w = 200.0;
    let vx = lx + 36.0 + label_w;
    let vw = lw - 56.0 - label_w;
    let mut ry = y + 34.0;
    // Keep the focused line visible on a low card.
    let avail = ((h - 90.0) / row_h) as usize;
    let skip = (f.field + 3).saturating_sub(avail.max(4));
    for (i, &field) in FIELDS.iter().enumerate().skip(skip) {
        let headline = match field {
            F::Name => Some("Rule"),
            F::AppId => Some("Windows it matches"),
            F::Workspace => Some("What happens"),
            _ => None,
        };
        if let Some(hl) = headline {
            c.text(lx + 36.0, ry + SUB_H - 9.0, &upper(t, hl), lf, t.faint);
            ry += SUB_H;
        }
        let on = f.field == i;
        let cy = ry + row_h / 2.0;
        if field == F::Buttons {
            ry += 8.0;
            let cy = ry + row_h / 2.0;
            let mut x = lx + 36.0;
            for (b, label) in ["Save", "Cancel"].iter().enumerate() {
                let w = c.measure(label, bf) + 32.0;
                let focus = on && f.button == b;
                if b == 0 {
                    c.rrect(x, cy - 14.0, w, 28.0, t.radius.min(8.0), if focus { t.accent } else { t.surface_hi });
                    c.text(x + 16.0, cy, label, bf, if focus { t.on_accent } else { t.text });
                } else {
                    c.border(x, cy - 14.0, w, 28.0, t.radius.min(8.0), 1.0, if focus { t.accent } else { t.line_strong });
                    c.text(x + 16.0, cy, label, bf, t.text);
                }
                hits.push(x, cy - 14.0, w, 28.0, Hit::SetupField(1000 + b));
                x += w + 10.0;
            }
            if let Some((F::Buttons, e)) = &f.error {
                let e = fit(c, e, sf, lw - (x - lx) - 30.0);
                c.text(x + 10.0, cy, &e, sf, t.warn);
            }
            break;
        }
        if on {
            selection(c, t, lx, ry, lw, row_h);
        }
        hits.push(lx, ry, lw, row_h, Hit::SetupField(i));
        let accent = field == F::FromWindow;
        c.text(lx + 36.0, cy, label(field), ui(t, t.fs_body, on), if accent { t.accent } else { t.text });
        let err = f.error.as_ref().filter(|(x, _)| *x == field).map(|(_, e)| e.as_str());
        if is_text(field) {
            let text = f.value(field);
            c.border(vx, cy - 12.0, vw, 24.0, t.radius.min(6.0), 1.0, if err.is_some() { t.warn } else if on { t.accent } else { t.line });
            let shown = fit(c, &text, nf, vw - 24.0);
            let tw = c.text(vx + 10.0, cy, &shown, nf, t.text);
            if on {
                c.rect(vx + 10.0 + tw + 1.0, cy - t.fs_body * 0.65, 1.5, t.fs_body * 1.3, t.accent);
            }
            let placeholder = match field {
                F::AppId => "regex, e.g. ^firefox$",
                F::Title => "regex over the whole title; empty: any",
                F::Workspace => "none · ←→ workspaces",
                F::Output => "none · ←→ outputs",
                F::Size => "WxH, floating windows",
                _ => "",
            };
            if text.is_empty() && !placeholder.is_empty() {
                c.text(vx + 10.0 + tw + 6.0, cy, placeholder, sf, t.faint);
            }
            if let Some(e) = err {
                let e = fit(c, e, sf, vw);
                c.text(vx, cy + 20.0, &e, sf, t.warn);
                ry += 16.0;
            }
        } else {
            let v = match field {
                F::FromWindow => match f.windows.get(f.pick.min(f.windows.len().saturating_sub(1))) {
                    Some((a, ti)) => format!("‹ {a} — {ti} ›"),
                    None => "no open windows".into(),
                },
                F::Enabled => String::new(),
                _ => format!("‹ {} ›", f.value(field)),
            };
            if field == F::Enabled {
                crate::setup_idle::toggle(c, t, vx, cy, f.enabled);
            } else {
                let v = fit(c, &v, nf, vw);
                c.text(vx, cy, &v, nf, if on { t.text } else { t.muted });
            }
        }
        ry += row_h;
    }
}

#[cfg(test)]
mod tests;
