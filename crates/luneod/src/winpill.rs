//! Window pills (B-114): the title bar, rethought. Every visible window carries a small pill in
//! its top right corner: what it is (not the raw title), the app and what happens in it. Claude
//! Code terminals show the session's project, tool or question, a state dot and the context in
//! use. The focused window shows its pill only for a few seconds after it got the focus; it is
//! marked by a quiet accent frame instead (Hyprland's border, `[focus] border`). A click on a
//! pill or Super+I (focused window) opens the card under it: details and the window actions a
//! title bar used to carry (float, fullscreen, pin, hide, move, close).
//!
//! On luneo-wm (W8) the windows come from luneo_wm_v1 (`wmc`, window places in layout
//! coordinates through the cameras): window, place, focus, flags and camera events trigger a
//! look, there is no poll at all, and a click on a pill focuses its window. Pills are hidden
//! while the camera flies or the map is open; minimized windows get none (not on screen).
//!
//! Hyprland sends no event for moves and resizes: with a floating window visible the pills look
//! at the window list twice a second (tiled only: every 5 s) and follow at 30 Hz for a second
//! after something moved. Content is recomputed on Hyprland
//! events (title changes at most once a second) and repainted only when it changed; a moved pill
//! only gets a new margin.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use calloop::RegistrationToken;
use calloop::timer::{TimeoutAction, Timer};
use serde_json::{Value as Json, json};
use smithay_client_toolkit::shell::wlr_layer::{Anchor, KeyboardInteractivity, Layer};
use xkbcommon::xkb::Keysym;

use crate::app::{App, Input, KeyIn, Role, Spec};
use crate::wintypes::Client;
use crate::panel::{self, Hits, icon};

/// Inset from the window's top right corner.
/// Distance of the pill from the window's top and right edge (equal, so its corner runs
/// parallel to the window's rounded corner).
const INSET: f64 = 8.0;
const ICON: f32 = 26.0;
const PILL_H: f32 = 38.0;
const MAX_W: f32 = 480.0;
const CARD_W: f32 = 430.0;
/// Pill text size (KC wanted the pill bigger: 12 → 14 px, still from the bitmap atlas).
const PILL_FS: f32 = 14.0;
/// Status dot and context bar.
const DOT: f32 = 10.0;
const BAR_W: f32 = 40.0;
/// Windows smaller than this get no pill.
const MIN_WIN: (i64, i64) = (200, 90);
/// The focused window's pill stays this long after it got the focus.
const FOCUS_SHOW: Duration = Duration::from_secs(3);
/// Title changes (spinners) are looked at this often at most.
const TITLE_EVERY: Duration = Duration::from_millis(1000);
/// Structural changes (focus, workspace, windows) are looked at after this.
const SOON: Duration = Duration::from_millis(40);
/// Geometry poll: calm, and while something moves.
const POLL: Duration = Duration::from_millis(500);
/// Only tiled windows visible: they move on events (open, close, layout); a slow look catches a
/// mouse resize, which sends none.
const POLL_TILED: Duration = Duration::from_secs(5);
const POLL_FAST: Duration = Duration::from_millis(33);
const FAST_FOR: Duration = Duration::from_millis(1000);
/// A terminal's processes are read again after this when its title didn't change.
const TERM_STALE: Duration = Duration::from_secs(5);

/// Glyphs (Material Design in the Nerd Font).
const G_TERM: &str = "\u{f018d}";
const G_WEB: &str = "\u{f059f}";
const G_AGENT: &str = "\u{f06a9}";
const G_EDIT: &str = "\u{f0219}";
const G_PLAY: &str = "\u{f040a}";

#[derive(Clone, Copy, Debug, PartialEq)]
enum Dot {
    Busy,
    Wait,
    Idle,
}

/// What a pill shows (compared to skip repaints).
#[derive(Clone, Debug, PartialEq, Default)]
struct Info {
    address: String,
    class: String,
    /// Glyph instead of the app icon (agents, terminals, browsers …).
    glyph: Option<&'static str>,
    /// App icon name for the theme lookup.
    icon_name: String,
    name: String,
    key: String,
    /// (text, accent) parts of line 2.
    line2: Vec<(String, bool)>,
    dot: Option<Dot>,
    state: String,
    /// Context in use, 0..1.
    ctx: Option<f32>,
    tags: Vec<&'static str>,
    /// Card rows (label, value, dim suffix).
    rows: Vec<(&'static str, String, String)>,
    /// Claude Code session pid with an open permission question.
    asks: Option<i64>,
    pid: i64,
    floating: bool,
    fullscreen: bool,
    pinned: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Act {
    Float,
    Full,
    Pin,
    Hide,
    Move,
    Close,
    Allow,
    Deny,
}

impl Act {
    fn label(self) -> &'static str {
        match self {
            Act::Float => "float",
            Act::Full => "full",
            Act::Pin => "pin",
            Act::Hide => "hide",
            Act::Move => "move",
            Act::Close => "close",
            Act::Allow => "allow",
            Act::Deny => "deny",
        }
    }
    fn key(self) -> &'static str {
        match self {
            Act::Float => "f",
            Act::Full => "m",
            Act::Pin => "p",
            Act::Hide => "h",
            Act::Move => "1…9",
            Act::Close => "q",
            // Shift: a stray "a" must not approve an agent's command.
            Act::Allow => "⇧a",
            Act::Deny => "d",
        }
    }
}

struct Card {
    output: String,
    address: String,
    sel: usize,
    opened: Instant,
    /// Move picks a workspace digit next.
    moving: bool,
    hits: Vec<([f32; 4], Act)>,
}

/// One window's pill.
struct Pill {
    info: Info,
    output: String,
    /// What the info was derived from: (title, floating, pinned, workspace).
    from: (String, bool, bool, i64),
    size: (f32, f32),
    /// Margins from the output's top right: (top, right).
    margin: (i32, i32),
    /// Painted with the focus mark.
    focused: bool,
}

#[derive(Default)]
pub struct State {
    pills: HashMap<String, Pill>,
    /// Windows whose last paint missed their app icon (image loading).
    icon_missing: Vec<String>,
    card: Option<Card>,
    timer: Option<(RegistrationToken, Instant)>,
    /// Next look is a full one (events), not only geometry.
    full: bool,
    /// Follow at 30 Hz until then.
    fast_until: Option<Instant>,
    /// The focused window and when it got the focus.
    focus: Option<(String, Instant)>,
    /// Terminal reads per window: (title then, when, info parts).
    terms: HashMap<String, (String, Instant, Term)>,
    last_error: Option<String>,
    /// Looks so far: (all, full ones) (introspect: what the pills cost).
    count: (u64, u64),
    /// Hyprland's window corner radius (`decoration:rounding`), read once per config.
    rounding: Option<f32>,
}

#[derive(Clone, Debug, Default)]
struct Term {
    /// Working directory of the newest process, home as ~.
    dir: String,
    /// What runs in the shell (None: the shell itself is the newest process).
    running: Option<String>,
    /// Program name of what runs (nvim …).
    prog: String,
    /// First file argument of an editor.
    file: Option<String>,
}

fn enabled(app: &App) -> bool {
    app.core.config.desktop.window_pill && (crate::wmc::on(app) || app.core.hypr.as_ref().is_some_and(|h| h.connected))
}

// ---------------------------------------------------------------------------------------------
// Triggers

/// Focus, workspace or windows changed: look again shortly.
pub fn changed(app: &mut App) {
    app.ui.winpill.full = true;
    schedule(app, SOON);
}

/// Window places or cameras changed (luneo-wm): look again shortly, content as it is.
pub fn geometry_changed(app: &mut App) {
    if !app.core.config.desktop.window_pill {
        return;
    }
    schedule(app, SOON);
}

