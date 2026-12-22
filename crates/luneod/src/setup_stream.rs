//! Setup → Network displays (B-183): the Moonlight host switch, where devices find it, and the
//! paired devices (removable). The host lives in `stream.rs`.

use serde_json::{Value as Json, json};
use smithay_client_toolkit::seat::keyboard::Keysym;

use crate::app::{App, KeyIn};
use crate::panel::{Hit, Hits};
use crate::setup::{DETAIL_H, ROW_H, SUB_H, fit, note, selection, ui, upper};
use crate::theme::Theme;
use luneo_render::Canvas;

#[derive(Default)]
pub struct Page {
    sel: usize,
    /// The rows as last painted: a click or Enter acts only on the row the user saw.
    painted: std::cell::RefCell<Vec<Row>>,
    /// Device id whose removal waits for a second Enter.
    confirm: Option<String>,
}

#[derive(Clone, PartialEq, Debug)]
enum Row {
    /// `[stream] enabled`.
    Host,
    /// Where devices find the host.
    Address,
    Device(String),
    /// No device paired yet.
    NoDevice,
}

fn rows(app: &App) -> Vec<Row> {
    let mut v = vec![Row::Host];
    if !app.core.config.stream.enabled {
        return v;
    }
    v.push(Row::Address);
    if app.core.stream.devices.is_empty() {
        v.push(Row::NoDevice);
    }
    v.extend(app.core.stream.devices.iter().map(|(id, _)| Row::Device(id.clone())));
    v
}

pub fn load(app: &mut App, nav: &str) {
    if nav == "stream" {
        app.ui.setup.stream.confirm = None;
    }
}

pub fn counts(app: &App) -> (usize, usize) {
    (app.core.stream.devices.len(), 0)
}

fn press(app: &mut App, r: &Row) {
    match r {
        Row::Host => {
            let v = !app.core.config.stream.enabled;
            let call = if v {
                luneo_proto::Call { name: "config.set".into(), params: json!({ "key": "stream.enabled", "value": true }) }
            } else {
                luneo_proto::Call { name: "config.unset".into(), params: json!({ "key": "stream.enabled" }) }
            };
            if let Err(e) = crate::actions::run(app, call, false, false, true) {
                note(app, &e.message, true);
            }
        }
        Row::Address | Row::NoDevice => note(app, "in Moonlight: add a host by this address (or wait until it shows up), then pick it", false),
        Row::Device(id) => {
            if app.ui.setup.stream.confirm.as_deref() == Some(id) {
                app.ui.setup.stream.confirm = None;
                crate::stream::unpair(app, id);
                note(app, "removed: the device has to pair again with a PIN", false);
            } else {
                app.ui.setup.stream.confirm = Some(id.clone());
            }
        }
    }
}

pub fn key(app: &mut App, k: &KeyIn) -> bool {
    let list = rows(app);
    let n = list.len();
    let sel = app.ui.setup.stream.sel.min(n.saturating_sub(1));
    let row = list.get(sel).cloned();
    match k.sym {
        Keysym::Down => move_to(app, (sel + 1).min(n.saturating_sub(1))),
        Keysym::Up => move_to(app, sel.saturating_sub(1)),
        Keysym::Return | Keysym::KP_Enter | Keysym::space => {
            if let Some(r) = row.filter(|r| still_shown(app, sel, r)) {
                press(app, &r);
            }
        }
        Keysym::Delete => {
            if let Some(r @ Row::Device(_)) = row.filter(|r| still_shown(app, sel, r)) {
                press(app, &r);
            }
        }
        Keysym::Escape if app.ui.setup.stream.confirm.is_some() => app.ui.setup.stream.confirm = None,
        _ => return false,
    }
    true
}

fn move_to(app: &mut App, i: usize) {
    let p = &mut app.ui.setup.stream;
    if p.sel != i {
        p.confirm = None;
    }
    p.sel = i;
}

fn still_shown(app: &App, i: usize, r: &Row) -> bool {
    let painted = app.ui.setup.stream.painted.borrow();
    rows(app).get(i) == Some(r) && (painted.is_empty() || painted.get(i) == Some(r))
}

pub fn click(app: &mut App, hit: &Hit) {
    if let Hit::SetupRow(r) = *hit {
        let Some(row) = app.ui.setup.stream.painted.borrow().get(r).cloned() else { return };
        if rows(app).get(r) != Some(&row) {
            return;
        }
        let again = app.ui.setup.stream.sel == r;
        move_to(app, r);
        if again || row == Row::Host {
            press(app, &row);
        }
    }
}

pub fn scroll(app: &mut App, delta: i64) {
    let n = rows(app).len();
    let i = (app.ui.setup.stream.sel as i64 + delta).clamp(0, n.saturating_sub(1) as i64) as usize;
    move_to(app, i);
}

fn name_of(app: &App, id: &str) -> String {
    app.core.stream.devices.iter().find(|(d, _)| d == id).map(|(_, n)| n.clone()).unwrap_or_else(|| id.to_string())
}

fn texts(app: &App, r: &Row) -> (String, String) {
    match r {
        Row::Host => ("Moonlight host".into(), "devices with Moonlight extend or mirror this desktop".into()),
        Row::Address => ("Address".into(), "local network and Tailscale only".into()),
        Row::NoDevice => ("No device paired".into(), "pair from Moonlight: the panel asks for its PIN".into()),
        Row::Device(id) => (name_of(app, id), "paired".into()),
    }
}

pub fn search(app: &App) -> Vec<crate::setup::SearchRow> {
    rows(app)
        .iter()
        .enumerate()
        .filter(|(_, r)| matches!(r, Row::Host | Row::Address))
        .map(|(row, r)| {
            let (label, what) = texts(app, r);
            crate::setup::SearchRow { row, label, what }
        })
        .collect()
}

