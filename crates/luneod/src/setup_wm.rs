//! Setup → luneo-wm → Look (W8, C-10): luneo-wm's own `[look]` section (crates/wmconf): the
//! layout new workspaces start with (R2), gaps, rounded corners, dimming behind modal dialogs and fading. Written through `config.set` /
//! `config.unset` (journal, `luneo undo`); a value equal to luneo's default is unset.

use std::cell::Cell;

use luneo_render::Canvas;
use luneo_wmconf::{FULLSCREEN_MODES, HEADER_MODES, LAYOUTS, Look, MAX_GAP};
use serde_json::{Value as Json, json};
use smithay_client_toolkit::seat::keyboard::Keysym;

use crate::app::{App, KeyIn};
use crate::panel::{Hit, Hits};
use crate::setup::{DETAIL_H, ROW_H, SUB_H, fit, note, num_font, selection, ui, upper};
use crate::theme::Theme;

/// The luneo-wm pages: Look here, Window rules in `setup_wmrules`, Input in `setup_wminput`.
pub const PAGES: [&str; 3] = ["wmlook", "wmrules", "wminput"];

const R_LAYOUT: usize = 0;
const R_SINGLE: usize = 1;
const R_SINGLE_ASPECT: usize = 2;
const R_SINGLE_MARGIN: usize = 3;
const R_GAP: usize = 4;
const R_GAP_OUT: usize = 5;
const R_ROUNDING: usize = 6;
const R_FULLSCREEN: usize = 7;
const R_DIM: usize = 8;
const R_DIM_STRENGTH: usize = 9;
const R_HEADER: usize = 10;
const R_HEADER_HOLD: usize = 11;
const R_HEADER_ZONE: usize = 12;
const R_FADE: usize = 13;
const R_FADE_MS: usize = 14;
const ROWS: usize = 15;

/// The `[look]` key of each row.
const KEYS: [&str; ROWS] = [
    "layout",
    "single",
    "single_min_aspect",
    "single_margin",
    "gap",
    "gap_out",
    "rounding",
    "fullscreen",
    "dim_modal",
    "dim_strength",
    "header",
    "header_hold_ms",
    "header_zone",
    "fade",
    "fade_ms",
];
const LABELS: [&str; ROWS] = [
    "Default layout",
    "One window on a wide screen",
    "Wide screen from",
    "Margin above and below",
    "Gap between windows",
    "Gap to the screen edge",
    "Rounded corners",
    "When an app goes fullscreen",
    "Dim behind dialogs",
    "Dim strength",
    "Window header",
    "Header stays",
    "Edge that shows it",
    "Fade windows",
    "Fade duration",
];

fn what_of(row: usize) -> &'static str {
    match row {
        R_LAYOUT => "the layout a workspace starts with (Super+L changes one workspace's)",
        R_SINGLE => "a window alone on its workspace stays centred in this shape instead of filling an ultrawide",
        R_SINGLE_ASPECT => "screens at least this much wider than high count as wide (21:9 = 2.39, 16:9 = 1.78)",
        R_SINGLE_MARGIN => "space above and below that window",
        R_GAP => "space between two tiles",
        R_GAP_OUT => "space between the tiles and the edge of the screen",
        R_ROUNDING => "corner radius of every window that isn't fullscreen",
        R_FULLSCREEN => "the app lays itself out fullscreen; its window keeps its place, or covers the screen",
        R_DIM => "a window darkens while its modal dialog is open",
        R_DIM_STRENGTH => "how dark that window gets",
        R_HEADER => "the bar with folder, git, notes and agent: on the window's top edge, or always above it",
        R_HEADER_HOLD => "how long the bar stays after the pointer touched the edge (longer while on it)",
        R_HEADER_ZONE => "how close to a window's top edge the pointer must come",
        R_FADE => "windows fade in when they open and out when they close",
        _ => "how long a fade takes",
    }
}

/// The shapes offered for a window alone on a wide screen (the file may hold another).
const SINGLES: [&str; 6] = ["off", "16:10", "16:9", "3:2", "4:3", "21:9"];

/// The largest corner radius offered (the file may hold more).
const MAX_ROUNDING: u32 = 40;
/// The longest header hold offered.
const MAX_HOLD_MS: u32 = 15_000;
/// The longest fade offered.
const MAX_FADE_MS: u32 = 1000;

#[derive(Default)]
pub struct Page {
    sel: usize,
    /// Kept for the setup API (the page has no scrolling list).
    scroll: Cell<usize>,
    /// The Window rules page.
    pub rules: crate::setup_wmrules::Page,
    /// The Input page.
    pub input: crate::setup_wminput::Page,
}