/// A window's title changed (Claude Code's spinner: many times a second). Only windows that
/// show a pill now matter: the others cost nothing.
pub fn title_changed(app: &mut App, addr: &str) {
    if !app.ui.winpill.pills.contains_key(addr) {
        return;
    }
    app.ui.winpill.full = true;
    schedule(app, TITLE_EVERY);
}

/// The focus moved to `addr`: its pill shows for a moment.
pub fn focused(app: &mut App, addr: &str) {
    app.ui.winpill.focus = Some((addr.to_string(), Instant::now()));
    changed(app);
}

fn schedule(app: &mut App, after: Duration) {
    let at = Instant::now() + after;
    if let Some((t, when)) = app.ui.winpill.timer.take() {
        if when <= at {
            app.ui.winpill.timer = Some((t, when));
            return;
        }
        app.handle().remove(t);
    }
    let t = app.handle().insert_source(Timer::from_duration(after), |_, _, app: &mut App| {
        app.ui.winpill.timer = None;
        sync(app);
        TimeoutAction::Drop
    });
    if let Ok(t) = t {
        app.ui.winpill.timer = Some((t, at));
    }
}

/// Theme or config changed: repaint every pill (or hide them when switched off).
pub fn config_changed(app: &mut App) {
    app.ui.winpill.rounding = None;
    for p in app.ui.winpill.pills.values_mut() {
        p.info = Info::default();
    }
    changed(app);
}

/// The pill's corner radius: concentric with the window's corner it sits in (KC), i.e. the
/// window's rounding minus the inset, at least 3 px and at most half the pill's height.
fn corner_radius(app: &mut App) -> f32 {
    #[derive(serde::Deserialize)]
    struct IntOpt {
        #[serde(default)]
        int: i64,
    }
    let rounding = match app.ui.winpill.rounding {
        Some(r) => r,
        None if crate::wmc::on(app) => {
            let r = app.core.config.look.rounding as f32;
            app.ui.winpill.rounding = Some(r);
            r
        }
        None => {
            let r = app.core.hypr.as_ref().and_then(|h| h.query::<IntOpt>("getoption decoration:rounding").ok()).map_or(0.0, |o| o.int as f32);
            app.ui.winpill.rounding = Some(r);
            r
        }
    };
    (rounding - INSET as f32).clamp(3.0, PILL_H / 2.0)
}

/// An app icon arrived: repaint the pills that waited for theirs.
pub fn image_done(app: &mut App) {
    for addr in std::mem::take(&mut app.ui.winpill.icon_missing) {
        let role = Role::WinPill(addr);
        if app.is_mapped(&role) {
            draw_pill(app, &role);
        }
    }
}

/// The Hyprland settings of the focus frame (`[focus] border`), merged over the user's `[hypr]`
/// table: a thin accent border on the focused window, none on the others.
pub fn hypr_overrides(app: &App, user: &mut toml::Table) {
    if !app.core.config.focus.border {
        return;
    }
    let a = app.theme.accent;
    let hex = |alpha: u8| format!("rgba({:02x}{:02x}{:02x}{alpha:02x})", a.0, a.1, a.2);
    let general = user.entry("general").or_insert_with(|| toml::Value::Table(toml::Table::new()));
    let Some(g) = general.as_table_mut() else { return };
    g.entry("border_size").or_insert(toml::Value::Integer(2));
    if !g.contains_key("col.active_border") {
        let mut grad = toml::Table::new();
        grad.insert("colors".into(), toml::Value::Array(vec![toml::Value::String(hex(0xdd)), toml::Value::String(hex(0x40))]));
        grad.insert("angle".into(), toml::Value::Integer(45));
        g.insert("col.active_border".into(), toml::Value::Table(grad));
    }
    g.entry("col.inactive_border").or_insert(toml::Value::String("rgba(00000000)".into()));
}

// ---------------------------------------------------------------------------------------------
// Model

/// The windows that get a pill, with their output: on a visible workspace, large enough, not
/// under a fullscreen window. Clients come in stacking order (bottom first).
fn visible(app: &App, clients: &[Client]) -> Vec<(usize, String)> {
    let Some(h) = app.core.hypr.as_ref() else { return Vec::new() };
    let outs = app.user_output_names();
    let mut v = Vec::new();
    for m in h.model.monitors.iter().filter(|m| outs.contains(&m.name)) {
        let special = (!m.special_workspace.name.is_empty()).then_some(m.special_workspace.name.as_str());
        let on = |c: &Client| {
            c.mapped
                && !c.hidden
                && c.monitor == m.id
                && match special {
                    Some(s) => c.workspace.name == s,
                    None => c.workspace.id == m.active_workspace.id || c.pinned,
                }
        };
        if clients.iter().any(|c| on(c) && c.full.on()) {
            continue;
        }
        for (i, c) in clients.iter().enumerate() {
            if on(c) && c.size.0 >= MIN_WIN.0 && c.size.1 >= MIN_WIN.1 {
                v.push((i, m.name.clone()));
            }
        }
    }
    v
}

/// What one look works on.
struct View {
    clients: Vec<Client>,
    shown: Vec<(usize, String)>,
    monitors: Vec<crate::wintypes::Monitor>,
    active: Option<String>,
}

/// luneo-wm: the windows that get a pill, with their output (`Client::monitor` indexes `outs`,
/// as `wmlayout::wm_clients` sets it). Hidden (no camera shows it, minimized) and unmapped windows
/// get none; an output with a fullscreen window shows none.
fn wm_shown(clients: &[Client], outs: &[String]) -> Vec<(usize, String)> {
    let mut v = Vec::new();
    for (mi, name) in outs.iter().enumerate() {
        let on = |c: &Client| c.mapped && !c.hidden && c.monitor == mi as i64;
        if clients.iter().any(|c| on(c) && c.full.on()) {
            continue;
        }
        for (i, c) in clients.iter().enumerate() {
            if on(c) && c.size.0 >= MIN_WIN.0 && c.size.1 >= MIN_WIN.1 {
                v.push((i, name.clone()));
            }
        }
    }
    v
}

/// The output whose camera a flight moves: the one showing the newly focused window; when no
/// camera shows it (it is off screen), the active output (`app.output` is still the old one then,
/// the best guess left).
fn moving_output(clients: &[Client], outs: &[String], focused: Option<&str>, active_output: Option<&str>) -> Option<String> {
    let c = clients.iter().find(|c| Some(c.address.as_str()) == focused && !c.hidden);
    match c.and_then(|c| outs.get(c.monitor as usize)) {
        Some(o) => Some(o.clone()),
        None => active_output.map(str::to_string),
    }
}

fn view(app: &App) -> Result<View, String> {
    if crate::wmc::on(app) {
        let st = &app.core.wm;
        let outs: Vec<String> = crate::capture::user_outputs(app).into_iter().map(|o| o.name).collect();
        // The map shows the world from afar: no pills.
        if st.map {
            return Ok(View { clients: Vec::new(), shown: Vec::new(), monitors: Vec::new(), active: None });
        }
        // wm_clients hides minimized windows.
        let clients = crate::capture::wmlayout::wm_clients(app);
        let active = crate::wmc::focused_address(app);
        let mut shown = wm_shown(&clients, &outs);
        // While a camera may fly only the active output's (the moving one's) pills go; the other
        // outputs keep theirs untouched (no remap: PSR on an idle eDP-1).
        if crate::wmc::flying(st) {
            let moving = moving_output(&clients, &outs, active.as_deref(), app.output.as_deref());
            shown.retain(|(_, o)| Some(o.as_str()) != moving.as_deref());
        }
        return Ok(View { clients, shown, monitors: Vec::new(), active });
    }
    let clients = app.core.hypr.as_ref().ok_or("no Hyprland")?.clients()?;
    let shown = visible(app, &clients);
    let monitors = app.core.hypr.as_ref().map(|h| h.model.monitors.clone()).unwrap_or_default();
    let active = app.core.hypr.as_ref().and_then(|h| h.model.active_window.as_ref().map(|w| w.address.clone()));
    Ok(View { clients, shown, monitors, active })
}

