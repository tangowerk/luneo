//! Setup → Keyboard layout (B-122, KC review 2026-12-11): the layouts by name with their
//! variant, more than one, and the key that switches between them. Stored as Hyprland's
//! `input:kb_layout`, `kb_variant` and the `grp:` part of `kb_options` in luneo.toml, written in
//! one journaled step (`keyboard.layout`).
//!
//! Enter on a layout (or "Add a layout") opens a picker that filters as you type; ‹ › choose
//! the variant and the switch key; Delete removes a layout.

use serde_json::{Value as Json, json};
use smithay_client_toolkit::seat::keyboard::Keysym;

use crate::app::{App, KeyIn};
use crate::panel::{Hit, Hits};
use crate::setup::{DETAIL_H, ROW_H, SUB_H, fit, note, selection, ui, upper};
use crate::theme::Theme;
use luneo_render::Canvas;

/// `Hit::SetupField(row * FIELDS + k)`: k = 0 ‹, 1 ›, 2 picker entry (row = entry index).
const FIELDS: usize = 4;
/// xkb allows four groups.
const MAX_LAYOUTS: usize = 4;
const RULES: &str = "/usr/share/X11/xkb/rules/base.lst";

/// Switch keys offered (xkb `grp:` options); Super+Space is left out: it opens luneo's panel.
const SWITCHES: &[(&str, &str)] = &[
    ("", "none (only the panel)"),
    ("grp:alt_shift_toggle", "Alt+Shift"),
    ("grp:ctrl_shift_toggle", "Ctrl+Shift"),
    ("grp:alt_space_toggle", "Alt+Space"),
    ("grp:ctrl_space_toggle", "Ctrl+Space"),
    ("grp:caps_toggle", "Caps Lock"),
    ("grp:shifts_toggle", "Both Shifts together"),
    ("grp:alt_caps_toggle", "Alt+Caps Lock"),
    ("grp:menu_toggle", "Menu key"),
    ("grp:rctrl_toggle", "Right Ctrl"),
];

#[derive(Default)]
pub struct Page {
    sel: usize,
    pick: Option<Pick>,
}

struct Pick {
    /// Layout index replaced, or None: add one.
    slot: Option<usize>,
    query: String,
    sel: usize,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Row {
    Layout(usize),
    Variant(usize),
    Add,
    Switch,
}

/// (code, name) of every xkb layout, and (layout, code, name) of every variant.
struct Xkb {
    layouts: Vec<(String, String)>,
    variants: Vec<(String, String, String)>,
}

fn xkb() -> &'static Xkb {
    static X: std::sync::OnceLock<Xkb> = std::sync::OnceLock::new();
    X.get_or_init(|| parse_rules(&std::fs::read_to_string(RULES).unwrap_or_default()))
}

fn parse_rules(text: &str) -> Xkb {
    let (mut layouts, mut variants) = (Vec::new(), Vec::new());
    let mut sec = "";
    for l in text.lines() {
        if let Some(s) = l.strip_prefix("! ") {
            sec = match s.trim() {
                "layout" => "layout",
                "variant" => "variant",
                _ => "",
            };
            continue;
        }
        let t = l.trim();
        let Some((code, rest)) = t.split_once(char::is_whitespace) else { continue };
        let rest = rest.trim();
        match sec {
            "layout" => layouts.push((code.to_string(), rest.to_string())),
            "variant" => {
                if let Some((lay, name)) = rest.split_once(": ") {
                    variants.push((lay.to_string(), code.to_string(), name.to_string()));
                }
            }
            _ => {}
        }
    }
    layouts.sort_by_key(|a| a.1.to_lowercase());
    Xkb { layouts, variants }
}

fn layout_name(code: &str) -> String {
    xkb().layouts.iter().find(|(c, _)| c == code).map_or_else(|| code.to_string(), |(_, n)| n.clone())
}

fn variants_of(layout: &str) -> Vec<(String, String)> {
    let mut v = vec![(String::new(), "default".to_string())];
    v.extend(xkb().variants.iter().filter(|(l, _, _)| l == layout).map(|(_, c, n)| (c.clone(), n.clone())));
    v
}

