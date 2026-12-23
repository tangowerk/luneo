
//! Setup mode of the panel (M12b, SPEC 2026-12-05): luneo's settings, page by page.
//!
//! Left the navigation (pages grouped by topic), right the open page. Most pages draw themselves
//! (`setup_*.rs`); this file holds the navigation, the search over all settings (every page's rows
//! as links, `Kind::Link`) and the Monitors page, whose rows are fields of the selected monitor's
//! `[[output]]` entry written through `monitors::update` (journalled: `luneo undo`).

use std::cell::Cell;

use luneo_render::{Canvas, Font, Rgba};
use serde_json::{Value as Json, json};
use smithay_client_toolkit::seat::keyboard::Keysym;

use crate::app::{App, KeyIn};
use crate::panel::{Hit, Hits};
use crate::theme::Theme;

const NAV_W: f32 = 232.0;
const NAV_ROW: f32 = 25.0;
/// Below this width (a TV set) Setup shows the list of pages or one page, not both.
const TWO_PANES: f32 = 760.0;
/// The way back to the list of pages above a page on a narrow screen.
const BACK_H: f32 = 30.0;
/// Height of a topic heading in the navigation.
const TOPIC_H: f32 = 22.0;
pub(crate) const ROW_H: f32 = 30.0;
pub(crate) const SUB_H: f32 = 26.0;
pub(crate) const DETAIL_H: f32 = 72.0;

#[derive(Clone, Debug, PartialEq)]
enum Kind {
    Bool,
    Text,
    /// Fixed values with their own labels; `true`: ←→ cycles through them.
    Pick(Vec<(String, Json)>, bool),
    /// Opens something of its own.
    Run,
    /// A search hit on one of luneo's own pages: its row there (Enter opens the page on it).
    Link(usize),
}

#[derive(Clone, Debug)]
struct Opt {
    /// "monitor <key> · <field>" (searched with the label).
    name: String,
    desc: String,
    def: Json,
    cur: Json,
    kind: Kind,
    /// Navigation entry id.
    nav: &'static str,
    sub: String,
    label: String,
    /// Monitor field (Monitors page, for the selected monitor); None: a search link.
    mon: Option<&'static str>,
}

#[derive(Clone, Copy, Debug, PartialEq, Default)]
enum Focus {
    #[default]
    Nav,
    List,
    /// The monitor arrangement (Monitors page).
    Arrange,
}

#[derive(Clone, Debug)]
enum Edit {
    Text(String),
    Menu(Vec<(String, Json)>, usize),
}

struct Nav {
    id: &'static str,
    label: &'static str,
    /// Topic heading above the first page of a topic (KC 2026-12-11: sorted by topics).
    topic: &'static str,
}

/// Id and label of navigation entry `i` (panel:rows).
pub fn nav_info(i: usize) -> Option<(&'static str, &'static str)> {
    NAV.get(i).map(|n| (n.id, n.label))
}

const fn nav(id: &'static str, label: &'static str, topic: &'static str) -> Nav {
    Nav { id, label, topic }
}

const NAV: [Nav; 28] = [
    nav("effects", "Effects", "Look"),
    nav("desktop", "Desktop", "Desktop"),
    nav("monitors", "Monitors", ""),
    nav("stream", "Network displays", ""),
    nav("games", "Games", ""),
    nav("keyboard", "Keyboard layout", "Input"),
    nav("keys", "Keys", ""),
    nav("wmlook", "Look", "luneo-wm"),
    nav("wmrules", "Window rules", ""),
    nav("wminput", "Input", ""),
    nav("idle", "Idle", "Power"),
    nav("power", "Power & lid", ""),
    nav("battery", "Battery", ""),
    nav("ai", "AI", "Assistants"),
    nav("agents", "Agents", ""),
    nav("dictation", "Dictation", ""),
    nav("whatsapp", "WhatsApp", ""),
    nav("optional", "Apps", "Apps"),
    nav("apps", "Default apps", "System"),
    nav("time", "Date & time", ""),
    nav("printers", "Printers", ""),
    nav("session", "Programs & drives", ""),
    nav("privacy", "Privacy", ""),
    nav("autostart", "Autostart", ""),
    nav("env", "Environment", ""),
    nav("fingerprint", "Fingerprint", ""),
    nav("updates", "System updates", ""),
    nav("system", "System check", ""),
];

/// A row of one of luneo's own pages for the search over all settings: its index in the page's
/// rows, label and short description as painted.
pub struct SearchRow {
    pub row: usize,
    pub label: String,
    pub what: String,
}

#[derive(Default)]
pub struct State {
    opts: Vec<Opt>,
    nav: usize,
    focus: Focus,
    sel: usize,
    scroll: Cell<usize>,
    rows_vis: Cell<usize>,
    edit: Option<Edit>,
    /// Monitors page: the monitors and the selected one.
    mons: Vec<crate::monitors::Mon>,
    mon: usize,
    /// Dragged monitor: (index, press x, y, pointer x, y) in card coordinates.
    drag: Option<(usize, f32, f32, f32, f32)>,
    /// Last painted arrangement: origin x, y, px per logical px, layout min x, y.
    arr: Cell<(f32, f32, f32, i64, i64)>,
    /// Keys page (M12d).
    pub keys: crate::setup_keys::Page,
    /// Autostart and Environment pages (M12e).
    pub lists: crate::setup_lists::Page,
    /// luneo-wm pages: Look and Window rules (W8).
    pub wm: crate::setup_wm::Page,
    /// Desktop page (M12f).
    pub desktop: crate::setup_desktop::Page,
    /// System page (B-095).
    pub system: crate::setup_system::Page,
    /// Battery & fingerprint page (B-025).
    pub device: crate::setup_device::Page,
    /// Default apps page (B-121).
    pub apps: crate::setup_apps::Page,
    pub optional: crate::setup_optional::Page,
    /// Keyboard layout page (B-122).
    pub keyboard: crate::setup_keyboard::Page,
    /// Date & time page (B-123).
    pub time: crate::setup_time::Page,
    /// Printers page (B-125).
    pub printers: crate::setup_printers::Page,
    /// System updates page (B-124).
    pub updates: crate::setup_updates::Page,
    pub stream: crate::setup_stream::Page,
    /// Idle page (B-059).
    pub idle: crate::setup_idle::Page,
    /// Dictation page (B-061).
    pub dictate: crate::setup_dictate::Page,
    /// WhatsApp page (B-116).
    pub whatsapp: crate::setup_whatsapp::Page,
    pub privacy: crate::setup_privacy::Page,
    pub ai: crate::setup_ai::Page,
}

/// Pages without a filter of their own give way to the search over all settings while
/// something is typed ("Filter all settings"); an empty field shows the page again.
fn unfiltered_page(app: &App, ids: &[&str]) -> bool {
    let id = NAV[app.ui.setup.nav].id;
    ids.contains(&id) && query(app).is_empty()
}

fn desktop_page(app: &App) -> bool {
    unfiltered_page(app, &crate::setup_desktop::PAGES)
}

fn idle_page(app: &App) -> bool {
    unfiltered_page(app, &["idle"])
}

fn dictate_page(app: &App) -> bool {
    unfiltered_page(app, &["dictation"])
}

fn whatsapp_page(app: &App) -> bool {
    unfiltered_page(app, &["whatsapp"])
}

fn privacy_page(app: &App) -> bool {
    unfiltered_page(app, &["privacy"])
}

fn ai_page(app: &App) -> bool {
    unfiltered_page(app, &["ai"])
}

fn time_page(app: &App) -> bool {
    unfiltered_page(app, &["time"])
}

fn printers_page(app: &App) -> bool {
    unfiltered_page(app, &["printers"])
}

fn keyboard_page(app: &App) -> bool {
    unfiltered_page(app, &["keyboard"])
}

fn optional_page(app: &App) -> bool {
    unfiltered_page(app, &["optional"])
}

fn apps_page(app: &App) -> bool {
    unfiltered_page(app, &["apps"])
}

fn device_page(app: &App) -> bool {
    unfiltered_page(app, &["battery", "fingerprint"])
}

/// Id of the open page.
pub(crate) fn nav_id(app: &App) -> &'static str {
    NAV[app.ui.setup.nav].id
}

fn system_page(app: &App) -> bool {
    unfiltered_page(app, &["system"])
}

fn updates_page(app: &App) -> bool {
    unfiltered_page(app, &["updates"])
}

fn stream_page(app: &App) -> bool {
    unfiltered_page(app, &["stream"])
}

/// One of the luneo-wm pages (Look, Window rules, Input): its id.
fn wm_page(app: &App) -> Option<&'static str> {
    let id = NAV[app.ui.setup.nav].id;
    unfiltered_page(app, &crate::setup_wm::PAGES).then_some(id)
}

fn keys_page(app: &App) -> bool {
    NAV[app.ui.setup.nav].id == "keys"
}

/// The current page is one of the keyed lists (autostart, env).
fn list_page(app: &App) -> Option<&'static str> {
    let id = NAV[app.ui.setup.nav].id;
    crate::setup_lists::which(id).map(|_| id)
}

/// Keys or a list page: the page handles its own rows, search and form.
fn custom_page(app: &App) -> bool {
    keys_page(app) || list_page(app).is_some() || wm_page(app).is_some() || desktop_page(app) || idle_page(app) || dictate_page(app) || whatsapp_page(app) || privacy_page(app) || ai_page(app) || system_page(app)
}

impl State {
    fn keys_form_closed(&self) -> bool {
        self.keys.form_closed()
    }
    fn keys_reset(&mut self) {
        self.keys.reset_view();
    }
}

/// Loads the Monitors page and the Keys rows.
pub fn load(app: &mut App) {
    let s = &mut app.ui.setup;
    s.opts.clear();
    if s.nav >= NAV.len() {
        s.nav = 0;
    }
    load_monitors(app);
    crate::setup_keys::load(app);
}

// ---------------------------------------------------------------------------------------------
// Monitors page (M12c)

const ARR_H: f32 = 200.0;

/// Re-reads the monitors and rebuilds the selected monitor's lines.
fn load_monitors(app: &mut App) {
    let mons = crate::monitors::list(app);
    let s = &mut app.ui.setup;
    if s.mon >= mons.len() || s.mons.is_empty() {
        s.mon = mons.iter().position(|m| m.focused).unwrap_or(0);
    }
    s.mons = mons;
    s.opts.retain(|o| o.mon.is_none());
    if let Some(m) = s.mons.get(s.mon) {
        let extra = mon_opts(m, &s.mons, &app.core.config.beam);
        s.opts.extend(extra);
    }
}

fn cur_mon(app: &App) -> Option<&crate::monitors::Mon> {
    app.ui.setup.mons.get(app.ui.setup.mon)
}

/// Monitors changed (hotplug, reload, a revert): refresh an open Monitors page.
pub fn monitors_changed(app: &mut App) {
    crate::pages::also(app, crate::palette::Mode::Setup, monitors_changed_here);
    monitors_changed_here(app);
}

fn monitors_changed_here(app: &mut App) {
    if app.ui.pal.open.as_ref().is_some_and(|p| p.mode == crate::palette::Mode::Setup) && !app.ui.setup.opts.is_empty() {
        load_monitors(app);
        crate::card::refresh_soon(app);
    }
}

fn mopt(m: &crate::monitors::Mon, field: &'static str, label: &str, sub: &str, desc: &str, kind: Kind, cur: Json, def: Json) -> Opt {
    Opt {
        name: format!("monitor {} · {field}", m.key),
        desc: desc.into(),
        def,
        cur,
        kind,
        nav: "monitors",
        sub: sub.into(),
        label: label.into(),
        mon: Some(field),
    }
}

const GEOMETRY: &str = "__geometry";
const FLICKER: &str = "__flicker";
const LAG: &str = "__lag";

