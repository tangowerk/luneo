//! Setup → luneo-wm → Input (W8, C-11): luneo-wm's touchpad, pointer and key repeat keys of
//! `[input]` (crates/wmconf, A-06). Written through `config.set` / `config.unset` (journal,
//! `luneo undo`); a value equal to luneo-wm's default is unset. The keyboard layout stays on
//! Setup → Keyboard layout. Same layout and keys as the Look page (`setup_wm`).

use std::cell::Cell;

use luneo_render::Canvas;
use luneo_wmconf::{AccelProfile, Input};
use serde_json::{Value as Json, json};
use smithay_client_toolkit::seat::keyboard::Keysym;

use crate::app::{App, KeyIn};
use crate::panel::{Hit, Hits};
use crate::setup::{DETAIL_H, ROW_H, SUB_H, fit, note, num_font, selection, ui, upper};
use crate::theme::Theme;

const R_TAP: usize = 0;
const R_CLICKFINGER: usize = 1;
const R_DWT: usize = 2;
const R_SCROLL: usize = 3;
const R_NATURAL: usize = 4;
const R_SPEED: usize = 5;
const R_ACCEL: usize = 6;
const R_LEFT: usize = 7;
const R_FOCUS: usize = 8;
const R_RATE: usize = 9;
const R_DELAY: usize = 10;
const ROWS: usize = 11;

/// The `[input]` key of each row.
const KEYS: [&str; ROWS] = [
    "tap",
    "clickfinger",
    "disable_while_typing",
    "scroll_factor",
    "natural_scroll",
    "pointer_speed",
    "accel_profile",
    "left_handed",
    "focus_follows_mouse",
    "repeat_rate",
    "repeat_delay",
];
const LABELS: [&str; ROWS] = [
    "Tap to click",
    "Two-finger click",
    "Off while typing",
    "Scroll speed",
    "Natural scrolling",
    "Pointer speed",
    "Acceleration",
    "Left-handed",
    "Focus follows mouse",
    "Key repeat rate",
    "Key repeat delay",
];

fn what_of(row: usize) -> &'static str {
    match row {
        R_TAP => "a tap clicks: one finger left, two right, three middle",
        R_CLICKFINGER => "two fingers pressed are a right click, three a middle click",
        R_DWT => "the touchpad ignores touches while you type",
        R_SCROLL => "two-finger scrolling is multiplied by this",
        R_NATURAL => "content follows the fingers; mouse wheels turn the other way",
        R_SPEED => "how far the pointer moves",
        R_ACCEL => "adaptive: faster movements go further · flat: games",
        R_LEFT => "swaps the left and right buttons",
        R_FOCUS => "the window under the pointer gets the keyboard, no click needed",
        R_RATE => "repeats per second while a key is held",
        _ => "how long a key is held before it repeats",
    }
}

const MAX_RATE: u32 = 100;
const MIN_DELAY: u32 = 100;
const MAX_DELAY: u32 = 2000;

#[derive(Default)]
pub struct Page {
    sel: usize,
    /// Kept for the setup API (the page has no scrolling list).
    scroll: Cell<usize>,
}

impl Page {
    pub fn reset_view(&mut self) {
        self.sel = 0;
        self.scroll.set(0);
    }
}

pub fn search(_app: &App) -> Vec<crate::setup::SearchRow> {
    LABELS.iter().enumerate().map(|(row, l)| crate::setup::SearchRow { row, label: l.to_string(), what: what_of(row).into() }).collect()
}

pub fn select(app: &mut App, i: usize) {
    app.ui.setup.wm.input.sel = i.min(ROWS - 1);
}

fn input(app: &App) -> &Input {
    &app.core.config.input
}

fn value(i: &Input, row: usize) -> Json {
    match row {
        R_TAP => json!(i.tap),
        R_CLICKFINGER => json!(i.clickfinger),
        R_DWT => json!(i.disable_while_typing),
        R_SCROLL => json!(i.scroll_factor),
        R_NATURAL => json!(i.natural_scroll),
        R_SPEED => json!(i.pointer_speed),
        R_ACCEL => json!(i.accel_profile),
        R_LEFT => json!(i.left_handed),
        R_FOCUS => json!(i.focus_follows_mouse),
        R_RATE => json!(i.repeat_rate),
        _ => json!(i.repeat_delay),
    }
}

fn changed(app: &App, row: usize) -> bool {
    value(input(app), row) != value(&Input::default(), row)
}

pub fn counts(app: &App) -> (usize, usize) {
    ((0..ROWS).filter(|r| changed(app, *r)).count(), ROWS)
}