/// What luneo.toml asks for now (falling back to luneo's defaults): layouts with variants and
/// the options string. On luneo-wm its own `[input]` (W8), on Hyprland `[hypr.input]`.
fn current(app: &App) -> (Vec<(String, String)>, String) {
    let (lay, var, opts) = if crate::wmc::on(app) {
        let i = &app.core.config.input;
        (i.kb_layout.clone(), i.kb_variant.clone(), i.kb_options.clone())
    } else {
        let merged = crate::hyprconf::merged(&app.core.config.hypr).unwrap_or_default();
        let input = merged.get("input").and_then(|v| v.as_table());
        let get = |k: &str| input.and_then(|t| t.get(k)).and_then(|v| v.as_str()).unwrap_or("").to_string();
        (get("kb_layout"), get("kb_variant"), get("kb_options"))
    };
    parse_current(&lay, &var, opts)
}

fn parse_current(lay: &str, var: &str, opts: String) -> (Vec<(String, String)>, String) {
    let vars: Vec<&str> = var.split(',').collect();
    let mut v: Vec<(String, String)> = lay
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .enumerate()
        .map(|(i, l)| (l.to_string(), vars.get(i).map_or("", |s| s.trim()).to_string()))
        .collect();
    if v.is_empty() {
        v.push(("us".into(), String::new()));
    }
    (v, opts)
}

fn switch_of(opts: &str) -> String {
    opts.split(',').map(str::trim).find(|o| o.starts_with("grp:")).unwrap_or("").to_string()
}

/// The three option strings for `layouts` and the switch `grp` (other options kept).
fn values(layouts: &[(String, String)], opts: &str, grp: &str) -> (String, String, String) {
    let lay = layouts.iter().map(|(l, _)| l.as_str()).collect::<Vec<_>>().join(",");
    let var = if layouts.iter().all(|(_, v)| v.is_empty()) { String::new() } else { layouts.iter().map(|(_, v)| v.as_str()).collect::<Vec<_>>().join(",") };
    let mut o: Vec<String> = opts.split(',').map(str::trim).filter(|o| !o.is_empty() && !o.starts_with("grp:")).map(String::from).collect();
    if !grp.is_empty() && layouts.len() > 1 {
        o.push(grp.to_string());
    }
    (lay, var, o.join(","))
}

fn apply(app: &mut App, layouts: &[(String, String)], grp: &str, msg: &str) {
    let (_, opts) = current(app);
    let (lay, var, o) = values(layouts, &opts, grp);
    let call = luneo_proto::Call { name: "keyboard.layout".into(), params: json!({ "layout": lay, "variant": var, "options": o }) };
    match crate::actions::run(app, call, false, false, true) {
        Ok(_) => match app.core.hyprconf.error.clone() {
            Some(e) => note(app, &e, true),
            None => note(app, msg, false),
        },
        Err(e) => note(app, &e.message, true),
    }
}

fn rows(app: &App) -> Vec<Row> {
    let (l, _) = current(app);
    let mut v = Vec::new();
    for i in 0..l.len() {
        v.push(Row::Layout(i));
        v.push(Row::Variant(i));
    }
    if l.len() < MAX_LAYOUTS {
        v.push(Row::Add);
    }
    if l.len() > 1 {
        v.push(Row::Switch);
    }
    v
}

fn texts(r: Row) -> (String, String) {
    match r {
        Row::Layout(i) => (format!("Layout {}", i + 1), if i == 0 { "the one you start with".into() } else { "switch to it with the key below".into() }),
        Row::Variant(_) => ("  Variant".into(), "dead keys, other arrangements of the same layout".into()),
        Row::Add => ("Add a layout".into(), "type in another language, switch with a key".into()),
        Row::Switch => ("Switch layouts with".into(), "pressing it goes to the next layout".into()),
    }
}

pub fn search(_app: &App) -> Vec<crate::setup::SearchRow> {
    [("Layout 1", "keyboard layout language"), ("Add a layout", "second keyboard layout"), ("Switch layouts with", "key to switch keyboard layouts")]
        .iter()
        .enumerate()
        .map(|(row, (l, w))| crate::setup::SearchRow { row, label: l.to_string(), what: w.to_string() })
        .collect()
}

/// The layout picker is open (Tab and Esc belong to it).
pub fn picking(app: &App) -> bool {
    app.ui.setup.keyboard.pick.is_some()
}