/// The rows of a monitor: what `[[output]]` has (mode, scale, rotation, VRR, on/off; the position
/// comes from the arrangement), mirroring (B-156) when another monitor is on. Bit depth, colour
/// and reserved areas don't exist on luneo-wm.
fn mon_opts(m: &crate::monitors::Mon, all: &[crate::monitors::Mon], beams: &[luneo_wmconf::Beam]) -> Vec<Opt> {
    let mut v = Vec::new();
    let head = match &m.name {
        Some(n) if m.internal => format!("{} · {n}", m.label),
        Some(n) if m.key.starts_with("desc:") => format!("{} · {n} · matched by desc:", m.label),
        Some(n) => format!("{} · {n}", m.label),
        None => format!("{} · not connected", m.label),
    };
    let rule_s = |f: &str| m.ruled(f).cloned();
    if m.connected() {
        let modes = crate::monitors::sorted_modes(m);
        let mut items = vec![("preferred".to_string(), json!("preferred"))];
        items.extend(modes.iter().map(|s| (s.replace('x', "×").replace('@', " @ ") + " Hz", json!(s))));
        let cur = rule_s("mode").unwrap_or_else(|| json!("preferred"));
        v.push(mopt(m, "mode", "Mode", &head, "Resolution and refresh rate; \"preferred\" lets the monitor choose. Changing it asks “Keep?” for 15 s.", Kind::Pick(items, false), cur, json!("preferred")));
        let mut sc = vec![("1 (default)".to_string(), json!("auto"))];
        for s in crate::monitors::scales(m.w, m.h) {
            let (lw, lh) = ((m.w as f64 / s).round() as i64, (m.h as f64 / s).round() as i64);
            sc.push((format!("{}  ({lw}×{lh})", num_str(s, false)), json!(s)));
        }
        let cur = rule_s("scale").unwrap_or(json!(m.scale));
        v.push(mopt(m, "scale", "Scale", &head, "Only scales that give a whole-pixel logical size. Asks “Keep?”.", Kind::Pick(sc, true), cur, json!("auto")));
        let rot: Vec<(String, Json)> = luneo_wmconf::Transform::ALL
            .iter()
            .map(|t| {
                let label = match t.name() {
                    "normal" => "normal".to_string(),
                    "flipped" => "flipped".to_string(),
                    n if n.starts_with("flipped-") => format!("flipped, {}°", &n[8..]),
                    n => format!("{n}°"),
                };
                (label, json!(t.name()))
            })
            .collect();
        let cur = rule_s("transform").unwrap_or(json!("normal"));
        v.push(mopt(m, "transform", "Rotation", &head, "Turns the picture for a monitor standing on its side. Asks “Keep?” for 15 s.", Kind::Pick(rot, false), cur, json!("normal")));
        let vrr = vec![("off".to_string(), json!("off")), ("on".to_string(), json!("on")), ("fullscreen only".to_string(), json!("fullscreen"))];
        v.push(mopt(m, "vrr", "Variable refresh rate", &head, "Adaptive sync (FreeSync/G-Sync); asks \"Keep?\" and goes back after 15 s without an answer.", Kind::Pick(vrr, true), rule_s("vrr").unwrap_or(json!("fullscreen")), json!("fullscreen")));
        let others: Vec<(String, Json)> = all
            .iter()
            .filter(|o| o.placed() && o.name != m.name)
            .filter_map(|o| o.name.as_ref().map(|n| (format!("{} · {n}", o.label), json!(n))))
            .collect();
        if !others.is_empty() {
            let mut items = vec![("off (extends the desktop)".to_string(), json!("none"))];
            items.extend(others);
            let cur = rule_s("mirror").unwrap_or(json!("none"));
            v.push(mopt(m, "mirror", "Mirror", &head, "Shows another monitor's picture, fitted whole; its windows move there until it stops. Asks “Keep?”.", Kind::Pick(items, false), cur, json!("none")));
        }
        if m.name.as_deref().is_some_and(|n| n.starts_with("NET-")) && m.desc.contains("beam-") {
            v.push(mopt(m, GEOMETRY, "Picture geometry", &head, "A test picture on the TV set: position, size and sides, by arrow keys or controller.", Kind::Run, Json::Null, Json::Null));
            v.push(mopt(m, LAG, "Lag test", &head, "Measures with a high-speed camera how much later than the monitor it shows a change.", Kind::Run, Json::Null, Json::Null));
            let beam = beams.iter().find(|b| m.name.as_deref().and_then(|n| n.strip_prefix("NET-")) == Some(&b.name));
            // Only interlaced modes flicker.
            if let Some(b) = beam.filter(|b| b.mode.contains('i')) {
                let items = [("off", "off"), ("light (sharper)", "light"), ("strong", "strong")].map(|(l, v)| (l.to_string(), json!(v)));
                v.push(mopt(m, FLICKER, "Flicker filter", &head, "Mixes neighbouring lines so that thin ones don't flicker. Never in games.", Kind::Pick(items.to_vec(), true), json!(b.flicker_filter), json!(luneo_wmconf::Flicker::default())));
            }
        }
        v.push(mopt(m, "disabled", "Enabled", &head, "Turns the monitor off (the last one can't be). Asks “Keep?”.", Kind::Bool, json!(!m.disabled), json!(true)));
    } else {
        let r = |f: &str| m.ruled(f).cloned().unwrap_or(json!(""));
        v.push(mopt(m, "mode", "Mode", &head, "Mode used when it is connected (WxH@Hz or preferred).", Kind::Text, r("mode"), json!("preferred")));
        v.push(mopt(m, "position", "Position", &head, "Position when connected (XxY, logical pixels).", Kind::Text, r("position"), json!("auto")));
        v.push(mopt(m, "scale", "Scale", &head, "Scale when connected.", Kind::Text, r("scale"), json!("auto")));
        v.push(mopt(m, "__rule", "Remembered settings", &head, "This monitor is not connected. Delete forgets its settings.", Kind::Text, json!("del forgets"), Json::Null));
    }
    v
}

/// Whether `o` is set in luneo.toml.
fn changed(app: &App, o: &Opt) -> bool {
    match o.mon {
        Some("__rule") => cur_mon(app).is_some_and(|m| m.rule.is_some()),
        Some(FLICKER) => o.cur != o.def,
        Some(f) => cur_mon(app).is_some_and(|m| m.ruled(f).is_some()),
        None => false,
    }
}

/// Writes a monitor field (None: remove it from the rule).
fn set_mon(app: &mut App, field: &'static str, value: Option<Json>) {
    let Some(m) = cur_mon(app).cloned() else { return };
    let res = if field == "__rule" {
        if value.is_some() {
            return;
        }
        crate::monitors::forget(app, &m)
    } else if field == FLICKER {
        let name = m.name.as_deref().unwrap_or_default().trim_start_matches("NET-");
        let value = value.filter(|v| *v != json!(luneo_wmconf::Flicker::default()));
        let call = luneo_proto::Call { name: "wm.beam".into(), params: json!({ "name": name, "flicker_filter": value }) };
        crate::actions::run(app, call, false, false, true).map(drop).map_err(|e| e.message)
    } else {
        let value = match (field, value) {
            ("disabled", Some(Json::Bool(on))) => (!on).then_some(json!(true)),
            // luneo-wm's scale is a number (the text row of a monitor that isn't connected).
            ("scale", Some(Json::String(s))) if s.parse::<f64>().is_ok() => s.parse::<f64>().ok().map(|f| json!(f)),
            (_, Some(Json::String(s))) if s.is_empty() => None,
            (_, v) => v,
        };
        crate::monitors::update(app, &m, field, value)
    };
    load_monitors(app);
    match res {
        Ok(()) => note(app, "", false),
        Err(e) => note(app, &e, true),
    }
}

/// Monitor indices in the arrangement and the rest (off, mirroring, not connected).
fn placed(s: &State) -> Vec<usize> {
    (0..s.mons.len()).filter(|&i| s.mons[i].placed()).collect()
}

fn logical_rect(m: &crate::monitors::Mon) -> crate::monitors::Rect {
    let (w, h) = m.logical();
    (m.x, m.y, w, h)
}

fn others(s: &State, sel: usize) -> Vec<crate::monitors::Rect> {
    placed(s).into_iter().filter(|&i| i != sel).map(|i| logical_rect(&s.mons[i])).collect()
}

/// Arrow keys in the arrangement: dock to the next spot (Shift: slide along the edge).
fn arrange_key(app: &mut App, k: &KeyIn) -> bool {
    let s = &app.ui.setup;
    let (dx, dy) = match k.sym {
        Keysym::Left => (-1, 0),
        Keysym::Right => (1, 0),
        Keysym::Up => (0, -1),
        Keysym::Down => (0, 1),
        _ => return false,
    };
    let sel = s.mon;
    let Some(m) = s.mons.get(sel).filter(|m| m.placed()) else { return true };
    let others = others(s, sel);
    if others.is_empty() {
        return true;
    }
    let r = logical_rect(m);
    let target = if k.shift {
        crate::monitors::slide(r, &others, dx, dy, 40)
    } else {
        crate::monitors::step_dock(&crate::monitors::candidates(r.2, r.3, &others), (r.0, r.1), dx, dy)
    };
    if let Some((x, y)) = target {
        let mons = s.mons.clone();
        if let Err(e) = crate::monitors::move_to(app, &mons, sel, x, y) {
            note(app, &e, true);
        }
        load_monitors(app);
    }
    true
}

/// Selects monitor `i` (its lines rebuild).
fn select_mon(app: &mut App, i: usize) {
    let s = &mut app.ui.setup;
    if i < s.mons.len() && i != s.mon {
        s.mon = i;
        s.sel = 0;
        s.scroll.set(0);
        s.edit = None;
        load_monitors(app);
    }
}

pub fn dragging(app: &App) -> bool {
    app.ui.setup.drag.is_some()
}

pub fn drag_motion(app: &mut App, x: f32, y: f32) {
    if let Some(d) = app.ui.setup.drag.as_mut() {
        d.3 = x;
        d.4 = y;
    }
}

/// Drop: dock at the nearest free spot to where the monitor was let go.
pub fn drag_end(app: &mut App, x: f32, y: f32) {
    let Some((i, px, py, _, _)) = app.ui.setup.drag.take() else { return };
    if (x - px).abs() < 4.0 && (y - py).abs() < 4.0 {
        return;
    }
    let s = &app.ui.setup;
    let Some(m) = s.mons.get(i) else { return };
    let (_, _, k, _, _) = s.arr.get();
    let r = logical_rect(m);
    let (nx, ny) = (r.0 + ((x - px) / k) as i64, r.1 + ((y - py) / k) as i64);
    let others = others(s, i);
    let Some((tx, ty)) = crate::monitors::nearest(&crate::monitors::candidates(r.2, r.3, &others), nx, ny) else { return };
    let mons = s.mons.clone();
    if let Err(e) = crate::monitors::move_to(app, &mons, i, tx, ty) {
        note(app, &e, true);
    }
    load_monitors(app);
}