pub fn select(app: &mut App, i: usize) {
    move_to(app, i);
}

pub fn hint(app: &App) -> &'static str {
    let p = &app.ui.setup.stream;
    match rows(app).get(p.sel) {
        Some(Row::Host) => "enter switch · tab sections",
        Some(Row::Device(_)) if p.confirm.is_some() => "enter remove for good · esc keep",
        Some(Row::Device(_)) => "enter or del remove · tab sections",
        _ => "↑↓ move · tab sections · esc back",
    }
}

pub fn state(app: &App) -> Json {
    let p = &app.ui.setup.stream;
    json!({
        "selected": rows(app).get(p.sel).map(|r| format!("{r:?}")),
        "rows": rows(app).len(),
        "confirm": p.confirm,
    })
}

pub fn snapshot_state(app: &mut App) {
    let p = &mut app.ui.setup.stream;
    p.sel = 0;
    p.confirm = None;
    p.painted.borrow_mut().clear();
}

#[allow(clippy::too_many_arguments)]
pub fn paint(c: &mut Canvas, t: &Theme, app: &App, lx: f32, y: f32, lw: f32, h: f32, hits: &mut Hits) {
    let p = &app.ui.setup.stream;
    let st = &app.core.stream;
    let on = app.core.config.stream.enabled;
    let list = rows(app);
    *p.painted.borrow_mut() = list.clone();
    let sel = p.sel.min(list.len().saturating_sub(1));
    let lf = ui(t, t.fs_label, false);
    let sf = ui(t, t.fs_small, false);
    let bf = ui(t, t.fs_body, false);
    let rh = ROW_H + 18.0;
    let vx = crate::setup::value_x(lx, lw);
    let right = lx + lw - 20.0;
    let bottom = y + h - DETAIL_H;
    let mut ry = y + 6.0;
    for (i, r) in list.iter().enumerate() {
        let head = match r {
            Row::Host => Some("Host".to_string()),
            Row::NoDevice => Some("Paired devices".to_string()),
            Row::Device(_) if !matches!(list.get(i.wrapping_sub(1)), Some(Row::Device(_))) => {
                Some(format!("Paired devices · {}", st.devices.len()))
            }
            _ => None,
        };
        if let Some(head) = head {
            if ry + SUB_H + rh > bottom {
                break;
            }
            c.text(lx + 20.0, ry + SUB_H - 9.0, &upper(t, &head), lf, t.faint);
            ry += SUB_H;
        }
        if ry + rh > bottom {
            break;
        }
        let is_sel = i == sel;
        if is_sel {
            selection(c, t, lx, ry, lw, rh);
        }
        hits.push(lx, ry, lw, rh, Hit::SetupRow(i));
        let vf = ui(t, t.fs_body, is_sel);
        let vcol = if is_sel { t.text } else { t.muted };
        let cy = ry + rh / 2.0;
        let (ly, dy) = (cy - 9.0, cy + 11.0);
        let (label, what) = texts(app, r);
        let s_ = fit(c, &label, vf, vx - lx - 50.0);
        c.text(lx + 36.0, ly, &s_, vf, t.text);
        let s_ = fit(c, &what, sf, vx - lx - 50.0);
        c.text(lx + 36.0, dy, &s_, sf, t.faint);
        let (value, detail, vc): (String, String, _) = match r {
            Row::Host => {
                let detail = match st.status.as_str() {
                    _ if !on => "off: no port is open".to_string(),
                    "on" => "on: waiting for devices".to_string(),
                    "starting" | "" => "starting …".to_string(),
                    why => why.to_string(),
                };
                let warn = on && !matches!(st.status.as_str(), "on" | "starting" | "");
                (if on { "on" } else { "off" }.into(), detail, if warn { t.warn } else if on { t.accent } else { vcol })
            }
            Row::Address => {
                // A guest's host listens on 127.0.0.1 only.
                let a = if crate::guest() { vec!["127.0.0.1 (guest desktop)".to_string()] } else { crate::stream::addresses() };
                let v = if a.is_empty() { "no network".to_string() } else { a.join(" · ") };
                (v, "Moonlight usually finds it by itself (Avahi)".into(), vcol)
            }
            Row::NoDevice => ("—".into(), String::new(), vcol),
            Row::Device(id) => match (p.confirm.as_deref() == Some(id.as_str()), crate::stream::streaming(app, id)) {
                (true, _) => ("enter again: remove".into(), "it can pair again later".into(), t.warn),
                (false, Some(out)) => (format!("showing {out}"), "streaming now".into(), t.accent),
                (false, None) => ("not connected".into(), id.clone(), vcol),
            },
        };
        let s_ = fit(c, &value, vf, right - vx);
        c.text(vx, ly, &s_, vf, vc);
        let s_ = fit(c, &detail, sf, right - vx);
        c.text(vx, dy, &s_, sf, t.faint);
        ry += rh;
    }
    let dy = y + h - DETAIL_H;
    c.rect(lx + 20.0, dy, lw - 40.0, t.border.max(1.0), t.line);
    let l1 = "A Moonlight device shows a network display of its own (Extend) or a monitor (Mirror).";
    let l2 = "Keyboard and mouse of the device work here; the lock screen shows there too.";
    let s_ = fit(c, l1, bf, lw - 40.0);
    c.text(lx + 20.0, dy + 24.0, &s_, bf, t.text);
    let s_ = fit(c, l2, sf, lw - 40.0);
    c.text(lx + 20.0, dy + 50.0, &s_, sf, t.faint);
}