impl Page {
    pub fn reset_view(&mut self) {
        self.sel = 0;
        self.scroll.set(0);
        self.rules.reset_view();
        self.input.reset_view();
    }
}

pub fn search(app: &App, nav: &str) -> Vec<crate::setup::SearchRow> {
    if nav == "wminput" {
        return crate::setup_wminput::search(app);
    }
    if nav == "wmrules" {
        return crate::setup_wmrules::search(app);
    }
    LABELS.iter().enumerate().map(|(row, l)| crate::setup::SearchRow { row, label: l.to_string(), what: what_of(row).into() }).collect()
}

pub fn select(app: &mut App, nav: &str, i: usize) {
    if nav == "wminput" {
        return crate::setup_wminput::select(app, i);
    }
    if nav == "wmrules" {
        return crate::setup_wmrules::select(app, i);
    }
    app.ui.setup.wm.sel = i.min(ROWS - 1);
}

fn look(app: &App) -> &Look {
    &app.core.config.look
}

fn value(l: &Look, row: usize) -> Json {
    match row {
        R_LAYOUT => json!(l.layout),
        R_SINGLE => json!(l.single),
        R_SINGLE_ASPECT => json!(l.single_min_aspect),
        R_SINGLE_MARGIN => json!(l.single_margin),
        R_GAP => json!(l.gap),
        R_GAP_OUT => json!(l.gap_out),
        R_ROUNDING => json!(l.rounding),
        R_FULLSCREEN => json!(l.fullscreen),
        R_DIM => json!(l.dim_modal),
        R_DIM_STRENGTH => json!(l.dim_strength),
        R_HEADER => json!(l.header),
        R_HEADER_HOLD => json!(l.header_hold_ms),
        R_HEADER_ZONE => json!(l.header_zone),
        R_FADE => json!(l.fade),
        _ => json!(l.fade_ms),
    }
}

fn changed(app: &App, row: usize) -> bool {
    value(look(app), row) != value(&Look::default(), row)
}

/// Rows greyed out: the strength while dimming is off, the duration while fading is off.
fn dim(app: &App, row: usize) -> bool {
    let single_off = look(app).single_ratio().is_none();
    (row == R_DIM_STRENGTH && !look(app).dim_modal)
        || (row == R_FADE_MS && !look(app).fade)
        || (matches!(row, R_SINGLE_ASPECT | R_SINGLE_MARGIN) && single_off)
        || (matches!(row, R_HEADER_HOLD | R_HEADER_ZONE) && look(app).header != "hover")
}

pub fn counts(app: &App, nav: &str) -> (usize, usize) {
    if nav == "wminput" {
        return crate::setup_wminput::counts(app);
    }
    if nav == "wmrules" {
        return crate::setup_wmrules::counts(app);
    }
    ((0..ROWS).filter(|r| changed(app, *r)).count(), ROWS)
}

/// Writes `[look] <key>`: luneo's default is unset instead.
fn write(app: &mut App, row: usize, v: Json) {
    let key = format!("look.{}", KEYS[row]);
    let call = if v == value(&Look::default(), row) {
        luneo_proto::Call { name: "config.unset".into(), params: json!({ "key": key }) }
    } else {
        luneo_proto::Call { name: "config.set".into(), params: json!({ "key": key, "value": v }) }
    };
    if let Err(e) = crate::actions::run(app, call, false, false, true) {
        note(app, &e.message, true);
    }
}