/// Writes `[input] <key>`: luneo-wm's default is unset instead.
fn write(app: &mut App, row: usize, v: Json) {
    let key = format!("input.{}", KEYS[row]);
    let call = if v == value(&Input::default(), row) {
        luneo_proto::Call { name: "config.unset".into(), params: json!({ "key": key }) }
    } else {
        luneo_proto::Call { name: "config.set".into(), params: json!({ "key": key, "value": v }) }
    };
    if let Err(e) = crate::actions::run(app, call, false, false, true) {
        note(app, &e.message, true);
    }
}

/// `x` rounded to two decimals (no 0.30000000000000004 in the file).
fn r2(x: f64) -> f64 {
    (x * 100.0).round() / 100.0
}

/// The value one step (`d`) from the current one; `big`: Shift.
fn stepped(i: &Input, row: usize, d: i64, big: bool) -> Json {
    let d = d as f64;
    let int = |cur: u32, small: f64, large: f64, min: u32, max: u32| {
        let s = if big { large } else { small };
        // A value outside the offered range (hand edit) only moves back towards it.
        json!((cur as f64 + s * d).clamp(min.min(cur) as f64, max.max(cur) as f64) as u32)
    };
    match row {
        R_SCROLL => {
            // Finer below 1 (luneo's 0.4 lives there).
            let s = if big { 1.0 } else if i.scroll_factor < 1.0 || (i.scroll_factor == 1.0 && d < 0.0) { 0.05 } else { 0.1 };
            json!(r2((i.scroll_factor + s * d).clamp(0.1, 10.0)))
        }
        R_SPEED => json!(r2((i.pointer_speed + if big { 0.5 } else { 0.1 } * d).clamp(-1.0, 1.0))),
        R_ACCEL => json!(match i.accel_profile {
            AccelProfile::Adaptive => AccelProfile::Flat,
            AccelProfile::Flat => AccelProfile::Adaptive,
        }),
        R_RATE => int(i.repeat_rate, 1.0, 5.0, 1, MAX_RATE),
        R_DELAY => int(i.repeat_delay, 10.0, 50.0, MIN_DELAY, MAX_DELAY),
        _ => json!(!value(i, row).as_bool().unwrap_or(false)),
    }
}

fn change(app: &mut App, row: usize, d: i64, big: bool) {
    let v = stepped(input(app), row, d, big);
    if v != value(input(app), row) {
        write(app, row, v);
    }
}

fn reset(app: &mut App, row: usize) {
    if !changed(app, row) {
        note(app, "already luneo-wm's default", false);
        return;
    }
    write(app, row, value(&Input::default(), row));
    note(app, &format!("{}: back to luneo-wm's default", LABELS[row]), false);
}

fn is_toggle(row: usize) -> bool {
    matches!(row, R_TAP | R_CLICKFINGER | R_DWT | R_NATURAL | R_LEFT | R_FOCUS)
}

/// Rows whose value cycles through names (← and → both switch).
fn is_choice(row: usize) -> bool {
    row == R_ACCEL
}

// ---------------------------------------------------------------------------------------------
// Input

pub fn key(app: &mut App, k: &KeyIn) -> bool {
    let sel = app.ui.setup.wm.input.sel;
    match k.sym {
        Keysym::Down => app.ui.setup.wm.input.sel = (sel + 1).min(ROWS - 1),
        Keysym::Up => app.ui.setup.wm.input.sel = sel.saturating_sub(1),
        Keysym::Right | Keysym::space => change(app, sel, 1, k.shift),
        Keysym::Return | Keysym::KP_Enter if is_toggle(sel) || is_choice(sel) => change(app, sel, 1, false),
        Keysym::Delete => reset(app, sel),
        _ => return false,
    }
    true
}

/// ← on the page: one step down on a value; false (back to the navigation) on toggles.
pub fn left(app: &mut App, k: &KeyIn) -> bool {
    let sel = app.ui.setup.wm.input.sel;
    if is_toggle(sel) {
        return false;
    }
    change(app, sel, -1, k.shift);
    true
}

/// Click targets per row: SetupField(row * 2) ‹, row * 2 + 1 ›.
pub fn click(app: &mut App, hit: &Hit) {
    match *hit {
        Hit::SetupRow(r) if r < ROWS => {
            let again = app.ui.setup.wm.input.sel == r;
            app.ui.setup.wm.input.sel = r;
            if again && is_toggle(r) {
                change(app, r, 1, false);
            }
        }
        Hit::SetupField(f) if f / 2 < ROWS => {
            app.ui.setup.wm.input.sel = f / 2;
            change(app, f / 2, if f % 2 == 0 { -1 } else { 1 }, false);
        }
        _ => {}
    }
}

