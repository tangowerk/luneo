
//! Setup → Autostart, Environment (M12e, SPEC 2026-12-05): luneo's defaults merged with the
//! user's `[[hypr.exec]]` / `[hypr.env]` (luneod applies them on luneo-wm, see sessenv), edited in
//! a small form. Autostart goes through the `hypr.entries` action, environment variables through
//! `config.set` / `config.unset` (`NAME = false` turns a default off). Everything is journalled
//! (`luneo undo`).

use std::cell::Cell;

use luneo_render::Canvas;
use serde_json::{Value as Json, json};
use smithay_client_toolkit::seat::keyboard::Keysym;
use toml::{Table, Value};

use crate::app::{App, KeyIn};
use crate::panel::{Hit, Hits};
use crate::setup::{DETAIL_H, ROW_H, fit, note, num_font, selection, ui, upper};
use crate::theme::Theme;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Which {
    Autostart,
    Env,
}

impl Which {
    fn section(self) -> &'static str {
        match self {
            Which::Autostart => "exec",
            Which::Env => "env",
        }
    }
    fn field(self) -> &'static str {
        match self {
            Which::Autostart => "cmd",
            Which::Env => "name",
        }
    }
    fn noun(self) -> &'static str {
        match self {
            Which::Autostart => "autostart command",
            Which::Env => "variable",
        }
    }
    fn key_label(self) -> &'static str {
        match self {
            Which::Autostart => "Command",
            Which::Env => "Name",
        }
    }
}

/// The page for a setup navigation id.
pub fn which(nav: &str) -> Option<Which> {
    Some(match nav {
        "autostart" => Which::Autostart,
        "env" => Which::Env,
        _ => return None,
    })
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum St {
    Default,
    Changed,
    Added,
    Off,
}

#[derive(Clone, Debug)]
struct Row {
    key: String,
    entry: Table,
    st: St,
}

#[derive(Clone, Debug, PartialEq)]
enum LKind {
    /// The entry's key (name, workspace, command, variable name).
    Key,
    /// The variable's value (Env).
    Value,
    Buttons,
}

#[derive(Clone, Debug)]
struct Line {
    kind: LKind,
    text: String,
}

#[derive(Clone, Debug)]
struct Form {
    which: Which,
    /// Key of the edited entry; None: new.
    orig: Option<String>,
    lines: Vec<Line>,
    field: usize,
    button: usize,
}

#[derive(Default)]
pub struct Page {
    which: Option<Which>,
    rows: Vec<Row>,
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
        self.form = None;
    }
}

// ---------------------------------------------------------------------------------------------
// Rows

/// Entries by key.
type Keyed = Vec<(String, Table)>;

fn defaults_and_user(app: &App, w: Which) -> Result<(Keyed, Keyed), String> {
    let defaults = crate::hyprconf::defaults()?;
    let user = &app.core.config.hypr;
    if w == Which::Env {
        let pairs = |t: Option<&Value>| -> Keyed {
            t.and_then(Value::as_table)
                .map(|t| {
                    t.iter()
                        .map(|(k, v)| {
                            let mut e = Table::new();
                            e.insert("value".into(), v.clone());
                            (k.clone(), e)
                        })
                        .collect()
                })
                .unwrap_or_default()
        };
        return Ok((pairs(defaults.get("env")), pairs(user.get("env"))));
    }
    let keyed = |t: Option<&Value>| -> Keyed {
        t.map(crate::hyprconf::list)
            .unwrap_or_default()
            .into_iter()
            .map(|e| (e.get(w.field()).and_then(Value::as_str).unwrap_or_default().to_string(), e))
            .collect()
    };
    Ok((keyed(defaults.get(w.section())), keyed(user.get(w.section()))))
}

fn is_off(w: Which, e: &Table) -> bool {
    if w == Which::Env {
        e.get("value").and_then(Value::as_bool) == Some(false)
    } else {
        e.get("enabled").and_then(Value::as_bool) == Some(false)
    }
}