/// The value one step (`d`) from `cur`; `big`: Shift.
fn stepped(l: &Look, row: usize, d: i64, big: bool) -> Json {
    let int = |cur: u32, small: i64, large: i64, max: u32| {
        let s = if big { large } else { small };
        // A value above the offered maximum (hand edit) only goes down.
        json!((cur as i64 + s * d).clamp(0, max.max(cur) as i64))
    };
    match row {
        R_LAYOUT => {
            let at = LAYOUTS.iter().position(|x| *x == l.layout).unwrap_or(0) as i64;
            json!(LAYOUTS[(at + d).rem_euclid(LAYOUTS.len() as i64) as usize])
        }
        R_SINGLE => {
            let at = SINGLES.iter().position(|x| *x == l.single.trim()).map_or(if d > 0 { -1 } else { 0 }, |i| i as i64);
            json!(SINGLES[(at + d).rem_euclid(SINGLES.len() as i64) as usize])
        }
        R_SINGLE_ASPECT => {
            let s = if big { 0.5 } else { 0.1 };
            json!(((l.single_min_aspect + s * d as f64).clamp(1.0, 4.0) * 100.0).round() / 100.0)
        }
        R_SINGLE_MARGIN => int(l.single_margin, 1, 10, MAX_GAP),
        R_GAP => int(l.gap, 1, 10, MAX_GAP),
        R_GAP_OUT => int(l.gap_out, 1, 10, MAX_GAP),
        R_ROUNDING => int(l.rounding, 1, 5, MAX_ROUNDING),
        R_DIM => json!(!l.dim_modal),
        R_DIM_STRENGTH => {
            let s = if big { 0.25 } else { 0.05 };
            json!(((l.dim_strength + s * d as f64).clamp(0.0, 1.0) * 100.0).round() / 100.0)
        }
        R_FULLSCREEN => {
            let at = FULLSCREEN_MODES.iter().position(|x| *x == l.fullscreen).unwrap_or(0) as i64;
            json!(FULLSCREEN_MODES[(at + d).rem_euclid(FULLSCREEN_MODES.len() as i64) as usize])
        }
        R_HEADER => {
            let at = HEADER_MODES.iter().position(|x| *x == l.header).unwrap_or(0) as i64;
            json!(HEADER_MODES[(at + d).rem_euclid(HEADER_MODES.len() as i64) as usize])
        }
        R_HEADER_HOLD => {
            let s = if big { 2000 } else { 500 };
            json!((l.header_hold_ms as i64 + s * d).clamp(0, MAX_HOLD_MS.max(l.header_hold_ms) as i64))
        }
        R_HEADER_ZONE => json!((l.header_zone as i64 + if big { 5 } else { 1 } * d).clamp(1, 40.max(l.header_zone) as i64)),
        R_FADE => json!(!l.fade),
        _ => int(l.fade_ms, 10, 50, MAX_FADE_MS),
    }
}

fn change(app: &mut App, row: usize, d: i64, big: bool) {
    let v = stepped(look(app), row, d, big);
    if v != value(look(app), row) {
        write(app, row, v);
    }
}

fn reset(app: &mut App, row: usize) {
    if !changed(app, row) {
        note(app, "already luneo's default", false);
        return;
    }
    write(app, row, value(&Look::default(), row));
    note(app, &format!("{}: back to luneo's default", LABELS[row]), false);
}

fn is_toggle(row: usize) -> bool {
    matches!(row, R_DIM | R_FADE)
}

// ---------------------------------------------------------------------------------------------
// Input

pub fn key(app: &mut App, nav: &str, k: &KeyIn) -> bool {
    if nav == "wminput" {
        return crate::setup_wminput::key(app, k);
    }
    if nav == "wmrules" {
        return crate::setup_wmrules::key(app, k);
    }
    let sel = app.ui.setup.wm.sel;
    match k.sym {
        Keysym::Down => app.ui.setup.wm.sel = (sel + 1).min(ROWS - 1),
        Keysym::Up => app.ui.setup.wm.sel = sel.saturating_sub(1),
        Keysym::Right | Keysym::space => change(app, sel, 1, k.shift),
        Keysym::Return | Keysym::KP_Enter if is_toggle(sel) => change(app, sel, 1, false),
        Keysym::Delete => reset(app, sel),
        _ => return false,
    }
    true
}

/// ← on the page: one step down on a value; false (back to the navigation) on toggles.
pub fn left(app: &mut App, nav: &str, k: &KeyIn) -> bool {
    if nav == "wminput" {
        return crate::setup_wminput::left(app, k);
    }
    if nav == "wmrules" {
        return crate::setup_wmrules::left(app);
    }
    let sel = app.ui.setup.wm.sel;
    if is_toggle(sel) {
        return false;
    }
    change(app, sel, -1, k.shift);
    true
}

/// Click targets per row: SetupField(row * 2) ‹, row * 2 + 1 ›.
pub fn click(app: &mut App, nav: &str, hit: &Hit) {
    if nav == "wminput" {
        return crate::setup_wminput::click(app, hit);
    }
    if nav == "wmrules" {
        return crate::setup_wmrules::click(app, hit);
    }
    match *hit {
        Hit::SetupRow(r) if r < ROWS => {
            let again = app.ui.setup.wm.sel == r;
            app.ui.setup.wm.sel = r;
            if again && is_toggle(r) {
                change(app, r, 1, false);
            }
        }
        Hit::SetupField(f) if f / 2 < ROWS => {
            app.ui.setup.wm.sel = f / 2;
            change(app, f / 2, if f % 2 == 0 { -1 } else { 1 }, false);
        }
        _ => {}
    }
}