/// Re-reads the windows: places, moves, repaints or hides pills; plans the next look.
pub fn sync(app: &mut App) {
    let full = std::mem::take(&mut app.ui.winpill.full);
    app.ui.winpill.count.0 += 1;
    app.ui.winpill.count.1 += u64::from(full);
    if !enabled(app) || crate::lock::is_locked(app) || screens_off(app) {
        hide_all(app);
        return;
    }
    let wm = crate::wmc::on(app);
    let View { clients, shown, monitors, active } = match view(app) {
        Ok(v) => v,
        Err(e) => {
            app.ui.winpill.last_error = Some(e);
            return;
        }
    };
    let outs = crate::capture::user_outputs(app);
    let card_addr = app.ui.winpill.card.as_ref().map(|k| k.address.clone());
    // The focused window's pill only right after it got the focus.
    let focus_left = match &app.ui.winpill.focus {
        Some((a, at)) if Some(a) == active.as_ref() => FOCUS_SHOW.checked_sub(at.elapsed()),
        _ => None,
    };
    if full && shown.iter().any(|(i, _)| agent_of(app, &clients[*i].address).is_some()) {
        crate::agents::refresh_details(app);
    }
    let mut keep: Vec<String> = Vec::new();
    let mut moved = false;
    for (i, out) in &shown {
        let c = &clients[*i];
        let is_focus = active.as_deref() == Some(c.address.as_str());
        let carded = card_addr.as_deref() == Some(c.address.as_str());
        if is_focus && focus_left.is_none() && !carded {
            continue;
        }
        let Some(o) = outs.iter().find(|o| &o.name == out) else { continue };
        let from = (c.title.clone(), c.floating, c.pinned, c.workspace.id);
        let old = app.ui.winpill.pills.get(&c.address);
        let stale = full || old.is_none_or(|p| p.from != from || p.output != *out || p.info == Info::default());
        let info = if stale { derive(app, c, &monitors) } else { old.map(|p| p.info.clone()).unwrap_or_default() };
        let prev = app.ui.winpill.pills.get(&c.address).map(|p| (p.info == info, p.size, p.focused, p.margin));
        let size = match prev {
            Some((true, size, ..)) => size,
            _ => measure(app, out, &info),
        };
        let size = (size.0.min((c.size.0 as f64 - 2.0 * INSET) as f32).max(60.0), size.1);
        // Global rect of the pill: the window's top right corner.
        let right = (c.at.0 + c.size.0) as f64 - INSET;
        let top = c.at.1 as f64 + INSET;
        let rect = (right - size.0 as f64, top, size.0 as f64, size.1 as f64);
        let covered = covered(&clients, *i, rect, wm);
        if covered {
            continue;
        }
        // luneo-wm: the corner must be on the output (a window half off the camera's edge).
        if wm && (rect.0 < o.x || rect.1 < o.y || rect.0 + rect.2 > o.x + o.w || rect.1 + rect.3 > o.y + o.h) {
            continue;
        }
        let local = (rect.0 - o.x, rect.1 - o.y, rect.2, rect.3);
        if crate::capture::video::records(app, out, local) {
            continue;
        }
        let margin = ((rect.1 - o.y).round() as i32, (o.x + o.w - right).round() as i32);
        let mark = is_focus && !carded;
        let role = Role::WinPill(c.address.clone());
        let repaint = prev.is_none_or(|(same, sz, f, _)| !same || sz != size || f != mark) || !app.is_mapped(&role);
        if prev.is_some_and(|(.., m)| m != margin) {
            moved = true;
        }
        app.ui.winpill.pills.insert(
            c.address.clone(),
            Pill { info, output: out.clone(), from, size, margin, focused: mark },
        );
        keep.push(c.address.clone());
        let spec = Spec {
            layer: Layer::Top,
            anchor: Anchor::TOP | Anchor::RIGHT,
            size: (size.0.ceil() as u32, size.1.ceil() as u32),
            margin: [margin.0, margin.1, 0, 0],
            keyboard: KeyboardInteractivity::None,
            input: true,
            namespace: "luneo-pill",
            output: Some(out.clone()),
            tiny: false,
        };
        app.place(role.clone(), spec);
        if repaint && app.is_mapped(&role) {
            draw_pill(app, &role);
        }
    }
    let gone: Vec<String> = app.ui.winpill.pills.keys().filter(|a| !keep.contains(a)).cloned().collect();
    for a in gone {
        app.ui.winpill.pills.remove(&a);
        app.unmap(&Role::WinPill(a));
    }
    app.ui.winpill.terms.retain(|a, _| keep.contains(a));
    if let Some(k) = app.ui.winpill.card.as_ref() {
        if !keep.contains(&k.address) {
            close_card(app);
        } else if moved || full {
            place_card(app);
        }
    }
    // The next look.
    if wm {
        // luneo-wm sends events for everything the pills show: no poll. Only the focused
        // window's pill has a time (it goes after FOCUS_SHOW), and the cameras' flight ends.
        if let Some(left) = focus_left {
            app.ui.winpill.full = true;
            schedule(app, left + Duration::from_millis(10));
        }
        if let Some(t) = app.core.wm.fly_until.filter(|t| *t > Instant::now()) {
            app.ui.winpill.full = true;
            schedule(app, t - Instant::now() + Duration::from_millis(10));
        }
        return;
    }
    if moved {
        app.ui.winpill.fast_until = Some(Instant::now() + FAST_FOR);
    }
    let fast = app.ui.winpill.fast_until.is_some_and(|t| t > Instant::now());
    let floating = shown.iter().any(|(i, _)| clients[*i].floating);
    let mut next = if fast {
        POLL_FAST
    } else if floating {
        POLL
    } else {
        POLL_TILED
    };
    if let Some(left) = focus_left {
        // Hide the focused window's pill on time (a full look: its pill goes).
        if left < next {
            next = left + Duration::from_millis(10);
            app.ui.winpill.full = true;
        }
    }
    if !shown.is_empty() || app.ui.winpill.card.is_some() {
        schedule(app, next);
    }
}

/// Whether a window above window `i` covers the pill's rectangle (x, y, w, h). Hyprland: pinned
/// above floating above tiled, list order within each, only on the same workspace (or pinned).
/// luneo-wm: fullscreen above floating above island windows, the focused one first (capture's
/// order); no workspaces, all windows of an output are on screen together.
fn covered(clients: &[Client], i: usize, rect: (f64, f64, f64, f64), wm: bool) -> bool {
    let z = |j: usize, w: &Client| {
        (u8::from(wm && w.full.on()) * 4 + u8::from(w.pinned) * 2 + u8::from(w.floating), wm && w.focus_history == 0, j)
    };
    let c = &clients[i];
    let zc = z(i, c);
    clients.iter().enumerate().filter(|(j, u)| *j != i && z(*j, u) > zc).map(|(_, u)| u).any(|u| {
        u.mapped
            && !u.hidden
            && u.monitor == c.monitor
            && (wm || u.workspace.id == c.workspace.id || u.pinned)
            && (u.at.0 as f64) < rect.0 + rect.2
            && ((u.at.0 + u.size.0) as f64) > rect.0
            && (u.at.1 as f64) < rect.1 + rect.3
            && ((u.at.1 + u.size.1) as f64) > rect.1
    })
}

/// The screens are off (DPMS): nothing to show, nothing to poll.
fn screens_off(app: &App) -> bool {
    app.core.idle.screens_off
}

fn hide_all(app: &mut App) {
    app.ui.winpill.pills.clear();
    for role in app.roles() {
        if matches!(role, Role::WinPill(_)) {
            app.unmap(&role);
        }
    }
    close_card(app);
}