#[allow(clippy::too_many_arguments)]
fn paint_arrangement(c: &mut Canvas, t: &Theme, app: &App, x: f32, y: f32, w: f32, h: f32, hits: &mut Hits) {
    let s = &app.ui.setup;
    let lf = ui(t, t.fs_label, false);
    let sf = ui(t, t.fs_small, false);
    let nf = num_font(t, t.fs_small);
    c.rect(x, y + h - 1.0, w, t.border.max(1.0), t.line);
    c.text(x + 20.0, y + 16.0, &upper(t, "Arrangement"), lf, if s.focus == Focus::Arrange { t.accent } else { t.faint });
    let hint = "drag · arrows dock · shift+arrows slide · space next · enter settings";
    let hw = c.measure(hint, sf);
    if hw < w - 160.0 {
        c.text(x + w - 20.0 - hw, y + 16.0, hint, sf, t.faint);
    }
    let pl = placed(s);
    let rest: Vec<usize> = (0..s.mons.len()).filter(|i| !pl.contains(i)).collect();
    let area_h = h - 44.0 - if rest.is_empty() { 0.0 } else { 26.0 };
    if !pl.is_empty() {
        let rects: Vec<_> = pl.iter().map(|&i| (i, logical_rect(&s.mons[i]))).collect();
        let minx = rects.iter().map(|r| r.1.0).min().unwrap_or(0);
        let miny = rects.iter().map(|r| r.1.1).min().unwrap_or(0);
        let maxx = rects.iter().map(|r| r.1.0 + r.1.2).max().unwrap_or(1);
        let maxy = rects.iter().map(|r| r.1.1 + r.1.3).max().unwrap_or(1);
        let k = ((w - 80.0) / (maxx - minx).max(1) as f32).min(area_h / (maxy - miny).max(1) as f32);
        let ox = x + (w - (maxx - minx) as f32 * k) / 2.0;
        let oy = y + 32.0;
        s.arr.set((ox, oy, k, minx, miny));
        let panel_out = app.ui.card.output.clone().or_else(|| crate::wmc::active_output(app));
        let mut order: Vec<_> = rects.clone();
        order.sort_by_key(|r| r.0 == s.mon);
        for (i, r) in order {
            let m = &s.mons[i];
            let (mut rx, mut ry) = (ox + (r.0 - minx) as f32 * k, oy + (r.1 - miny) as f32 * k);
            if let Some((di, px, py, cx, cy)) = s.drag
                && di == i
            {
                rx += cx - px;
                ry += cy - py;
            }
            let (rw, rh) = (r.2 as f32 * k, r.3 as f32 * k);
            let on = i == s.mon;
            c.rect(rx, ry, rw, rh, if on { Rgba(t.accent.0 / 6, t.accent.1 / 6, t.accent.2 / 6, 255) } else { t.surface_2 });
            c.border(rx, ry, rw, rh, 0.0, if on { 2.0 } else { 1.0 }, if on && s.focus == Focus::Arrange { t.accent } else if on { t.muted } else { t.line_strong });
            let tw = rw - 16.0;
            let name = fit(c, &m.label, ui(t, t.fs_body, true), tw);
            c.text(rx + 8.0, ry + 14.0, &name, ui(t, t.fs_body, true), t.text);
            if rh > 44.0 {
                let l1 = fit(c, &format!("{}×{} @ {:.2}", m.w, m.h, m.hz), nf, tw);
                c.text(rx + 8.0, ry + 31.0, &l1, nf, t.muted);
            }
            if rh > 60.0 {
                let l2 = fit(c, &format!("scale {} · {}", num_str(m.scale, false), m.name.as_deref().unwrap_or("")), nf, tw);
                c.text(rx + 8.0, ry + 46.0, &l2, nf, t.muted);
            }
            if rh > 76.0 && m.name.is_some() && m.name == panel_out {
                c.text(rx + 8.0, ry + rh - 10.0, "● panel", nf, t.active);
            }
            hits.push(rx, ry, rw, rh, Hit::SetupMon(i));
        }
    }
    // Monitors outside the arrangement.
    let mut cx = x + 20.0;
    let cy = y + h - 18.0;
    for i in rest {
        let m = &s.mons[i];
        let why = if !m.connected() { "not connected" } else if m.disabled { "off" } else { "mirroring" };
        let txt = format!("{} · {why}", m.label);
        let tw = c.measure(&txt, sf) + 16.0;
        let on = i == s.mon;
        c.border(cx, cy - 10.0, tw, 20.0, 0.0, 1.0, if on { t.accent } else { t.line });
        c.text(cx + 8.0, cy, &txt, sf, if on { t.text } else { t.faint });
        hits.push(cx, cy - 10.0, tw, 20.0, Hit::SetupMon(i));
        cx += tw + 8.0;
    }
}

/// The page setup opens on next (the welcome toast opens System).
/// Whether `nav` names a setup page.
pub fn has_page(nav: &str) -> bool {
    !nav.is_empty() && NAV.iter().any(|n| n.id == nav)
}

pub fn preselect(app: &mut App, nav: &str) {
    if let Some(i) = NAV.iter().position(|n| n.id == nav) {
        let s = &mut app.ui.setup;
        s.nav = i;
        s.sel = 0;
        s.focus = Focus::List;
        // Setup may be open already: `enter` doesn't run then.
        load_page(app, NAV[i].id);
    }
}

/// Reads what page `id` shows.
fn load_page(app: &mut App, id: &'static str) {
    crate::setup_lists::load(app, id);
    crate::setup_system::load(app, id);
    crate::setup_device::load(app, id);
    crate::setup_apps::load(app, id);
    crate::setup_keyboard::load(app, id);
    crate::setup_time::load(app, id);
    crate::setup_printers::load(app, id);
    crate::setup_updates::load(app, id);
    crate::setup_stream::load(app, id);
}

/// Entering setup (the panel switched to the mode).
pub fn enter(app: &mut App) {
    crate::setup_keys::closed(app);
    crate::setup_lists::closed(app);
    crate::setup_wm::closed(app);
    load(app);
    let id = NAV[app.ui.setup.nav].id;
    load_page(app, id);
    let s = &mut app.ui.setup;
    s.edit = None;
    s.focus = Focus::List;
}

// ---------------------------------------------------------------------------------------------
// Rows and values

fn query(app: &App) -> String {
    // While a key is typed the field holds it, not a filter.
    if crate::palette::secret_open(app) {
        return String::new();
    }
    app.ui.pal.open.as_ref().map(|p| p.query.trim().to_lowercase()).unwrap_or_default()
}

/// Search words of the pages beyond their rows: the navigation marks a matching page, Enter
/// opens it.
const PAGE_WORDS: [(&str, &str); 16] = [
    ("optional", "apps optional switch on off install podcasts anwendungen"),
    ("monitors", "monitor display screen resolution mode scale refresh vrr rotation rotate transform portrait tv crt flicker geometry lag latency fernseher"),
    ("keys", "keys binds bindings shortcuts hotkeys keyboard"),
    ("desktop", "desktop workspaces lid hot corners copy paste universal split"),
    ("idle", "idle screensaver saver screen lock sleep suspend hibernate displays off dpms timeout bildschirmschoner"),
    ("dictation", "dictation dictate speech voice microphone mic whisper speak diktat sprache"),
    ("ai", "ai model models provider providers llm ollama llama anthropic openai gemini mistral openrouter claude key api ki modell"),
    ("whatsapp", "whatsapp chats messages link qr messenger nachrichten"),
    ("privacy", "privacy history delete clear browser verlauf löschen datenschutz"),
    ("battery", "battery charge limit threshold power"),
    ("fingerprint", "fingerprint fprint finger enroll"),
    ("updates", "updates update upgrade pacman packages restart reboot aktualisierung"),
    ("stream", "moonlight sunshine stream streaming network display displays tv television tablet phone remote extend mirror pair pin fernseher netzwerk"),
    ("wmlook", "luneo-wm layout default master grid dwindle columns gaps gap rounding corners dim modal dialog fade look header title bar hidden grip handle unfocused ultrawide single fullscreen full screen pseudo"),
    ("wmrules", "luneo-wm window rules app_id title workspace output fullscreen floating size"),
    ("wminput", "luneo-wm input touchpad tap click clickfinger natural scrolling scroll speed pointer mouse acceleration left-handed key repeat"),
];

/// NAV indices of pages whose label or search words hold every word of `q` (empty `q`: none).
fn page_hits(q: &str) -> Vec<usize> {
    let words: Vec<&str> = q.split_whitespace().collect();
    if words.is_empty() {
        return Vec::new();
    }
    (0..NAV.len())
        .filter(|&i| {
            let extra = PAGE_WORDS.iter().find(|(id, _)| *id == NAV[i].id).map_or("", |(_, w)| w);
            let hay = format!("{} {} {extra}", NAV[i].label, NAV[i].id).to_lowercase();
            words.iter().all(|w| hay.split_whitespace().any(|h| h.starts_with(w)))
        })
        .collect()
}

/// The rows of luneo's own pages as search entries.
fn link_opts(app: &App) -> Vec<Opt> {
    let mut v = Vec::new();
    for n in NAV.iter() {
        let rows = match n.id {
            id if crate::setup_desktop::PAGES.contains(&id) => crate::setup_desktop::search(app, id),
            "idle" => crate::setup_idle::search(app),
            "dictation" => crate::setup_dictate::search(app),
            "whatsapp" => crate::setup_whatsapp::search(app),
            "privacy" => crate::setup_privacy::search(app),
            "ai" => crate::setup_ai::search(app),
            "battery" | "fingerprint" => crate::setup_device::search(app, n.id),
            "apps" => crate::setup_apps::search(app),
            "optional" => crate::setup_optional::search(app),
            "keyboard" => crate::setup_keyboard::search(app),
            "time" => crate::setup_time::search(app),
            "printers" => crate::setup_printers::search(app),
            "updates" => crate::setup_updates::search(app),
            "stream" => crate::setup_stream::search(app),
            id if crate::setup_wm::PAGES.contains(&id) => crate::setup_wm::search(app, id),
            _ => continue,
        };
        v.extend(rows.into_iter().filter(|r| !r.label.is_empty()).map(|r| Opt {
            name: String::new(),
            desc: r.what,
            def: Json::Null,
            cur: Json::Null,
            kind: Kind::Link(r.row),
            nav: n.id,
            sub: String::new(),
            label: r.label,
            mon: None,
        }));
    }
    v
}

/// Opens the page of a search hit on one of luneo's own pages, on its row.
fn open_link(app: &mut App, nav: &str, row: usize) {
    let Some(i) = NAV.iter().position(|n| n.id == nav) else { return };
    open_page(app, i);
    app.ui.setup.opts.retain(|o| !matches!(o.kind, Kind::Link(_)));
    match nav {
        id if crate::setup_desktop::PAGES.contains(&id) => crate::setup_desktop::select(app, row),
        "idle" => crate::setup_idle::select(app, row),
        "dictation" => crate::setup_dictate::select(app, row),
        "whatsapp" => crate::setup_whatsapp::select(app, row),
        "privacy" => crate::setup_privacy::select(app, row),
        "ai" => crate::setup_ai::select(app, row),
        "battery" | "fingerprint" => crate::setup_device::select(app, row),
        "apps" => crate::setup_apps::select(app, row),
        "optional" => crate::setup_optional::select(app, row),
        "keyboard" => crate::setup_keyboard::select(app, row),
        "time" => crate::setup_time::select(app, row),
        "printers" => crate::setup_printers::select(app, row),
        "updates" => crate::setup_updates::select(app, row),
        "stream" => crate::setup_stream::select(app, row),
        id if crate::setup_wm::PAGES.contains(&id) => crate::setup_wm::select(app, id, row),
        _ => {}
    }
}

/// Opens page `i` (navigation click, Enter on a page found by the filter): the filter clears.
fn open_page(app: &mut App, i: usize) {
    crate::setup_keys::closed(app);
    let s = &mut app.ui.setup;
    if NAV[i].id == "keys" {
        s.keys_reset();
    }
    s.lists.reset_view();
    s.wm.reset_view();
    s.desktop.reset_view();
    s.idle.reset_view();
    s.dictate.reset_view();
    s.whatsapp.reset_view();
    s.privacy.reset_view();
    s.ai.reset_view();
    s.system.reset_view();
    s.updates.reset_view();
    s.nav = i;
    s.sel = 0;
    s.scroll.set(0);
    s.focus = Focus::List;
    s.edit = None;
    if let Some(p) = app.ui.pal.open.as_mut() {
        p.query.clear();
        p.cursor = 0;
    }
    load_page(app, NAV[i].id);
}