pub fn scroll(app: &mut App, nav: &str, delta: i64) {
    if nav == "wminput" {
        return crate::setup_wminput::scroll(app, delta);
    }
    if nav == "wmrules" {
        return crate::setup_wmrules::scroll(app, delta);
    }
    let p = &mut app.ui.setup.wm;
    p.sel = (p.sel as i64 + delta).clamp(0, ROWS as i64 - 1) as usize;
}

pub fn closed(app: &mut App) {
    crate::setup_wmrules::closed(app);
}

/// Whether the page keeps Tab and ← for itself (an open form).
pub fn form_open(app: &App, nav: &str) -> bool {
    nav == "wmrules" && crate::setup_wmrules::form_open(app)
}

pub fn hint(app: &App, nav: &str) -> &'static str {
    if nav == "wminput" {
        return crate::setup_wminput::hint(app);
    }
    if nav == "wmrules" {
        return crate::setup_wmrules::hint(app);
    }
    match app.ui.setup.wm.sel {
        R_DIM | R_FADE => "space on/off · del default · tab sections",
        _ => "←→ change (shift: big steps) · del default · tab sections · esc back",
    }
}

pub fn state(app: &App) -> Json {
    let l = look(app);
    json!({
        "selected": LABELS[app.ui.setup.wm.sel.min(ROWS - 1)],
        "look": { "layout": l.layout, "single": l.single, "single_min_aspect": l.single_min_aspect,
                  "single_margin": l.single_margin, "gap": l.gap, "gap_out": l.gap_out, "rounding": l.rounding, "dim_modal": l.dim_modal,
                  "dim_strength": l.dim_strength, "header": l.header, "header_hold_ms": l.header_hold_ms,
                  "header_zone": l.header_zone, "fullscreen": l.fullscreen, "fade": l.fade, "fade_ms": l.fade_ms },
        "rules": crate::setup_wmrules::state(app),
        "input": crate::setup_wminput::state(app),
    })
}

/// Snapshot: `wmlook` the first row, `wmrules` the list, `wmrules-edit` the form of its first rule,
/// `wminput` / `wminput-edit` (setup_wminput).
pub fn snapshot_state(app: &mut App, nav: &str, edit: bool) {
    if nav == "wminput" {
        return crate::setup_wminput::snapshot_state(app, edit);
    }
    if nav == "wmrules" {
        return crate::setup_wmrules::snapshot_state(app, edit);
    }
    app.ui.setup.wm.sel = if edit { R_DIM_STRENGTH } else { R_LAYOUT };
}

// ---------------------------------------------------------------------------------------------
// Paint

fn shown(l: &Look, row: usize) -> String {
    match row {
        R_LAYOUT => crate::palette::layout_label(&l.layout).to_string(),
        R_SINGLE if l.single_ratio().is_none() => "off · fills the screen".into(),
        R_SINGLE => format!("{} centred", l.single.trim()),
        R_SINGLE_ASPECT => format!("{:.2} : 1", l.single_min_aspect),
        R_GAP | R_GAP_OUT | R_ROUNDING | R_SINGLE_MARGIN => format!("{} px", value(l, row)),
        R_DIM_STRENGTH => format!("{} %", (l.dim_strength * 100.0).round()),
        R_FADE_MS => format!("{} ms", l.fade_ms),
        R_FULLSCREEN if l.fullscreen == "pseudo" => "keeps its place".into(),
        R_FULLSCREEN => "covers the screen".into(),
        R_HEADER if l.header == "hover" => "on the top edge".into(),
        R_HEADER => "always above".into(),
        R_HEADER_HOLD => format!("{:.1} s", l.header_hold_ms as f64 / 1000.0),
        R_HEADER_ZONE => format!("{} px", l.header_zone),
        _ => String::new(),
    }
}

