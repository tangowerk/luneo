//! Setup → Battery & fingerprint (B-025): the battery charge limit (stop / start thresholds,
//! applied through the root helper with one password) and the fingerprints (enroll with live
//! feedback from the reader, delete). ←→ choose a value, Enter applies, Delete removes a finger,
//! Esc stops an enrollment.

use serde_json::{Value as Json, json};
use smithay_client_toolkit::seat::keyboard::Keysym;

use crate::app::{App, KeyIn};
use crate::charge;
use crate::fingerprint::{self, FINGERS};
use crate::panel::{Hit, Hits};
use crate::setup::{DETAIL_H, ROW_H, SUB_H, fit, note, selection, ui, upper};
use crate::theme::Theme;
use luneo_render::Canvas;

const STOPS: [u8; 9] = [50, 60, 70, 75, 80, 85, 90, 95, 100];
const STARTS: [u8; 12] = [0, 40, 45, 50, 55, 60, 65, 70, 75, 80, 85, 90];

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

fn rows(app: &App) -> Vec<Row> {
    let mut v = Vec::new();
    match charge::read() {
        Some(l) => {
            v.push(Row::Stop);
            if l.start.is_some() {
                v.push(Row::Start);
            }
        }
        None => v.push(Row::NoBattery),
    }
    let fp = &app.core.fingerprint;
    if fp.device.is_some() {
        v.extend((0..fp.fingers.len()).map(Row::Finger));
        v.push(Row::Enroll);
    } else {
        v.push(Row::NoReader);
    }
    v
}

/// The page opened: read the fingers.
pub fn load(app: &mut App, nav: &str) {
    if nav != "device" {
        return;
    }
    app.ui.setup.device = Page::default();
    fingerprint::refresh(app);
}

/// Fingers that can still be enrolled.
fn free_fingers(app: &App) -> Vec<&'static str> {
    FINGERS.iter().copied().filter(|f| !app.core.fingerprint.fingers.iter().any(|e| e == f)).collect()
}

fn values(app: &App) -> (u8, Option<u8>) {
    let cur = charge::read();
    let p = &app.ui.setup.device;
    let stop = p.stop.or(cur.as_ref().map(|c| c.stop)).unwrap_or(100);
    let start = p.start.or(cur.and_then(|c| c.start));
    (stop, start)
}

/// Next value of `list` from `v` in direction `d` (the nearest one when `v` isn't in the list).
fn step(list: &[u8], v: u8, d: i64) -> u8 {
    let i = list.iter().position(|x| *x >= v).unwrap_or(list.len() - 1) as i64;
    let i = if list.get(i as usize) == Some(&v) || d < 0 { i + d } else { i };
    list[i.clamp(0, list.len() as i64 - 1) as usize]
}

fn change(app: &mut App, r: Row, d: i64) {
    let (stop, start) = values(app);
    let free = free_fingers(app).len();
    let p = &mut app.ui.setup.device;
    match r {
        Row::Stop => {
            let s = step(&STOPS, stop, d);
            p.stop = Some(s);
            // Keep start below stop.
            if let Some(st) = start.filter(|st| *st >= s) {
                p.start = Some(STARTS.iter().rev().copied().find(|x| *x < s).unwrap_or(0).min(st));
            }
        }
        Row::Start => {
            let s = step(&STARTS, start.unwrap_or(0), d);
            if s < stop {
                p.start = Some(s);
            }
        }
        Row::Enroll if free > 0 => p.pick = (p.pick as i64 + d).rem_euclid(free as i64) as usize,
        _ => {}
    }
}