/// Rebuilds the rows of the page for setup's current navigation entry.
pub fn load(app: &mut App, nav: &str) {
    let Some(w) = which(nav) else {
        app.ui.setup.lists.which = None;
        return;
    };
    let (defaults, user) = match defaults_and_user(app, w) {
        Ok(x) => x,
        Err(e) => {
            app.ui.setup.lists.error = Some(e);
            return;
        }
    };
    let mut rows = Vec::new();
    for (k, d) in &defaults {
        match user.iter().find(|(uk, _)| uk == k) {
            None => rows.push(Row { key: k.clone(), entry: d.clone(), st: St::Default }),
            Some((_, u)) if is_off(w, u) => rows.push(Row { key: k.clone(), entry: d.clone(), st: St::Off }),
            Some((_, u)) => rows.push(Row { key: k.clone(), entry: u.clone(), st: St::Changed }),
        }
    }
    for (k, u) in user.iter().filter(|(k, u)| !is_off(w, u) && !defaults.iter().any(|(dk, _)| dk == k)) {
        rows.push(Row { key: k.clone(), entry: u.clone(), st: St::Added });
    }
    let p = &mut app.ui.setup.lists;
    if p.which != Some(w) {
        p.sel = 0;
        p.scroll.set(0);
        p.form = None;
    }
    p.which = Some(w);
    p.rows = rows;
    p.error = None;
}

/// luneo.toml changed: rebuild the rows of a loaded page.
pub fn config_changed(app: &mut App, nav: &str) {
    if app.ui.setup.lists.which.is_some() {
        load(app, nav);
    }
}

fn query(app: &App) -> String {
    app.ui.pal.open.as_ref().map(|p| p.query.trim().to_lowercase()).unwrap_or_default()
}