#[allow(clippy::too_many_arguments)]
pub fn paint(c: &mut Canvas, t: &Theme, app: &App, nav: &str, lx: f32, y: f32, lw: f32, h: f32, hits: &mut Hits) {
    if nav == "wminput" {
        return crate::setup_wminput::paint(c, t, app, lx, y, lw, h, hits);
    }
    if nav == "wmrules" {
        return crate::setup_wmrules::paint(c, t, app, lx, y, lw, h, hits);
    }
    let l = look(app);
    let sel = app.ui.setup.wm.sel.min(ROWS - 1);
    let lf = ui(t, t.fs_label, false);
    let sf = ui(t, t.fs_small, false);
    let bf = ui(t, t.fs_body, false);
    let nf = num_font(t, t.fs_body);
    // Values right of the longest description.
    let vx = (lx + lw - 260.0).max(lx + 36.0 + 420.0);
    // Roomy rows where the page has the height, tighter ones on a small screen (no scrolling).
    let room = (h - DETAIL_H - 12.0 - 5.0 * SUB_H) / ROWS as f32;
    let row_h = room.clamp(ROW_H, ROW_H + 18.0);
    let mut ry = y + 6.0;
    for (row, label) in LABELS.iter().enumerate() {
        let head = match row {
            R_LAYOUT => Some("Workspaces"),
            R_GAP => Some("Spacing · tiles"),
            R_ROUNDING => Some("Windows"),
            R_HEADER => Some("Header"),
            R_FADE => Some("Motion"),
            _ => None,
        };
        if let Some(head) = head {
            c.text(lx + 20.0, ry + SUB_H - 9.0, &upper(t, head), lf, t.faint);
            ry += SUB_H;
        }
        let is_sel = row == sel;
        let cy = ry + row_h / 2.0;
        let (ly, dy) = (cy - 8.0, cy + 11.0);
        if is_sel {
            selection(c, t, lx, ry, lw, row_h);
        }
        hits.push(lx, ry, lw, row_h, Hit::SetupRow(row));
        if changed(app, row) {
            c.rrect(lx + 20.0, ly - 3.0, 6.0, 6.0, 3.0, t.accent);
        }
        let grey = dim(app, row);
        c.text(lx + 36.0, ly, label, ui(t, t.fs_body, is_sel), if grey { t.muted } else { t.text });
        let what = match row {
            R_DIM_STRENGTH if grey => "no effect while dimming is off",
            R_SINGLE_ASPECT | R_SINGLE_MARGIN if grey => "no effect while it is off",
            R_HEADER_HOLD | R_HEADER_ZONE if grey => "only for a header on the top edge",
            R_FADE_MS if grey => "no effect while fading is off",
            _ => what_of(row),
        };
        c.text(lx + 36.0, dy, what, sf, t.faint);
        if is_toggle(row) {
            crate::setup_idle::toggle(c, t, vx, cy, value(l, row).as_bool() == Some(true));
        } else {
            let col = if grey { t.muted } else if is_sel { t.text } else { t.muted };
            let v = shown(l, row);
            let lw_ = c.measure("‹", nf);
            c.text(vx, cy, "‹", nf, col);
            hits.push(vx - 8.0, ry, lw_ + 16.0, row_h, Hit::SetupField(row * 2));
            let tw = c.text(vx + lw_ + 12.0, cy, &v, nf, col);
            let rx = vx + lw_ + 24.0 + tw;
            c.text(rx, cy, "›", nf, col);
            hits.push(rx - 8.0, ry, lw_ + 16.0, row_h, Hit::SetupField(row * 2 + 1));
        }
        ry += row_h;
    }
    // Detail strip.
    let dy = y + h - DETAIL_H;
    c.rect(lx, dy, lw, t.border.max(1.0), t.line);
    let (l1, l2) = match sel {
        R_LAYOUT => (
            "Master and stack, grid, dwindle or scrolling columns; an emptied workspace goes back to it.",
            "←→ change · Super+L steps one workspace through them",
        ),
        R_SINGLE | R_SINGLE_ASPECT | R_SINGLE_MARGIN => (
            "Alone on a workspace of an ultrawide, a window keeps this shape, as high as the screen allows, centred.",
            "Laptop and 16:9 screens stay as they are · two windows tile as usual",
        ),
        R_GAP | R_GAP_OUT => ("Space between the tiles of every layout; the outer gap lies along the screen's edges.", "0 … 200 px · Shift+←→ in steps of 10"),
        R_ROUNDING => ("Fullscreen windows are never rounded.", "Shift+←→ in steps of 5"),
        R_FULLSCREEN => (
            "Keeps its place: alone on a workspace the single window's size, else its tile. Games, X windows and rules cover the screen.",
            "Super+F covers the screen · Super+Shift+F keeps the place",
        ),
        R_HEADER | R_HEADER_HOLD | R_HEADER_ZONE => (
            "On the top edge: the bar lies over the window's top while shown and takes no room; always: above the window.",
            "Hold 0 … 15 s · Shift+←→ big steps · Setup → Desktop turns the bars off",
        ),
        R_DIM | R_DIM_STRENGTH => ("GTK 4 apps tell luneo-wm when a dialog is modal; the window behind it darkens.", "0 % keeps it as it is, 100 % makes it black"),
        _ => ("Windows fade in when placed and out when they close; fullscreen windows don't fade.", "Shift+←→ in steps of 50 ms"),
    };
    let l1 = fit(c, l1, bf, lw - 40.0);
    c.text(lx + 20.0, dy + 24.0, &l1, bf, t.text);
    let l2 = fit(c, &format!("{l2}  ·  [look] {}  ·  del: back to luneo's default", KEYS[sel]), sf, lw - 40.0);
    c.text(lx + 20.0, dy + 50.0, &l2, sf, t.faint);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_stay_in_range() {
        let l = Look::default();
        assert_eq!(stepped(&l, R_GAP, -1, false), json!(0));
        assert_eq!(stepped(&l, R_GAP, 1, true), json!(10));
        assert_eq!(stepped(&l, R_LAYOUT, 1, false), json!("grid"));
        assert_eq!(stepped(&l, R_LAYOUT, -1, false), json!("columns"));
        let l = Look { gap: 195, ..Look::default() };
        assert_eq!(stepped(&l, R_GAP, 1, true), json!(200));
        assert_eq!(stepped(&l, R_DIM_STRENGTH, 1, false), json!(0.55));
        let l = Look { dim_strength: 0.98, ..Look::default() };
        assert_eq!(stepped(&l, R_DIM_STRENGTH, 1, true), json!(1.0));
        assert_eq!(stepped(&l, R_DIM, 1, false), json!(false));
        assert_eq!(stepped(&l, R_SINGLE, 1, false), json!("16:9"));
        assert_eq!(stepped(&l, R_SINGLE, -1, false), json!("off"));
        assert_eq!(stepped(&l, R_SINGLE_ASPECT, 1, false), json!(2.1));
        assert_eq!(stepped(&Look { single: "5:4".into(), ..Look::default() }, R_SINGLE, 1, false), json!("off"));
        assert_eq!(stepped(&l, R_HEADER, 1, false), json!("always"));
        assert_eq!(stepped(&l, R_HEADER_HOLD, -1, false), json!(2500));
        assert_eq!(stepped(&Look { header_hold_ms: 200, ..Look::default() }, R_HEADER_HOLD, -1, false), json!(0));
        assert_eq!(stepped(&l, R_HEADER_ZONE, -1, true), json!(1));
        // A hand-edited radius above the offered maximum only goes down.
        let l = Look { rounding: 60, ..Look::default() };
        assert_eq!(stepped(&l, R_ROUNDING, 1, false), json!(60));
        assert_eq!(stepped(&l, R_ROUNDING, -1, false), json!(59));
    }

    #[test]
    fn look_writes_go_through_config_edit() {
        let text = "# mine\n[panel]\nshared = true\n";
        let (t, old) = crate::config::edit(text, "look.gap", Some(&json!(12))).unwrap();
        assert_eq!(old, None);
        assert!(t.starts_with(text));
        let c = crate::config::Config::parse(&t).unwrap();
        assert_eq!(c.look.gap, 12);
        assert_eq!(luneo_wmconf::parse(&t).unwrap().look.gap, 12);
        let (t2, _) = crate::config::edit(&t, "look.dim_strength", Some(&json!(0.35))).unwrap();
        assert_eq!(crate::config::Config::parse(&t2).unwrap().look.dim_strength, 0.35);
        // Out of range: luneod's check refuses it, so config.set writes nothing.
        let (bad, _) = crate::config::edit(&t, "look.gap", Some(&json!(MAX_GAP + 1))).unwrap();
        assert!(crate::config::Config::parse(&bad).is_err());
        // Back to the default: the key and the emptied table go.
        let (back, old) = crate::config::edit(&t, "look.gap", None).unwrap();
        assert_eq!(old, Some(json!(12)));
        assert_eq!(back, text);
    }

    #[test]
    fn keys_are_wmconf_fields() {
        let t = KEYS.iter().map(|k| format!("{k} = {}", value(&Look::default(), KEYS.iter().position(|x| x == k).unwrap()))).collect::<Vec<_>>();
        let c = luneo_wmconf::parse(&format!("[look]\n{}\n", t.join("\n"))).expect("every key known to wmconf");
        assert_eq!(c.look, Look::default());
    }
}