/// Indices of the shown options.
fn rows(app: &App) -> Vec<usize> {
    let s = &app.ui.setup;
    let q = query(app);
    if !q.is_empty() {
        let words: Vec<&str> = q.split_whitespace().collect();
        return (0..s.opts.len())
            .filter(|&i| {
                let o = &s.opts[i];
                let hay = format!("{} {} {} {}", o.label, o.name, o.desc, o.sub).to_lowercase();
                words.iter().all(|w| hay.contains(w))
            })
            .collect();
    }
    let id = NAV[s.nav].id;
    (0..s.opts.len()).filter(|&i| s.opts[i].nav == id).collect()
}

fn num_str(v: f64, int: bool) -> String {
    if int {
        format!("{}", v.round() as i64)
    } else {
        let s = format!("{v:.3}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

/// Short text for a value (descriptions format).
fn same(a: &Json, b: &Json) -> bool {
    match (a.as_f64(), b.as_f64()) {
        (Some(x), Some(y)) => (x - y).abs() < 1e-3,
        _ => a == b,
    }
}

fn show(o: &Opt, v: &Json) -> String {
    match (&o.kind, v) {
        (Kind::Pick(items, _), v) => items.iter().find(|(_, x)| same(x, v)).map_or_else(
            || v.as_str().map_or(v.to_string(), str::to_string),
            |(l, _)| l.split("  (").next().unwrap_or(l).to_string(),
        ),
        (Kind::Bool, Json::Bool(b)) => if *b { "on" } else { "off" }.into(),
        (_, Json::String(s)) if s.is_empty() => "empty".into(),
        (_, Json::String(s)) => s.clone(),
        (_, v) => v.to_string(),
    }
}

// ---------------------------------------------------------------------------------------------
// Changing values

/// Writes `value` (None: back to the default) for the monitor field of `o`.
fn set(app: &mut App, idx: usize, value: Option<Json>) {
    let Some(o) = app.ui.setup.opts.get(idx).cloned() else { return };
    if let Some(field) = o.mon {
        set_mon(app, field, value);
    }
}

pub(crate) fn note(app: &mut App, msg: &str, err: bool) {
    if let Some(p) = app.ui.pal.open.as_mut() {
        p.set_note((!msg.is_empty()).then(|| (msg.to_string(), err)));
    }
}

/// ←→ on the selected option.
fn step(app: &mut App, idx: usize, dir: i64) -> bool {
    let Some(o) = app.ui.setup.opts.get(idx).cloned() else { return false };
    let v = match &o.kind {
        Kind::Link(_) | Kind::Run => return false,
        Kind::Bool => json!(dir > 0),
        Kind::Pick(_, false) => return true,
        Kind::Pick(items, true) => {
            let i = items.iter().position(|(_, x)| same(x, &o.cur)).unwrap_or(0) as i64;
            let j = (i + dir).rem_euclid(items.len() as i64) as usize;
            items[j].1.clone()
        }
        _ => return false,
    };
    set(app, idx, Some(v));
    true
}

/// The test picture or the lag test of a TV set. They tell about their errors themselves.
fn open_tool(command: &'static str, tv: String) {
    let beside = std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.join("luneo-games"))).filter(|p| p.exists());
    let mut c = crate::spawn::command("systemd-run");
    c.args(["--user", "--quiet", "--collect"]).arg(beside.unwrap_or_else(|| "luneo-games".into())).args([command, "--screen", &tv]);
    std::thread::spawn(move || {
        if let Err(e) = c.stdin(std::process::Stdio::null()).status() {
            eprintln!("luneod: {command}: {e}");
        }
    });
}

/// Enter on the selected option: toggle, or open its editor.
fn open_editor(app: &mut App, idx: usize) {
    let Some(o) = app.ui.setup.opts.get(idx).cloned() else { return };
    let edit = match &o.kind {
        Kind::Link(row) => {
            open_link(app, o.nav, *row);
            return;
        }
        Kind::Run => {
            let Some(name) = cur_mon(app).and_then(|m| m.name.clone()) else { return };
            crate::palette::close(app);
            open_tool(if o.mon == Some(LAG) { "lag" } else { "geometry" }, name.trim_start_matches("NET-").to_string());
            return;
        }
        Kind::Bool => {
            set(app, idx, Some(json!(!o.cur.as_bool().unwrap_or(false))));
            return;
        }
        Kind::Pick(items, _) => {
            let sel = items.iter().position(|(_, x)| same(x, &o.cur)).unwrap_or(0);
            Edit::Menu(items.clone(), sel)
        }
        _ if o.mon == Some("__rule") => return,
        _ => Edit::Text(match show(&o, &o.cur).as_str() {
            "empty" => String::new(),
            s => s.to_string(),
        }),
    };
    app.ui.setup.edit = Some(edit);
}

// ---------------------------------------------------------------------------------------------
// Keys

/// Keys of the setup mode. False: not handled (typing goes to the search).
pub fn key(app: &mut App, k: &KeyIn) -> bool {
    if app.ui.setup.edit.is_some() {
        edit_key(app, k);
        return true;
    }
    if keys_page(app) && app.ui.setup.focus != Focus::Nav {
        let free = app.ui.setup.keys_form_closed();
        if free && matches!(k.sym, Keysym::Tab | Keysym::ISO_Left_Tab | Keysym::Left) {
            app.ui.setup.focus = Focus::Nav;
            return true;
        }
        return crate::setup_keys::key(app, k);
    }
    if desktop_page(app) && app.ui.setup.focus != Focus::Nav {
        let back = match k.sym {
            Keysym::Tab | Keysym::ISO_Left_Tab => true,
            Keysym::Left => !crate::setup_desktop::left(app),
            _ => return crate::setup_desktop::key(app, k),
        };
        if back {
            app.ui.setup.focus = Focus::Nav;
        }
        return true;
    }
    if idle_page(app) && app.ui.setup.focus != Focus::Nav {
        let back = match k.sym {
            Keysym::Tab | Keysym::ISO_Left_Tab => true,
            Keysym::Left => !crate::setup_idle::left(app),
            _ => return crate::setup_idle::key(app, k),
        };
        if back {
            app.ui.setup.focus = Focus::Nav;
        }
        return true;
    }
    if dictate_page(app) && app.ui.setup.focus != Focus::Nav {
        let back = match k.sym {
            Keysym::Tab | Keysym::ISO_Left_Tab => true,
            Keysym::Left => !crate::setup_dictate::left(app),
            _ => return crate::setup_dictate::key(app, k),
        };
        if back {
            app.ui.setup.focus = Focus::Nav;
        }
        return true;
    }
    if privacy_page(app) && app.ui.setup.focus != Focus::Nav {
        let back = match k.sym {
            Keysym::Tab | Keysym::ISO_Left_Tab | Keysym::Left => true,
            _ => return crate::setup_privacy::key(app, k),
        };
        if back {
            app.ui.setup.focus = Focus::Nav;
        }
        return true;
    }
    if whatsapp_page(app) && app.ui.setup.focus != Focus::Nav {
        let back = match k.sym {
            Keysym::Tab | Keysym::ISO_Left_Tab | Keysym::Left => true,
            _ => return crate::setup_whatsapp::key(app, k),
        };
        if back {
            app.ui.setup.focus = Focus::Nav;
        }
        return true;
    }
    if ai_page(app) && app.ui.setup.focus != Focus::Nav {
        let back = match k.sym {
            Keysym::Tab | Keysym::ISO_Left_Tab => true,
            _ => return crate::setup_ai::key(app, k),
        };
        if back {
            app.ui.setup.focus = Focus::Nav;
        }
        return true;
    }
    if device_page(app) && app.ui.setup.focus != Focus::Nav {
        if matches!(k.sym, Keysym::Tab | Keysym::ISO_Left_Tab) {
            app.ui.setup.focus = Focus::Nav;
            return true;
        }
        return crate::setup_device::key(app, k);
    }
    if optional_page(app) && app.ui.setup.focus != Focus::Nav {
        if matches!(k.sym, Keysym::Tab | Keysym::ISO_Left_Tab) {
            app.ui.setup.focus = Focus::Nav;
            return true;
        }
        return crate::setup_optional::key(app, k);
    }
    if apps_page(app) && app.ui.setup.focus != Focus::Nav {
        if matches!(k.sym, Keysym::Tab | Keysym::ISO_Left_Tab) {
            app.ui.setup.focus = Focus::Nav;
            return true;
        }
        return crate::setup_apps::key(app, k);
    }
    if keyboard_page(app) && app.ui.setup.focus != Focus::Nav {
        let picking = crate::setup_keyboard::picking(app);
        if !picking && matches!(k.sym, Keysym::Tab | Keysym::ISO_Left_Tab) {
            app.ui.setup.focus = Focus::Nav;
            return true;
        }
        return crate::setup_keyboard::key(app, k);
    }
    if time_page(app) && app.ui.setup.focus != Focus::Nav {
        let picking = crate::setup_time::picking(app);
        if !picking && matches!(k.sym, Keysym::Tab | Keysym::ISO_Left_Tab) {
            app.ui.setup.focus = Focus::Nav;
            return true;
        }
        return crate::setup_time::key(app, k);
    }
    if printers_page(app) && app.ui.setup.focus != Focus::Nav {
        let picking = crate::setup_printers::picking(app);
        if !picking && matches!(k.sym, Keysym::Tab | Keysym::ISO_Left_Tab) {
            app.ui.setup.focus = Focus::Nav;
            return true;
        }
        if crate::setup_printers::key(app, k) {
            return true;
        }
    }
    if system_page(app) && app.ui.setup.focus != Focus::Nav {
        if matches!(k.sym, Keysym::Tab | Keysym::ISO_Left_Tab | Keysym::Left) {
            app.ui.setup.focus = Focus::Nav;
            return true;
        }
        return crate::setup_system::key(app, k);
    }
    if updates_page(app) && app.ui.setup.focus != Focus::Nav {
        // ← changes the interval on its row; elsewhere it goes to the navigation.
        if matches!(k.sym, Keysym::Tab | Keysym::ISO_Left_Tab) || (k.sym == Keysym::Left && !crate::setup_updates::left(app)) {
            app.ui.setup.focus = Focus::Nav;
            return true;
        }
        return crate::setup_updates::key(app, k);
    }
    if stream_page(app) && app.ui.setup.focus != Focus::Nav {
        if matches!(k.sym, Keysym::Tab | Keysym::ISO_Left_Tab | Keysym::Left) {
            app.ui.setup.focus = Focus::Nav;
            return true;
        }
        return crate::setup_stream::key(app, k);
    }

    if let Some(nav) = wm_page(app)
        && app.ui.setup.focus != Focus::Nav
    {
        let form = crate::setup_wm::form_open(app, nav);
        let back = match k.sym {
            Keysym::Tab | Keysym::ISO_Left_Tab if !form => true,
            Keysym::Left if !form => !crate::setup_wm::left(app, nav, k),
            _ => return crate::setup_wm::key(app, nav, k),
        };
        if back {
            app.ui.setup.focus = Focus::Nav;
        }
        return true;
    }
    if let Some(nav) = list_page(app)
        && app.ui.setup.focus != Focus::Nav
    {
        let free = app.ui.setup.lists.form_closed();
        if free && matches!(k.sym, Keysym::Tab | Keysym::ISO_Left_Tab | Keysym::Left) {
            app.ui.setup.focus = Focus::Nav;
            return true;
        }
        return crate::setup_lists::key(app, nav, k);
    }
    let list = rows(app);
    let searching = !query(app).is_empty() && !custom_page(app);
    let mon_page = NAV[app.ui.setup.nav].id == "monitors" && !searching;
    let s = &mut app.ui.setup;
    if searching {
        s.focus = Focus::List;
    }
    if mon_page && s.focus == Focus::Arrange {
        match k.sym {
            Keysym::Tab | Keysym::Return | Keysym::KP_Enter => {
                s.focus = Focus::List;
                s.sel = 0;
            }
            Keysym::ISO_Left_Tab => s.focus = Focus::Nav,
            Keysym::space => {
                let n = s.mons.len().max(1);
                let next = (s.mon + 1) % n;
                select_mon(app, next);
            }
            _ => return arrange_key(app, k),
        }
        return true;
    }
    match (s.focus, k.sym) {
        (_, Keysym::Tab | Keysym::ISO_Left_Tab) if !searching => {
            let fwd = k.sym == Keysym::Tab;
            s.focus = match (s.focus, fwd, mon_page) {
                (Focus::Nav, true, true) | (Focus::List, false, true) => Focus::Arrange,
                (Focus::Nav, _, _) => Focus::List,
                _ => Focus::Nav,
            };
            s.sel = 0;
            s.scroll.set(0);
        }
        (Focus::Nav, Keysym::Right | Keysym::Return | Keysym::KP_Enter) if mon_page => s.focus = Focus::Arrange,
        (Focus::List, Keysym::Up) if mon_page && s.sel == 0 => s.focus = Focus::Arrange,
        (Focus::Nav, Keysym::Down | Keysym::Up) => {
            let d: i64 = if k.sym == Keysym::Down { 1 } else { -1 };
            let i = s.nav as i64 + d;
            if i >= 0 && (i as usize) < NAV.len() {
                if NAV[i as usize].id == "keys" {
                    s.keys_reset();
                }
                s.lists.reset_view();
                s.wm.reset_view();
                s.desktop.reset_view();
                s.idle.reset_view();
                s.dictate.reset_view();
                s.whatsapp.reset_view();
    s.privacy.reset_view();
                s.ai.reset_view();
                s.system.reset_view();
                s.updates.reset_view();
                s.nav = i as usize;
                s.sel = 0;
                s.scroll.set(0);
                let id = NAV[i as usize].id;
                load_page(app, id);
                return true;
            }
        }
        (Focus::Nav, Keysym::Right | Keysym::Return | Keysym::KP_Enter) => {
            s.focus = Focus::List;
            s.sel = 0;
        }
        (Focus::List, Keysym::Down) => s.sel = (s.sel + 1).min(list.len().saturating_sub(1)),
        (Focus::List, Keysym::Up) => s.sel = s.sel.saturating_sub(1),
        (Focus::List, Keysym::Page_Down) => s.sel = (s.sel + s.rows_vis.get().max(1)).min(list.len().saturating_sub(1)),
        (Focus::List, Keysym::Page_Up) => s.sel = s.sel.saturating_sub(s.rows_vis.get().max(1)),
        (Focus::List, Keysym::Left | Keysym::Right) => {
            let Some(&idx) = list.get(s.sel) else { return true };
            let dir = if k.sym == Keysym::Right { 1 } else { -1 };
            if !step(app, idx, dir) && k.sym == Keysym::Left && !searching {
                app.ui.setup.focus = Focus::Nav;
            }
        }
        (Focus::List, Keysym::space) => {
            let Some(&idx) = list.get(s.sel) else { return true };
            if s.opts[idx].kind == Kind::Bool {
                open_editor(app, idx);
            } else {
                return false;
            }
        }
        (Focus::List, Keysym::Return | Keysym::KP_Enter) => {
            if let Some(&idx) = list.get(s.sel) {
                open_editor(app, idx);
            } else if searching && let Some(&i) = page_hits(&query(app)).first() {
                open_page(app, i);
            }
        }
        (Focus::List, Keysym::Delete) => {
            if let Some(&idx) = list.get(s.sel) {
                set(app, idx, None);
            }
        }
        _ => return false,
    }
    true
}

fn selected_idx(app: &App) -> Option<usize> {
    rows(app).get(app.ui.setup.sel).copied()
}

fn edit_key(app: &mut App, k: &KeyIn) {
    let Some(idx) = selected_idx(app) else {
        app.ui.setup.edit = None;
        return;
    };
    let Some(edit) = app.ui.setup.edit.take() else { return };
    let typed = k.text.as_deref().filter(|t| !t.is_empty() && !t.chars().any(char::is_control) && !k.ctrl && !k.alt);
    match edit {
        Edit::Text(mut buf) => match k.sym {
            Keysym::Escape => {}
            Keysym::Return | Keysym::KP_Enter => set(app, idx, Some(Json::String(buf.trim().to_string()))),
            Keysym::BackSpace => {
                buf.pop();
                app.ui.setup.edit = Some(Edit::Text(buf));
            }
            Keysym::u if k.ctrl => app.ui.setup.edit = Some(Edit::Text(String::new())),
            _ => {
                if let Some(t) = typed {
                    buf.push_str(t);
                }
                app.ui.setup.edit = Some(Edit::Text(buf));
            }
        },
        Edit::Menu(items, mut sel) => match k.sym {
            Keysym::Escape => {}
            Keysym::Down => {
                sel = (sel + 1).min(items.len().saturating_sub(1));
                app.ui.setup.edit = Some(Edit::Menu(items, sel));
            }
            Keysym::Up => {
                sel = sel.saturating_sub(1);
                app.ui.setup.edit = Some(Edit::Menu(items, sel));
            }
            Keysym::Page_Down | Keysym::Page_Up => {
                sel = if k.sym == Keysym::Page_Down { (sel + 10).min(items.len().saturating_sub(1)) } else { sel.saturating_sub(10) };
                app.ui.setup.edit = Some(Edit::Menu(items, sel));
            }
            Keysym::Return | Keysym::KP_Enter => {
                if let Some((_, v)) = items.get(sel) {
                    set(app, idx, Some(v.clone()));
                }
            }
            _ => {
                // Typing jumps to the first entry starting with the letter.
                if let Some(t) = typed.map(str::to_lowercase)
                    && let Some(j) = items.iter().position(|(l, _)| l.to_lowercase().starts_with(&t))
                {
                    sel = j;
                }
                app.ui.setup.edit = Some(Edit::Menu(items, sel));
            }
        },
    }
}

// ---------------------------------------------------------------------------------------------
// Mouse

pub fn click(app: &mut App, hit: &Hit, x: f32, y: f32) {
    if keys_page(app) && matches!(hit, Hit::SetupRow(_) | Hit::SetupField(_)) {
        app.ui.setup.focus = Focus::List;
        crate::setup_keys::click(app, hit);
        return;
    }
    if desktop_page(app) && matches!(hit, Hit::SetupRow(_) | Hit::SetupField(_)) {
        app.ui.setup.focus = Focus::List;
        crate::setup_desktop::click(app, hit);
        return;
    }
    if idle_page(app) && matches!(hit, Hit::SetupRow(_) | Hit::SetupField(_)) {
        app.ui.setup.focus = Focus::List;
        crate::setup_idle::click(app, hit);
        return;
    }
    if dictate_page(app) && matches!(hit, Hit::SetupRow(_) | Hit::SetupField(_)) {
        app.ui.setup.focus = Focus::List;
        crate::setup_dictate::click(app, hit);
        return;
    }
    if privacy_page(app) && matches!(hit, Hit::SetupRow(_) | Hit::SetupField(_)) {
        app.ui.setup.focus = Focus::List;
        crate::setup_privacy::click(app, hit);
        return;
    }
    if whatsapp_page(app) && matches!(hit, Hit::SetupRow(_) | Hit::SetupField(_)) {
        app.ui.setup.focus = Focus::List;
        crate::setup_whatsapp::click(app, hit);
        return;
    }
    if ai_page(app) && matches!(hit, Hit::SetupRow(_) | Hit::SetupField(_)) {
        app.ui.setup.focus = Focus::List;
        crate::setup_ai::click(app, hit);
        return;
    }
    if device_page(app) && matches!(hit, Hit::SetupRow(_) | Hit::SetupField(_)) {
        app.ui.setup.focus = Focus::List;
        crate::setup_device::click(app, hit);
        return;
    }
    if optional_page(app) && matches!(hit, Hit::SetupRow(_) | Hit::SetupField(_)) {
        app.ui.setup.focus = Focus::List;
        crate::setup_optional::click(app, hit);
        return;
    }
    if apps_page(app) && matches!(hit, Hit::SetupRow(_) | Hit::SetupField(_)) {
        app.ui.setup.focus = Focus::List;
        crate::setup_apps::click(app, hit);
        return;
    }
    if keyboard_page(app) && matches!(hit, Hit::SetupRow(_) | Hit::SetupField(_)) {
        app.ui.setup.focus = Focus::List;
        crate::setup_keyboard::click(app, hit);
        return;
    }
    if time_page(app) && matches!(hit, Hit::SetupRow(_) | Hit::SetupField(_)) {
        app.ui.setup.focus = Focus::List;
        crate::setup_time::click(app, hit);
        return;
    }
    if printers_page(app) && matches!(hit, Hit::SetupRow(_) | Hit::SetupField(_)) {
        app.ui.setup.focus = Focus::List;
        crate::setup_printers::click(app, hit);
        return;
    }
    if system_page(app) && matches!(hit, Hit::SetupRow(_)) {
        app.ui.setup.focus = Focus::List;
        crate::setup_system::click(app, hit);
        return;
    }
    if updates_page(app) && matches!(hit, Hit::SetupRow(_)) {
        app.ui.setup.focus = Focus::List;
        crate::setup_updates::click(app, hit);
        return;
    }
    if stream_page(app) && matches!(hit, Hit::SetupRow(_)) {
        app.ui.setup.focus = Focus::List;
        crate::setup_stream::click(app, hit);
        return;
    }
    if let Some(nav) = wm_page(app)
        && matches!(hit, Hit::SetupRow(_) | Hit::SetupField(_))
    {
        app.ui.setup.focus = Focus::List;
        crate::setup_wm::click(app, nav, hit);
        return;
    }

    if let Some(nav) = list_page(app)
        && matches!(hit, Hit::SetupRow(_) | Hit::SetupField(_))
    {
        app.ui.setup.focus = Focus::List;
        crate::setup_lists::click(app, nav, hit);
        return;
    }
    match *hit {
        Hit::SetupMon(i) => {
            select_mon(app, i);
            let s = &mut app.ui.setup;
            s.focus = Focus::Arrange;
            if s.mons.get(i).is_some_and(|m| m.placed()) {
                s.drag = Some((i, x, y, x, y));
            }
        }
        Hit::SetupNav(i) if i < NAV.len() => open_page(app, i),
        Hit::SetupBack => {
            app.ui.setup.edit = None;
            app.ui.setup.focus = Focus::Nav;
        }
        Hit::SetupRow(r) => {
            let s = &mut app.ui.setup;
            let again = s.sel == r && s.focus == Focus::List;
            s.sel = r;
            s.focus = Focus::List;
            s.edit = None;
            if again && let Some(&idx) = rows(app).get(r) {
                open_editor(app, idx);
            }
        }
        Hit::SetupToggle(r) => {
            if let Some(&idx) = rows(app).get(r) {
                app.ui.setup.sel = r;
                open_editor(app, idx);
            }
        }
        Hit::SetupMenu(j) => {
            let Some(idx) = selected_idx(app) else { return };
            if let Some(Edit::Menu(items, _)) = app.ui.setup.edit.take()
                && let Some((_, v)) = items.get(j)
            {
                set(app, idx, Some(v.clone()));
            }
        }
        _ => {}
    }
}

/// Wheel over the list or an open menu.
pub fn scroll(app: &mut App, rows_delta: i64) {
    if keys_page(app) {
        return crate::setup_keys::scroll(app, rows_delta);
    }
    if list_page(app).is_some() {
        return crate::setup_lists::scroll(app, rows_delta);
    }

    if let Some(nav) = wm_page(app) {
        return crate::setup_wm::scroll(app, nav, rows_delta);
    }
    if desktop_page(app) {
        return crate::setup_desktop::scroll(app, rows_delta);
    }
    if idle_page(app) {
        return crate::setup_idle::scroll(app, rows_delta);
    }
    if dictate_page(app) {
        return crate::setup_dictate::scroll(app, rows_delta);
    }
    if privacy_page(app) {
        return crate::setup_privacy::scroll(app, rows_delta);
    }
    if whatsapp_page(app) {
        return crate::setup_whatsapp::scroll(app, rows_delta);
    }
    if ai_page(app) {
        return crate::setup_ai::scroll(app, rows_delta);
    }
    if system_page(app) {
        return crate::setup_system::scroll(app, rows_delta);
    }
    if updates_page(app) {
        return crate::setup_updates::scroll(app, rows_delta);
    }
    if stream_page(app) {
        return crate::setup_stream::scroll(app, rows_delta);
    }
    if device_page(app) {
        return crate::setup_device::scroll(app, rows_delta);
    }
    if optional_page(app) {
        return crate::setup_optional::scroll(app, rows_delta);
    }
    if apps_page(app) {
        return crate::setup_apps::scroll(app, rows_delta);
    }
    if keyboard_page(app) {
        return crate::setup_keyboard::scroll(app, rows_delta);
    }
    if time_page(app) {
        return crate::setup_time::scroll(app, rows_delta);
    }
    if printers_page(app) {
        return crate::setup_printers::scroll(app, rows_delta);
    }
    let s = &mut app.ui.setup;
    if let Some(Edit::Menu(items, sel)) = s.edit.as_mut() {
        *sel = (*sel as i64 + rows_delta).clamp(0, items.len() as i64 - 1) as usize;
        return;
    }
    let n = rows(app).len();
    let s = &mut app.ui.setup;
    s.sel = (s.sel as i64 + rows_delta).clamp(0, n.saturating_sub(1) as i64) as usize;
}

// ---------------------------------------------------------------------------------------------
// Paint

pub(crate) fn ui(t: &Theme, size: f32, strong: bool) -> Font {
    Font { family: t.font_ui, size, weight: if strong { t.weight_strong } else { 400 } }
}

pub(crate) fn num_font(t: &Theme, size: f32) -> Font {
    Font { family: t.font_num, size, weight: 400 }
}

pub(crate) fn upper(t: &Theme, s: &str) -> String {
    if t.label_upper { s.to_uppercase() } else { s.to_string() }
}

pub(crate) fn fit(c: &mut Canvas, s: &str, f: Font, w: f32) -> String {
    if c.measure(s, f) <= w {
        return s.to_string();
    }
    let mut out: String = s.to_string();
    while !out.is_empty() && c.measure(&(out.clone() + "…"), f) > w {
        out.pop();
    }
    out + "…"
}

pub(crate) fn selection(c: &mut Canvas, t: &Theme, x: f32, y: f32, w: f32, h: f32) {
    if t.selection_edge {
        c.rect(x, y, 2.0, h, t.accent);
        c.rect(x + 2.0, y, w - 2.0, h, t.surface_hi);
    } else {
        c.rrect(x + 6.0, y + 1.0, w - 12.0, h - 2.0, (t.radius * 0.7).min(8.0), t.surface_hi);
    }
}

/// The setup body in (x, y, w, h): navigation, list, detail strip and an open editor.
pub fn paint(c: &mut Canvas, t: &Theme, app: &App, x: f32, y: f32, w: f32, h: f32, hits: &mut Hits) {
    let s = &app.ui.setup;
    let searching = !query(app).is_empty() && !custom_page(app);
    let found_pages = if searching { page_hits(&query(app)) } else { Vec::new() };
    let (keys_changed, keys_total) = crate::setup_keys::counts(app);
    let list_counts: Vec<(&str, (usize, usize))> =
        ["autostart", "env"].iter().map(|id| (*id, crate::setup_lists::counts(app, id))).collect();
    let idle_counts = crate::setup_idle::counts(app);
    let dictate_counts = crate::setup_dictate::counts(app);
    let whatsapp_counts = crate::setup_whatsapp::counts(app);
    let ai_counts = crate::setup_ai::counts(app);
    let system_counts = crate::setup_system::counts(app);
    let battery_counts = crate::setup_device::counts(app, "battery");
    let finger_counts = crate::setup_device::counts(app, "fingerprint");
    let optional_counts = crate::setup_optional::counts(app);
    let apps_counts = crate::setup_apps::counts(app);
    let keyboard_counts = crate::setup_keyboard::counts(app);
    let time_counts = crate::setup_time::counts(app);
    let printers_counts = crate::setup_printers::counts(app);
    let updates_counts = crate::setup_updates::counts(app);
    let stream_counts = crate::setup_stream::counts(app);
    let list_count = |id: &str| {
        if crate::setup_wm::PAGES.contains(&id) {
            return Some(crate::setup_wm::counts(app, id));
        }
        if crate::setup_desktop::PAGES.contains(&id) {
            return Some(crate::setup_desktop::counts(app, id));
        }
        if id == "idle" {
            return Some(idle_counts);
        }
        if id == "dictation" {
            return Some(dictate_counts);
        }
        if id == "whatsapp" {
            return Some(whatsapp_counts);
        }
        if id == "ai" {
            return Some(ai_counts);
        }
        if id == "system" {
            return Some(system_counts);
        }
        if id == "optional" {
            return Some(optional_counts);
        }
        if id == "apps" {
            return Some(apps_counts);
        }
        if id == "keyboard" {
            return Some(keyboard_counts);
        }
        if id == "time" {
            return Some(time_counts);
        }
        if id == "printers" {
            return Some(printers_counts);
        }
        if id == "updates" {
            return Some(updates_counts);
        }
        if id == "stream" {
            return Some(stream_counts);
        }
        if id == "battery" {
            return Some(battery_counts);
        }
        if id == "fingerprint" {
            return Some(finger_counts);
        }
        list_counts.iter().find(|(i, _)| *i == id).map(|(_, c)| *c)
    };
    // Navigation: beside the page, or on a narrow screen instead of it.
    let narrow = w < TWO_PANES;
    let show_nav = !narrow || (s.focus == Focus::Nav && !searching);
    let split = if narrow { nav_split() } else { NAV.len() };
    let nav_w = if narrow { (w / 2.0).floor() } else { NAV_W };
    if show_nav {
        c.rect(x + nav_w, y, t.border.max(1.0), h, t.line);
    }
    let lf = ui(t, t.fs_label, false);
    let bf = ui(t, t.fs_body, false);
    let mut ny = y + 10.0;
    let counts = |id: &str| {
        if id == "monitors" {
            s.mons.iter().filter(|m| m.rule.is_some()).count()
        } else if id == "keys" {
            keys_changed
        } else {
            list_count(id).map_or(0, |c| c.0)
        }
    };
    let totals = |id: &str| match id {
        "monitors" => s.mons.len(),
        "keys" => keys_total,
        id if list_count(id).is_some() => list_count(id).map_or(0, |c| c.1),
        _ => s.opts.iter().filter(|o| o.nav == id).count(),
    };
    // Rows and topic headings shrink together when the card is too low for every entry.
    let shrink = ((h - 16.0) / nav_height(&NAV[..split]).max(nav_height(&NAV[split..]))).min(1.0);
    let nav_row = (NAV_ROW * shrink).max(16.0);
    let topic_h = (TOPIC_H * shrink).max(12.0);
    let page_x = x;
    let mut x = x;
    for (i, n) in NAV.iter().enumerate().filter(|_| show_nav) {
        if i == split {
            x += nav_w;
            ny = y + 10.0;
        }
        if !n.topic.is_empty() {
            c.text(x + 18.0, ny + topic_h / 2.0 + 2.0, &upper(t, n.topic), lf, t.faint);
            ny += topic_h;
        }
        let on = i == s.nav && !searching;
        if on {
            if s.focus == Focus::Nav { selection(c, t, x, ny, nav_w, nav_row) } else { c.rect(x, ny, nav_w, nav_row, t.surface_2) }
        }
        let cy = ny + nav_row / 2.0;
        let found = searching && found_pages.contains(&i);
        let col = if on { t.text } else if found { t.accent } else { t.muted };
        c.text(x + 18.0, cy, n.label, bf, col);
        let sf = num_font(t, t.fs_small);
        let right = x + nav_w - 16.0;
        let ch = counts(n.id);
        let txt = if ch > 0 { format!("● {ch}") } else { totals(n.id).to_string() };
        let tw = c.measure(&txt, sf);
        c.text(right - tw, cy, &txt, sf, if ch > 0 { t.accent } else { t.faint });
        hits.push(x, ny, nav_w, nav_row, Hit::SetupNav(i));
        ny += nav_row;
    }

    // List (on the Monitors page under the arrangement).
    if narrow && show_nav {
        return;
    }
    let x = page_x;
    let (lx, lw) = if narrow { (x, w) } else { (x + NAV_W + 1.0, w - NAV_W - 1.0) };
    let (y, h) = if narrow && !searching {
        let cy = y + BACK_H / 2.0;
        let bw = c.text(x + 20.0, cy, "‹  All settings", bf, t.accent);
        let title = NAV[s.nav].label;
        let tf = ui(t, t.fs_body, true);
        let tw = c.measure(title, tf);
        c.text(x + w - 20.0 - tw, cy, title, tf, t.text);
        c.rect(x, y + BACK_H, w, t.border.max(1.0), t.line);
        hits.push(x, y, bw + 40.0, BACK_H, Hit::SetupBack);
        (y + BACK_H + 1.0, h - BACK_H - 1.0)
    } else {
        (y, h)
    };
    if keys_page(app) {
        crate::setup_keys::paint(c, t, app, lx, y, lw, h, hits);
        return;
    }
    if list_page(app).is_some() {
        crate::setup_lists::paint(c, t, app, lx, y, lw, h, hits);
        return;
    }
    let lw = lw.min(PAGE_MAX);

    if let Some(nav) = wm_page(app) {
        crate::setup_wm::paint(c, t, app, nav, lx, y, lw, h, hits);
        return;
    }
    if desktop_page(app) {
        crate::setup_desktop::paint(c, t, app, lx, y, lw, h, hits);
        return;
    }
    if idle_page(app) {
        crate::setup_idle::paint(c, t, app, lx, y, lw, h, hits);
        return;
    }
    if dictate_page(app) {
        crate::setup_dictate::paint(c, t, app, lx, y, lw, h, hits);
        return;
    }
    if whatsapp_page(app) {
        crate::setup_whatsapp::paint(c, t, app, lx, y, lw, h, hits);
        return;
    }
    if privacy_page(app) {
        crate::setup_privacy::paint(c, t, app, lx, y, lw, h, hits);
        return;
    }
    if ai_page(app) {
        crate::setup_ai::paint(c, t, app, lx, y, lw, h, hits);
        return;
    }
    if system_page(app) {
        crate::setup_system::paint(c, t, app, lx, y, lw, h, hits);
        return;
    }
    if updates_page(app) {
        crate::setup_updates::paint(c, t, app, lx, y, lw, h, hits);
        return;
    }
    if stream_page(app) {
        crate::setup_stream::paint(c, t, app, lx, y, lw, h, hits);
        return;
    }
    if device_page(app) {
        crate::setup_device::paint(c, t, app, lx, y, lw, h, hits);
        return;
    }
    if optional_page(app) {
        crate::setup_optional::paint(c, t, app, lx, y, lw, h, hits);
        return;
    }
    if apps_page(app) {
        crate::setup_apps::paint(c, t, app, lx, y, lw, h, hits);
        return;
    }
    if keyboard_page(app) {
        crate::setup_keyboard::paint(c, t, app, lx, y, lw, h, hits);
        return;
    }
    if time_page(app) {
        crate::setup_time::paint(c, t, app, lx, y, lw, h, hits);
        return;
    }
    if printers_page(app) {
        crate::setup_printers::paint(c, t, app, lx, y, lw, h, hits);
        return;
    }
    let full_h = h;
    let y0 = y;
    let mon_page = NAV[s.nav].id == "monitors" && !searching;
    if mon_page {
        paint_arrangement(c, t, app, lx, y, lw, ARR_H, hits);
    }
    let y = if mon_page { y + ARR_H } else { y };
    let list_h = full_h - DETAIL_H - (y - y0);
    let list = rows(app);
    let sel = s.sel.min(list.len().saturating_sub(1));
    // Rows with their sub-headings, laid out first to scroll the selection into view.
    let mut lines: Vec<(Option<String>, usize)> = Vec::new(); // (heading, row index)
    let mut last_sub: Option<String> = None;
    for (r, &idx) in list.iter().enumerate() {
        let o = &s.opts[idx];
        let sub = if searching {
            let nav = NAV.iter().find(|n| n.id == o.nav).map_or("", |n| n.label);
            if o.sub.is_empty() { nav.to_string() } else { format!("{nav} › {}", o.sub) }
        } else {
            o.sub.clone()
        };
        if !sub.is_empty() && last_sub.as_deref() != Some(&sub) {
            lines.push((Some(sub.clone()), r));
        }
        last_sub = Some(sub);
        lines.push((None, r));
    }
    let height = |l: &(Option<String>, usize)| if l.0.is_some() { SUB_H } else { ROW_H };
    if lines.is_empty() {
        s.scroll.set(0);
        if searching && let Some(&i) = page_hits(&query(app)).first() {
            c.text(lx + 20.0, y + 30.0, &format!("No setting matches · Enter opens {}", NAV[i].label), bf, t.muted);
            return;
        }
        let msg = if searching { "No setting matches" } else if mon_page { "No monitor" } else { "Nothing here yet" };
        c.text(lx + 20.0, y + 30.0, msg, bf, t.muted);
        return;
    }
    let sel_line = lines.iter().position(|l| l.0.is_none() && l.1 == sel).unwrap_or(0);
    let mut first = s.scroll.get().min(lines.len().saturating_sub(1));
    if sel_line < first {
        first = sel_line.saturating_sub(1);
    }
    loop {
        let used: f32 = lines[first..=sel_line.max(first)].iter().map(height).sum();
        if used + 12.0 <= list_h || first >= sel_line {
            break;
        }
        first += 1;
    }
    s.scroll.set(first);
    s.rows_vis.set(((list_h - 12.0) / ROW_H) as usize);
    let mut ry = y + 6.0;
    let mut sel_y = None;
    for l in &lines[first..] {
        if ry + height(l) > y + list_h - 4.0 {
            break;
        }
        match &l.0 {
            Some(sub) => {
                c.text(lx + 20.0, ry + SUB_H - 9.0, &upper(t, sub), lf, t.faint);
                ry += SUB_H;
            }
            None => {
                let r = l.1;
                let o = &s.opts[list[r]];
                let is_sel = r == sel && s.focus == Focus::List;
                if is_sel {
                    selection(c, t, lx, ry, lw, ROW_H);
                    sel_y = Some(ry);
                }
                paint_row(c, t, app, o, r, lx, ry, lw, is_sel, hits);
                ry += ROW_H;
            }
        }
    }
    if list.is_empty() {
        c.text(lx + 20.0, y + 30.0, if searching { "No setting matches" } else { "Nothing here yet" }, bf, t.muted);
    }

    // Detail strip.
    let dy = y + list_h;
    c.rect(lx + 20.0, dy, lw - 40.0, t.border.max(1.0), t.line);
    if let Some(&idx) = list.get(sel) {
        let o = &s.opts[idx];
        let user = changed(app, o);
        let right_w = if matches!(o.kind, Kind::Link(_) | Kind::Run) { 0.0 } else { (lw * 0.35).min(260.0) };
        let df = ui(t, t.fs_body, false);
        let mf = num_font(t, t.fs_small);
        let desc = fit(c, &o.desc, df, lw - 40.0 - right_w);
        c.text(lx + 20.0, dy + 24.0, &desc, df, t.text);
        if o.kind == Kind::Run {
            c.text(lx + 20.0, dy + 50.0, "enter opens it on the TV set", mf, t.faint);
            return;
        }
        if let Kind::Link(_) = o.kind {
            let label = NAV.iter().find(|n| n.id == o.nav).map_or("", |n| n.label);
            c.text(lx + 20.0, dy + 50.0, &format!("enter opens {label} on this setting"), mf, t.faint);
            return;
        }
        let meta = fit(c, &o.name, mf, lw - 40.0 - right_w);
        c.text(lx + 20.0, dy + 50.0, &meta, mf, t.faint);
        let d = fit(c, &format!("default {}", show(o, &o.def)), mf, right_w);
        let dw = c.measure(&d, mf);
        c.text(lx + lw - 20.0 - dw, dy + 24.0, &d, mf, t.muted);
        if user {
            let m = "● changed · del resets";
            let mw = c.measure(m, mf);
            c.text(lx + lw - 20.0 - mw, dy + 50.0, m, mf, t.accent);
        }
    }

    // Editor popover under the selected row.
    if let (Some(edit), Some(ry), Some(&idx)) = (&s.edit, sel_y, list.get(sel)) {
        paint_editor(c, t, &s.opts[idx], edit, lx, lw, ry + ROW_H + 4.0, y0, y + list_h, hits);
    }
}

/// Setup's rows end here on a wide screen: a value stays near its name.
const PAGE_MAX: f32 = 1120.0;

/// Where a page's values start: the names and their explanations get what the width allows.
pub(crate) fn value_x(lx: f32, lw: f32) -> f32 {
    if lw < TWO_PANES - NAV_W {
        return lx + (lw * 0.58).floor();
    }
    lx + 36.0 + (lw * 0.42).clamp(300.0, 440.0)
}

/// How far a page of fixed rows moves up so that the selected one, ending at `sel_end`, is above `bottom`.
pub(crate) fn follow_px(sel_end: f32, bottom: f32) -> f32 {
    (sel_end - bottom).max(0.0)
}

fn nav_height(n: &[Nav]) -> f32 {
    n.len() as f32 * NAV_ROW + n.iter().filter(|n| !n.topic.is_empty()).count() as f32 * TOPIC_H
}

/// Where the list of pages breaks into two columns of about the same height: at a topic.
fn nav_split() -> usize {
    let higher = |i: &usize| nav_height(&NAV[..*i]).max(nav_height(&NAV[*i..])) as u32;
    (1..NAV.len()).filter(|i| !NAV[*i].topic.is_empty()).min_by_key(higher).unwrap_or(NAV.len())
}

#[allow(clippy::too_many_arguments)]
fn paint_row(c: &mut Canvas, t: &Theme, app: &App, o: &Opt, r: usize, x: f32, y: f32, w: f32, sel: bool, hits: &mut Hits) {
    let cy = y + ROW_H / 2.0;
    hits.push(x, y, w, ROW_H, Hit::SetupRow(r));
    if changed(app, o) {
        c.rrect(x + 20.0, cy - 3.0, 6.0, 6.0, 3.0, t.accent);
    }
    let bf = ui(t, t.fs_body, sel);
    let nf = num_font(t, t.fs_body);
    let mut right = x + w - 20.0;
    // Value / editor preview.
    match &o.kind {
        Kind::Link(_) | Kind::Run => {
            let sf = ui(t, t.fs_small, false);
            let lw = c.measure("open ›", sf);
            c.text(right - lw, cy, "open ›", sf, if sel { t.accent } else { t.muted });
            right -= lw + 12.0;
        }
        Kind::Bool => {
            let on = o.cur.as_bool().unwrap_or(false);
            let (tw, th) = (34.0, 16.0);
            let tx = right - tw;
            c.border(tx, cy - th / 2.0, tw, th, t.radius.min(8.0), 1.0, if on { t.accent } else { t.line_strong });
            let kx = if on { tx + tw - 13.0 } else { tx + 3.0 };
            c.rrect(kx, cy - 5.0, 10.0, 10.0, t.radius.min(5.0), if on { t.accent } else { t.muted });
            hits.push(tx - 4.0, y, tw + 8.0, ROW_H, Hit::SetupToggle(r));
            right = tx - 12.0;
        }
        Kind::Pick(..) => {
            let v = show(o, &o.cur);
            let v = if v == "empty" { "default".to_string() } else { v };
            let af = ui(t, t.fs_body, false);
            let arrow = " ›";
            let aw = c.measure(arrow, af);
            c.text(right - aw, cy, arrow, af, t.faint);
            right -= aw;
            let v = fit(c, &v, nf, 260.0);
            let vw = c.measure(&v, nf);
            c.text(right - vw, cy, &v, nf, t.text);
            right -= vw;
            if !matches!(o.kind, Kind::Pick(_, false)) {
                let lw = c.measure("‹ ", af);
                c.text(right - lw, cy, "‹ ", af, t.faint);
                right -= lw;
            }
            right -= 12.0;
        }
        Kind::Text => {
            let v = show(o, &o.cur);
            let col = if v == "empty" { t.faint } else { t.muted };
            let v = fit(c, &v, nf, 300.0);
            let vw = c.measure(&v, nf);
            c.text(right - vw, cy, &v, nf, col);
            right -= vw + 12.0;
        }
    }
    let label = fit(c, &o.label, bf, right - x - 40.0);
    c.text(x + 36.0, cy, &label, bf, if sel { t.text } else { t.text });
}

#[allow(clippy::too_many_arguments)]
fn paint_editor(c: &mut Canvas, t: &Theme, o: &Opt, edit: &Edit, lx: f32, lw: f32, top: f32, min_y: f32, max_y: f32, hits: &mut Hits) {
    let bf = ui(t, t.fs_body, false);
    let nf = num_font(t, t.fs_body);
    let lf = ui(t, t.fs_label, false);
    let pw = 380.0;
    let px = lx + lw - 20.0 - pw;
    let panel_box = |c: &mut Canvas, y: f32, h: f32| {
        c.shadow(px, y, pw, h, t.radius.min(10.0), 24.0, Rgba(0, 0, 0, 150));
        c.rrect(px, y, pw, h, t.radius.min(10.0), t.surface_2);
        c.border(px, y, pw, h, t.radius.min(10.0), 1.0, t.accent);
    };
    let place = |h: f32| if top + h <= max_y { top } else { (top - ROW_H - 8.0 - h).max(min_y + 4.0) };
    match edit {
        Edit::Text(buf) => {
            let h = 62.0;
            let y = place(h);
            panel_box(c, y, h);
            c.text(px + 14.0, y + 16.0, &upper(t, &o.label), lf, t.muted);
            c.border(px + 12.0, y + 28.0, pw - 24.0, 24.0, 0.0, 1.0, t.accent);
            let shown = fit(c, buf, nf, pw - 44.0);
            let tw = c.text(px + 20.0, y + 40.0, &shown, nf, t.text);
            c.rect(px + 21.0 + tw, y + 32.0, 2.0, 16.0, t.accent);
        }
        Edit::Menu(items, sel) => {
            let vis = items.len().min(10);
            let h = vis as f32 * 26.0 + 10.0;
            let y = place(h);
            panel_box(c, y, h);
            let start = sel.saturating_sub(vis / 2).min(items.len().saturating_sub(vis));
            for (k, (label, _)) in items.iter().enumerate().skip(start).take(vis) {
                let ry = y + 5.0 + (k - start) as f32 * 26.0;
                if k == *sel {
                    c.rect(px + 1.0, ry, pw - 2.0, 26.0, t.surface_hi);
                }
                let l = fit(c, label, bf, pw - 28.0);
                c.text(px + 14.0, ry + 13.0, &l, bf, if k == *sel { t.text } else { t.muted });
                hits.push(px, ry, pw, 26.0, Hit::SetupMenu(k));
            }
        }
    }
}

/// The search text changed: start at the first match.
/// luneo.toml changed: refresh an open list page.
pub fn lists_config_changed(app: &mut App) {
    let id = NAV[app.ui.setup.nav].id;
    crate::setup_lists::config_changed(app, id);
}

pub fn query_changed(app: &mut App) {
    crate::setup_keys::query_changed(app);
    crate::setup_lists::query_changed(app);
    // The search covers luneo's own pages row by row (KC 2026-12-11); rows() filters them.
    let links = if query(app).is_empty() { Vec::new() } else { link_opts(app) };
    let s = &mut app.ui.setup;
    s.opts.retain(|o| !matches!(o.kind, Kind::Link(_)));
    s.opts.extend(links);
    s.sel = 0;
    s.scroll.set(0);
    s.edit = None;
}

/// Snapshot variants: `colour` (active border colour editor open), `menu` (layout list open).
pub fn snapshot_state(app: &mut App, which: &str) {
    if which == "battery" || which == "fingerprint" {
        let s = &mut app.ui.setup;
        s.nav = NAV.iter().position(|n| n.id == which).unwrap_or(0);
        s.focus = Focus::List;
        if !app.core.fingerprint.loaded {
            crate::fingerprint::refresh(app);
        }
        return;
    }
    if which == "system" {
        let s = &mut app.ui.setup;
        s.nav = NAV.iter().position(|n| n.id == "system").unwrap_or(0);
        s.focus = Focus::List;
        crate::setup_system::snapshot_state(app);
        return;
    }
    if which == "updates" {
        let s = &mut app.ui.setup;
        s.nav = NAV.iter().position(|n| n.id == "updates").unwrap_or(0);
        s.focus = Focus::List;
        crate::setup_updates::snapshot_state(app);
        return;
    }
    if which == "stream" {
        let s = &mut app.ui.setup;
        s.nav = NAV.iter().position(|n| n.id == "stream").unwrap_or(0);
        s.focus = Focus::List;
        crate::setup_stream::snapshot_state(app);
        return;
    }
    if which == "ai" {
        let s = &mut app.ui.setup;
        s.nav = NAV.iter().position(|n| n.id == "ai").unwrap_or(0);
        s.focus = Focus::List;
        crate::setup_ai::snapshot_state(app);
        return;
    }
    if let Some(rest) = which.strip_prefix("whatsapp") {
        let s = &mut app.ui.setup;
        s.nav = NAV.iter().position(|n| n.id == "whatsapp").unwrap_or(0);
        s.focus = Focus::List;
        crate::setup_whatsapp::snapshot_state(app, rest);
        return;
    }
    if let Some(rest) = which.strip_prefix("dictation") {
        let s = &mut app.ui.setup;
        s.nav = NAV.iter().position(|n| n.id == "dictation").unwrap_or(0);
        s.focus = Focus::List;
        crate::setup_dictate::snapshot_state(app, rest);
        return;
    }
    if let Some(rest) = which.strip_prefix("idle") {
        let s = &mut app.ui.setup;
        s.nav = NAV.iter().position(|n| n.id == "idle").unwrap_or(0);
        s.focus = Focus::List;
        crate::setup_idle::snapshot_state(app, rest);
        return;
    }
    if let Some(rest) = which.strip_prefix("desktop") {
        let s = &mut app.ui.setup;
        // desktop-<page> shows one of the pages split from Desktop; -end the last row of the last.
        let page = match rest.strip_prefix('-') {
            Some("end") => "session",
            Some(p) if crate::setup_desktop::PAGES.contains(&p) => p,
            _ => "desktop",
        };
        s.nav = NAV.iter().position(|n| n.id == page).unwrap_or(0);
        s.focus = Focus::List;
        crate::setup_desktop::snapshot_state(app, rest);
        return;
    }
    for nav in crate::setup_wm::PAGES {
        if let Some(rest) = which.strip_prefix(nav) {
            let s = &mut app.ui.setup;
            s.nav = NAV.iter().position(|n| n.id == nav).unwrap_or(0);
            s.focus = Focus::List;
            crate::setup_wm::snapshot_state(app, nav, rest == "-edit");
            return;
        }
    }
    for nav in ["autostart", "env"] {
        if let Some(rest) = which.strip_prefix(nav) {
            let s = &mut app.ui.setup;
            s.nav = NAV.iter().position(|n| n.id == nav).unwrap_or(0);
            s.focus = Focus::List;
            crate::setup_lists::snapshot_state(app, nav, rest == "-edit");
            return;
        }
    }
    if let Some(rest) = which.strip_prefix("keys") {
        let s = &mut app.ui.setup;
        s.nav = NAV.iter().position(|n| n.id == "keys").unwrap_or(0);
        s.focus = Focus::List;
        crate::setup_keys::snapshot_state(app, rest == "-edit");
        return;
    }
    if let Some(rest) = which.strip_prefix("monitors") {
        let s = &mut app.ui.setup;
        s.nav = NAV.iter().position(|n| n.id == "monitors").unwrap_or(0);
        // The external monitor if there is one (more to see), else the first.
        s.mon = s.mons.iter().position(|m| m.connected() && !m.internal).unwrap_or(0);
        s.focus = Focus::List;
        s.sel = 0;
        load_monitors(app);
        if rest == "-mode"
            && let Some(&idx) = rows(app).first()
        {
            open_editor(app, idx);
        }
    }
}

/// Footer hint of the setup mode.
pub fn hint(app: &App) -> &'static str {
    if keys_page(app) && app.ui.setup.focus != Focus::Nav {
        return crate::setup_keys::hint(app);
    }
    if list_page(app).is_some() && app.ui.setup.focus != Focus::Nav {
        return crate::setup_lists::hint(app);
    }

    if let Some(nav) = wm_page(app)
        && app.ui.setup.focus != Focus::Nav
    {
        return crate::setup_wm::hint(app, nav);
    }
    if desktop_page(app) && app.ui.setup.focus != Focus::Nav {
        return crate::setup_desktop::hint(app);
    }
    if idle_page(app) && app.ui.setup.focus != Focus::Nav {
        return crate::setup_idle::hint(app);
    }
    if dictate_page(app) && app.ui.setup.focus != Focus::Nav {
        return crate::setup_dictate::hint(app);
    }
    if whatsapp_page(app) && app.ui.setup.focus != Focus::Nav {
        return crate::setup_whatsapp::hint(app);
    }
    if privacy_page(app) && app.ui.setup.focus != Focus::Nav {
        return crate::setup_privacy::hint(app);
    }
    if ai_page(app) && app.ui.setup.focus != Focus::Nav {
        return crate::setup_ai::hint(app);
    }
    if system_page(app) && app.ui.setup.focus != Focus::Nav {
        return crate::setup_system::hint(app);
    }
    if updates_page(app) && app.ui.setup.focus != Focus::Nav {
        return crate::setup_updates::hint(app);
    }
    if stream_page(app) && app.ui.setup.focus != Focus::Nav {
        return crate::setup_stream::hint(app);
    }
    if device_page(app) && app.ui.setup.focus != Focus::Nav {
        return crate::setup_device::hint(app);
    }
    if optional_page(app) && app.ui.setup.focus != Focus::Nav {
        return crate::setup_optional::hint(app);
    }
    if apps_page(app) && app.ui.setup.focus != Focus::Nav {
        return crate::setup_apps::hint(app);
    }
    if keyboard_page(app) && app.ui.setup.focus != Focus::Nav {
        return crate::setup_keyboard::hint(app);
    }
    if time_page(app) && app.ui.setup.focus != Focus::Nav {
        return crate::setup_time::hint(app);
    }
    if printers_page(app) && app.ui.setup.focus != Focus::Nav {
        return crate::setup_printers::hint(app);
    }
    match &app.ui.setup.edit {
        Some(Edit::Text(_)) => "type · enter apply · esc cancel",
        Some(Edit::Menu(..)) => "↑↓ choose · enter apply · type a letter to jump · esc cancel",
        None if app.ui.setup.focus == Focus::Nav => "↑↓ sections · → or enter settings · type to search all · esc back",
        None => "↑↓ move · ←→ change · space toggle · enter edit · del reset · tab sections · esc back",
    }
}

