//! Setup → Companion (B-115): companion devices on/off, pairing with a QR code shown in the
//! panel, and the paired devices (connected or last seen, remove).
//!
//! Pairing and removing go through `luneo-bridge` (`pair --print`, `pair --close`, `revoke`):
//! it owns the store under `$XDG_STATE_HOME/luneo/companion` and its lock; luneod only reads
//! `devices.json`. While a code is open a 1 s timer checks for the new device and redraws the
//! countdown; nothing runs otherwise.

use std::time::Duration;

use calloop::timer::{TimeoutAction, Timer};
use serde_json::{Value as Json, json};
use smithay_client_toolkit::seat::keyboard::Keysym;

use crate::app::{App, KeyIn};
use crate::panel::{Hit, Hits};
use crate::setup::{DETAIL_H, ROW_H, SUB_H, fit, note, selection, ui, upper};
use crate::theme::Theme;
use luneo_render::{Canvas, Rgba};

/// `Hit::SetupField(row * FIELDS + k)`: k = 0 ‹, 1 ›, 2 the row's button.
const FIELDS: usize = 4;
const BTN_H: f32 = 24.0;

#[derive(Default)]
pub struct Page {
    sel: usize,
    /// Pairing offers read only instead of full control.
    read_only: bool,
}

/// An open pairing code (shown as a QR code).
pub struct Pairing {
    qr: String,
    code: String,
    hosts: Vec<String>,
    port: u64,
    expires: u64,
    read_only: bool,
    /// Devices before the code was opened (the new one is the one not in here).
    before: Vec<String>,
    /// QR modules, row by row.
    modules: Vec<Vec<bool>>,
}