/// Display text of a TOML value: strings bare, the rest inline TOML.
fn show(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        v => inline(v),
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

fn title(r: &Row) -> String {
    r.key.clone()
}

/// Summary on the right: the variable's value.
fn summary(w: Which, e: &Table) -> String {
    match w {
        Which::Env => e.get("value").map(show).unwrap_or_default(),
        Which::Autostart => String::new(),
    }
}

/// Visible list: None is the "Add" line, then row indices.
fn shown(app: &App) -> Vec<Option<usize>> {
    let p = &app.ui.setup.lists;
    let Some(w) = p.which else { return Vec::new() };
    let q = query(app);
    let words: Vec<&str> = q.split_whitespace().collect();
    let mut out = Vec::new();
    if words.is_empty() {
        out.push(None);
    }
    for (i, r) in p.rows.iter().enumerate() {
        if !words.is_empty() {
            let hay = format!("{} {}", title(r), summary(w, &r.entry)).to_lowercase();
            if !words.iter().all(|x| hay.contains(x)) {
                continue;
            }
        }
        out.push(Some(i));
    }
    out
}

/// Navigation counts (changed, total) of a page, read straight from the config.
pub fn counts(app: &App, nav: &str) -> (usize, usize) {
    let Some(w) = which(nav) else { return (0, 0) };
    let Ok((d, u)) = defaults_and_user(app, w) else { return (0, 0) };
    let total = d.len() + u.iter().filter(|(k, e)| !is_off(w, e) && !d.iter().any(|(dk, _)| dk == k)).count();
    (u.len(), total)
}

// ---------------------------------------------------------------------------------------------
// Changes

fn run(app: &mut App, nav: &str, w: Which, changes: Vec<(String, Option<Json>)>) -> Result<(), String> {
    let mut res = Ok(());
    if w == Which::Env {
        for (k, v) in changes {
            let call = match v {
                Some(v) => luneo_proto::Call { name: "config.set".into(), params: json!({ "key": format!("hypr.env.{k}"), "value": v }) },
                None => luneo_proto::Call { name: "config.unset".into(), params: json!({ "key": format!("hypr.env.{k}") }) },
            };
            if let Err(e) = crate::actions::run(app, call, false, false, true) {
                res = Err(e.message);
                break;
            }
        }
    } else {
        let ch: Vec<Json> = changes.into_iter().map(|(k, e)| json!({ "key": k, "entry": e })).collect();
        let call = luneo_proto::Call { name: "hypr.entries".into(), params: json!({ "section": w.section(), "changes": ch }) };
        res = crate::actions::run(app, call, false, false, true).map(|_| ()).map_err(|e| e.message);
    }
    load(app, nav);
    res
}

fn default_of(app: &App, w: Which, key: &str) -> Option<Table> {
    defaults_and_user(app, w).ok()?.0.into_iter().find(|(k, _)| k == key).map(|(_, e)| e)
}

/// Delete on a row: a default turns off, a user entry goes (back to the default).
fn reset(app: &mut App, nav: &str, i: usize) {
    let Some(w) = app.ui.setup.lists.which else { return };
    let Some(r) = app.ui.setup.lists.rows.get(i).cloned() else { return };
    let off = if w == Which::Env { json!(false) } else { json!({ w.field(): r.key, "enabled": false }) };
    let (change, msg) = match r.st {
        St::Default => (Some(off), "turned off"),
        St::Off => (None, "back on"),
        St::Changed => (None, "back to luneo's default"),
        St::Added => (None, "removed"),
    };
    match run(app, nav, w, vec![(r.key.clone(), change)]) {
        Ok(()) => note(app, &format!("{}: {msg}", title(&r)), false),
        Err(e) => note(app, &e, true),
    }
}

// ---------------------------------------------------------------------------------------------
// Form

fn form_for(app: &App, w: Which, row: Option<usize>) -> Form {
    let r = row.and_then(|i| app.ui.setup.lists.rows.get(i));
    let mut lines = vec![Line { kind: LKind::Key, text: r.map(|r| r.key.clone()).unwrap_or_default() }];
    let e = r.map(|r| r.entry.clone()).unwrap_or_default();
    if w == Which::Env {
        lines.push(Line { kind: LKind::Value, text: e.get("value").map(show).unwrap_or_default() });
    }
    lines.push(Line { kind: LKind::Buttons, text: String::new() });
    Form { which: w, orig: r.map(|r| r.key.clone()), lines, field: 0, button: 0 }
}

/// The form's entry (key, entry json).
fn form_entry(f: &Form) -> Result<(String, Json), String> {
    let key = f.lines.iter().find(|l| l.kind == LKind::Key).map(|l| l.text.trim().to_string()).unwrap_or_default();
    if key.is_empty() {
        return Err(format!("the {} needs a {}", f.which.noun(), f.which.key_label().to_lowercase()));
    }
    if f.which == Which::Env {
        if key.contains(['.', ' ', '=']) {
            return Err("a variable name has no dots, spaces or =".into());
        }
        let v = f.lines.iter().find(|l| l.kind == LKind::Value).map(|l| l.text.clone()).unwrap_or_default();
        return Ok((key, json!(v)));
    }
    Ok((key.clone(), json!({ f.which.field(): key })))
}

fn save(app: &mut App, nav: &str, f: &Form) -> Result<String, String> {
    let w = f.which;
    let (key, entry) = form_entry(f)?;
    let to_toml = |j: &Json| -> Option<Value> { serde_json::from_value::<Value>(j.clone()).ok() };
    let mut changes = Vec::new();
    // Equal to luneo's default: no user entry.
    let def = default_of(app, w, &key);
    let same = def.as_ref().is_some_and(|d| {
        if w == Which::Env { d.get("value").and_then(|v| to_toml(&entry).map(|e| &e == v)).unwrap_or(false) } else { to_toml(&entry).as_ref() == Some(&Value::Table(d.clone())) }
    });
    changes.push((key.clone(), (!same).then_some(entry)));
    if let Some(old) = f.orig.as_ref().filter(|o| **o != key) {
        // Renamed: the old key goes (a default under it is turned off).
        let off = if w == Which::Env { json!(false) } else { json!({ w.field(): old, "enabled": false }) };
        changes.push((old.clone(), default_of(app, w, old).map(|_| off)));
    }
    run(app, nav, w, changes)?;
    Ok(key)
}

fn editable(k: &LKind) -> bool {
    matches!(k, LKind::Key | LKind::Value)
}

fn form_key(app: &mut App, nav: &str, k: &KeyIn) {
    let Some(mut f) = app.ui.setup.lists.form.take() else { return };
    let typed = k.text.as_deref().filter(|t| !t.is_empty() && !t.chars().any(char::is_control) && !k.ctrl && !k.alt);
    let n = f.lines.len();
    let kind = f.lines[f.field].kind.clone();
    match k.sym {
        Keysym::Escape => {
            note(app, "", false);
            return;
        }
        Keysym::Down | Keysym::Tab => f.field = (f.field + 1).min(n - 1),
        Keysym::Up | Keysym::ISO_Left_Tab => f.field = f.field.saturating_sub(1),
        Keysym::Left | Keysym::Right if kind == LKind::Buttons => f.button = 1 - f.button.min(1),
        Keysym::Return | Keysym::KP_Enter if kind == LKind::Buttons && f.button == 1 => {
            note(app, "", false);
            return;
        }
        Keysym::Return | Keysym::KP_Enter => match save(app, nav, &f) {
            Ok(key) => {
                note(app, &format!("{} saved", key), false);
                if let Some(p) = app.ui.pal.open.as_mut() {
                    p.query.clear();
                    p.cursor = 0;
                }
                let list = shown(app);
                let pg = &mut app.ui.setup.lists;
                if let Some(pos) = list.iter().position(|e| e.is_some_and(|i| pg.rows[i].key == key)) {
                    pg.sel = pos;
                }
                return;
            }
            Err(e) => note(app, &e, true),
        },

        Keysym::BackSpace if editable(&kind) => {
            f.lines[f.field].text.pop();
        }
        Keysym::u if k.ctrl && editable(&kind) => f.lines[f.field].text.clear(),
        _ => {
            if let Some(t) = typed.filter(|_| editable(&kind)) {
                f.lines[f.field].text.push_str(t);
            }
        }
    }
    app.ui.setup.lists.form = Some(f);
}

// ---------------------------------------------------------------------------------------------
// Input

pub fn key(app: &mut App, nav: &str, k: &KeyIn) -> bool {
    if app.ui.setup.lists.form.is_some() {
        form_key(app, nav, k);
        return true;
    }
    let Some(w) = app.ui.setup.lists.which else { return false };
    let list = shown(app);
    let p = &mut app.ui.setup.lists;
    let n = list.len();
    match k.sym {
        Keysym::Down => p.sel = (p.sel + 1).min(n.saturating_sub(1)),
        Keysym::Up => p.sel = p.sel.saturating_sub(1),
        Keysym::Page_Down => p.sel = (p.sel + 12).min(n.saturating_sub(1)),
        Keysym::Page_Up => p.sel = p.sel.saturating_sub(12),
        Keysym::Return | Keysym::KP_Enter => {
            let row = list.get(p.sel).copied().flatten();
            let f = form_for(app, w, row);
            app.ui.setup.lists.form = Some(f);
        }
        Keysym::Delete => {
            if let Some(Some(i)) = list.get(p.sel) {
                reset(app, nav, *i);
            }
        }
        _ => return false,
    }
    true
}

pub fn click(app: &mut App, nav: &str, hit: &Hit) {
    match *hit {
        Hit::SetupRow(r) => {
            let p = &app.ui.setup.lists;
            let again = p.sel == r && p.form.is_none();
            app.ui.setup.lists.sel = r;
            if again && let Some(w) = app.ui.setup.lists.which {
                let row = shown(app).get(r).copied().flatten();
                let f = form_for(app, w, row);
                app.ui.setup.lists.form = Some(f);
            }
        }
        Hit::SetupField(i) => {
            let Some(f) = app.ui.setup.lists.form.as_mut() else { return };
            let enter = KeyIn { sym: Keysym::Return, text: None, ctrl: false, shift: false, alt: false, logo: false, code: 0 };
            if i >= 1000 {
                // Buttons: 1000 save, 1001 cancel.
                f.field = f.lines.len() - 1;
                f.button = i - 1000;
                form_key(app, nav, &enter);
            } else if i < f.lines.len() {
                let again = f.field == i;
                f.field = i;
                if again && !editable(&f.lines[i].kind) {
                    form_key(app, nav, &enter);
                }
            }
        }
        _ => {}
    }
}

pub fn scroll(app: &mut App, delta: i64) {
    if app.ui.setup.lists.form.is_some() {
        return;
    }
    let n = shown(app).len();
    let p = &mut app.ui.setup.lists;
    p.sel = (p.sel as i64 + delta).clamp(0, n.saturating_sub(1) as i64) as usize;
}

pub fn query_changed(app: &mut App) {
    let p = &mut app.ui.setup.lists;
    p.sel = 0;
    p.scroll.set(0);
}

pub fn closed(app: &mut App) {
    app.ui.setup.lists.form = None;
}

pub fn hint(app: &App) -> &'static str {
    match &app.ui.setup.lists.form {
        Some(f) => match &f.lines[f.field].kind {
            LKind::Buttons => "←→ choose · enter · esc cancel",
            _ => "type · ↑↓ line · enter save · esc cancel",
        },
        None => "↑↓ move · enter edit · del off / reset · type to filter · tab sections · esc back",
    }
}

