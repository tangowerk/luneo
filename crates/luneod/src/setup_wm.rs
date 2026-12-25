//! Setup → Windows and Setup → Views (W8, C-10): luneo-wm's own `[look]` section (crates/wmconf): a lone
//! app's shape on wide screens, gaps, rounded corners, dimming behind modal dialogs and fading. Written through `config.set` /
//! `config.unset` (journal, `luneo undo`); a value equal to luneo's default is unset.

use luneo_render::Canvas;
use luneo_wmconf::{FULLSCREEN_MODES, Look, MAX_GAP};
use serde_json::{Value as Json, json};
use smithay_client_toolkit::seat::keyboard::Keysym;

use crate::app::{App, KeyIn};
use crate::hits::{Hits, SetupHit};
use crate::setup::pages::{SearchRow, SetupPage, detail, heading, set, toggle};
use crate::setup::{DETAIL_H, ROW_H, SUB_H, fit, nav_id, note, num_font, selection, ui};
use crate::theme::Theme;

pub static PAGE: SetupPage = SetupPage {
    name: "look",
    reset: |app| app.ui.setup.wm.reset_view(),
    search,
    counts,
    len: |app| rows_of(nav_id(app)).len(),
    sel: |app| &mut app.ui.setup.wm.sel,
    left,
    key,
    click,
    hint,
    state,
    paint,
    ..SetupPage::PLAIN
};

/// The luneo-wm pages: Look here, Window rules in `setup_wmrules`, Input in `setup_wminput`.

const R_SINGLE: usize = 0;
const R_SINGLE_ASPECT: usize = 1;
const R_SINGLE_MARGIN: usize = 2;
const R_GAP: usize = 3;
const R_GAP_OUT: usize = 4;
const R_ROUNDING: usize = 5;
const R_FULLSCREEN: usize = 6;
const R_DIM: usize = 7;
const R_DIM_STRENGTH: usize = 8;
const R_FADE: usize = 9;
const R_FADE_MS: usize = 10;
const ROWS: usize = 11;

/// The `[look]` key of each row.
const KEYS: [&str; ROWS] = [
    "single",
    "single_min_aspect",
    "single_margin",
    "gap",
    "gap_out",
    "rounding",
    "fullscreen",
    "dim_modal",
    "dim_strength",
    "fade",
    "fade_ms",
];
const LABELS: [&str; ROWS] = [
    "One app on a wide monitor",
    "Wide monitor from",
    "Margin above and below",
    "Gap between the two apps",
    "Gap to the monitor's edge",
    "Rounded corners",
    "When an app goes fullscreen",
    "Dim behind dialogs",
    "Dim strength",
    "Fade windows",
    "Fade duration",
];

fn what_of(row: usize) -> &'static str {
    match row {
        R_SINGLE => "an app shown alone stays centred in this shape instead of filling an ultrawide monitor",
        R_SINGLE_ASPECT => "monitors at least this much wider than high count as wide (21:9 = 2.39, 16:9 = 1.78)",
        R_SINGLE_MARGIN => "space above and below that app",
        R_GAP => "space between the two apps of a dual view",
        R_GAP_OUT => "space around them",
        R_ROUNDING => "corner radius of every window that isn't fullscreen",
        R_FULLSCREEN => "the app lays itself out fullscreen; its window keeps its place, or covers the screen",
        R_DIM => "a window darkens while its modal dialog is open",
        R_DIM_STRENGTH => "how dark that window gets",
        R_FADE => "windows fade in when they open and out when they close",
        _ => "how long a fade takes",
    }
}

/// The shapes offered for a window alone on a wide screen (the file may hold another).
const SINGLES: [&str; 6] = ["off", "16:10", "16:9", "3:2", "4:3", "21:9"];

/// The largest corner radius offered (the file may hold more).
const MAX_ROUNDING: u32 = 40;
/// The longest fade offered.
const MAX_FADE_MS: u32 = 1000;

#[derive(Default)]
pub struct Page {
    sel: usize,
    /// The Window rules page.
    pub rules: crate::setup_wmrules::Page,
    /// The Input page.
    pub input: crate::setup_wminput::Page,
}

impl Page {
    pub fn reset_view(&mut self) {
        self.sel = 0;
    }
}

/// The rows of a page: how apps stand in a view, and what windows look like.
fn rows_of(nav: &str) -> &'static [usize] {
    match nav {
        "views" => &[R_SINGLE, R_SINGLE_ASPECT, R_SINGLE_MARGIN, R_FULLSCREEN, R_GAP, R_GAP_OUT],
        _ => &[R_ROUNDING, R_FADE, R_FADE_MS, R_DIM, R_DIM_STRENGTH],
    }
}

/// The selected row of the open page.
fn selected(app: &App) -> usize {
    let rows = rows_of(nav_id(app));
    rows[app.ui.setup.wm.sel.min(rows.len() - 1)]
}

pub fn search(_app: &App, nav: &str) -> Vec<SearchRow> {
    rows_of(nav).iter().enumerate().map(|(row, &r)| SearchRow { row, label: LABELS[r].into(), what: what_of(r).into() }).collect()
}

