//! Setup → Battery and Setup → Fingerprint (B-025). Battery: the charge limit (stop / start
//! thresholds, applied through the root helper with one password). Fingerprint: the enrolled
//! fingers (remove) and enrolling a new one with live feedback from the reader.
//!
//! The mouse never starts anything by clicking a row: ‹ › only change the value, a button
//! (Apply, Scan, Stop, Remove) does the work. Keys: ←→ choose, Enter applies / scans, Delete
//! removes a finger, Esc stops an enrollment.

use serde_json::{Value as Json, json};
use smithay_client_toolkit::seat::keyboard::Keysym;

use crate::app::{App, KeyIn};
use crate::charge;
use crate::fingerprint::{self, FINGERS};
use crate::hits::{Hits, SetupHit};
use crate::setup::pages::{SearchRow, SetupPage, along, detail, heading};
use crate::setup::{DETAIL_H, ROW_H, SUB_H, fit, nav_id, note, selection, ui};
use crate::theme::Theme;
use luneo_render::Canvas;

pub static PAGE: SetupPage = SetupPage {
    name: "device",
    reset: |app| app.ui.setup.device.sel = 0,
    search,
    counts,
    len: |app| rows(app).len(),
    sel: |app| &mut app.ui.setup.device.sel,
    load,
    left,
    snapshot: |app, _| {
        if !app.core.fingerprint.loaded {
            fingerprint::refresh(app);
        }
    },
    key,
    click,
    hint,
    state,
    paint,
    ..SetupPage::PLAIN
};

const STOPS: [u8; 9] = [50, 60, 70, 75, 80, 85, 90, 95, 100];
const STARTS: [u8; 12] = [0, 40, 45, 50, 55, 60, 65, 70, 75, 80, 85, 90];

/// `SetupHit::Field(row * FIELDS + k)`: k = 0 ‹, 1 ›, 2 the row's button.
const FIELDS: usize = 4;
const BTN_H: f32 = 24.0;

#[derive(Default)]
pub struct Page {
    sel: usize,
    /// Chosen but not yet applied thresholds (None: the current ones).
    stop: Option<u8>,
    start: Option<u8>,
    /// Finger offered for enrolling (index into the fingers not enrolled yet).
    pick: usize,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Row {
    /// No thresholds on this machine.
    NoBattery,
    Stop,
    Start,
    /// An enrolled finger (index into fingerprint.fingers).
    Finger(usize),
    Enroll,
    /// No reader / fprintd.
    NoReader,
}

fn rows_of(app: &App, nav: &str) -> Vec<Row> {
    let mut v = Vec::new();
    if nav == "battery" {
        match charge::read() {
            Some(l) => {
                v.push(Row::Stop);
                if l.start.is_some() {
                    v.push(Row::Start);
                }
            }
            None => v.push(Row::NoBattery),
        }
    } else {
        let fp = &app.core.fingerprint;
        if fp.device.is_some() {
            v.extend((0..fp.fingers.len()).map(Row::Finger));
            v.push(Row::Enroll);
        } else {
            v.push(Row::NoReader);
        }
    }
    v
}

fn rows(app: &App) -> Vec<Row> {
    rows_of(app, nav_id(app))
}

/// A row's label and short description, as `paint` draws them.
fn texts(app: &App, r: Row) -> (String, String) {
    let fp = &app.core.fingerprint;
    let (l, w): (String, String) = match r {
        Row::NoBattery => ("Charge limit".into(), "this battery has no charge thresholds".into()),
        Row::Stop => ("Stop charging at".into(), "keeps the battery healthy when mostly plugged in".into()),
        Row::Start => ("Start charging below".into(), "after unplugging, it only charges again under this".into()),
        Row::Finger(fi) => {
            let f = fp.fingers.get(fi).map(|f| fingerprint::label(f)).unwrap_or_default();
            (f, "unlocks the screen and answers password dialogs".into())
        }
        Row::Enroll => ("Add a finger".into(), fp.device.clone().unwrap_or_default()),
        Row::NoReader => {
            let d = if !fp.loaded { "looking for the reader …".to_string() } else { fp.error.clone().unwrap_or_else(|| "no fingerprint reader".into()) };
            ("Fingerprint".into(), d)
        }
    };
    (l, w)
}

/// Setup search (2026-12-11): each row's label and short description as painted, with its
/// index in `rows_of(app, nav)`.
pub fn search(app: &App, nav: &str) -> Vec<SearchRow> {
    rows_of(app, nav).into_iter().enumerate().map(|(row, r)| {
        let (label, what) = texts(app, r);
        SearchRow { row, label, what }
    }).collect()
}

/// A page opened: start fresh, read the fingers.
pub fn load(app: &mut App, nav: &str) {
    if nav != "battery" && nav != "fingerprint" {
        return;
    }
    app.ui.setup.device = Page::default();
    if nav == "fingerprint" {
        fingerprint::refresh(app);
    }
}

/// Fingers that can still be enrolled.
fn free_fingers(app: &App) -> Vec<&'static str> {
    FINGERS.iter().copied().filter(|f| !app.core.fingerprint.fingers.iter().any(|e| e == f)).collect()
}