pub fn select(app: &mut App, i: usize) {
    app.ui.setup.keyboard.sel = i;
}

pub fn load(app: &mut App, nav: &str) {
    if nav == "keyboard" {
        app.ui.setup.keyboard.pick = None;
    }
}

/// Picker entries for the query: (code, name), names first that start with it.
fn matches(q: &str) -> Vec<(String, String)> {
    let q = q.trim().to_lowercase();
    let all = &xkb().layouts;
    if q.is_empty() {
        return all.clone();
    }
    let mut v: Vec<(i32, &(String, String))> = all
        .iter()
        .filter_map(|e| {
            let (c, n) = (e.0.to_lowercase(), e.1.to_lowercase());
            let s = if c == q {
                0
            } else if n.starts_with(&q) {
                1
            } else if n.split(|ch: char| !ch.is_alphanumeric()).any(|w| w.starts_with(&q)) {
                2
            } else if n.contains(&q) {
                3
            } else {
                return None;
            };
            Some((s, e))
        })
        .collect();
    v.sort_by_key(|(s, _)| *s);
    v.into_iter().map(|(_, e)| e.clone()).collect()
}

fn choose(app: &mut App, code: String) {
    let Some(p) = app.ui.setup.keyboard.pick.take() else { return };
    let (mut l, opts) = current(app);
    let grp = switch_of(&opts);
    let name = layout_name(&code);
    match p.slot {
        Some(i) if i < l.len() => l[i] = (code, String::new()),
        _ => l.push((code, String::new())),
    }
    // A second layout without a switch key gets Alt+Shift.
    let grp = if grp.is_empty() && l.len() > 1 { "grp:alt_shift_toggle".to_string() } else { grp };
    apply(app, &l, &grp, &format!("keyboard: {name}"));
}

fn change(app: &mut App, r: Row, d: i64) {
    let (mut l, opts) = current(app);
    let grp = switch_of(&opts);
    match r {
        Row::Variant(i) => {
            let Some((lay, var)) = l.get(i).cloned() else { return };
            let list = variants_of(&lay);
            let at = list.iter().position(|(c, _)| *c == var).unwrap_or(0);
            let next = (at as i64 + d).rem_euclid(list.len() as i64) as usize;
            l[i].1 = list[next].0.clone();
            apply(app, &l, &grp, &format!("{}: {}", layout_name(&lay), list[next].1));
        }
        Row::Switch => {
            let at = SWITCHES.iter().position(|(c, _)| *c == grp).unwrap_or(0);
            let next = SWITCHES[(at as i64 + d).rem_euclid(SWITCHES.len() as i64) as usize];
            apply(app, &l, next.0, &format!("switch: {}", next.1));
        }
        Row::Layout(_) | Row::Add => press(app, r),
    }
}

fn press(app: &mut App, r: Row) {
    match r {
        Row::Layout(i) => app.ui.setup.keyboard.pick = Some(Pick { slot: Some(i), query: String::new(), sel: 0 }),
        Row::Add => app.ui.setup.keyboard.pick = Some(Pick { slot: None, query: String::new(), sel: 0 }),
        Row::Variant(_) | Row::Switch => change(app, r, 1),
    }
}

fn remove(app: &mut App, i: usize) {
    let (mut l, opts) = current(app);
    if l.len() < 2 || i >= l.len() {
        note(app, "the last layout stays", false);
        return;
    }
    let (code, _) = l.remove(i);
    apply(app, &l, &switch_of(&opts), &format!("removed {}", layout_name(&code)));
}