#[derive(Default)]
pub struct State {
    pub pairing: Option<Pairing>,
    /// `luneo-bridge pair --print` is running.
    starting: bool,
    /// The last device paired here (shown until the page closes).
    paired: Option<String>,
    ticking: bool,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Row {
    Enabled,
    Pair,
    Device(usize),
}

#[derive(Clone, Debug)]
struct Device {
    id: String,
    name: String,
    scopes: Vec<String>,
    paired: u64,
    last_seen: Option<u64>,
}

fn store_dir() -> std::path::PathBuf {
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/state"));
    base.join("luneo/companion")
}

fn devices() -> Vec<Device> {
    let Ok(t) = std::fs::read_to_string(store_dir().join("devices.json")) else { return Vec::new() };
    let Ok(v) = serde_json::from_str::<Json>(&t) else { return Vec::new() };
    v["devices"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|d| {
            Some(Device {
                id: d["id"].as_str()?.to_string(),
                name: d["name"].as_str().unwrap_or("").to_string(),
                scopes: d["scopes"].as_array().into_iter().flatten().filter_map(|s| s.as_str().map(String::from)).collect(),
                paired: d["paired"].as_u64().unwrap_or(0),
                last_seen: d["last_seen"].as_u64(),
            })
        })
        .collect()
}

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn rows(_app: &App, list: &[Device]) -> Vec<Row> {
    let mut v = vec![Row::Enabled, Row::Pair];
    v.extend((0..list.len()).map(Row::Device));
    v
}

/// The panel shows this page.
fn on_page(app: &App) -> bool {
    crate::card::is_open(app)
        && app.ui.pal.open.as_ref().is_some_and(|p| p.mode == crate::palette::Mode::Setup)
        && crate::setup::nav_id(app) == "companion"
}

/// A device connected or left: the page shows it at once.
pub fn devices_changed(app: &mut App) {
    if on_page(app) {
        crate::card::refresh(app);
    }
}

pub fn load(app: &mut App) {
    app.ui.setup.companion = Page::default();
    app.core.companion_ui.paired = None;
}

fn enabled(app: &App) -> bool {
    app.core.config.companion.enabled
}

fn set_enabled(app: &mut App, on: bool) {
    let call = luneo_proto::Call { name: "config.set".into(), params: json!({ "key": "companion.enabled", "value": on }) };
    if let Err(e) = crate::actions::run(app, call, false, false, true) {
        note(app, &e.message, true);
        return;
    }
    if !on {
        close(app);
    }
}

fn bridge() -> String {
    crate::companion::bridge_binary().to_string_lossy().into_owned()
}

/// Opens a pairing code: `luneo-bridge pair --print` writes it and returns its data.
fn open(app: &mut App) {
    if !enabled(app) {
        note(app, "turn companion devices on first", false);
        return;
    }
    let s = &mut app.core.companion_ui;
    if s.starting {
        return;
    }
    s.starting = true;
    s.paired = None;
    let read_only = app.ui.setup.companion.read_only;
    let before: Vec<String> = devices().into_iter().map(|d| d.id).collect();
    let b = bridge();
    let mut argv = vec![b.as_str(), "pair", "--print"];
    if read_only {
        argv.push("--read-only");
    }
    let r = crate::fingerprint::run(
        app,
        &argv,
        None,
        Box::new(move |app: &mut App, code: Option<i32>, out: String| {
            app.core.companion_ui.starting = false;
            let v = out.lines().rev().find_map(|l| serde_json::from_str::<Json>(l).ok());
            match (code, v) {
                (Some(0), Some(v)) => opened(app, &v, read_only, before),
                _ => {
                    let msg = out.lines().last().unwrap_or("pairing failed").trim().to_string();
                    note(app, &msg, true);
                }
            }
            crate::card::refresh(app);
        }),
    );
    if let Err(e) = r {
        app.core.companion_ui.starting = false;
        note(app, &e, true);
    }
}

fn opened(app: &mut App, v: &Json, read_only: bool, before: Vec<String>) {
    let qr = v["qr"].as_str().unwrap_or("").to_string();
    let modules = match qrcode::QrCode::new(qr.as_bytes()) {
        Ok(q) => {
            let w = q.width();
            let colors = q.to_colors();
            colors.chunks(w).map(|r| r.iter().map(|c| *c == qrcode::Color::Dark).collect()).collect()
        }
        Err(e) => {
            note(app, &format!("QR code: {e}"), true);
            return;
        }
    };
    app.core.companion_ui.pairing = Some(Pairing {
        qr,
        code: v["code"].as_str().unwrap_or("").to_string(),
        hosts: v["hosts"].as_array().into_iter().flatten().filter_map(|h| h.as_str().map(String::from)).collect(),
        port: v["port"].as_u64().unwrap_or(0),
        expires: v["expires"].as_u64().unwrap_or(0),
        read_only,
        before,
        modules,
    });
    eprintln!("luneod: companion pairing code open");
    tick(app);
}

/// Closes the open code (also in the store, so it can't be used any more).
fn close(app: &mut App) {
    if app.core.companion_ui.pairing.take().is_none() {
        return;
    }
    let b = bridge();
    if let Err(e) = crate::fingerprint::run(app, &[b.as_str(), "pair", "--close"], None, Box::new(|_, _, _| {})) {
        eprintln!("luneod: companion: closing the code: {e}");
    }
}

/// Once a second while a code is open: new device? expired? Redraws the countdown.
fn tick(app: &mut App) {
    let s = &mut app.core.companion_ui;
    if s.ticking {
        return;
    }
    s.ticking = true;
    let _ = app.handle().insert_source(Timer::from_duration(Duration::from_secs(1)), |_, _, app: &mut App| {
        app.core.companion_ui.ticking = false;
        let Some(p) = app.core.companion_ui.pairing.as_ref() else { return TimeoutAction::Drop };
        let shown = on_page(app);
        if !shown {
            // The page was left: the code goes with it.
            close(app);
        } else if let Some(d) = devices().into_iter().find(|d| !p.before.contains(&d.id)) {
            eprintln!("luneod: companion {} paired", d.id);
            // The store closed the code itself.
            app.core.companion_ui.pairing = None;
            app.core.companion_ui.paired = Some(if d.name.is_empty() { d.id } else { d.name });
        } else if now() > p.expires || !store_dir().join("pairing.json").exists() {
            close(app);
            note(app, "the pairing code expired", false);
        } else {
            tick(app);
        }
        if crate::card::is_open(app) {
            crate::card::refresh(app);
        }
        TimeoutAction::Drop
    });
}

fn revoke(app: &mut App, d: &Device) {
    let b = bridge();
    let id = d.id.clone();
    let r = crate::fingerprint::run(
        app,
        &[b.as_str(), "revoke", &d.id],
        None,
        Box::new(move |app: &mut App, code: Option<i32>, out: String| {
            if code == Some(0) {
                note(app, &format!("removed {id}"), false);
                let n = devices().len() + 2;
                let p = &mut app.ui.setup.companion;
                p.sel = p.sel.min(n - 1);
            } else {
                note(app, out.lines().last().unwrap_or("remove failed").trim(), true);
            }
            crate::card::refresh(app);
        }),
    );
    if let Err(e) = r {
        note(app, &e, true);
    }
}

fn change(app: &mut App, r: Row) {
    match r {
        Row::Enabled => set_enabled(app, !enabled(app)),
        Row::Pair if app.core.companion_ui.pairing.is_none() => {
            let p = &mut app.ui.setup.companion;
            p.read_only = !p.read_only;
        }
        _ => {}
    }
}

fn press(app: &mut App, r: Row, list: &[Device]) {
    match r {
        Row::Enabled => change(app, r),
        Row::Pair => {
            if app.core.companion_ui.pairing.is_some() {
                close(app);
            } else {
                open(app);
            }
        }
        Row::Device(i) => {
            if let Some(d) = list.get(i) {
                revoke(app, d);
            }
        }
    }
}

pub fn key(app: &mut App, k: &KeyIn) -> bool {
    let list = devices();
    let rs = rows(app, &list);
    let n = rs.len();
    let sel = app.ui.setup.companion.sel.min(n - 1);
    let r = rs[sel];
    match k.sym {
        Keysym::Down => app.ui.setup.companion.sel = (sel + 1).min(n - 1),
        Keysym::Up => app.ui.setup.companion.sel = sel.saturating_sub(1),
        Keysym::Left | Keysym::Right => change(app, r),
        // Enter on a device removes nothing: that takes Delete.
        Keysym::Return | Keysym::KP_Enter | Keysym::space if !matches!(r, Row::Device(_)) => press(app, r, &list),
        Keysym::Delete if matches!(r, Row::Device(_)) => press(app, r, &list),
        // Esc closes an open code; otherwise it goes back as everywhere in Setup.
        Keysym::Escape if app.core.companion_ui.pairing.is_some() => close(app),
        _ => return false,
    }
    true
}

pub fn click(app: &mut App, hit: &Hit) {
    let list = devices();
    let rs = rows(app, &list);
    match *hit {
        // A row click only selects.
        Hit::SetupRow(r) => app.ui.setup.companion.sel = r,
        Hit::SetupField(f) => {
            let (i, k) = (f / FIELDS, f % FIELDS);
            app.ui.setup.companion.sel = i;
            let Some(&r) = rs.get(i) else { return };
            if k < 2 {
                change(app, r);
            } else {
                press(app, r, &list);
            }
        }
        _ => {}
    }
}

pub fn scroll(app: &mut App, delta: i64) {
    let n = devices().len() + 2;
    let p = &mut app.ui.setup.companion;
    p.sel = (p.sel as i64 + delta).clamp(0, n as i64 - 1) as usize;
}

pub fn counts(_app: &App) -> (usize, usize) {
    (0, devices().len() + 2)
}

pub fn hint(app: &App) -> &'static str {
    let list = devices();
    let rs = rows(app, &list);
    if app.core.companion_ui.pairing.is_some() {
        return "scan the code with the companion app · esc close the code";
    }
    match rs.get(app.ui.setup.companion.sel) {
        Some(Row::Enabled) => "enter / ←→ on or off · tab sections",
        Some(Row::Pair) => "←→ full control or read only · enter show the code · tab sections",
        Some(Row::Device(_)) => "delete remove this device · tab sections",
        None => "tab sections · esc back",
    }
}