fn picked(app: &App) -> Option<&'static str> {
    let free = free_fingers(app);
    free.get(app.ui.setup.device.pick.min(free.len().saturating_sub(1))).copied()
}

fn enrolling(app: &App) -> bool {
    app.core.fingerprint.enroll.as_ref().is_some_and(|e| e.done.is_none())
}

fn values(app: &App) -> (u8, Option<u8>) {
    let cur = charge::read();
    let p = &app.ui.setup.device;
    let stop = p.stop.or(cur.as_ref().map(|c| c.stop)).unwrap_or(100);
    let start = p.start.or(cur.and_then(|c| c.start));
    (stop, start)
}

/// The chosen thresholds differ from the battery's.
fn pending(app: &App) -> bool {
    let (stop, start) = values(app);
    charge::read().is_some_and(|c| c.stop != stop || c.start != start)
}

fn change(app: &mut App, r: Row, d: i64) {
    let (stop, start) = values(app);
    let free = free_fingers(app).len();
    let busy = enrolling(app);
    let p = &mut app.ui.setup.device;
    match r {
        Row::Stop => {
            let s = along(&STOPS, stop, d);
            p.stop = Some(s);
            // Keep start below stop.
            if let Some(st) = start.filter(|st| *st >= s) {
                p.start = Some(STARTS.iter().rev().copied().find(|x| *x < s).unwrap_or(0).min(st));
            }
        }
        Row::Start => {
            let s = along(&STARTS, start.unwrap_or(0), d);
            if s < stop {
                p.start = Some(s);
            }
        }
        Row::Enroll if free > 0 && !busy => p.pick = (p.pick as i64 + d).rem_euclid(free as i64) as usize,
        _ => {}
    }
}

/// The row's action: Apply, Scan / Stop, Remove.
fn press(app: &mut App, r: Row) {
    match r {
        Row::Stop | Row::Start => {
            if !pending(app) {
                note(app, "‹ › choose a value, then Apply", false);
                return;
            }
            let (stop, start) = values(app);
            match charge::set(app, start, stop, false) {
                Ok(e) => {
                    let p = &mut app.ui.setup.device;
                    p.stop = None;
                    p.start = None;
                    note(app, &format!("{e} · confirm with your password"), false);
                }
                Err(e) => note(app, &e, true),
            }
        }
        Row::Enroll => {
            if enrolling(app) {
                fingerprint::cancel(app);
                return;
            }
            let Some(f) = picked(app) else {
                note(app, "every finger is enrolled", false);
                return;
            };
            match fingerprint::enroll(app, f) {
                Ok(()) => note(app, &format!("{}: touch the reader (fprintd may ask for your password first)", fingerprint::label(f)), false),
                Err(e) => note(app, &e, true),
            }
        }
        Row::Finger(i) => {
            let Some(f) = app.core.fingerprint.fingers.get(i).cloned() else { return };
            match fingerprint::delete(app, &f) {
                Ok(()) => note(app, &format!("removing {} · confirm with your password", fingerprint::label(&f)), false),
                Err(e) => note(app, &e, true),
            }
        }
        _ => {}
    }
}