pub fn state(app: &App) -> Json {
    let p = &app.ui.setup.lists;
    let list = shown(app);
    let sel = list.get(p.sel).copied().flatten().and_then(|i| p.rows.get(i)).map(|r| r.key.clone());
    json!({
        "page": p.which.map(|w| w.section()),
        "rows": p.rows.len(),
        "changed": p.rows.iter().filter(|r| r.st != St::Default).count(),
        "selected": sel,
        "form": p.form.as_ref().map(|f| json!({
            "field": f.field,
            "lines": f.lines.iter().map(|l| format!("{:?} = {}", l.kind, l.text)).collect::<Vec<_>>(),
        })),
        "error": p.error,
    })
}

/// Snapshot: the page's list, or (`edit`) the form of its first entry.
pub fn snapshot_state(app: &mut App, nav: &str, edit: bool) {
    app.ui.setup.lists.which = None;
    load(app, nav);
    let p = &mut app.ui.setup.lists;
    p.sel = 1;
    if edit && let Some(w) = p.which {
        let row = shown(app).get(1).copied().flatten();
        let mut f = form_for(app, w, row);
        f.field = 1.min(f.lines.len() - 1);
        app.ui.setup.lists.form = Some(f);
    }
}

// ---------------------------------------------------------------------------------------------
// Paint