pub fn state(app: &App) -> Json {
    let s = &app.core.companion_ui;
    json!({
        "selected": rows(app, &devices()).get(app.ui.setup.companion.sel).map(|r| format!("{r:?}")),
        "read_only": app.ui.setup.companion.read_only,
        "pairing": s.pairing.as_ref().map(|p| json!({ "code": p.code, "hosts": p.hosts, "port": p.port, "expires": p.expires, "read_only": p.read_only, "qr": p.qr })),
        "starting": s.starting,
        "paired": s.paired,
        "devices": devices().iter().map(|d| d.id.clone()).collect::<Vec<_>>(),
    })
}

fn ago(secs: u64) -> String {
    match secs {
        0..60 => "just now".into(),
        60..3600 => format!("{} min ago", secs / 60),
        3600..86400 => format!("{} h ago", secs / 3600),
        _ => format!("{} days ago", secs / 86400),
    }
}

/// Where a device may connect from, in words.
fn listen_words(app: &App) -> String {
    let words: Vec<String> = app
        .core
        .config
        .companion
        .listen
        .iter()
        .map(|l| match l.as_str() {
            "tailscale" => "Tailscale".to_string(),
            "lan" => "local network".to_string(),
            "local" => "this machine".to_string(),
            other => other.to_string(),
        })
        .collect();
    words.join(", ")
}