pub fn scroll(app: &mut App, delta: i64) {
    let p = &mut app.ui.setup.wm.input;
    p.sel = (p.sel as i64 + delta).clamp(0, ROWS as i64 - 1) as usize;
}

pub fn hint(app: &App) -> &'static str {
    let sel = app.ui.setup.wm.input.sel;
    if is_toggle(sel) {
        "space on/off · del default · tab sections"
    } else if is_choice(sel) {
        "←→ switch · del default · tab sections · esc back"
    } else {
        "←→ change (shift: big steps) · del default · tab sections · esc back"
    }
}

pub fn state(app: &App) -> Json {
    let i = input(app);
    json!({
        "selected": LABELS[app.ui.setup.wm.input.sel.min(ROWS - 1)],
        "input": (0..ROWS).map(|r| (KEYS[r].to_string(), value(i, r))).collect::<serde_json::Map<_, _>>(),
    })
}

/// Snapshot: `wminput` the first row, `wminput-edit` the scroll speed.
pub fn snapshot_state(app: &mut App, edit: bool) {
    app.ui.setup.wm.input.sel = if edit { R_SCROLL } else { R_TAP };
}

// ---------------------------------------------------------------------------------------------
// Paint

fn shown(i: &Input, row: usize) -> String {
    match row {
        R_SCROLL => format!("× {}", r2(i.scroll_factor)),
        R_SPEED => format!("{:+.1}", i.pointer_speed).replace("+0.0", "0"),
        R_ACCEL => match i.accel_profile {
            AccelProfile::Adaptive => "adaptive".into(),
            AccelProfile::Flat => "flat".into(),
        },
        R_RATE => format!("{} /s", i.repeat_rate),
        R_DELAY => format!("{} ms", i.repeat_delay),
        _ => String::new(),
    }
}