pub fn key(app: &mut App, k: &KeyIn) -> bool {
    if let Some(q) = app.ui.setup.keyboard.pick.as_ref().map(|p| p.query.clone()) {
        let hits = matches(&q);
        let n = hits.len();
        if matches!(k.sym, Keysym::Return | Keysym::KP_Enter) {
            let sel = app.ui.setup.keyboard.pick.as_ref().map_or(0, |p| p.sel);
            if let Some((code, _)) = hits.get(sel).cloned() {
                choose(app, code);
            }
            return true;
        }
        let Some(p) = app.ui.setup.keyboard.pick.as_mut() else { return true };
        match k.sym {
            Keysym::Escape => app.ui.setup.keyboard.pick = None,
            Keysym::Down => p.sel = (p.sel + 1).min(n.saturating_sub(1)),
            Keysym::Up => p.sel = p.sel.saturating_sub(1),
            Keysym::Page_Down => p.sel = (p.sel + 10).min(n.saturating_sub(1)),
            Keysym::Page_Up => p.sel = p.sel.saturating_sub(10),
            Keysym::BackSpace => {
                p.query.pop();
                p.sel = 0;
            }
            _ => {
                let t = k.text.as_deref().filter(|t| !t.is_empty() && !t.chars().any(char::is_control) && !k.ctrl && !k.alt);
                if let Some(t) = t {
                    p.query.push_str(t);
                    p.sel = 0;
                }
            }
        }
        return true;
    }
    let list = rows(app);
    let n = list.len();
    let sel = app.ui.setup.keyboard.sel.min(n.saturating_sub(1));
    let r = list.get(sel).copied();
    match k.sym {
        Keysym::Down => app.ui.setup.keyboard.sel = (sel + 1).min(n.saturating_sub(1)),
        Keysym::Up => app.ui.setup.keyboard.sel = sel.saturating_sub(1),
        Keysym::Left | Keysym::Right => {
            if let Some(r @ (Row::Variant(_) | Row::Switch)) = r {
                change(app, r, if k.sym == Keysym::Right { 1 } else { -1 });
            }
        }
        Keysym::Return | Keysym::KP_Enter | Keysym::space => {
            if let Some(r) = r {
                press(app, r);
            }
        }
        Keysym::Delete => {
            if let Some(Row::Layout(i)) = r {
                remove(app, i);
            }
        }
        _ => return false,
    }
    true
}

pub fn click(app: &mut App, hit: &Hit) {
    if app.ui.setup.keyboard.pick.is_some() {
        if let Hit::SetupField(f) = *hit
            && f % FIELDS == 2
        {
            let q = app.ui.setup.keyboard.pick.as_ref().map(|p| p.query.clone()).unwrap_or_default();
            if let Some((code, _)) = matches(&q).get(f / FIELDS).cloned() {
                choose(app, code);
            }
        } else {
            app.ui.setup.keyboard.pick = None;
        }
        return;
    }
    let list = rows(app);
    match *hit {
        Hit::SetupRow(r) => {
            app.ui.setup.keyboard.sel = r;
            if let Some(&row @ (Row::Layout(_) | Row::Add)) = list.get(r) {
                press(app, row);
            }
        }
        Hit::SetupField(f) => {
            let (i, k) = (f / FIELDS, f % FIELDS);
            app.ui.setup.keyboard.sel = i;
            if let Some(&r) = list.get(i) {
                change(app, r, if k == 0 { -1 } else { 1 });
            }
        }
        _ => {}
    }
}

pub fn scroll(app: &mut App, delta: i64) {
    if let Some(p) = app.ui.setup.keyboard.pick.as_mut() {
        let n = matches(&p.query).len();
        p.sel = (p.sel as i64 + delta).clamp(0, n.saturating_sub(1) as i64) as usize;
        return;
    }
    let n = rows(app).len();
    let p = &mut app.ui.setup.keyboard;
    p.sel = (p.sel as i64 + delta).clamp(0, n.saturating_sub(1) as i64) as usize;
}

pub fn counts(app: &App) -> (usize, usize) {
    (0, rows(app).len())
}

pub fn hint(app: &App) -> &'static str {
    if app.ui.setup.keyboard.pick.is_some() {
        return "type to search · ↑↓ choose · enter take it · esc cancel";
    }
    match rows(app).get(app.ui.setup.keyboard.sel) {
        Some(Row::Layout(_)) => "enter choose another layout · delete remove it · tab sections",
        Some(Row::Variant(_) | Row::Switch) => "←→ choose (applies at once, undo goes back) · tab sections",
        _ => "enter add a layout · tab sections",
    }
}

pub fn state(app: &App) -> Json {
    let (l, opts) = current(app);
    let p = &app.ui.setup.keyboard;
    json!({
        "layouts": l.iter().map(|(c, v)| json!({ "layout": c, "variant": v, "name": layout_name(c) })).collect::<Vec<_>>(),
        "switch": switch_of(&opts),
        "selected": rows(app).get(p.sel).map(|r| format!("{r:?}")),
        "pick": p.pick.as_ref().map(|k| json!({ "query": k.query, "sel": k.sel, "first": matches(&k.query).first().map(|e| e.1.clone()) })),
    })
}