fn agent_of<'a>(app: &'a App, address: &str) -> Option<&'a crate::agents::Session> {
    app.core.agents.list.iter().find(|s| s.window.as_deref() == Some(address))
}

/// Home as ~; absolute paths outside it only by their last component.
fn tilde(p: &str) -> String {
    let home = std::env::var("HOME").unwrap_or_default();
    if !home.is_empty() && (p == home || p.starts_with(&format!("{home}/"))) {
        return format!("~{}", &p[home.len()..]);
    }
    if p.starts_with('/') && p.len() > 1 {
        return p.rsplit('/').find(|s| !s.is_empty()).unwrap_or(p).to_string();
    }
    p.to_string()
}

/// "google-chrome" → "Google Chrome", "org.gnome.Nautilus" → "Nautilus" (no desktop entry found).
fn pretty_class(class: &str) -> String {
    let last = class.rsplit('.').next().unwrap_or(class);
    last.split(['-', '_'])
        .filter(|w| !w.is_empty())
        .map(|w| {
            let mut c = w.chars();
            c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn base(p: &str) -> String {
    p.trim_end_matches('/').rsplit('/').next().unwrap_or(p).to_string()
}

/// Words of a command line with paths shortened.
fn short_cmd(s: &str) -> String {
    s.split_whitespace().map(|w| if w.starts_with('/') { tilde(w) } else { w.to_string() }).collect::<Vec<_>>().join(" ")
}

/// " - Google Chrome", " — Mozilla Firefox" … taken off a title.
fn clean_title(title: &str, app_name: &str) -> String {
    let t = title.trim();
    for sep in [" - ", " — ", " – ", " | "] {
        if let Some((head, tail)) = t.rsplit_once(sep) {
            let tl = tail.to_lowercase();
            let an = app_name.to_lowercase();
            if !head.is_empty() && (tl.contains(&an) || an.contains(&tl) || tail.len() <= 24 && tl.split_whitespace().count() <= 3) {
                return head.trim().to_string();
            }
        }
    }
    t.to_string()
}

const SHELLS: [&str; 7] = ["bash", "zsh", "fish", "sh", "nu", "dash", "xonsh"];
const EDITORS: [&str; 8] = ["nvim", "vim", "vi", "hx", "helix", "nano", "micro", "emacs"];

fn read_term(pid: i64) -> Term {
    let kids = crate::launch::children();
    let chain = crate::launch::leaf(&kids, pid);
    let mut t = Term::default();
    if let Some(d) = chain.iter().rev().find_map(|p| crate::launch::cwd(*p)) {
        t.dir = tilde(&d.to_string_lossy());
    }
    let Some(&leaf) = chain.last() else { return t };
    let prog = crate::launch::comm(leaf);
    if leaf == pid || SHELLS.contains(&prog.as_str()) {
        return t;
    }
    let args: Vec<String> = std::fs::read(format!("/proc/{leaf}/cmdline"))
        .map(|b| b.split(|c| *c == 0).filter(|a| !a.is_empty()).map(|a| String::from_utf8_lossy(a).to_string()).collect())
        .unwrap_or_default();
    let mut line = short_cmd(&args.join(" "));
    if let Some(first) = args.first() {
        // The program by its name, not its path.
        line = std::iter::once(base(first)).chain(args.iter().skip(1).map(|a| short_cmd(a))).collect::<Vec<_>>().join(" ");
    }
    if EDITORS.contains(&prog.as_str()) {
        t.file = args.iter().skip(1).find(|a| !a.starts_with('-') && !a.starts_with('+')).map(|a| base(a));
    }
    t.running = Some(line.chars().take(120).collect());
    t.prog = prog;
    t
}

fn term_of(app: &mut App, c: &Client) -> Term {
    let now = Instant::now();
    if let Some((title, at, t)) = app.ui.winpill.terms.get(&c.address)
        && *title == c.title
        && now.duration_since(*at) < TERM_STALE
    {
        return t.clone();
    }
    let t = read_term(c.pid);
    app.ui.winpill.terms.insert(c.address.clone(), (c.title.clone(), now, t.clone()));
    if app.ui.winpill.terms.len() > 64 {
        app.ui.winpill.terms.retain(|_, (_, at, _)| now.duration_since(*at) < Duration::from_secs(60));
    }
    t
}

fn ago(ms: u64) -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
    let s = now.saturating_sub(ms) / 1000;
    match s {
        0..60 => String::new(),
        60..3600 => format!(" {}m", s / 60),
        _ => format!(" {}h", s / 3600),
    }
}

fn kilo(n: u64) -> String {
    if n >= 1000 { format!("{}k", n / 1000) } else { n.to_string() }
}

fn derive(app: &mut App, c: &Client, monitors: &[crate::wintypes::Monitor]) -> Info {
    let entry = app.ui.pal.apps.for_class(&c.class);
    let app_name = entry.map(|a| a.name.clone()).filter(|n| !n.is_empty()).unwrap_or_else(|| pretty_class(&c.class));
    let icon_name = entry.map(|a| a.icon.clone()).filter(|i| !i.is_empty()).unwrap_or_else(|| c.class.to_lowercase());
    let mon = if crate::wmc::on(app) {
        crate::capture::user_outputs(app).get(c.monitor as usize).map_or(String::new(), |o| o.name.clone())
    } else {
        monitors.iter().find(|m| m.id == c.monitor).map_or(String::new(), |m| m.name.clone())
    };
    let ws = if c.workspace.id < 0 {
        c.workspace.name.trim_start_matches("special:").to_string()
    } else if crate::wmc::on(app) {
        c.workspace.name.clone()
    } else {
        crate::wsmap::key(app, c.workspace.id)
    };
    let mut win_row = format!("{} · workspace {ws} · {mon} · {}×{}", app_name, c.size.0, c.size.1);
    let mut tags: Vec<&'static str> = Vec::new();
    if c.floating {
        tags.push("floating");
    }
    if c.pinned {
        tags.push("pinned");
    }
    if !tags.is_empty() {
        win_row.push_str(&format!(" · {}", tags.join(" · ")));
    }
    let mut info = Info {
        address: c.address.clone(),
        class: c.class.clone(),
        icon_name,
        tags,
        pid: c.pid,
        floating: c.floating,
        fullscreen: c.full.on(),
        pinned: c.pinned,
        ..Info::default()
    };
    let lc = c.class.to_lowercase();
    if let Some(s) = agent_of(app, &c.address).cloned() {
        use crate::agents::Phase;
        info.glyph = Some(G_AGENT);
        // The project names the pill (KC): the glyph already says it is Claude Code.
        let project = base(&s.dir);
        info.name = if project.is_empty() { "Claude Code".into() } else { project };
        info.key = "Claude Code".into();
        let d = &s.detail;
        let ask = crate::agents::ask_of(app, &s).map(|a| (a.tool.clone(), a.target.clone()));
        match s.phase {
            Phase::NeedsYou => {
                info.dot = Some(Dot::Wait);
                info.state = "waiting for you".into();
                match &ask {
                    Some((tool, target)) => {
                        info.line2 = vec![("asks ".into(), true), (format!("{tool}: {}", short_cmd(target)), false)];
                        info.asks = Some(s.pid);
                    }
                    None => info.line2 = vec![("waits for your answer".into(), false)],
                }
            }
            Phase::Working => {
                info.dot = Some(Dot::Busy);
                info.state = format!("working{}", ago(s.since));
                match &d.activity {
                    Some((tool, target)) => info.line2 = vec![(format!("{tool} "), true), (short_cmd(target), false)],
                    None => info.line2 = vec![("thinking …".into(), false)],
                }
            }
            Phase::Done | Phase::Other => {
                info.dot = Some(Dot::Idle);
                info.state = s.phase.label().into();
                let last = d.last.lines().find(|l| !l.trim().is_empty()).unwrap_or("").trim().to_string();
                info.line2 = vec![(if last.is_empty() { "ready".into() } else { last }, false)];
            }
        }
        if d.window > 0 && d.context > 0 {
            info.ctx = Some((d.context as f32 / d.window as f32).clamp(0.0, 1.0));
        }
        let branch = if d.branch.is_empty() { String::new() } else { format!(" · {}", d.branch) };
        info.rows.push(("project", s.dir.clone(), branch));
        if let Some((tool, target)) = &ask {
            info.rows.push(("asks", format!("{tool}: {}", short_cmd(target)), String::new()));
        } else if let Some((tool, target)) = &d.activity {
            info.rows.push(("doing", format!("{tool} {}", short_cmd(target)), String::new()));
        }
        let last = d.last.lines().find(|l| !l.trim().is_empty()).unwrap_or("").trim().to_string();
        if !last.is_empty() {
            info.rows.push(("last said", last, String::new()));
        }
        if d.window > 0 && d.context > 0 {
            let pct = d.context * 100 / d.window;
            info.rows.push(("context", format!("{} / {}", kilo(d.context), kilo(d.window)), format!(" ({pct} %)")));
        }
    } else if crate::launch::is_terminal(&c.class) {
        let t = term_of(app, c);
        let dir = if t.dir.is_empty() { "~".to_string() } else { t.dir.clone() };
        if let Some(f) = &t.file {
            info.glyph = Some(G_EDIT);
            info.name = f.clone();
            info.key = t.prog.clone();
            info.line2 = vec![(dir.clone(), false)];
            info.rows.push(("file", f.clone(), String::new()));
        } else {
            info.glyph = Some(G_TERM);
            info.name = dir.clone();
            info.key = app_name.to_lowercase();
            match &t.running {
                Some(r) => info.line2 = vec![(r.clone(), true)],
                None => info.line2 = vec![("shell".into(), false)],
            }
        }
        info.rows.push(("directory", dir, String::new()));
        if let Some(r) = &t.running {
            info.rows.push(("running", r.clone(), String::new()));
        }
    } else if ["chrome", "chromium", "firefox", "brave", "zen", "vivaldi", "librewolf", "epiphany"].iter().any(|b| lc.contains(b)) {
        info.glyph = Some(G_WEB);
        let page = clean_title(&c.title, &app_name);
        info.name = if page.is_empty() { app_name.clone() } else { page.clone() };
        info.key = app_name.clone();
        info.rows.push(("page", page, String::new()));
    } else if let Some(m) = crate::media::view(app).filter(|m| m.player.to_lowercase().contains(&lc) || lc.contains(&m.player.to_lowercase())) {
        info.glyph = Some(G_PLAY);
        info.name = if m.title.is_empty() { clean_title(&c.title, &app_name) } else { m.title.clone() };
        info.key = app_name.clone();
        if !m.artist.is_empty() {
            info.line2 = vec![(m.artist.clone(), false)];
        }
        info.rows.push(("playing", info.name.clone(), if m.artist.is_empty() { String::new() } else { format!(" · {}", m.artist) }));
    } else {
        let t = clean_title(&c.title, &app_name);
        if t.is_empty() || t == app_name {
            info.name = app_name.clone();
        } else {
            info.name = t.clone();
            info.key = app_name.clone();
        }
        info.rows.push(("title", if c.title.is_empty() { "—".into() } else { c.title.clone() }, String::new()));
    }
    info.rows.push(("window", win_row, String::new()));
    info
}

// ---------------------------------------------------------------------------------------------
// Painting

/// Pill size for `info` on `out` (logical).
fn measure(app: &mut App, out: &str, info: &Info) -> (f32, f32) {
    let t = app.theme;
    let scale = app.output_scale(Some(out));
    let i = info.clone();
    app.measure(scale, |_, c| {
        let (w, h) = layout(c, &t, &i);
        (w.min(MAX_W), h)
    })
}

/// Natural width and height: one line.
fn layout(c: &mut luneo_render::Canvas, t: &crate::theme::Theme, i: &Info) -> (f32, f32) {
    let f1 = panel::num(t, PILL_FS, true);
    let fk = panel::num(t, PILL_FS, false);
    let mut w = 7.0 + ICON + 10.0 + c.measure(&i.name, f1);
    let rest = rest_text(i);
    if !rest.is_empty() {
        w += 10.0 + c.measure(&rest, fk);
    }
    if i.dot.is_some() {
        w += 10.0 + DOT;
    }
    if i.ctx.is_some() {
        w += 10.0 + BAR_W;
    }
    ((w + 14.0).ceil(), PILL_H)
}

/// The muted part after the name: line 2 if there is one, else the app (and tags).
fn rest_text(i: &Info) -> String {
    let mut s: String = i.line2.iter().map(|(t, _)| t.as_str()).collect();
    if s.is_empty() {
        s = i.key.clone();
    }
    if !i.tags.is_empty() {
        s.push_str(&format!(" · {}", i.tags.join(" · ")));
    }
    s
}

fn draw_pill(app: &mut App, role: &Role) {
    let Role::WinPill(addr) = role else { return };
    let Some(p) = app.ui.winpill.pills.get(addr) else { return };
    let (info, mark) = (p.info.clone(), p.focused);
    let t = app.theme;
    let key = info.glyph.is_none().then(|| app.images.icon(&info.icon_name));
    let open = app.ui.winpill.card.as_ref().is_some_and(|k| &k.address == addr);
    let mut missing = false;
    let radius = corner_radius(app);
    app.present(role, |_, c, w, h| {
        let r = radius.min(h / 2.0);
        c.rrect(0.0, 0.0, w, h, r, t.surface.with_alpha(0.92));
        c.border(0.0, 0.0, w, h, r, t.border.max(1.0), if open || mark { t.accent } else { t.line_strong });
        let (ix, iy) = (7.0, (h - ICON) / 2.0);
        match info.glyph {
            Some(g) => {
                let f = icon(18.0);
                let gw = c.measure(g, f);
                c.text(ix + (ICON - gw) / 2.0, h / 2.0, g, f, t.accent);
            }
            None => {
                if let Some(k) = key
                    && !c.image(ix, iy, ICON, ICON, 0.0, k)
                {
                    missing = true;
                    panel::monogram(c, &t, ix, iy, ICON, &info.name);
                }
            }
        }
        let mut right = w - 14.0;
        if let Some(p) = info.ctx {
            let bw = BAR_W;
            right -= bw;
            c.rrect(right, h / 2.0 - 2.5, bw, 5.0, 2.5, t.surface_hi);
            c.rrect(right, h / 2.0 - 2.5, (bw * p).max(2.5), 5.0, 2.5, if p > 0.8 { t.warn } else { t.muted });
            right -= 10.0;
        }
        if let Some(d) = info.dot {
            let col = match d {
                Dot::Busy => t.accent,
                Dot::Wait => WAIT,
                Dot::Idle => t.muted,
            };
            right -= DOT;
            c.rrect(right, h / 2.0 - DOT / 2.0, DOT, DOT, DOT / 2.0, col);
            right -= 10.0;
        }
        let tx = ix + ICON + 10.0;
        let tw = (right - tx).max(10.0);
        let f1 = panel::num(&t, PILL_FS, true);
        let fk = panel::num(&t, PILL_FS, false);
        let name = panel::fit(c, &info.name, f1, tw);
        let nw = c.text(tx, h / 2.0, &name, f1, t.text);
        let mut x = tx + nw + 10.0;
        if x < tx + tw - 16.0 {
            if info.line2.is_empty() {
                let rest = panel::fit(c, &rest_text(&info), fk, tx + tw - x);
                c.text(x, h / 2.0, &rest, fk, t.muted);
            } else {
                for (s, acc) in &info.line2 {
                    if x >= tx + tw - 8.0 {
                        break;
                    }
                    let part = panel::fit(c, s, fk, tx + tw - x);
                    x += c.text(x, h / 2.0, &part, fk, if *acc { t.accent } else { t.muted });
                }
            }
        }
        Hits::default()
    });
    let list = &mut app.ui.winpill.icon_missing;
    if missing && !list.contains(addr) {
        list.push(addr.clone());
    }
}

/// Amber of a waiting agent (as in the agents column).
const WAIT: luneo_render::Rgba = luneo_render::Rgba::hex(0xe6c20d);

// ---------------------------------------------------------------------------------------------
// Card

fn acts(info: &Info, wm: bool) -> Vec<Act> {
    let mut v = Vec::new();
    if info.asks.is_some() {
        v.extend([Act::Allow, Act::Deny]);
    }
    // Pin and move to a workspace slot have no counterpart on luneo-wm.
    if wm {
        v.extend([Act::Float, Act::Full, Act::Hide, Act::Close]);
    } else {
        v.extend([Act::Float, Act::Full, Act::Pin, Act::Hide, Act::Move, Act::Close]);
    }
    v
}

pub fn card_open(app: &App) -> bool {
    app.ui.winpill.card.is_some()
}

/// The card's window info.
fn card_info(app: &App) -> Option<Info> {
    let k = app.ui.winpill.card.as_ref()?;
    app.ui.winpill.pills.get(&k.address).map(|p| p.info.clone())
}

/// Opens (or closes) the card of window `address` (None: the focused window).
pub fn toggle_card(app: &mut App, address: Option<String>) -> Result<String, String> {
    if !app.core.config.desktop.window_pill {
        return Err("window pills are off ([desktop] window_pill)".into());
    }
    if let Some(k) = app.ui.winpill.card.as_ref()
        && address.as_ref().is_none_or(|a| *a == k.address)
    {
        close_card(app);
        return Ok("window card closed".into());
    }
    close_card(app);
    let addr = address
        .or_else(|| crate::wmc::focused_address(app))
        .ok_or("no focused window")?;
    if crate::card::is_open(app) {
        crate::card::close(app);
    }
    app.ui.winpill.card =
        Some(Card { output: String::new(), address: addr.clone(), sel: 0, opened: Instant::now(), moving: false, hits: Vec::new() });
    app.ui.winpill.full = true;
    sync(app);
    let Some(p) = app.ui.winpill.pills.get(&addr) else {
        app.ui.winpill.card = None;
        return Err("that window has no pill (too small, covered or fullscreen on another monitor)".into());
    };
    let (out, name) = (p.output.clone(), p.info.name.clone());
    if let Some(k) = app.ui.winpill.card.as_mut() {
        k.output = out;
    }
    place_card(app);
    draw_pill(app, &Role::WinPill(addr));
    Ok(format!("window card of {name} open"))
}

pub fn close_card(app: &mut App) {
    let k = app.ui.winpill.card.take();
    for role in app.roles() {
        if matches!(role, Role::WinCard(_)) {
            app.unmap(&role);
        }
    }
    if let Some(k) = k {
        // The focused window's pill goes again once its time is over.
        app.ui.winpill.full = true;
        let role = Role::WinPill(k.address);
        if app.is_mapped(&role) {
            draw_pill(app, &role);
        }
        schedule(app, SOON);
    }
}

fn card_layout(c: &mut luneo_render::Canvas, t: &crate::theme::Theme, i: &Info, w: f32) -> f32 {
    let fv = panel::num(t, t.fs_small, false);
    let vw = w - 28.0 - 100.0;
    let mut h = 12.0 + 38.0 + 8.0;
    for (_, v, _) in &i.rows {
        let lines = (c.measure(v, fv) / vw).ceil().clamp(1.0, 2.0);
        h += 18.0 * lines + 2.0;
    }
    h + 10.0 + 42.0
}

fn place_card(app: &mut App) {
    let Some(k) = app.ui.winpill.card.as_ref() else { return };
    let out = k.output.clone();
    let Some(p) = app.ui.winpill.pills.get(&k.address) else {
        close_card(app);
        return;
    };
    let (info, pm, ph) = (p.info.clone(), p.margin, p.size.1);
    let t = app.theme;
    let scale = app.output_scale(Some(&out));
    let h = app.measure(scale, |_, c| card_layout(c, &t, &info, CARD_W));
    let spec = Spec {
        layer: Layer::Overlay,
        anchor: Anchor::TOP | Anchor::RIGHT,
        size: (CARD_W as u32, h.ceil() as u32),
        margin: [pm.0 + ph as i32 + 6, pm.1, 0, 0],
        keyboard: KeyboardInteractivity::OnDemand,
        input: true,
        namespace: "luneo-pill",
        output: Some(out.clone()),
        tiny: false,
    };
    let role = Role::WinCard(out);
    app.place(role.clone(), spec);
    if app.is_mapped(&role) {
        draw_card(app, &role);
    }
}

fn draw_card(app: &mut App, role: &Role) {
    let Role::WinCard(_) = role else { return };
    let Some(info) = card_info(app) else { return };
    let Some(k) = app.ui.winpill.card.as_ref() else { return };
    let (sel, moving) = (k.sel, k.moving);
    let t = app.theme;
    let key = info.glyph.is_none().then(|| app.images.icon(&info.icon_name));
    let list = acts(&info, crate::wmc::on(app));
    let mut hits: Vec<([f32; 4], Act)> = Vec::new();
    app.present(role, |_, c, w, h| {
        let r = t.radius.min(12.0);
        c.rrect(0.0, 0.0, w, h, r, t.surface);
        c.border(0.0, 0.0, w, h, r, t.border.max(1.0), t.line_strong);
        // Header.
        let (ix, iy, s) = (14.0, 12.0, 34.0);
        match info.glyph {
            Some(g) => {
                c.rrect(ix, iy, s, s, 8.0, t.surface_hi);
                let f = icon(18.0);
                let gw = c.measure(g, f);
                c.text(ix + (s - gw) / 2.0, iy + s / 2.0, g, f, t.accent);
            }
            None => panel::app_icon(c, &t, ix, iy, s, key, &info.name),
        }
        let tx = ix + s + 10.0;
        let tw = w - tx - 14.0;
        let fb = panel::num(&t, t.fs_body, true);
        let fs = panel::num(&t, t.fs_small, false);
        let name = panel::fit(c, &info.name, fb, tw);
        c.text(tx, iy + 9.0, &name, fb, t.text);
        let sub = [info.key.as_str(), info.state.as_str()].iter().filter(|s| !s.is_empty()).copied().collect::<Vec<_>>().join(" · ");
        let sub = panel::fit(c, &sub, fs, tw);
        c.text(tx, iy + 26.0, &sub, fs, t.muted);
        // Rows.
        let fl = panel::num(&t, t.fs_label, false);
        let mut y = iy + s + 12.0;
        let vx = 14.0 + 100.0;
        let vw = w - vx - 14.0;
        for (label, v, dim) in &info.rows {
            c.text(14.0, y + 8.0, &panel::label(&t, label), fl, t.faint);
            // Up to two lines, the rest cut.
            let mut text = v.clone();
            let mut ly = y + 8.0;
            for line in 0..2 {
                if text.is_empty() {
                    break;
                }
                let fits = panel::fit(c, &text, fs, vw);
                let piece = if line == 1 || fits == text {
                    fits.clone()
                } else {
                    // Break at the last space that fits.
                    let cut = fits.trim_end_matches('…');
                    match cut.rfind(' ').filter(|i| *i > 8) {
                        Some(i) => cut[..i].to_string(),
                        None => cut.to_string(),
                    }
                };
                let pw = c.text(vx, ly, &piece, fs, t.text);
                // What is left: none when it all fitted; else after the piece without the "…" `fit` added
                // (that is not part of the text, and counting it could cut inside a character).
                let rest = if fits == text { "" } else { text.get(piece.trim_end_matches('…').len()..).unwrap_or("") };
                text = rest.trim_start().to_string();
                if text.is_empty() && !dim.is_empty() && pw + 10.0 < vw {
                    let d = panel::fit(c, dim, fs, vw - pw);
                    c.text(vx + pw, ly, &d, fs, t.muted);
                }
                if !text.is_empty() {
                    ly += 18.0;
                }
            }
            y = ly + 10.0 + 2.0;
        }
        // Actions.
        let ay = h - 42.0;
        c.rect(0.0, ay, w, t.border.max(1.0), t.line);
        let n = list.len() as f32;
        let bw = w / n;
        for (i, a) in list.iter().enumerate() {
            let bx = i as f32 * bw;
            if i == sel {
                c.rect(bx, ay + 1.0, bw, 41.0, t.surface_hi);
            }
            if i > 0 {
                c.rect(bx, ay, t.border.max(1.0), 42.0, t.line);
            }
            let col = match a {
                Act::Close => t.warn,
                _ if i == sel => t.accent,
                _ => t.muted,
            };
            let on = match a {
                Act::Float => info.floating,
                Act::Full => info.fullscreen,
                Act::Pin => info.pinned,
                _ => false,
            };
            let label = if *a == Act::Move && moving { "to …" } else { a.label() };
            let lw = c.measure(label, fs);
            c.text(bx + (bw - lw) / 2.0, ay + 15.0, label, fs, if on { t.accent } else { col });
            let kf = panel::num(&t, (t.fs_label - 1.0).max(9.0), false);
            let kw = c.measure(a.key(), kf);
            c.text(bx + (bw - kw) / 2.0, ay + 30.0, a.key(), kf, t.faint);
            hits.push(([bx, ay, bw, 42.0], *a));
        }
        Hits::default()
    });
    if let Some(k) = app.ui.winpill.card.as_mut() {
        k.hits = hits;
    }
}

pub fn redraw(app: &mut App, role: &Role) {
    match role {
        Role::WinPill(_) => draw_pill(app, role),
        Role::WinCard(_) => draw_card(app, role),
        _ => {}
    }
}

fn run(app: &mut App, name: &str, params: Json) -> Result<String, String> {
    let call = luneo_proto::Call { name: name.into(), params };
    crate::actions::run(app, call, false, true, true).map(|r| r.effect).map_err(|e| e.message)
}

fn act(app: &mut App, a: Act) {
    let Some(k) = app.ui.winpill.card.as_ref() else { return };
    let (out, addr) = (k.output.clone(), k.address.clone());
    let Some(info) = card_info(app) else { return };
    let r = match a {
        Act::Float => run(app, "window.set", json!({ "address": addr, "floating": !info.floating })),
        Act::Full => run(app, "window.set", json!({ "address": addr, "fullscreen": if info.fullscreen { "off" } else { "fullscreen" } })),
        Act::Pin => pin(app, &addr, &info),
        Act::Hide => run(app, "window.minimize", json!({ "address": addr })),
        Act::Close => run(app, "window.close", json!({ "address": addr })),
        Act::Move => {
            if let Some(k) = app.ui.winpill.card.as_mut() {
                k.moving = !k.moving;
            }
            redraw(app, &Role::WinCard(out));
            return;
        }
        Act::Allow if crate::capture::control::guard_confirm(app) => Err("not allowed right after an agent's input".into()),
        Act::Allow | Act::Deny => match info.asks {
            Some(pid) => crate::agents::answer(app, pid, a == Act::Allow, false),
            None => Ok(String::new()),
        },
    };
    if let Err(e) = r {
        eprintln!("luneod: window card: {e}");
        app.ui.winpill.last_error = Some(e);
    }
    close_card(app);
    changed(app);
}

/// Pins a window (floating first: Hyprland pins floating windows only).
fn pin(app: &mut App, addr: &str, info: &Info) -> Result<String, String> {
    let h = app.core.hypr.as_ref().ok_or("no Hyprland")?;
    let w = format!("window = \"address:{addr}\"");
    let mut lua = String::new();
    if !info.floating && !info.pinned {
        lua.push_str(&format!("hl.dispatch(hl.dsp.window.float({{ action = \"enable\", {w} }}))\n"));
    }
    lua.push_str(&format!("hl.dispatch(hl.dsp.window.pin({{ action = \"toggle\", {w} }}))\n"));
    let r = h.request(&format!("eval {lua}"))?;
    if r.trim() == "ok" { Ok("pinned".into()) } else { Err(r.trim().to_string()) }
}

fn move_to(app: &mut App, slot: i64) {
    let Some(k) = app.ui.winpill.card.as_ref() else { return };
    let (out, addr) = (k.output.clone(), k.address.clone());
    let id = crate::wsmap::slot_id(app, &out, slot);
    // Hyprland keeps a pinned window on every workspace and refuses to move it.
    if let Some(info) = card_info(app).filter(|i| i.pinned)
        && let Err(e) = pin(app, &addr, &info)
    {
        eprintln!("luneod: window card: {e}");
    }
    if let Err(e) = run(app, "window.move", json!({ "address": addr, "workspace": id.to_string() })) {
        eprintln!("luneod: window card: {e}");
    }
    close_card(app);
    changed(app);
}

fn key(app: &mut App, k: &KeyIn) {
    let Some(card) = app.ui.winpill.card.as_ref() else { return };
    let Some(info) = card_info(app) else { return };
    let list = acts(&info, crate::wmc::on(app));
    let (sel, moving) = (card.sel, card.moving);
    let digit = k.text.as_deref().and_then(|s| s.chars().next()).and_then(|c| c.to_digit(10)).map(|d| if d == 0 { 10 } else { d as i64 });
    if let Some(d) = digit {
        // Workspace slots are Hyprland's; luneo-wm has none.
        if !crate::wmc::on(app) {
            move_to(app, d);
        }
        return;
    }
    let ch = k.text.as_deref().map(|s| s.to_lowercase()).unwrap_or_default();
    let by_key = if k.text.as_deref() == Some("A") {
        list.iter().copied().find(|a| *a == Act::Allow)
    } else {
        list.iter().copied().find(|a| *a != Act::Allow && a.key() == ch)
    };
    match k.sym {
        Keysym::Escape if moving => {
            if let Some(c) = app.ui.winpill.card.as_mut() {
                c.moving = false;
            }
            redraw(app, &Role::WinCard(info_out(app)));
        }
        Keysym::Escape => close_card(app),
        Keysym::Left | Keysym::ISO_Left_Tab => set_sel(app, (sel + list.len() - 1) % list.len()),
        Keysym::Right | Keysym::Tab => set_sel(app, (sel + 1) % list.len()),
        Keysym::Return | Keysym::KP_Enter | Keysym::space => act(app, list[sel.min(list.len() - 1)]),
        _ => {
            if let Some(a) = by_key {
                act(app, a);
            }
        }
    }
}

fn info_out(app: &App) -> String {
    app.ui.winpill.card.as_ref().map(|k| k.output.clone()).unwrap_or_default()
}

fn set_sel(app: &mut App, i: usize) {
    if let Some(k) = app.ui.winpill.card.as_mut() {
        k.sel = i;
    }
    let out = info_out(app);
    redraw(app, &Role::WinCard(out));
}

/// Pointer and keys for the pills and the card. True: handled.
pub fn input(app: &mut App, ev: &Input) -> bool {
    match ev {
        // luneo-wm: a click focuses the window (the card opens with Super+I).
        Input::Click(Role::WinPill(a), ..) if crate::wmc::on(app) => {
            if let Some(id) = a.strip_prefix("0x").and_then(|h| u32::from_str_radix(h, 16).ok()) {
                crate::wmc::focus_window(app, id);
            }
            true
        }
        Input::Click(Role::WinPill(a), ..) => {
            let a = a.clone();
            if let Err(e) = toggle_card(app, Some(a)) {
                eprintln!("luneod: {e}");
            }
            true
        }
        Input::Click(Role::WinCard(_), x, y) => {
            let hit = app.ui.winpill.card.as_ref().and_then(|k| {
                k.hits.iter().find(|(r, _)| *x >= r[0] && *x < r[0] + r[2] && *y >= r[1] && *y < r[1] + r[3]).map(|(_, a)| *a)
            });
            if let Some(a) = hit {
                act(app, a);
            }
            true
        }
        Input::Key(k) if card_open(app) && app.kb_role.as_ref().is_some_and(|r| matches!(r, Role::WinCard(_))) => {
            let k = k.clone();
            key(app, &k);
            true
        }
        // A click elsewhere takes the keyboard away: the card goes (not while it is just opening).
        Input::KeyboardLeave => {
            if app.ui.winpill.card.as_ref().is_some_and(|k| k.opened.elapsed() > Duration::from_millis(400)) {
                let _ = app.handle().insert_source(Timer::from_duration(Duration::from_millis(120)), |_, _, app: &mut App| {
                    if card_open(app) && !app.kb_role.as_ref().is_some_and(|r| matches!(r, Role::WinCard(_))) {
                        close_card(app);
                    }
                    TimeoutAction::Drop
                });
            }
            false
        }
        Input::Enter(Role::WinPill(_) | Role::WinCard(_))
        | Input::Leave(Role::WinPill(_) | Role::WinCard(_))
        | Input::Motion(Role::WinPill(_) | Role::WinCard(_), ..)
        | Input::Release(Role::WinPill(_) | Role::WinCard(_), ..)
        | Input::RightClick(Role::WinPill(_) | Role::WinCard(_), ..)
        | Input::Scroll(Role::WinPill(_) | Role::WinCard(_), _) => true,
        _ => false,
    }
}

pub fn state(app: &App) -> Json {
    let s = &app.ui.winpill;
    let pills: Json = s
        .pills
        .iter()
        .map(|(a, p)| {
            let i = &p.info;
            let line2: String = i.line2.iter().map(|(t, _)| t.as_str()).collect();
            (a.clone(), json!({ "output": p.output, "name": i.name, "key": i.key, "line2": line2, "state": i.state, "ctx": i.ctx, "tags": i.tags, "margin": [p.margin.0, p.margin.1], "size": [p.size.0, p.size.1], "focused": p.focused }))
        })
        .collect::<serde_json::Map<_, _>>()
        .into();
    json!({
        "enabled": app.core.config.desktop.window_pill,
        "border": app.core.config.focus.border,
        "rounding": s.rounding,
        "pills": pills,
        "focus": s.focus.as_ref().map(|(a, t)| json!({ "address": a, "ms": t.elapsed().as_millis() as u64 })),
        "fast": s.fast_until.is_some_and(|t| t > Instant::now()),
        "looks": s.count.0,
        "full_looks": s.count.1,
        "card": s.card.as_ref().map(|k| json!({ "output": k.output, "address": k.address, "sel": k.sel, "moving": k.moving })),
        "error": s.last_error,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles() {
        assert_eq!(clean_title("Actions · tangowerk/luneo - Google Chrome", "Google Chrome"), "Actions · tangowerk/luneo");
        assert_eq!(clean_title("Inbox — Mozilla Thunderbird", "Thunderbird"), "Inbox");
        assert_eq!(clean_title("plain title", "App"), "plain title");
        assert_eq!(pretty_class("google-chrome"), "Google Chrome");
        assert_eq!(pretty_class("org.gnome.Nautilus"), "Nautilus");
    }

    #[test]
    fn paths() {
        let home = std::env::var("HOME").unwrap_or_default();
        if !home.is_empty() {
            assert_eq!(tilde(&format!("{home}/projects/x")), "~/projects/x");
        }
        assert_eq!(tilde("/etc/pacman.conf"), "pacman.conf");
        assert_eq!(short_cmd("cargo build --manifest-path /opt/x/Cargo.toml"), "cargo build --manifest-path Cargo.toml");
    }

    fn client(id: u32, mon: i64, at: (i64, i64), size: (i64, i64)) -> Client {
        Client {
            address: format!("0x{id:x}"),
            class: "kitty".into(),
            title: String::new(),
            workspace: crate::wintypes::WsRef { id: 1, name: "a".into() },
            mapped: true,
            focus_history: 0,
            pid: 1,
            at,
            size,
            floating: false,
            pinned: false,
            hidden: false,
            fullscreen: 0,
            monitor: mon,
            stable_id: String::new(),
            output: String::new(),
            place: Default::default(),
            full: Default::default(),
        }
    }

    #[test]
    fn wm_pills_by_output() {
        let outs = vec!["A".to_string(), "B".to_string()];
        let mut v = vec![client(1, 0, (0, 0), (800, 600)), client(2, 1, (0, 0), (800, 600)), client(3, 0, (0, 0), (100, 50))];
        // Small windows get none; each window goes to its output.
        assert_eq!(wm_shown(&v, &outs), vec![(0, "A".to_string()), (1, "B".to_string())]);
        // Hidden (no camera / minimized) and unmapped: none.
        v[0].hidden = true;
        v[1].mapped = false;
        assert!(wm_shown(&v, &outs).is_empty());
        // A fullscreen window takes its output's pills away, not the other output's.
        v[0].hidden = false;
        v[1].mapped = true;
        v[1].full = crate::wintypes::Fullscreen::Maximized;
        assert_eq!(wm_shown(&v, &outs), vec![(0, "A".to_string())]);
    }

    #[test]
    fn wm_card_has_no_pin_or_move() {
        let i = Info::default();
        assert!(acts(&i, true).iter().all(|a| !matches!(a, Act::Pin | Act::Move)));
        assert!(acts(&i, false).contains(&Act::Pin));
    }

    #[test]
    fn wm_cover_ignores_workspace_and_stacks_floating_above() {
        let rect = (700.0, 10.0, 90.0, 38.0);
        let mut tiled = client(1, 0, (0, 0), (800, 600));
        let mut float = client(2, 0, (600, 0), (400, 300));
        float.floating = true;
        // Island id differs (workspace.id): luneo-wm doesn't care.
        float.workspace.id = 7;
        tiled.workspace.id = 1;
        let v = vec![tiled.clone(), float.clone()];
        assert!(covered(&v, 0, rect, true), "a floating window above covers the tiled one's pill");
        assert!(!covered(&v, 0, rect, false), "Hyprland: another workspace doesn't cover");
        assert!(!covered(&v, 1, rect, true), "never the other way round");
        // The focused of two equal windows is above.
        let mut a = client(3, 0, (0, 0), (800, 600));
        let b = client(4, 0, (0, 0), (800, 600));
        a.focus_history = 0;
        let mut b2 = b;
        b2.focus_history = 1;
        assert!(covered(&[b2.clone(), a.clone()], 0, rect, true));
        assert!(!covered(&[b2, a], 1, rect, true));
    }

    #[test]
    fn flight_moves_the_output_of_the_focused_window() {
        let outs = vec!["A".to_string(), "B".to_string()];
        let v = vec![client(1, 0, (0, 0), (800, 600)), client(2, 1, (0, 0), (800, 600))];
        assert_eq!(moving_output(&v, &outs, Some("0x2"), Some("A")).as_deref(), Some("B"));
        let mut v2 = v.clone();
        v2[1].hidden = true;
        assert_eq!(moving_output(&v2, &outs, Some("0x2"), Some("A")).as_deref(), Some("A"), "off screen: the active output");
        assert_eq!(moving_output(&v, &outs, None, None), None);
    }
}