pub fn key(app: &mut App, k: &KeyIn) -> bool {
    let list = rows(app);
    let n = list.len();
    let sel = app.ui.setup.device.sel.min(n.saturating_sub(1));
    let r = list.get(sel).copied();
    match k.sym {
        Keysym::Right => {
            if let Some(r) = r {
                change(app, r, 1);
            }
        }
        Keysym::Return | Keysym::KP_Enter | Keysym::space => {
            // Enter on a finger removes nothing: that takes Delete.
            if let Some(r) = r.filter(|r| !matches!(r, Row::Finger(_))) {
                press(app, r);
            }
        }
        Keysym::Delete => {
            if let Some(r @ Row::Finger(_)) = r {
                press(app, r);
            }
        }
        // Esc stops a running enrollment; otherwise it goes back as everywhere in Setup.
        Keysym::Escape if enrolling(app) => fingerprint::cancel(app),
        Keysym::F5 => fingerprint::refresh(app),
        _ => return false,
    }
    true
}

/// ← on the page: the value before, where a row has several.
fn left(app: &mut App, _: &KeyIn) -> bool {
    let Some(&r @ (Row::Stop | Row::Start | Row::Enroll)) = rows(app).get(app.ui.setup.device.sel) else { return false };
    change(app, r, -1);
    true
}

pub fn click(app: &mut App, hit: &SetupHit) {
    let list = rows(app);
    match *hit {
        // A row click only selects.
        SetupHit::Row(r) => app.ui.setup.device.sel = r,
        SetupHit::Field(f) => {
            let (i, k) = (f / FIELDS, f % FIELDS);
            app.ui.setup.device.sel = i;
            let Some(&r) = list.get(i) else { return };
            match k {
                0 => change(app, r, -1),
                1 => change(app, r, 1),
                _ => press(app, r),
            }
        }
        _ => {}
    }
}

/// Navigation counts of page `nav`: (marked, rows).
pub fn counts(app: &App, nav: &str) -> (usize, usize) {
    (0, rows_of(app, nav).len())
}

pub fn hint(app: &App) -> &'static str {
    let p = &app.ui.setup.device;
    match rows(app).get(p.sel) {
        _ if enrolling(app) && nav_id(app) == "fingerprint" => "touch the reader until it says enrolled · esc stop",
        Some(Row::Stop | Row::Start) => "←→ choose · enter apply (password) · tab sections",
        Some(Row::Finger(_)) => "delete remove this finger (password) · tab sections",
        Some(Row::Enroll) => "←→ which finger · enter scan · tab sections",
        _ => "f5 check again · tab sections · esc back",
    }
}

pub fn state(app: &App) -> Json {
    let p = &app.ui.setup.device;
    json!({
        "selected": rows(app).get(p.sel).map(|r| format!("{r:?}")),
        "pending": { "stop": p.stop, "start": p.start },
        "pick": picked(app),
        "charge": charge::state(app),
        "fingerprint": fingerprint::state(app),
    })
}

/// A small button ending at `right`, vertically centred on `cy`.
#[allow(clippy::too_many_arguments)]
fn button(c: &mut Canvas, t: &Theme, right: f32, cy: f32, label: &str, primary: bool, hit: SetupHit, hits: &mut Hits) {
    let bf = ui(t, t.fs_small, false);
    let w = c.measure(label, bf) + 20.0;
    let (x, y) = (right - w, cy - BTN_H / 2.0);
    c.rrect(x, y, w, BTN_H, t.radius.min(4.0), t.surface);
    c.border(x, y, w, BTN_H, t.radius.min(4.0), 1.0, if primary { t.accent } else { t.line_strong });
    c.text(x + 10.0, cy, label, bf, if primary { t.accent } else { t.text });
    hits.push(x, y, w, BTN_H, hit);
}