#[allow(clippy::too_many_arguments)]
pub fn paint(c: &mut Canvas, t: &Theme, app: &App, lx: f32, y: f32, lw: f32, h: f32, hits: &mut Hits) {
    let (layouts, opts) = current(app);
    let grp = switch_of(&opts);
    let list = rows(app);
    let page = &app.ui.setup.keyboard;
    let sel = page.sel.min(list.len().saturating_sub(1));
    let lf = ui(t, t.fs_label, false);
    let sf = ui(t, t.fs_small, false);
    let bf = ui(t, t.fs_body, false);
    let row_h = ROW_H + 18.0;
    let vx = lx + 36.0 + 260.0;
    let right = lx + lw - 20.0;
    let mut ry = y + 6.0;
    c.text(lx + 20.0, ry + SUB_H - 9.0, &upper(t, "Keyboard"), lf, t.faint);
    ry += SUB_H;
    let top = ry;
    for (i, r) in list.iter().enumerate() {
        if ry + row_h > y + h - DETAIL_H {
            break;
        }
        let is_sel = i == sel && page.pick.is_none();
        let cy = ry + row_h / 2.0;
        let (ly, dy) = (cy - 9.0, cy + 11.0);
        if is_sel {
            selection(c, t, lx, ry, lw, row_h);
        }
        hits.push(lx, ry, lw, row_h, Hit::SetupRow(i));
        let (label, what) = texts(*r);
        c.text(lx + 36.0, ly, &label, ui(t, t.fs_body, is_sel), if matches!(r, Row::Add) { t.accent } else { t.text });
        let w = fit(c, &what, sf, vx - lx - 50.0);
        c.text(lx + 36.0, dy, &w, sf, t.faint);
        let vf = ui(t, t.fs_body, is_sel);
        let vcol = if is_sel { t.text } else { t.muted };
        let arrows = |c: &mut Canvas, hits: &mut Hits, v: &str| {
            let aw = 24.0;
            let vw = 300.0_f32.min(right - vx - aw * 2.0);
            let acol = if is_sel { t.muted } else { t.faint };
            c.text(vx, ly, "‹", vf, acol);
            let s = fit(c, v, vf, vw);
            c.text(vx + aw, ly, &s, vf, vcol);
            c.text(vx + aw + vw + 8.0, ly, "›", vf, acol);
            hits.push(vx - 6.0, ry + 4.0, aw + 2.0, row_h - 8.0, Hit::SetupField(i * FIELDS));
            hits.push(vx + aw + vw, ry + 4.0, aw, row_h - 8.0, Hit::SetupField(i * FIELDS + 1));
        };
        match *r {
            Row::Layout(li) => {
                let code = &layouts[li].0;
                let s = fit(c, &layout_name(code), vf, right - vx - 40.0);
                c.text(vx + 24.0, ly, &s, vf, vcol);
                c.text(vx + 24.0, dy, code, sf, t.faint);
            }
            Row::Variant(li) => {
                let (lay, var) = &layouts[li];
                let name = variants_of(lay).into_iter().find(|(c, _)| c == var).map_or_else(|| var.clone(), |(_, n)| n);
                arrows(c, hits, &name);
                let n = variants_of(lay).len() - 1;
                c.text(vx + 24.0, dy, &format!("{n} variant{}", if n == 1 { "" } else { "s" }), sf, t.faint);
            }
            Row::Add => {}
            Row::Switch => {
                let name = SWITCHES.iter().find(|(c, _)| *c == grp).map_or(grp.as_str(), |(_, n)| n);
                arrows(c, hits, name);
            }
        }
        ry += row_h;
    }
    // Picker over the rows.
    if let Some(p) = &page.pick {
        let (px, pw) = (lx + 20.0, lw - 40.0);
        let ph = y + h - DETAIL_H - top - 8.0;
        c.rrect(px, top, pw, ph, t.radius.min(6.0), t.surface);
        c.border(px, top, pw, ph, t.radius.min(6.0), 1.0, t.line_strong);
        let head = if p.slot.is_some() { "Choose the layout" } else { "Add a layout" };
        c.text(px + 14.0, top + 18.0, &upper(t, head), lf, t.faint);
        let q = if p.query.is_empty() { "type a language or country …".to_string() } else { format!("{}▏", p.query) };
        c.text(px + 14.0, top + 44.0, &q, bf, if p.query.is_empty() { t.faint } else { t.text });
        let all = matches(&p.query);
        let eh = 26.0;
        let first = top + 64.0;
        let fit_n = ((ph - 72.0) / eh).floor().max(1.0) as usize;
        let start = p.sel.saturating_sub(fit_n.saturating_sub(1));
        for (j, (code, name)) in all.iter().enumerate().skip(start).take(fit_n) {
            let ey = first + (j - start) as f32 * eh;
            if j == p.sel {
                selection(c, t, px + 4.0, ey, pw - 8.0, eh);
            }
            let s = fit(c, name, bf, pw - 120.0);
            c.text(px + 18.0, ey + eh / 2.0, &s, ui(t, t.fs_body, j == p.sel), t.text);
            let cw = c.measure(code, sf);
            c.text(px + pw - 18.0 - cw, ey + eh / 2.0, code, sf, t.faint);
            hits.push(px, ey, pw, eh, Hit::SetupField(j * FIELDS + 2));
        }
        if all.is_empty() {
            c.text(px + 18.0, first + eh / 2.0, "no layout matches", sf, t.faint);
        }
    }
    let dy = y + h - DETAIL_H;
    c.rect(lx, dy, lw, t.border.max(1.0), t.line);
    let l1 = fit(c, "Changes apply at once to every keyboard; undo (Super+Ctrl+Z) goes back.", bf, lw - 40.0);
    c.text(lx + 20.0, dy + 24.0, &l1, bf, t.text);
    let l2 = fit(c, "Stored as input:kb_layout, kb_variant and kb_options in luneo.toml. Key binds stay on the same keys.", sf, lw - 40.0);
    c.text(lx + 20.0, dy + 50.0, &l2, sf, t.faint);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules_and_values() {
        let x = parse_rules("! model\n  pc105 Generic\n\n! layout\n  us   English (US)\n  de   German\n\n! variant\n  nodeadkeys de: German (no dead keys)\n  intl us: English (US, intl.)\n\n! option\n  grp  Switching\n");
        assert_eq!(x.layouts, vec![("us".into(), "English (US)".into()), ("de".into(), "German".into())]);
        assert_eq!(x.variants[0], ("de".into(), "nodeadkeys".into(), "German (no dead keys)".into()));
        let l = vec![("de".to_string(), String::new()), ("us".to_string(), "intl".to_string())];
        assert_eq!(values(&l, "caps:escape,grp:caps_toggle", "grp:alt_shift_toggle"), ("de,us".into(), ",intl".into(), "caps:escape,grp:alt_shift_toggle".into()));
        // One layout: no switch option, no variant list.
        assert_eq!(values(&l[..1], "grp:caps_toggle", "grp:caps_toggle"), ("de".into(), "".into(), "".into()));
        assert_eq!(switch_of("caps:escape, grp:menu_toggle"), "grp:menu_toggle");
    }

    #[test]
    fn wm_input_section_edits() {
        // keyboard.layout on luneo-wm writes [input] (W8): the result passes the config check.
        let mut text = "[look]\ngap = 5\n".to_string();
        for (k, v) in [("input.kb_layout", "de,us"), ("input.kb_variant", ",intl"), ("input.kb_options", "grp:alt_shift_toggle")] {
            text = crate::config::edit(&text, k, Some(&json!(v))).unwrap().0;
        }
        let c = crate::config::Config::parse(&text).unwrap();
        assert_eq!(c.input.kb_layout, "de,us");
        let (l, o) = parse_current(&c.input.kb_layout, &c.input.kb_variant, c.input.kb_options.clone());
        assert_eq!(l, vec![("de".to_string(), String::new()), ("us".to_string(), "intl".to_string())]);
        assert_eq!(o, "grp:alt_shift_toggle");
        assert_eq!(parse_current("", "", String::new()).0, vec![("us".to_string(), String::new())]);
    }
}