#[allow(clippy::too_many_arguments)]
pub fn paint(c: &mut Canvas, t: &Theme, app: &App, lx: f32, y: f32, lw: f32, h: f32, hits: &mut Hits) {
    let i = input(app);
    let sel = app.ui.setup.wm.input.sel.min(ROWS - 1);
    let lf = ui(t, t.fs_label, false);
    let sf = ui(t, t.fs_small, false);
    let bf = ui(t, t.fs_body, false);
    let nf = num_font(t, t.fs_body);
    let vx = if lw < 700.0 { crate::setup::value_x(lx, lw) } else { (lx + lw - 260.0).max(lx + 36.0 + 420.0) };
    // Eleven rows and three headings: a bit tighter than the Look page.
    let row_h = ROW_H + 10.0;
    // A low screen scrolls to keep the selected row in view.
    let bottom = y + h - DETAIL_H;
    let heads = [R_TAP, R_NATURAL, R_RATE].iter().filter(|r| **r <= sel).count() as f32;
    let start = hits.len();
    c.clip(lx, y, lw, bottom - y);
    let mut ry = y + 6.0 - crate::setup::follow_px(y + 6.0 + heads * SUB_H + (sel + 1) as f32 * row_h, bottom - 4.0);
    for (row, label) in LABELS.iter().enumerate() {
        let head = match row {
            R_TAP => Some("Touchpad"),
            R_NATURAL => Some("Touchpad and mouse"),
            R_RATE => Some("Keyboard"),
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
        c.text(lx + 36.0, ly, label, ui(t, t.fs_body, is_sel), t.text);
        let what = fit(c, what_of(row), sf, vx - lx - 50.0);
        c.text(lx + 36.0, dy, &what, sf, t.faint);
        if is_toggle(row) {
            crate::setup_idle::toggle(c, t, vx, cy, value(i, row).as_bool() == Some(true));
        } else {
            let col = if is_sel { t.text } else { t.muted };
            let v = shown(i, row);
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
    c.unclip();
    hits.clip_from(start, [lx, y, lw, bottom - y]);
    // Detail strip.
    let dy = y + h - DETAIL_H;
    c.rect(lx + 20.0, dy, lw - 40.0, t.border.max(1.0), t.line);
    let (l1, l2) = match sel {
        R_TAP | R_CLICKFINGER | R_DWT => ("Applies to every touchpad that offers it.", "the keyboard layout is under Input → Keyboard layout"),
        R_SCROLL => ("Touchpads and trackpoints only; mouse wheels keep their notches.", "0.1 … 10 · luneo's default is 0.4"),
        R_NATURAL => ("One setting for touchpads and mice.", "luneo's Hyprland setup had one for each; the migration took the touchpad's"),
        R_SPEED | R_ACCEL => ("libinput's speed and acceleration for every pointer device.", "-1 … 1, 0 is libinput's default · Shift+←→ in steps of 0.5"),
        R_LEFT => ("Mice and touchpads: the primary button is on the right.", "applies to every pointer device that offers it"),
        R_FOCUS => ("Moving the pointer onto a window focuses it.", "not while the panel has the keyboard · a window partly out of sight takes a click"),
        _ => ("Held keys repeat after the delay at this rate.", "the keyboard layout is under Input → Keyboard layout"),
    };
    let l1 = fit(c, l1, bf, lw - 40.0);
    c.text(lx + 20.0, dy + 24.0, &l1, bf, t.text);
    let l2 = fit(c, &format!("{l2}  ·  [input] {}  ·  del: back to luneo-wm's default", KEYS[sel]), sf, lw - 40.0);
    c.text(lx + 20.0, dy + 50.0, &l2, sf, t.faint);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_stay_in_range() {
        let i = Input::default();
        assert_eq!(stepped(&i, R_SCROLL, -1, false), json!(0.95));
        assert_eq!(stepped(&i, R_SCROLL, 1, false), json!(1.1));
        assert_eq!(stepped(&Input { scroll_factor: 0.4, ..i.clone() }, R_SCROLL, 1, false), json!(0.45));
        assert_eq!(stepped(&Input { scroll_factor: 0.1, ..i.clone() }, R_SCROLL, -1, true), json!(0.1));
        assert_eq!(stepped(&Input { scroll_factor: 9.5, ..i.clone() }, R_SCROLL, 1, true), json!(10.0));
        assert_eq!(stepped(&i, R_SPEED, 1, false), json!(0.1));
        assert_eq!(stepped(&Input { pointer_speed: 0.2, ..i.clone() }, R_SPEED, 1, false), json!(0.3));
        assert_eq!(stepped(&Input { pointer_speed: -0.8, ..i.clone() }, R_SPEED, -1, true), json!(-1.0));
        assert_eq!(stepped(&i, R_ACCEL, 1, false), json!("flat"));
        assert_eq!(stepped(&Input { accel_profile: AccelProfile::Flat, ..i.clone() }, R_ACCEL, -1, false), json!("adaptive"));
        assert_eq!(stepped(&i, R_TAP, 1, false), json!(false));
        assert_eq!(stepped(&i, R_LEFT, 1, false), json!(true));
        assert_eq!(stepped(&i, R_RATE, 1, true), json!(45));
        assert_eq!(stepped(&Input { repeat_rate: 1, ..i.clone() }, R_RATE, -1, false), json!(1));
        assert_eq!(stepped(&i, R_DELAY, -1, true), json!(200));
        // A hand-edited delay above the offered maximum only goes down.
        let i = Input { repeat_delay: 3000, ..i };
        assert_eq!(stepped(&i, R_DELAY, 1, false), json!(3000));
        assert_eq!(stepped(&i, R_DELAY, -1, false), json!(2990));
    }

    #[test]
    fn keys_are_wmconf_fields_and_defaults_match() {
        let d = Input::default();
        let t = (0..ROWS).map(|r| format!("{} = {}", KEYS[r], value(&d, r))).collect::<Vec<_>>();
        let c = luneo_wmconf::parse(&format!("[input]\n{}\n", t.join("\n"))).expect("every key known to wmconf");
        assert_eq!(c.input, d);
    }

    #[test]
    fn input_writes_go_through_config_edit() {
        let text = "# mine\n[input]\nkb_layout = \"de\" # mine too\n\n[panel]\nshared = true\n";
        let (t, old) = crate::config::edit(text, "input.scroll_factor", Some(&json!(0.4))).unwrap();
        assert_eq!(old, None);
        let c = crate::config::Config::parse(&t).unwrap();
        assert_eq!((c.input.scroll_factor, c.input.kb_layout.as_str()), (0.4, "de"));
        let (t2, _) = crate::config::edit(&t, "input.accel_profile", Some(&json!("flat"))).unwrap();
        assert_eq!(crate::config::Config::parse(&t2).unwrap().input.accel_profile, AccelProfile::Flat);
        // Out of range: luneod's check refuses it, so config.set writes nothing.
        let (bad, _) = crate::config::edit(&t, "input.pointer_speed", Some(&json!(1.5))).unwrap();
        assert!(crate::config::Config::parse(&bad).is_err());
        // Back to the default: the key goes, the rest of [input] stays byte for byte.
        let (back, old) = crate::config::edit(&t2, "input.accel_profile", None).unwrap();
        assert_eq!(old, Some(json!("flat")));
        let (back, _) = crate::config::edit(&back, "input.scroll_factor", None).unwrap();
        assert_eq!(back, text);
    }
}