#[allow(clippy::too_many_arguments)]
pub fn paint(c: &mut Canvas, t: &Theme, app: &App, lx: f32, y: f32, lw: f32, h: f32, hits: &mut Hits) {
    let nav = nav_id(app);
    let p = &app.ui.setup.device;
    let list = rows(app);
    let sel = p.sel.min(list.len().saturating_sub(1));
    let sf = ui(t, t.fs_small, false);
    let row_h = ROW_H + 24.0;
    let vx = crate::setup::value_x(lx, lw);
    let right = lx + lw - 20.0;
    let cur = charge::read();
    let (stop, start) = values(app);
    let fp = &app.core.fingerprint;
    let mut ry = y + 6.0;
    let head = if nav == "battery" { "Charge limit" } else { "Fingerprints" };
    heading(c, t, lx, ry, head);
    ry += SUB_H;
    for (i, r) in list.iter().enumerate() {
        if ry + row_h > y + h - DETAIL_H {
            break;
        }
        let is_sel = i == sel;
        let cy = ry + row_h / 2.0;
        let (ly, dy) = (cy - 10.0, cy + 12.0);
        if is_sel {
            selection(c, t, lx, ry, lw, row_h);
        }
        hits.push(lx, ry, lw, row_h, SetupHit::Row(i));
        let label_f = ui(t, t.fs_body, is_sel);
        let vf = ui(t, t.fs_body, is_sel);
        let vcol = if is_sel { t.text } else { t.muted };
        let field = |k: usize| SetupHit::Field(i * FIELDS + k);
        // "‹ value ›" with the arrows as their own click targets; the value gets the width of
        // the widest choice so the arrows stay put while clicking through.
        let slot = if nav == "battery" { c.measure("100 %", vf) } else { FINGERS.iter().map(|f| c.measure(&fingerprint::label(f), vf)).fold(0.0, f32::max) };
        let chooser = |c: &mut Canvas, hits: &mut Hits, v: &str, col, live: bool| {
            let aw = 24.0;
            let vw = slot.max(c.measure(v, vf));
            let acol = if live { t.muted } else { t.faint };
            c.text(vx, ly, "‹", vf, acol);
            c.text(vx + aw + vw + 8.0, ly, "›", vf, acol);
            c.text(vx + aw, ly, v, vf, col);
            if live {
                hits.push(vx - 6.0, ry + 4.0, aw + 2.0, row_h - 8.0, field(0));
                hits.push(vx + aw + vw, ry + 4.0, aw, row_h - 8.0, field(1));
            }
        };
        match *r {
            Row::NoBattery => {
                c.text(lx + 36.0, ly, "Charge limit", label_f, t.text);
                c.text(lx + 36.0, dy, "this battery has no charge thresholds", sf, t.faint);
            }
            Row::Stop | Row::Start => {
                let is_stop = *r == Row::Stop;
                let (name, what, v, now) = if is_stop {
                    ("Stop charging at", "keeps the battery healthy when mostly plugged in", Some(stop), cur.as_ref().map(|c| c.stop))
                } else {
                    ("Start charging below", "after unplugging, it only charges again under this", start, cur.as_ref().and_then(|c| c.start))
                };
                c.text(lx + 36.0, ly, name, label_f, t.text);
                let w = fit(c, what, sf, vx - lx - 50.0);
                c.text(lx + 36.0, dy, &w, sf, t.faint);
                let changed = v != now;
                chooser(c, hits, &v.map(|v| format!("{v} %")).unwrap_or_default(), if changed { t.accent } else { vcol }, true);
                let d = if app.core.charge.busy {
                    "applying … (password dialog)".to_string()
                } else if changed {
                    format!("now {} %", now.unwrap_or(0))
                } else if !charge::helper().is_file() {
                    "to change it: sudo scripts/install-battery-helper.sh".into()
                } else {
                    String::new()
                };
                let d = fit(c, &d, sf, right - vx - 90.0);
                c.text(vx, dy, &d, sf, t.faint);
                if changed && !app.core.charge.busy {
                    button(c, t, right, cy, "Apply", true, field(2), hits);
                }
            }
            Row::Finger(fi) => {
                let f = &fp.fingers[fi];
                c.text(lx + 18.0, ly, "✓", label_f, t.accent);
                c.text(lx + 36.0, ly, &fingerprint::label(f), label_f, t.text);
                c.text(lx + 36.0, dy, "unlocks the screen and answers password dialogs", sf, t.faint);
                c.text(vx, ly, "enrolled", vf, vcol);
                if !fp.busy {
                    button(c, t, right, cy, "Remove", false, field(2), hits);
                }
            }
            Row::Enroll => {
                c.text(lx + 36.0, ly, "Add a finger", label_f, t.text);
                let dev = fp.device.as_deref().unwrap_or("");
                let w = fit(c, dev, sf, vx - lx - 50.0);
                c.text(lx + 36.0, dy, &w, sf, t.faint);
                match &fp.enroll {
                    Some(e) if e.done.is_none() => {
                        chooser(c, hits, &fingerprint::label(&e.finger), t.accent, false);
                        let d = format!("{} · {} scan{}", e.last, e.scans, if e.scans == 1 { "" } else { "s" });
                        let d = fit(c, &d, sf, right - vx - 90.0);
                        c.text(vx, dy, &d, sf, t.accent);
                        button(c, t, right, cy, "Stop", false, field(2), hits);
                    }
                    other => {
                        let v = picked(app).map(fingerprint::label).unwrap_or_else(|| "all enrolled".into());
                        chooser(c, hits, &v, vcol, picked(app).is_some());
                        let d = match other {
                            Some(e) if e.done == Some(true) => format!("{} enrolled", fingerprint::label(&e.finger)),
                            Some(e) => format!("{}: {}", fingerprint::label(&e.finger), e.last),
                            None => "‹ › pick the finger, then Scan".into(),
                        };
                        let d = fit(c, &d, sf, right - vx - 90.0);
                        c.text(vx, dy, &d, sf, t.faint);
                        if picked(app).is_some() {
                            button(c, t, right, cy, "Scan", true, field(2), hits);
                        }
                    }
                }
            }
            Row::NoReader => {
                c.text(lx + 36.0, ly, "Fingerprint", label_f, t.text);
                let d = if !fp.loaded { "looking for the reader …".to_string() } else { fp.error.clone().unwrap_or_else(|| "no fingerprint reader".into()) };
                c.text(lx + 36.0, dy, &d, sf, t.faint);
            }
        }
        ry += row_h;
    }
    // Detail strip.
    let (l1, l2) = if nav == "battery" {
        ("Changing the limit touches the system: luneo asks for your password in its own dialog.", "The laptop keeps the limit across reboots.")
    } else {
        ("Adding or removing a finger asks for your password in luneo's own dialog.", "Scan: touch the reader several times until it says enrolled. Fingerprints live in fprintd.")
    };
    detail(c, t, lx, y + h, lw, l1, l2);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps() {
        assert_eq!(along(&STOPS, 80, 1), 85);
        assert_eq!(along(&STOPS, 80, -1), 75);
        assert_eq!(along(&STOPS, 100, 1), 100);
        assert_eq!(along(&STOPS, 50, -1), 50);
        // A value outside the list moves to its neighbours.
        assert_eq!(along(&STOPS, 82, 1), 85);
        assert_eq!(along(&STOPS, 82, -1), 80);
    }
}