#[allow(clippy::too_many_arguments)]
fn button(c: &mut Canvas, t: &Theme, right: f32, cy: f32, label: &str, primary: bool, hit: Hit, hits: &mut Hits) {
    let bf = ui(t, t.fs_small, false);
    let w = c.measure(label, bf) + 20.0;
    let (x, y) = (right - w, cy - BTN_H / 2.0);
    c.rrect(x, y, w, BTN_H, t.radius.min(4.0), t.surface);
    c.border(x, y, w, BTN_H, t.radius.min(4.0), 1.0, if primary { t.accent } else { t.line_strong });
    c.text(x + 10.0, cy, label, bf, if primary { t.accent } else { t.text });
    hits.push(x, y, w, BTN_H, hit);
}

/// The QR code: dark modules on white with a quiet zone, runs of a row drawn as one rect.
fn paint_qr(c: &mut Canvas, modules: &[Vec<bool>], x: f32, y: f32, size: f32) {
    let n = modules.len();
    if n == 0 {
        return;
    }
    let quiet = 4;
    let m = (size / (n + 2 * quiet) as f32).floor().max(1.0);
    let side = m * (n + 2 * quiet) as f32;
    c.rrect(x, y, side, side, 6.0, Rgba(255, 255, 255, 255));
    let ox = x + m * quiet as f32;
    let oy = y + m * quiet as f32;
    let dark = Rgba(0, 0, 0, 255);
    for (r, row) in modules.iter().enumerate() {
        let mut col = 0;
        while col < n {
            if !row[col] {
                col += 1;
                continue;
            }
            let start = col;
            while col < n && row[col] {
                col += 1;
            }
            c.rect(ox + start as f32 * m, oy + r as f32 * m, (col - start) as f32 * m, m, dark);
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub fn paint(c: &mut Canvas, t: &Theme, app: &App, lx: f32, y: f32, lw: f32, h: f32, hits: &mut Hits) {
    let list = devices();
    let rs = rows(app, &list);
    let p = &app.ui.setup.companion;
    let s = &app.core.companion_ui;
    let sel = p.sel.min(rs.len() - 1);
    let lf = ui(t, t.fs_label, false);
    let sf = ui(t, t.fs_small, false);
    let bf = ui(t, t.fs_body, false);
    let row_h = ROW_H + 24.0;
    let vx = lx + 36.0 + 300.0;
    let right = lx + lw - 20.0;
    let bottom = y + h - DETAIL_H;
    let on = enabled(app);
    let connected = crate::companion::connected(app);
    let mut ry = y + 6.0;
    c.text(lx + 20.0, ry + SUB_H - 9.0, &upper(t, "Companion"), lf, t.faint);
    ry += SUB_H;
    for (i, r) in rs.iter().enumerate() {
        if let Row::Device(0) = r {
            // The open code takes the space of the device list (drawn below).
            if s.pairing.is_some() {
                break;
            }
            c.text(lx + 20.0, ry + SUB_H - 9.0, &upper(t, "Paired devices"), lf, t.faint);
            ry += SUB_H;
        }
        if ry + row_h > bottom {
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
        let field = |k: usize| Hit::SetupField(i * FIELDS + k);
        let chooser = |c: &mut Canvas, hits: &mut Hits, v: &str, slot: f32, col, live: bool| {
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
            Row::Enabled => {
                c.text(lx + 36.0, ly, "Companion devices", label_f, t.text);
                let w = fit(c, "a paired tablet shows agents, media and notifications and sets the volume", sf, vx - lx - 50.0);
                c.text(lx + 36.0, dy, &w, sf, t.faint);
                let slot = c.measure("off", vf);
                chooser(c, hits, if on { "on" } else { "off" }, slot, if on { t.accent } else { vcol }, true);
                let d = match (on, app.core.companion.running()) {
                    (false, _) => "nothing listens on the network".to_string(),
                    (true, true) => format!("port {} · from {}", app.core.config.companion.port, listen_words(app)),
                    (true, false) => app.core.companion.last_exit().map_or("starting …".to_string(), |e| format!("bridge {e}")),
                };
                let d = fit(c, &d, sf, right - vx);
                c.text(vx, dy, &d, sf, t.faint);
            }
            Row::Pair => {
                c.text(lx + 36.0, ly, "Pair a device", label_f, t.text);
                let w = fit(c, "shows a QR code for the luneo companion app (valid 5 minutes)", sf, vx - lx - 50.0);
                c.text(lx + 36.0, dy, &w, sf, t.faint);
                let slot = c.measure("full control", vf);
                let ro = s.pairing.as_ref().map_or(p.read_only, |pg| pg.read_only);
                chooser(c, hits, if ro { "read only" } else { "full control" }, slot, vcol, s.pairing.is_none());
                let d = if let Some(name) = &s.paired {
                    format!("paired: {name}")
                } else if ro {
                    "sees everything, changes nothing".into()
                } else {
                    "also volume, media, workspaces, do not disturb".into()
                };
                let d = fit(c, &d, sf, right - vx - 90.0);
                c.text(vx, dy, &d, sf, if s.paired.is_some() { t.accent } else { t.faint });
                if s.pairing.is_some() {
                    button(c, t, right, cy, "Close", false, field(2), hits);
                } else if on && !s.starting {
                    button(c, t, right, cy, "Pair", true, field(2), hits);
                }
            }
            Row::Device(di) => {
                let d = &list[di];
                let live = connected.iter().find(|(id, _)| *id == d.id);
                if live.is_some() {
                    c.text(lx + 18.0, ly, "●", label_f, t.accent);
                }
                let name = if d.name.is_empty() { d.id.as_str() } else { d.name.as_str() };
                c.text(lx + 36.0, ly, name, label_f, t.text);
                let rights = if d.scopes.iter().any(|s| s == "control") { "full control" } else { "read only" };
                let paired = chrono_date(d.paired);
                let w = if d.name.is_empty() { format!("{rights} · paired {paired}") } else { format!("{} · {rights} · paired {paired}", d.id) };
                let w = fit(c, &w, sf, vx - lx - 50.0);
                c.text(lx + 36.0, dy, &w, sf, t.faint);
                let v = match live {
                    Some((_, addr)) => format!(
                        "connected{}",
                        addr.as_deref().map(|a| format!(" from {}", a.trim_start_matches("::ffff:"))).unwrap_or_default()
                    ),
                    None => d.last_seen.map_or("never connected".to_string(), |s| format!("last seen {}", ago(now().saturating_sub(s)))),
                };
                let v = fit(c, &v, vf, right - vx - 90.0);
                c.text(vx, ly, &v, vf, if live.is_some() { t.accent } else { vcol });
                button(c, t, right, cy, "Remove", false, field(2), hits);
            }
        }
        ry += row_h;
    }
    if let Some(pg) = &s.pairing {
        paint_pairing(c, t, pg, lx, ry + 12.0, lw, bottom - ry - 24.0);
    } else if list.is_empty() && ry + SUB_H < bottom {
        c.text(lx + 20.0, ry + SUB_H - 9.0, &upper(t, "Paired devices"), lf, t.faint);
        c.text(lx + 36.0, ry + SUB_H + 20.0, "none yet", sf, t.faint);
    }
    // Detail strip.
    let dy = y + h - DETAIL_H;
    c.rect(lx, dy, lw, t.border.max(1.0), t.line);
    let l1 = fit(c, "Devices connect over TLS to this machine's certificate; the QR code carries its fingerprint.", bf, lw - 40.0);
    c.text(lx + 20.0, dy + 24.0, &l1, bf, t.text);
    let l2 = fit(c, "Remove ends a device's connection at once. Notification texts stay on this machine ([companion] notify_bodies).", sf, lw - 40.0);
    c.text(lx + 20.0, dy + 50.0, &l2, sf, t.faint);
}

/// "2026-12-10" from Unix seconds.
fn chrono_date(secs: u64) -> String {
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = (secs / 86400) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y}-{m:02}-{d:02}")
}

fn paint_pairing(c: &mut Canvas, t: &Theme, p: &Pairing, lx: f32, y: f32, lw: f32, h: f32) {
    let size = h.clamp(120.0, 300.0);
    let qx = lx + 36.0;
    paint_qr(c, &p.modules, qx, y, size);
    let tx = qx + size + 32.0;
    let tw = lx + lw - 20.0 - tx;
    let bf = ui(t, t.fs_body, false);
    let sf = ui(t, t.fs_small, false);
    let big = luneo_render::Font { family: t.font_num, size: 32.0, weight: 400 };
    let mut ty = y + 18.0;
    let l = fit(c, "Scan with the luneo companion app", bf, tw);
    c.text(tx, ty, &l, bf, t.text);
    ty += 44.0;
    let code = format!("{} {}", &p.code[..p.code.len().min(4)], p.code.get(4..).unwrap_or(""));
    c.text(tx, ty, &code, big, t.accent);
    ty += 36.0;
    let l = fit(c, "pairing code (inside the QR code, used once)", sf, tw);
    c.text(tx, ty, &l, sf, t.faint);
    ty += 32.0;
    let left = p.expires.saturating_sub(now());
    let lines = [
        format!("addresses  {} (port {})", p.hosts.join(", "), p.port),
        format!("rights     {}", if p.read_only { "read only" } else { "full control" }),
        format!("valid      {}:{:02}", left / 60, left % 60),
    ];
    for l in lines {
        let l = fit(c, &l, sf, tw);
        c.text(tx, ty, &l, sf, t.muted);
        ty += 22.0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates() {
        assert_eq!(chrono_date(0), "1970-01-01");
        assert_eq!(chrono_date(1_796_860_800), "2026-12-10");
    }
}