fn press(app: &mut App, r: Row) {
    match r {
        Row::Stop | Row::Start => {
            let (stop, start) = values(app);
            let cur = charge::read();
            if cur.as_ref().is_some_and(|c| c.stop == stop && c.start == start) {
                note(app, "←→ choose a value, then enter applies it", false);
                return;
            }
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
            if app.core.fingerprint.enroll.as_ref().is_some_and(|e| e.done.is_none()) {
                return;
            }
            let free = free_fingers(app);
            let Some(f) = free.get(app.ui.setup.device.pick.min(free.len().saturating_sub(1))).copied() else {
                note(app, "every finger is enrolled", false);
                return;
            };
            match fingerprint::enroll(app, f) {
                Ok(()) => note(app, &format!("{}: touch the reader (fprintd may ask for your password first)", fingerprint::label(f)), false),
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
        Keysym::Down => app.ui.setup.device.sel = (sel + 1).min(n.saturating_sub(1)),
        Keysym::Up => app.ui.setup.device.sel = sel.saturating_sub(1),
        Keysym::Left | Keysym::Right => {
            if let Some(r) = r {
                change(app, r, if k.sym == Keysym::Right { 1 } else { -1 });
            }
        }
        Keysym::Return | Keysym::KP_Enter | Keysym::space => {
            if let Some(r) = r {
                press(app, r);
            }
        }
        Keysym::Delete => {
            if let Some(Row::Finger(i)) = r
                && let Some(f) = app.core.fingerprint.fingers.get(i).cloned()
            {
                match fingerprint::delete(app, &f) {
                    Ok(()) => note(app, &format!("deleting {} · confirm with your password", fingerprint::label(&f)), false),
                    Err(e) => note(app, &e, true),
                }
            }
        }
        // Esc stops a running enrollment; otherwise it goes back as everywhere in Setup.
        Keysym::Escape if app.core.fingerprint.enroll.as_ref().is_some_and(|e| e.done.is_none()) => {
            fingerprint::cancel(app);
        }
        Keysym::F5 => fingerprint::refresh(app),
        _ => return false,
    }
    true
}

pub fn click(app: &mut App, hit: &Hit) {
    if let Hit::SetupRow(r) = *hit {
        let again = app.ui.setup.device.sel == r;
        app.ui.setup.device.sel = r;
        if again && let Some(&row) = rows(app).get(r) {
            press(app, row);
        }
    }
}

pub fn scroll(app: &mut App, delta: i64) {
    let n = rows(app).len();
    let p = &mut app.ui.setup.device;
    p.sel = (p.sel as i64 + delta).clamp(0, n.saturating_sub(1) as i64) as usize;
}

/// Navigation counts: (pending changes, rows).
pub fn counts(app: &App) -> (usize, usize) {
    (0, rows(app).len())
}

pub fn hint(app: &App) -> &'static str {
    let p = &app.ui.setup.device;
    let enrolling = app.core.fingerprint.enroll.as_ref().is_some_and(|e| e.done.is_none());
    match rows(app).get(p.sel) {
        _ if enrolling => "touch the reader until it says enrolled · esc stop",
        Some(Row::Stop | Row::Start) => "←→ choose · enter apply (password) · tab sections",
        Some(Row::Finger(_)) => "delete remove this finger (password) · tab sections",
        Some(Row::Enroll) => "←→ which finger · enter enroll · tab sections",
        _ => "f5 check again · tab sections · esc back",
    }
}

pub fn state(app: &App) -> Json {
    let p = &app.ui.setup.device;
    json!({
        "selected": rows(app).get(p.sel).map(|r| format!("{r:?}")),
        "pending": { "stop": p.stop, "start": p.start },
        "pick": free_fingers(app).get(p.pick).copied(),
        "charge": charge::state(app),
        "fingerprint": fingerprint::state(app),
    })
}

#[allow(clippy::too_many_arguments)]
pub fn paint(c: &mut Canvas, t: &Theme, app: &App, lx: f32, y: f32, lw: f32, h: f32, hits: &mut Hits) {
    let p = &app.ui.setup.device;
    let list = rows(app);
    let sel = p.sel.min(list.len().saturating_sub(1));
    let lf = ui(t, t.fs_label, false);
    let sf = ui(t, t.fs_small, false);
    let bf = ui(t, t.fs_body, false);
    let row_h = ROW_H + 24.0;
    let vx = lx + 36.0 + 300.0;
    let cur = charge::read();
    let (stop, start) = values(app);
    let fp = &app.core.fingerprint;
    let mut ry = y + 6.0;
    let mut last_head = "";
    for (i, r) in list.iter().enumerate() {
        let head = match r {
            Row::NoBattery | Row::Stop | Row::Start => "Battery",
            _ => "Fingerprint",
        };
        if head != last_head {
            c.text(lx + 20.0, ry + SUB_H - 9.0, &upper(t, head), lf, t.faint);
            ry += SUB_H;
            last_head = head;
        }
        if ry + row_h > y + h - DETAIL_H {
            break;
        }
        let is_sel = i == sel;
        let cy = ry + row_h / 2.0;
        let (ly, dy) = (cy - 10.0, cy + 12.0);
        if is_sel {
            selection(c, t, lx, ry, lw, row_h);
        }
        hits.push(lx, ry, lw, row_h, Hit::SetupRow(i));
        let label_f = ui(t, t.fs_body, is_sel);
        let vf = ui(t, t.fs_body, is_sel);
        let vcol = if is_sel { t.text } else { t.muted };
        let value = |c: &mut Canvas, v: &str, d: &str, col| {
            c.text(vx, ly, v, vf, col);
            let d = fit(c, d, sf, lw - (vx - lx) - 20.0);
            c.text(vx, dy, &d, sf, t.faint);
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
                let pending = v != now;
                let v = v.map(|v| format!("‹ {v} % ›")).unwrap_or_default();
                let d = if app.core.charge.busy {
                    "applying … (password dialog)".to_string()
                } else if pending {
                    format!("now {} % · enter applies", now.unwrap_or(0))
                } else if !charge::helper().is_file() {
                    "to change it: sudo scripts/install-battery-helper.sh".into()
                } else {
                    String::new()
                };
                value(c, &v, &d, if pending { t.accent } else { vcol });
            }
            Row::Finger(fi) => {
                let f = &fp.fingers[fi];
                c.text(lx + 18.0, ly, "✓", label_f, t.accent);
                c.text(lx + 36.0, ly, &fingerprint::label(f), label_f, t.text);
                c.text(lx + 36.0, dy, "unlocks the screen and answers password dialogs", sf, t.faint);
                value(c, "enrolled", if is_sel { "delete: remove it" } else { "" }, vcol);
            }
            Row::Enroll => {
                c.text(lx + 36.0, ly, "Enroll a finger", label_f, t.text);
                let dev = fp.device.as_deref().unwrap_or("");
                let w = fit(c, dev, sf, vx - lx - 50.0);
                c.text(lx + 36.0, dy, &w, sf, t.faint);
                match &fp.enroll {
                    Some(e) if e.done.is_none() => {
                        let d = format!("{} · {} scan{}", e.last, e.scans, if e.scans == 1 { "" } else { "s" });
                        value(c, &fingerprint::label(&e.finger), &d, t.accent);
                    }
                    other => {
                        let free = free_fingers(app);
                        let v = free.get(p.pick.min(free.len().saturating_sub(1))).map(|f| format!("‹ {} ›", fingerprint::label(f))).unwrap_or_else(|| "all enrolled".into());
                        let d = match other {
                            Some(e) if e.done == Some(true) => format!("{} enrolled", fingerprint::label(&e.finger)),
                            Some(e) => format!("{}: {}", fingerprint::label(&e.finger), e.last),
                            None => "enter: touch the reader several times".into(),
                        };
                        value(c, &v, &d, vcol);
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
    let dy = y + h - DETAIL_H;
    c.rect(lx, dy, lw, t.border.max(1.0), t.line);
    let l1 = "Changes here touch the system: luneo asks for your password in its own dialog.";
    let l2 = "The charge limit stays in the laptop across reboots; fingerprints live in fprintd.";
    let l1 = fit(c, l1, bf, lw - 40.0);
    c.text(lx + 20.0, dy + 24.0, &l1, bf, t.text);
    let l2 = fit(c, l2, sf, lw - 40.0);
    c.text(lx + 20.0, dy + 50.0, &l2, sf, t.faint);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps() {
        assert_eq!(step(&STOPS, 80, 1), 85);
        assert_eq!(step(&STOPS, 80, -1), 75);
        assert_eq!(step(&STOPS, 100, 1), 100);
        assert_eq!(step(&STOPS, 50, -1), 50);
        // A value outside the list moves to its neighbours.
        assert_eq!(step(&STOPS, 82, 1), 85);
        assert_eq!(step(&STOPS, 82, -1), 80);
    }
}