/// Esc in setup: closes an editor first. True: handled.
pub fn escape(app: &mut App) -> bool {
    app.ui.setup.edit.take().is_some()
}

/// Introspection.
pub fn state(app: &App) -> Json {
    let s = &app.ui.setup;
    let sel = selected_idx(app).and_then(|i| s.opts.get(i)).map(|o| o.name.clone());
    json!({
        "options": s.opts.len(),
        "nav": NAV[s.nav].id,
        "focus": format!("{:?}", s.focus),
        "selected": sel,
        "editing": s.edit.as_ref().map(|e| match e { Edit::Text(b) => format!("text {b}"), Edit::Menu(_, i) => format!("menu {i}") }),
        // Pages the filter's words point to (Enter opens the first when no row matches).
        "pages": page_hits(&query(app)).iter().map(|&i| NAV[i].id).collect::<Vec<_>>(),
        "keys": crate::setup_keys::state(app),
        "lists": crate::setup_lists::state(app),
        "wm": crate::setup_wm::state(app),
        "desktop": crate::setup_desktop::state(app),
        "idle": crate::setup_idle::state(app),
        "dictation": crate::setup_dictate::state(app),
        "whatsapp": crate::setup_whatsapp::state(app),
        "privacy": crate::setup_privacy::state(app),
        "ai": crate::setup_ai::state(app),
        "system": crate::setup_system::state(app),
        "device": crate::setup_device::state(app),
        "apps": crate::setup_apps::state(app),
        "optional": crate::setup_optional::state(app),
        "keyboard": crate::setup_keyboard::state(app),
        "time": crate::setup_time::state(app),
        "printers": crate::setup_printers::state(app),
        "updates": crate::setup_updates::state(app),
        "stream": crate::setup_stream::state(app),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn geometry_only_for_a_tv_set() {
        let has = |name: &str, desc: &str| {
            let m = crate::monitors::Mon { name: Some(name.into()), desc: desc.into(), w: 720, h: 480, ..Default::default() };
            mon_opts(&m, &[], &[]).iter().any(|o| o.kind == Kind::Run && o.mon == Some(GEOMETRY))
        };
        assert!(has("NET-tv", "luneo Network display beam-tv"));
        assert!(!has("NET-tablet", "luneo Network display d4932817ddae16d4") && !has("DP-2", "QHX GF005"));
    }

    #[test]
    fn pages_split_at_a_topic() {
        let i = nav_split();
        assert!(!NAV[i].topic.is_empty());
        let (a, b) = (nav_height(&NAV[..i]), nav_height(&NAV[i..]));
        assert!((a - b).abs() < 5.0 * NAV_ROW, "{a} {b}");
    }

    #[test]
    fn nav_ids_unique_and_named_pages_exist() {
        for (i, n) in NAV.iter().enumerate() {
            assert!(!NAV[..i].iter().any(|m| m.id == n.id), "{}", n.id);
        }
        for (id, _) in PAGE_WORDS {
            assert!(NAV.iter().any(|n| n.id == id), "{id}");
        }
        // panel.show's default page and the welcome toast's pages.
        for id in ["desktop", "system"] {
            assert!(has_page(id), "{id}");
        }
    }

    #[test]
    fn page_words() {
        let ids = |q: &str| page_hits(q).iter().map(|&i| NAV[i].id).collect::<Vec<_>>();
        assert_eq!(ids("screensaver"), ["idle"]);
        assert_eq!(ids("Fingerpr"), [] as [&str; 0], "query() lowercases; page_hits gets lowercase");
        assert_eq!(ids("fingerpr"), ["fingerprint"]);
        assert!(ids("lid").contains(&"desktop"));
        assert!(ids("").is_empty());
    }
}