#[allow(clippy::too_many_arguments)]
pub fn paint(c: &mut Canvas, t: &Theme, app: &App, lx: f32, y: f32, lw: f32, h: f32, hits: &mut Hits) {
    let p = &app.ui.setup.lists;
    let bf = ui(t, t.fs_body, false);
    let sf = ui(t, t.fs_small, false);
    let Some(w) = p.which else { return };
    if let Some(e) = &p.error {
        c.text(lx + 20.0, y + 30.0, e, bf, t.warn);
        return;
    }
    if let Some(f) = &p.form {
        paint_form(c, t, f, lx, y, lw, h, hits);
        return;
    }
    let list_h = h - DETAIL_H;
    let list = shown(app);
    if list.is_empty() {
        c.text(lx + 20.0, y + 30.0, "Nothing matches", bf, t.muted);
        return;
    }
    let sel = p.sel.min(list.len() - 1);
    let rows_fit = ((list_h - 12.0) / ROW_H).max(1.0) as usize;
    let mut first = p.scroll.get();
    if sel < first {
        first = sel;
    } else if sel >= first + rows_fit {
        first = sel + 1 - rows_fit;
    }
    p.scroll.set(first);
    let mut ry = y + 6.0;
    for (li, e) in list.iter().enumerate().skip(first).take(rows_fit) {
        let is_sel = li == sel;
        let cy = ry + ROW_H / 2.0;
        if is_sel {
            selection(c, t, lx, ry, lw, ROW_H);
        }
        hits.push(lx, ry, lw, ROW_H, Hit::SetupRow(li));
        match e {
            None => {
                let art = if w.noun().starts_with('a') { "an" } else { "a" };
                c.text(lx + 36.0, cy, &format!("+  Add {art} {}", w.noun()), ui(t, t.fs_body, is_sel), t.accent);
            }
            Some(i) => {
                let r = &p.rows[*i];
                let off = r.st == St::Off;
                if r.st != St::Default {
                    c.rrect(lx + 20.0, cy - 3.0, 6.0, 6.0, 3.0, if off { t.faint } else { t.accent });
                }
                let nf = num_font(t, t.fs_small);
                let mut right = lx + lw - 20.0;
                if off {
                    let ow = c.measure("off", sf);
                    c.text(right - ow, cy, "off", sf, t.faint);
                    right -= ow + 12.0;
                }
                let name_f = ui(t, t.fs_body, is_sel);
                let tl = title(r);
                let sm_full = summary(w, &r.entry);
                let cap = if sm_full.is_empty() { right - lx - 48.0 } else { lw * 0.42 };
                let name_w = c.measure(&tl, name_f).min(cap);
                let sm = fit(c, &sm_full, nf, right - (lx + 36.0 + name_w + 24.0));
                let sw = c.measure(&sm, nf);
                c.text(right - sw, cy, &sm, nf, if off { t.faint } else { t.muted });
                let tl = fit(c, &tl, name_f, name_w);
                c.text(lx + 36.0, cy, &tl, name_f, if off { t.faint } else { t.text });
            }
        }
        ry += ROW_H;
    }

    // Detail strip.
    let dy = y + list_h;
    c.rect(lx, dy, lw, t.border.max(1.0), t.line);
    let mf = num_font(t, t.fs_small);
    let df = ui(t, t.fs_body, false);
    let (line1, line2) = match w {
        Which::Autostart => ("Commands run once when the session starts.", "Changes apply at the next login."),
        Which::Env => ("Environment variables for everything luneo starts.", "Changes reach programs started from now on."),
    };
    match list.get(sel).copied().flatten().and_then(|i| p.rows.get(i)) {
        None => {
            c.text(lx + 20.0, dy + 24.0, line1, df, t.text);
            c.text(lx + 20.0, dy + 50.0, line2, mf, t.faint);
        }
        Some(r) => {
            let right_w = 250.0;
            let s = fit(c, &summary(w, &r.entry), num_font(t, t.fs_body), lw - 40.0 - right_w);
            let s = if s.is_empty() { title(r) } else { s };
            c.text(lx + 20.0, dy + 24.0, &s, num_font(t, t.fs_body), t.text);
            // A variable luneo-wm doesn't take says why (sessenv, c-17).
            let why = (w == Which::Env).then(|| crate::sessenv::why_not(&r.key, r.st != St::Default)).flatten();
            c.text(lx + 20.0, dy + 50.0, why.unwrap_or(line2), mf, if why.is_some() { t.muted } else { t.faint });
            let (st, col) = match r.st {
                St::Default => ("luneo default · del turns it off", t.muted),
                St::Changed => ("● changed · del resets", t.accent),
                St::Added => ("● added · del removes", t.accent),
                St::Off => ("○ off · del turns it on", t.muted),
            };
            let sw = c.measure(st, mf);
            c.text(lx + lw - 20.0 - sw, dy + 24.0, st, mf, col);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_form(c: &mut Canvas, t: &Theme, f: &Form, lx: f32, y: f32, lw: f32, h: f32, hits: &mut Hits) {
    let bf = ui(t, t.fs_body, false);
    let nf = num_font(t, t.fs_body);
    let lf = ui(t, t.fs_label, false);
    let head = format!("{} {}", if f.orig.is_some() { "Edit" } else { "New" }, f.which.noun());
    c.text(lx + 20.0, y + 22.0, &upper(t, &head), lf, t.faint);
    let row_h = 30.0;
    let label_w = 230.0;
    let vx = lx + 36.0 + label_w;
    let vw = lw - 56.0 - label_w;
    let mut ry = y + 38.0;
    // Keep the focused line visible: skip lines from the top if needed.
    let avail = (h - 120.0) / row_h;
    let skip = (f.field as f32 + 3.0 - avail).max(0.0) as usize;
    for (i, l) in f.lines.iter().enumerate().skip(skip) {
        let on = f.field == i;
        let cy = ry + row_h / 2.0;
        if l.kind == LKind::Buttons {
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
            break;
        }
        if on {
            selection(c, t, lx, ry, lw, row_h);
        }
        hits.push(lx, ry, lw, row_h, Hit::SetupField(i));
        let label = match &l.kind {
            LKind::Key => f.which.key_label(),
            LKind::Value => "Value",
            LKind::Buttons => "",
        };
        c.text(lx + 36.0, cy, label, ui(t, t.fs_body, on), t.text);
        if editable(&l.kind) {
            c.border(vx, cy - 12.0, vw, 24.0, t.radius.min(6.0), 1.0, if on { t.accent } else { t.line });
            let shown = fit(c, &l.text, nf, vw - 24.0);
            let tw = c.text(vx + 10.0, cy, &shown, nf, t.text);
            if on {
                c.rect(vx + 10.0 + tw + 1.0, cy - t.fs_body * 0.65, 1.5, t.fs_body * 1.3, t.accent);
            }
        }

        ry += row_h;
    }
}