pub(crate) fn look(app: &App) -> &Look {
    &app.core.config.look
}

fn value(l: &Look, row: usize) -> Json {
    match row {
        R_SINGLE => json!(l.single),
        R_SINGLE_ASPECT => json!(l.single_min_aspect),
        R_SINGLE_MARGIN => json!(l.single_margin),
        R_GAP => json!(l.gap),
        R_GAP_OUT => json!(l.gap_out),
        R_ROUNDING => json!(l.rounding),
        R_FULLSCREEN => json!(l.fullscreen),
        R_DIM => json!(l.dim_modal),
        R_DIM_STRENGTH => json!(l.dim_strength),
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
}

pub fn counts(app: &App, nav: &str) -> (usize, usize) {
    let rows = rows_of(nav);
    (rows.iter().filter(|r| changed(app, **r)).count(), rows.len())
}

/// Writes `[look] <key>`: luneo's default is unset instead.
fn write(app: &mut App, row: usize, v: Json) {
    let v = (v != value(&Look::default(), row)).then_some(v);
    set(app, &format!("look.{}", KEYS[row]), v);
}

/// The value one step (`d`) from `cur`; `big`: Shift.
fn stepped(l: &Look, row: usize, d: i64, big: bool) -> Json {
    let int = |cur: u32, small: i64, large: i64, max: u32| {
        let s = if big { large } else { small };
        // A value above the offered maximum (hand edit) only goes down.
        json!((cur as i64 + s * d).clamp(0, max.max(cur) as i64))
    };
    match row {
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

pub fn key(app: &mut App, k: &KeyIn) -> bool {
    let row = selected(app);
    match k.sym {
        Keysym::Right | Keysym::space => change(app, row, 1, k.shift),
        Keysym::Return | Keysym::KP_Enter if is_toggle(row) => change(app, row, 1, false),
        Keysym::Delete => reset(app, row),
        _ => return false,
    }
    true
}

/// ← on the page: one step down on a value; false (back to the list of pages) on toggles.
fn left(app: &mut App, k: &KeyIn) -> bool {
    let row = selected(app);
    if is_toggle(row) {
        return false;
    }
    change(app, row, -1, k.shift);
    true
}

/// Click targets per row: SetupField(i * 2) ‹, i * 2 + 1 ›.
pub fn click(app: &mut App, hit: &SetupHit) {
    let rows = rows_of(nav_id(app));
    match *hit {
        SetupHit::Row(i) if i < rows.len() => {
            let again = app.ui.setup.wm.sel == i;
            app.ui.setup.wm.sel = i;
            if again && is_toggle(rows[i]) {
                change(app, rows[i], 1, false);
            }
        }
        SetupHit::Field(f) if f / 2 < rows.len() => {
            app.ui.setup.wm.sel = f / 2;
            change(app, rows[f / 2], if f % 2 == 0 { -1 } else { 1 }, false);
        }
        _ => {}
    }
}

pub fn hint(app: &App) -> &'static str {
    match selected(app) {
        R_DIM | R_FADE => "space on/off · del default · tab sections",
        _ => "←→ change (shift: big steps) · del default · tab sections · esc back",
    }
}

pub fn state(app: &App) -> Json {
    let l = look(app);
    json!({
        "selected": LABELS[selected(app)],
        "look": { "single": l.single, "single_min_aspect": l.single_min_aspect,
                  "single_margin": l.single_margin, "gap": l.gap, "gap_out": l.gap_out, "rounding": l.rounding, "dim_modal": l.dim_modal,
                  "dim_strength": l.dim_strength,
                  "fullscreen": l.fullscreen, "fade": l.fade, "fade_ms": l.fade_ms },
    })
}

// ---------------------------------------------------------------------------------------------
// Paint

fn shown(l: &Look, row: usize) -> String {
    match row {
        R_SINGLE if l.single_ratio().is_none() => "off · fills the screen".into(),
        R_SINGLE => format!("{} centred", l.single.trim()),
        R_SINGLE_ASPECT => format!("{:.2} : 1", l.single_min_aspect),
        R_GAP | R_GAP_OUT | R_ROUNDING | R_SINGLE_MARGIN => format!("{} px", value(l, row)),
        R_DIM_STRENGTH => format!("{} %", (l.dim_strength * 100.0).round()),
        R_FADE_MS => format!("{} ms", l.fade_ms),
        R_FULLSCREEN if l.fullscreen == "pseudo" => "keeps its place".into(),
        R_FULLSCREEN => "covers the screen".into(),
        _ => String::new(),
    }
}

#[allow(clippy::too_many_arguments)]
pub fn paint(c: &mut Canvas, t: &Theme, app: &App, lx: f32, y: f32, lw: f32, h: f32, hits: &mut Hits) {
    let l = look(app);
    let rows = rows_of(nav_id(app));
    let sel = app.ui.setup.wm.sel.min(rows.len() - 1);
    let sf = ui(t, t.fs_small, false);
    let nf = num_font(t, t.fs_body);
    // Values right of the longest description.
    let vx = if lw < 700.0 { crate::setup::value_x(lx, lw) } else { (lx + lw - 260.0).max(lx + 36.0 + 420.0) };
    // Roomy rows where the page has the height, tighter ones on a small screen.
    let head_of = |row: usize| match row {
        R_SINGLE => Some("One app"),
        R_FULLSCREEN => Some("Fullscreen"),
        R_GAP => Some("Dual view"),
        R_ROUNDING => Some("Shape"),
        R_FADE => Some("Opening and closing"),
        R_DIM => Some("Dialogs"),
        _ => None,
    };
    let heads = |rows: &[usize]| rows.iter().filter(|r| head_of(**r).is_some()).count() as f32;
    let room = (h - DETAIL_H - 12.0 - heads(rows) * SUB_H) / rows.len() as f32;
    let row_h = room.clamp(ROW_H + 10.0, ROW_H + 18.0);
    // A low screen scrolls to keep the selected row in view.
    let bottom = y + h - DETAIL_H;
    let start = hits.len();
    c.clip(lx, y, lw, bottom - y);
    let mut ry = y + 6.0 - crate::setup::follow_px(y + 6.0 + heads(&rows[..=sel]) * SUB_H + (sel + 1) as f32 * row_h, bottom - 4.0);
    for (i, &row) in rows.iter().enumerate() {
        let label = LABELS[row];
        if let Some(head) = head_of(row) {
            heading(c, t, lx, ry, head);
            ry += SUB_H;
        }
        let is_sel = i == sel;
        let cy = ry + row_h / 2.0;
        let (ly, dy) = (cy - 8.0, cy + 11.0);
        if is_sel {
            selection(c, t, lx, ry, lw, row_h);
        }
        hits.push(lx, ry, lw, row_h, SetupHit::Row(i));
        if changed(app, row) {
            c.rrect(lx + 20.0, ly - 3.0, 6.0, 6.0, 3.0, t.accent);
        }
        let grey = dim(app, row);
        c.text(lx + 36.0, ly, label, ui(t, t.fs_body, is_sel), if grey { t.muted } else { t.text });
        let what = match row {
            R_DIM_STRENGTH if grey => "no effect while dimming is off",
            R_SINGLE_ASPECT | R_SINGLE_MARGIN if grey => "no effect while it is off",
            R_FADE_MS if grey => "no effect while fading is off",
            _ => what_of(row),
        };
        let what = fit(c, what, sf, vx - lx - 50.0);
        c.text(lx + 36.0, dy, &what, sf, t.faint);
        if is_toggle(row) {
            toggle(c, t, vx, cy, value(l, row).as_bool() == Some(true));
        } else {
            let col = if grey { t.muted } else if is_sel { t.text } else { t.muted };
            let v = shown(l, row);
            let lw_ = c.measure("‹", nf);
            c.text(vx, cy, "‹", nf, col);
            hits.push(vx - 8.0, ry, lw_ + 16.0, row_h, SetupHit::Field(i * 2));
            let tw = c.text(vx + lw_ + 12.0, cy, &v, nf, col);
            let rx = vx + lw_ + 24.0 + tw;
            c.text(rx, cy, "›", nf, col);
            hits.push(rx - 8.0, ry, lw_ + 16.0, row_h, SetupHit::Field(i * 2 + 1));
        }
        ry += row_h;
    }
    c.unclip();
    hits.clip_from(start, [lx, y, lw, bottom - y]);
    // Detail strip.
    let (l1, l2) = match rows[sel] {
        R_SINGLE | R_SINGLE_ASPECT | R_SINGLE_MARGIN => (
            "Alone on an ultrawide, an app keeps this shape, as high as the monitor allows, centred.",
            "Laptop and 16:9 monitors stay as they are · a dual view fills the monitor",
        ),
        R_GAP | R_GAP_OUT => ("Space between the two apps of a dual view; the outer gap lies along the app area's edges.", "0 … 200 px · Shift+←→ in steps of 10"),
        R_ROUNDING => ("Fullscreen windows are never rounded.", "Shift+←→ in steps of 5"),
        R_FULLSCREEN => (
            "Keeps its place: alone the single app's size, else its half of the dual view. Games, X windows and rules cover the screen.",
            "Super+F covers the screen",
        ),
        R_DIM | R_DIM_STRENGTH => ("GTK 4 apps tell luneo-wm when a dialog is modal; the window behind it darkens.", "0 % keeps it as it is, 100 % makes it black"),
        _ => ("Windows fade in when placed and out when they close; fullscreen windows don't fade.", "Shift+←→ in steps of 50 ms"),
    };
    detail(c, t, lx, y + h, lw, l1, &format!("{l2}  ·  [look] {}  ·  del: back to luneo's default", KEYS[rows[sel]]));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_stay_in_range() {
        let l = Look::default();
        assert_eq!(stepped(&l, R_GAP, -1, false), json!(0));
        assert_eq!(stepped(&l, R_GAP, 1, true), json!(10));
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
