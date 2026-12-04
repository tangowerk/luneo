//! Info panel, toasts, marker and hot corners: when they show, where, and what input does.
//!
//! Panel modes: **keyboard** (Super tap, hotkey, marker click: exclusive keyboard, a catcher
//! surface closes it on a click outside) and **pointer** (hot corner: closes once the pointer
//! has left panel and corner). Load and clock tick only while the panel is visible.

use std::time::{Duration, Instant};

use calloop::RegistrationToken;
use calloop::timer::{TimeoutAction, Timer};
use serde::Serialize;
use serde_json::json;
use smithay_client_toolkit::seat::keyboard::Keysym;
use smithay_client_toolkit::shell::wlr_layer::{Anchor, KeyboardInteractivity, Layer};

use crate::app::{App, Input, KeyIn, Role, Spec};
use crate::items::{Kind, Target, Urgency};
use crate::osd::{self, Phase};
use crate::panel::{self, Hit, Hits, RowUi, StripView, WsView};
use crate::status::{self, Load};
use crate::{actions, hypr, ipc, palette};

/// Pointer mode: grace time after leaving panel and corner before it closes.
const LEAVE_GRACE: Duration = Duration::from_millis(400);
/// Load meter refresh while visible.
const LOAD_TICK: Duration = Duration::from_secs(1);
/// After hovering a toast, it stays at least this long.
const TOAST_AFTER_HOVER: Duration = Duration::from_secs(2);
/// After closing the panel, the bind's keys wait this long (keyboard focus must be back).
const BIND_DELAY: Duration = Duration::from_millis(120);
/// Hot corner size (logical px).
const CORNER: u32 = 2;


#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Keyboard,
    Pointer,
}

/// Entry of a notification's menu (Tab in keyboard mode).
#[derive(Clone, Debug)]
enum MenuEntry {
    Open,
    Action(String),
    Reply,
    Mute(String),
    Dismiss,
}

struct Menu {
    id: String,
    entries: Vec<(String, MenuEntry)>,
    sel: usize,
}

struct Toast {
    id: String,
    /// None: stays (urgent).
    until: Option<Instant>,
}

#[derive(Default)]
pub struct Ui {
    pub open: Option<Mode>,
    pub panel_output: Option<String>,
    phase: Phase,
    anim: Option<RegistrationToken>,
    pub load: Load,
    load_timer: Option<RegistrationToken>,
    clock_timer: Option<RegistrationToken>,
    clock: String,
    sel: Option<usize>,
    leave_timer: Option<RegistrationToken>,
    toasts: Vec<Toast>,
    toast_timer: Option<RegistrationToken>,
    toast_phase: Phase,
    toast_anim: Option<RegistrationToken>,
    toast_hover: bool,
    marker_drawn: Option<(bool, bool, usize, bool, bool)>,
    /// Hot corners stay quiet until then (the pointer may still sit in a corner after closing).
    corner_quiet_until: Option<Instant>,
    pub pal: palette::State,
    menu: Option<Menu>,
    /// Inline reply being typed: (item id, text).
    reply: Option<(String, String)>,
    /// Minimized windows (M10).
    pub min: crate::minimize::State,
    /// Side column: focus, selection, lookup (M10).
    pub side: crate::side::State,
}

fn row_ui(app: &App) -> RowUi {
    RowUi {
        menu: app.ui.menu.as_ref().map(|m| (m.id.clone(), m.entries.iter().map(|e| e.0.clone()).collect(), m.sel)),
        reply: app.ui.reply.clone(),
        media: crate::media::view(app),
    }
}

// ---------------------------------------------------------------------------------------------
// Views and specs

fn strip_view(app: &App) -> StripView<'_> {
    let mut groups = Vec::new();
    if let Some(h) = &app.core.hypr {
        let m = &h.model;
        let mut mons: Vec<&hypr::Monitor> = m.monitors.iter().collect();
        mons.sort_by_key(|mo| (mo.x, mo.y));
        for mo in mons {
            let focused_mon = m.focused_monitor.as_deref() == Some(mo.name.as_str());
            let mut ws: Vec<WsView> = m
                .workspaces
                .iter()
                .filter(|w| w.monitor == mo.name && w.id > 0)
                .filter(|w| w.windows > 0 || w.id == mo.active_workspace.id)
                .map(|w| {
                    let active = w.id == mo.active_workspace.id;
                    WsView {
                        id: w.id,
                        label: if w.name == w.id.to_string() { String::new() } else { w.name.clone() },
                        windows: w.windows,
                        active,
                        focused: active && focused_mon,
                    }
                })
                .collect();
            if mo.active_workspace.id > 0 && !ws.iter().any(|w| w.active) {
                // A new, empty workspace may not be in j/workspaces yet.
                ws.push(WsView { id: mo.active_workspace.id, label: String::new(), windows: 0, active: true, focused: focused_mon });
            }
            ws.sort_by_key(|w| w.id);
            if !ws.is_empty() {
                groups.push(ws);
            }
        }
    }
    StripView { groups, clock: &app.ui.clock, load: &app.ui.load, sys: app.core.sysbus.as_ref().map(|s| &s.state) }
}

fn strip_spec(app: &App, mode: Mode, output: Option<String>) -> Spec {
    Spec {
        layer: Layer::Overlay,
        anchor: Anchor::TOP | Anchor::LEFT | Anchor::RIGHT,
        size: (0, panel::strip_surface_h(&app.theme)),
        margin: [0; 4],
        keyboard: if mode == Mode::Keyboard && !palette::is_open(app) {
            KeyboardInteractivity::Exclusive
        } else {
            KeyboardInteractivity::None
        },
        input: true,
        namespace: "luneo-panel",
        output,
        tiny: false,
    }
}

fn column_max_h(app: &App, output: Option<&str>) -> f32 {
    let out_h = app.output_size(output).map_or(1080.0, |s| s.1);
    panel::column_max_h(&app.theme, out_h)
}

fn column_spec(app: &mut App, output: Option<String>) -> Spec {
    let t = app.theme;
    let (x, y) = panel::column_box(&t);
    let max_h = column_max_h(app, output.as_deref());
    let sel = if app.ui.side.focus { None } else { app.ui.sel };
    let ru = row_ui(app);
    let scale = app.output_scale(output.as_deref());
    let h = app.measure(scale, |app, c| {
        let items = app.core.items.sorted();
        panel::paint_column(c, &t, &items, sel, x, y, max_h, 1.0, &ru).0
    });
    let (_, _, below) = panel::shadow_room(&t);
    Spec {
        layer: Layer::Overlay,
        anchor: Anchor::TOP | Anchor::RIGHT,
        size: (panel::column_surface_w(&t), (y + h + below.max(t.motion.enter_y)).ceil() as u32),
        margin: [panel::column_top(&t) as i32, 0, 0, 0],
        keyboard: KeyboardInteractivity::None,
        input: true,
        namespace: "luneo-panel",
        output,
        tiny: false,
    }
}

fn side_view(app: &App) -> crate::side::View<'_> {
    let icons = app
        .ui
        .min
        .list
        .iter()
        .map(|m| {
            let icon = app.ui.pal.apps.for_class(&m.class).map(|a| a.icon.clone()).filter(|i| !i.is_empty());
            Some(app.images.icon(icon.as_deref().unwrap_or(&m.class.to_lowercase())))
        })
        .collect();
    crate::side::View { min: &app.ui.min.list, icons, st: &app.ui.side, keyboard: app.ui.open == Some(Mode::Keyboard) }
}

fn side_spec(app: &mut App, output: Option<String>) -> Spec {
    let t = app.theme;
    let (x, y) = panel::column_box(&t);
    let max_h = column_max_h(app, output.as_deref());
    let scale = app.output_scale(output.as_deref());
    let h = app.measure(scale, |app, c| crate::side::paint(c, &t, &side_view(app), x, y, max_h, 1.0).0);
    let (_, _, below) = panel::shadow_room(&t);
    let (w, right) = panel::side_surface(&t);
    Spec {
        layer: Layer::Overlay,
        anchor: Anchor::TOP | Anchor::RIGHT,
        size: (w, (y + h + below.max(t.motion.enter_y)).ceil() as u32),
        margin: [panel::column_top(&t) as i32, right, 0, 0],
        keyboard: KeyboardInteractivity::None,
        input: true,
        namespace: "luneo-panel",
        output,
        tiny: false,
    }
}

fn catcher_spec(output: Option<String>) -> Spec {
    Spec {
        layer: Layer::Top,
        anchor: Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT,
        size: (0, 0),
        margin: [0; 4],
        keyboard: KeyboardInteractivity::None,
        input: true,
        namespace: "luneo-catcher",
        output,
        tiny: true,
    }
}

// ---------------------------------------------------------------------------------------------
// Drawing

/// Repaint after configure / scale change.
pub fn redraw(app: &mut App, role: &Role) {
    match role {
        Role::Strip | Role::Column | Role::Side => panel_frame(app),
        Role::Toast => toast_frame(app),
        Role::Marker => draw_marker(app),
        Role::Catcher | Role::Corner(..) => {
            app.present(role, |_, _, _, _| Hits::default());
        }
        Role::Palette => {
            let vis = panel_vis(app);
            palette::draw(app, vis);
        }
        Role::Osd
        | Role::Background(_)
        | Role::Capture(_)
        | Role::CapturePill
        | Role::AgentPill(_)
        | Role::AgentRing
        | Role::RecPill(_)
        | Role::CamBubble(_)
        | Role::Preview(_) => {}
    }
}

/// Visibility of the panel's enter/leave motion now (palette draws along with it).
pub fn panel_vis(app: &App) -> f32 {
    match app.ui.phase {
        Phase::Hidden | Phase::Pending => 0.0,
        p => osd::progress(&app.theme, p, Instant::now()),
    }
}

/// Re-places the strip after the palette took or gave back the keyboard.
pub fn replace_strip(app: &mut App) {
    if let Some(mode) = app.ui.open {
        let out = app.ui.panel_output.clone();
        let s = strip_spec(app, mode, out);
        app.place(Role::Strip, s);
    }
}

pub fn close_panel_now(app: &mut App) {
    close_now(app);
}

fn draw_strip(app: &mut App, vis: f32) -> bool {
    let t = app.theme;
    app.present(&Role::Strip, |app, c, w, _| panel::paint_strip(c, &t, &strip_view(app), w, vis))
}

fn draw_column(app: &mut App, vis: f32) -> bool {
    let t = app.theme;
    let (x, y) = panel::column_box(&t);
    let out = app.ui.panel_output.clone();
    let max_h = column_max_h(app, out.as_deref());
    let sel = if app.ui.side.focus { None } else { app.ui.sel };
    let ru = row_ui(app);
    app.present(&Role::Column, |app, c, _, _| {
        let items = app.core.items.sorted();
        panel::paint_column(c, &t, &items, sel, x, y, max_h, vis, &ru).1
    })
}

fn draw_side(app: &mut App, vis: f32) -> bool {
    let t = app.theme;
    let (x, y) = panel::column_box(&t);
    let out = app.ui.panel_output.clone();
    let max_h = column_max_h(app, out.as_deref());
    let mut fits = None;
    let drawn = app.present(&Role::Side, |app, c, _, _| {
        let (_, hits, n) = crate::side::paint(c, &t, &side_view(app), x, y, max_h, vis);
        fits = Some(n);
        hits
    });
    if let Some(n) = fits {
        app.ui.side.fits = n;
    }
    drawn
}

/// One animation frame of the panel (all parts), or its final frame.
fn panel_frame(app: &mut App) {
    let now = Instant::now();
    let t = app.theme;
    let phase = match app.ui.phase {
        Phase::Hidden => return,
        Phase::Pending => Phase::Entering(now - osd::frame_interval(&t)),
        p => p,
    };
    let vis = osd::progress(&t, phase, now);
    let a = draw_strip(app, vis);
    let b = draw_column(app, vis);
    let s = draw_side(app, vis);
    palette::draw(app, vis);
    if !a && !b && !s {
        return;
    }
    app.ui.phase = phase;
    if osd::settled(&t, phase, now) {
        if let Some(tk) = app.ui.anim.take() {
            app.handle().remove(tk);
        }
        match phase {
            Phase::Entering(_) => app.ui.phase = Phase::Shown,
            Phase::Leaving(_) => {
                app.ui.phase = Phase::Hidden;
                app.unmap(&Role::Strip);
                app.unmap(&Role::Column);
                app.unmap(&Role::Side);
            }
            _ => {}
        }
    } else if app.ui.anim.is_none() {
        app.ui.anim = app
            .handle()
            .insert_source(Timer::from_duration(osd::frame_interval(&t)), |_, _, app: &mut App| {
                app.ui.anim = None;
                panel_frame(app);
                TimeoutAction::Drop
            })
            .ok();
    }
}

/// Content changed: settled panels repaint now, animating ones on their next frame.
fn refresh_strip(app: &mut App) {
    if matches!(app.ui.phase, Phase::Shown) {
        draw_strip(app, 1.0);
    }
}

fn refresh_column(app: &mut App) {
    if app.ui.open.is_none() {
        return;
    }
    let out = app.ui.panel_output.clone();
    let spec = column_spec(app, out);
    // Same size: repaint here; a new size commits and its configure repaints.
    let same = app.is_mapped(&Role::Column) && app.surface_spec(&Role::Column) == Some(&spec);
    app.place(Role::Column, spec);
    if same && matches!(app.ui.phase, Phase::Shown) {
        draw_column(app, 1.0);
    }
}

fn refresh_side(app: &mut App) {
    if app.ui.open.is_none() {
        return;
    }
    let out = app.ui.panel_output.clone();
    let spec = side_spec(app, out);
    let same = app.is_mapped(&Role::Side) && app.surface_spec(&Role::Side) == Some(&spec);
    app.place(Role::Side, spec);
    if same && matches!(app.ui.phase, Phase::Shown) {
        draw_side(app, 1.0);
    }
}

/// Minimized windows changed (minimize, restore, snapshot arrived).
pub fn side_changed(app: &mut App) {
    clamp_side(app);
    refresh_side(app);
}

/// Lookup data from Hyprland's binds (read at every panel open: binds change with reloads).
fn load_lookup(app: &mut App) {
    let Some(h) = app.core.hypr.as_ref().filter(|h| h.connected) else { return };
    match h.request("j/binds") {
        Ok(j) => app.ui.side.groups = crate::lookup::from_binds(&j, &[]),
        Err(e) => eprintln!("luneod: lookup: {e}"),
    }
}

// ---------------------------------------------------------------------------------------------
// Panel open / close

pub fn open_panel(app: &mut App, mode: Mode, output: Option<String>) {
    let output = output.or_else(|| app.output.clone());
    if app.ui.open.is_some() {
        if app.ui.open == Some(mode) && app.ui.panel_output == output {
            return;
        }
        close_now(app);
    }
    app.ui.open = Some(mode);
    app.ui.panel_output = output.clone();
    app.ui.sel = (mode == Mode::Keyboard && !app.core.items.is_empty()).then_some(0);
    crate::minimize::refresh(app);
    load_lookup(app);
    app.ui.side.query.clear();
    app.ui.side.scroll = 0;
    app.ui.side.sel = 0;
    app.ui.side.focus = mode == Mode::Keyboard && app.core.items.is_empty();
    if let Some(t) = app.ui.leave_timer.take() {
        app.handle().remove(t);
    }

    // Toasts and marker give way to the panel.
    app.ui.toasts.clear();
    sync_toasts(app);
    sync_marker(app);

    app.ui.load.reset();
    app.ui.load.sample();
    start_ticks(app);
    if let Some(s) = &mut app.core.sysbus {
        s.refresh_wifi();
    }

    let leaving_here = app.is_mapped(&Role::Strip) && app.surface_output(&Role::Strip) == output.as_deref();
    let strip = strip_spec(app, mode, output.clone());
    app.place(Role::Strip, strip);
    let col = column_spec(app, output.clone());
    app.place(Role::Column, col);
    let side = side_spec(app, output.clone());
    app.place(Role::Side, side);
    if mode == Mode::Keyboard {
        app.place(Role::Catcher, catcher_spec(output));
    }
    if let Some(t) = app.ui.anim.take() {
        app.handle().remove(t);
    }
    if leaving_here {
        app.ui.phase = Phase::Entering(app.anim_start());
        panel_frame(app);
    } else {
        app.ui.phase = Phase::Pending;
    }
    ipc::broadcast(app, "panel", json!({ "open": true, "mode": mode, "output": app.ui.panel_output }));
}

fn stop_ticks(app: &mut App) {
    for t in [app.ui.load_timer.take(), app.ui.clock_timer.take(), app.ui.leave_timer.take()].into_iter().flatten() {
        app.handle().remove(t);
    }
}

fn start_ticks(app: &mut App) {
    stop_ticks(app);
    let (clock, sec) = status::clock();
    app.ui.clock = clock;
    app.ui.load_timer = app
        .handle()
        .insert_source(Timer::from_duration(LOAD_TICK), |_, _, app: &mut App| {
            app.ui.load.sample();
            refresh_strip(app);
            TimeoutAction::ToDuration(LOAD_TICK)
        })
        .ok();
    let first = Duration::from_secs((60 - sec.min(59)) as u64) + Duration::from_millis(50);
    app.ui.clock_timer = app
        .handle()
        .insert_source(Timer::from_duration(first), |_, _, app: &mut App| {
            let (clock, sec) = status::clock();
            app.ui.clock = clock;
            refresh_strip(app);
            TimeoutAction::ToDuration(Duration::from_secs((60 - sec.min(59)) as u64) + Duration::from_millis(50))
        })
        .ok();
}

/// Closes with the leave animation.
pub fn close_panel(app: &mut App) {
    if app.ui.open.is_none() {
        return;
    }
    palette::hide(app);
    app.ui.open = None;
    app.ui.menu = None;
    app.ui.reply = None;
    stop_ticks(app);
    app.unmap(&Role::Catcher);
    app.core.items.mark_read();
    app.ui.corner_quiet_until = Some(Instant::now() + Duration::from_millis(app.theme.motion.ms as u64) + LEAVE_GRACE);
    if matches!(app.ui.phase, Phase::Pending | Phase::Hidden) || !app.is_mapped(&Role::Strip) {
        app.ui.phase = Phase::Hidden;
        app.unmap(&Role::Strip);
        app.unmap(&Role::Column);
        app.unmap(&Role::Side);
    } else {
        app.ui.phase = Phase::Leaving(app.anim_start());
        panel_frame(app);
    }
    sync_marker(app);
    ipc::broadcast(app, "panel", json!({ "open": false }));
}

/// Closes without animation (before reopening elsewhere).
fn close_now(app: &mut App) {
    palette::hide(app);
    app.ui.open = None;
    app.ui.menu = None;
    app.ui.reply = None;
    stop_ticks(app);
    if let Some(t) = app.ui.anim.take() {
        app.handle().remove(t);
    }
    app.ui.phase = Phase::Hidden;
    for r in [Role::Catcher, Role::Strip, Role::Column, Role::Side] {
        app.unmap(&r);
    }
}

pub fn toggle_panel(app: &mut App, mode: Mode, output: Option<String>) {
    if app.ui.open.is_some() { close_panel(app) } else { open_panel(app, mode, output) }
}

// ---------------------------------------------------------------------------------------------
// Items, toasts, marker

/// Items changed; `new` is an item to toast (new or escalated).
pub fn items_changed(app: &mut App, new: Option<&str>) {
    crate::notify::sync(app);
    app.gc_raw_images();
    let items = &app.core.items;
    if app.ui.menu.as_ref().is_some_and(|m| items.get(&m.id).is_none()) {
        app.ui.menu = None;
    }
    if app.ui.reply.as_ref().is_some_and(|r| items.get(&r.0).is_none()) {
        app.ui.reply = None;
    }
    app.ui.toasts.retain(|t| items.get(&t.id).is_some());
    if let Some(id) = new
        && app.ui.open.is_none()
        && let Some(it) = app.core.items.get(id)
    {
        let urgent = it.urgency == Urgency::Urgent;
        let ms = app.core.config.panel.toast_ms as u64;
        app.ui.toasts.retain(|t| t.id != id);
        let until = (!urgent).then(|| Instant::now() + Duration::from_millis(ms));
        app.ui.toasts.insert(0, Toast { id: id.to_string(), until });
        app.ui.toasts.truncate(app.core.config.panel.toast_max.max(1) as usize);
    }
    let n = app.core.items.len();
    if let Some(s) = app.ui.sel {
        app.ui.sel = (n > 0).then(|| s.min(n - 1));
    }
    refresh_column(app);
    sync_toasts(app);
    sync_marker(app);
    let list = json!(app.core.items.all());
    ipc::broadcast(app, "items", list);
}

fn toast_spec(app: &mut App, output: Option<String>) -> Spec {
    let t = app.theme;
    let (x, y) = panel::toast_box(&t);
    let ids: Vec<String> = app.ui.toasts.iter().map(|t| t.id.clone()).collect();
    let scale = app.output_scale(output.as_deref());
    let h = app.measure(scale, |app, c| {
        let items: Vec<_> = ids.iter().filter_map(|id| app.core.items.get(id)).collect();
        panel::paint_toasts(c, &t, &items, x, y, 1.0).0
    });
    let (_, _, below) = panel::shadow_room(&t);
    Spec {
        layer: Layer::Overlay,
        anchor: Anchor::TOP | Anchor::RIGHT,
        size: (panel::column_surface_w(&t), (y + h + below.max(t.motion.enter_y)).ceil() as u32),
        margin: [panel::toast_top(&t) as i32, 0, 0, 0],
        keyboard: KeyboardInteractivity::None,
        input: true,
        namespace: "luneo-toast",
        output,
        tiny: false,
    }
}

fn sync_toasts(app: &mut App) {
    if let Some(t) = app.ui.toast_timer.take() {
        app.handle().remove(t);
    }
    if app.ui.toasts.is_empty() {
        let visible = !matches!(app.ui.toast_phase, Phase::Hidden | Phase::Leaving(_));
        if visible {
            if app.is_mapped(&Role::Toast) && app.ui.open.is_none() {
                app.ui.toast_phase = Phase::Leaving(app.anim_start());
                toast_frame(app);
            } else {
                app.ui.toast_phase = Phase::Hidden;
                app.unmap(&Role::Toast);
            }
        }
        return;
    }
    // Stay on the output the toast is on while visible; new stacks go to the focused one.
    let shown = matches!(app.ui.toast_phase, Phase::Shown | Phase::Entering(_));
    let output = if shown && app.has_surface(&Role::Toast) {
        app.surface_output(&Role::Toast).map(String::from).or(app.output.clone())
    } else {
        app.output.clone()
    };
    let spec = toast_spec(app, output);
    let mapped_same = app.is_mapped(&Role::Toast) && app.surface_output(&Role::Toast) == spec.output.as_deref();
    app.place(Role::Toast, spec);
    match app.ui.toast_phase {
        Phase::Hidden | Phase::Pending if !mapped_same => app.ui.toast_phase = Phase::Pending,
        Phase::Leaving(_) | Phase::Hidden | Phase::Pending => {
            app.ui.toast_phase = Phase::Entering(app.anim_start());
            toast_frame(app);
        }
        _ => toast_frame(app),
    }
    schedule_toast_expiry(app);
}

fn toast_frame(app: &mut App) {
    let now = Instant::now();
    let t = app.theme;
    let phase = match app.ui.toast_phase {
        Phase::Hidden => return,
        Phase::Pending => Phase::Entering(now - osd::frame_interval(&t)),
        p => p,
    };
    let vis = osd::progress(&t, phase, now);
    let (x, y) = panel::toast_box(&t);
    let ids: Vec<String> = app.ui.toasts.iter().map(|t| t.id.clone()).collect();
    let drawn = app.present(&Role::Toast, |app, c, _, _| {
        let items: Vec<_> = ids.iter().filter_map(|id| app.core.items.get(id)).collect();
        panel::paint_toasts(c, &t, &items, x, y, vis).1
    });
    if !drawn {
        return;
    }
    app.ui.toast_phase = phase;
    if osd::settled(&t, phase, now) {
        if let Some(tk) = app.ui.toast_anim.take() {
            app.handle().remove(tk);
        }
        match phase {
            Phase::Entering(_) => app.ui.toast_phase = Phase::Shown,
            Phase::Leaving(_) => {
                app.ui.toast_phase = Phase::Hidden;
                app.unmap(&Role::Toast);
            }
            _ => {}
        }
    } else if app.ui.toast_anim.is_none() {
        app.ui.toast_anim = app
            .handle()
            .insert_source(Timer::from_duration(osd::frame_interval(&t)), |_, _, app: &mut App| {
                app.ui.toast_anim = None;
                toast_frame(app);
                TimeoutAction::Drop
            })
            .ok();
    }
}

fn schedule_toast_expiry(app: &mut App) {
    if let Some(t) = app.ui.toast_timer.take() {
        app.handle().remove(t);
    }
    if app.ui.toast_hover {
        return;
    }
    let Some(next) = app.ui.toasts.iter().filter_map(|t| t.until).min() else { return };
    let wait = next.saturating_duration_since(Instant::now());
    app.ui.toast_timer = app
        .handle()
        .insert_source(Timer::from_duration(wait), |_, _, app: &mut App| {
            app.ui.toast_timer = None;
            let now = Instant::now();
            app.ui.toasts.retain(|t| t.until.is_none_or(|u| u > now));
            sync_toasts(app);
            TimeoutAction::Drop
        })
        .ok();
}

fn remove_toast(app: &mut App, id: &str) {
    app.ui.toasts.retain(|t| t.id != id);
    sync_toasts(app);
}

/// Re-evaluates the marker (e.g. a recording started or ended).
pub fn refresh_marker(app: &mut App) {
    sync_marker(app);
}

fn sync_marker(app: &mut App) {
    let (any, urgent, count) = app.core.items.pending();
    let dnd = app.core.notify.is_some() && app.core.config.notify.dnd;
    let rec = crate::capture::video::running(app);
    if !(any || dnd || rec) || app.ui.open.is_some() {
        if app.has_surface(&Role::Marker) {
            app.unmap(&Role::Marker);
        }
        app.ui.marker_drawn = None;
        return;
    }
    let normal = app
        .core
        .items
        .all()
        .iter()
        .any(|i| (i.kind == Kind::Needs || !i.read) && i.urgency != Urgency::Urgent);
    let content = (normal, urgent, count, dnd, rec);
    let t = app.theme;
    let output = app.output.clone();
    let scale = app.output_scale(output.as_deref());
    let dots = normal as usize + urgent as usize + rec as usize;
    let (w, h) = app.measure(scale, |_, c| panel::marker_size(c, &t, dots, count, dnd));
    let m = panel::marker_margin(&t);
    let spec = Spec {
        layer: Layer::Overlay,
        anchor: Anchor::TOP | Anchor::RIGHT,
        size: (w as u32, h as u32),
        margin: [m, m, 0, 0],
        keyboard: KeyboardInteractivity::None,
        input: true,
        namespace: "luneo-marker",
        output,
        tiny: false,
    };
    let same = app.is_mapped(&Role::Marker) && app.surface_spec(&Role::Marker) == Some(&spec);
    app.place(Role::Marker, spec);
    if same && app.ui.marker_drawn != Some(content) {
        draw_marker(app);
    }
}

fn draw_marker(app: &mut App) {
    let (_, urgent, count) = app.core.items.pending();
    let normal = app
        .core
        .items
        .all()
        .iter()
        .any(|i| (i.kind == Kind::Needs || !i.read) && i.urgency != Urgency::Urgent);
    let dnd = app.core.notify.is_some() && app.core.config.notify.dnd;
    let rec = crate::capture::video::running(app);
    let t = app.theme;
    if app.present(&Role::Marker, |_, c, w, h| panel::paint_marker(c, &t, normal, urgent, count, dnd, rec, w, h)) {
        app.ui.marker_drawn = Some((normal, urgent, count, dnd, rec));
    }
}

// ---------------------------------------------------------------------------------------------
// Hot corners

/// Whether a top corner of `m` is a real screen corner (no monitor above or beside it):
/// corners on an edge shared with another monitor would fire when crossing over.
fn corner_free(m: &hypr::Monitor, right: bool, all: &[hypr::Monitor]) -> bool {
    let lw = |m: &hypr::Monitor| (m.width as f64 / m.scale.max(0.1)).round() as i64;
    let lh = |m: &hypr::Monitor| (m.height as f64 / m.scale.max(0.1)).round() as i64;
    let x = if right { m.x + lw(m) - 1 } else { m.x };
    let probes = [(x, m.y - 1), (if right { x + 1 } else { x - 1 }, m.y)];
    !all.iter().filter(|o| o.name != m.name).any(|o| {
        probes.iter().any(|&(px, py)| px >= o.x && px < o.x + lw(o) && py >= o.y && py < o.y + lh(o))
    })
}

/// Creates/removes hot-corner surfaces to match monitors and config.
pub fn sync_corners(app: &mut App) {
    let mut want = Vec::new();
    if app.core.config.panel.hot_corners
        && let Some(h) = &app.core.hypr
    {
        for m in h.model.monitors.iter().filter(|m| !crate::capture::testmon::is_test(&m.name)) {
            for right in [false, true] {
                if corner_free(m, right, &h.model.monitors) {
                    want.push(Role::Corner(m.name.clone(), right));
                }
            }
        }
    }
    for r in app.roles() {
        if matches!(r, Role::Corner(..)) && !want.contains(&r) {
            app.destroy(&r);
        }
    }
    for r in want {
        if app.has_surface(&r) {
            continue;
        }
        let Role::Corner(name, right) = &r else { continue };
        let spec = Spec {
            layer: Layer::Overlay,
            anchor: Anchor::TOP | if *right { Anchor::RIGHT } else { Anchor::LEFT },
            size: (CORNER, CORNER),
            margin: [0; 4],
            keyboard: KeyboardInteractivity::None,
            input: true,
            namespace: "luneo-corner",
            output: Some(name.clone()),
            tiny: true,
        };
        app.place(r, spec);
    }
}

// ---------------------------------------------------------------------------------------------
// Hooks

/// The active media player or its track changed: the panel's media row follows.
pub fn media_changed(app: &mut App) {
    refresh_column(app);
}

pub fn status_changed(app: &mut App) {
    refresh_strip(app);
}

/// Hyprland model changed (`structural`: monitors/workspaces re-queried).
pub fn hypr_changed(app: &mut App, structural: bool) {
    if structural {
        sync_corners(app);
    }
    refresh_strip(app);
    sync_marker(app);
    // A minimized window closed or was moved out while the panel shows them.
    if app.ui.open.is_some() && crate::minimize::refresh(app) {
        side_changed(app);
    }
}

pub fn theme_changed(app: &mut App) {
    if let Some(mode) = app.ui.open {
        let out = app.ui.panel_output.clone();
        let s = strip_spec(app, mode, out.clone());
        app.place(Role::Strip, s);
        let c = column_spec(app, out);
        app.place(Role::Column, c);
        panel_frame(app);
    }
    if !app.ui.toasts.is_empty() {
        sync_toasts(app);
    }
    app.ui.marker_drawn = None;
    sync_marker(app);
    if app.is_mapped(&Role::Marker) {
        draw_marker(app);
    }
    palette::theme_changed(app);
    crate::background::sync(app);
}

/// The compositor closed one of our surfaces.
pub fn closed(app: &mut App, role: &Role) {
    match role {
        Role::Strip | Role::Column | Role::Side | Role::Palette if app.ui.open.is_some() => close_now(app),
        Role::Toast => {
            app.ui.toasts.clear();
            app.ui.toast_phase = Phase::Hidden;
        }
        Role::Marker => app.ui.marker_drawn = None,
        Role::Preview(n) => crate::capture::preview::closed(app, n),
        _ => {}
    }
}

// ---------------------------------------------------------------------------------------------
// Input and activation

/// Runs an item's target. Returns whether something happened.
pub fn activate(app: &mut App, id: &str) -> Result<bool, String> {
    if app.core.items.get(id).is_some_and(|i| i.notif.is_some()) {
        crate::notify::invoke(app, id, "default")?;
        return Ok(true);
    }
    let Some(target) = app.core.items.get(id).and_then(|i| i.target.clone()) else { return Ok(false) };
    match target {
        Target::Window(addr) => {
            let h = app.core.hypr.as_ref().ok_or("no Hyprland connection")?;
            let hex = addr.strip_prefix("0x").unwrap_or(&addr);
            if hex.is_empty() || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
                return Err(format!("invalid window address {addr:?}"));
            }
            h.dispatch(&format!("hl.dsp.focus({{ window = \"address:0x{hex}\" }})"))?;
        }
        Target::Workspace(ws) => {
            let c = luneo_proto::Call { name: "workspace.focus".into(), params: json!({ "id": ws }) };
            actions::run(app, c, false, false, true).map_err(|e| e.message)?;
        }
        Target::Command(cmd) => exec(app, &cmd)?,
    }
    Ok(true)
}

/// Starts a command: through Hyprland (session environment, own scope) or a shell.
pub fn exec(app: &App, cmd: &str) -> Result<(), String> {
    if let Some(h) = &app.core.hypr
        && h.connected
    {
        return h.dispatch(&format!("hl.dsp.exec_cmd({})", hypr::lua_str(cmd)));
    }
    // `&` detaches; the shell exits at once and is reaped here.
    std::process::Command::new("sh")
        .arg("-c")
        .arg(format!("{cmd} &"))
        .stdin(std::process::Stdio::null())
        .status()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

fn activate_and_close(app: &mut App, id: &str) {
    match activate(app, id) {
        Ok(true) => {
            if app.core.items.get(id).is_some_and(|i| i.kind == Kind::Notice && i.notif.is_none()) {
                app.core.items.remove(id);
                items_changed(app, None);
            }
            close_panel(app);
        }
        Ok(false) => {}
        Err(e) => eprintln!("luneod: item {id}: {e}"),
    }
}

fn dismiss(app: &mut App, id: &str) {
    if app.core.items.get(id).is_some_and(|i| i.dismissable) {
        app.core.items.remove(id);
        items_changed(app, None);
    }
}

fn hit(app: &mut App, h: Hit) {
    match h {
        Hit::Workspace(id) => {
            let c = luneo_proto::Call { name: "workspace.focus".into(), params: json!({ "id": id }) };
            if let Err(e) = actions::run(app, c, false, false, true) {
                eprintln!("luneod: workspace {id}: {}", e.message);
            }
            close_panel(app);
        }
        Hit::Item(id) => {
            let idx = app.core.items.sorted().iter().position(|i| i.id == id);
            if app.ui.sel != idx {
                app.ui.sel = idx;
                refresh_column(app);
            }
            activate_and_close(app, &id);
        }
        Hit::Dismiss(id) => dismiss(app, &id),
        Hit::Media(cmd) => {
            if let Err(e) = crate::media::command(app, cmd, false) {
                eprintln!("luneod: media: {e}");
            }
        }
        Hit::ClearAll => {
            if app.core.items.clear() > 0 {
                items_changed(app, None);
            }
        }
        Hit::Open => open_panel(app, Mode::Keyboard, None),
        Hit::Row(_) | Hit::Preview => {}
        Hit::Restore(addr) => {
            let c = luneo_proto::Call { name: "window.restore".into(), params: json!({ "address": addr }) };
            if let Err(e) = actions::run(app, c, false, false, true) {
                eprintln!("luneod: restore: {}", e.message);
            }
            close_panel(app);
        }
        Hit::Bind(i) => {
            let n = app.ui.min.list.len();
            app.ui.side.sel = n + i;
            run_bind(app);
        }
        Hit::Action(id, key) => {
            if let Err(e) = crate::notify::invoke(app, &id, &key) {
                eprintln!("luneod: {e}");
            }
        }
        Hit::Reply(id) => start_reply(app, &id),
        Hit::Link(url) => {
            open_link(app, &url);
            close_panel(app);
        }
        Hit::Menu(i) => {
            if let Some(m) = &mut app.ui.menu {
                m.sel = i;
            }
            run_menu(app);
        }
    }
}

fn open_link(app: &App, url: &str) {
    let ok = ["http://", "https://", "mailto:", "file://"].iter().any(|p| url.starts_with(p));
    if !ok {
        eprintln!("luneod: link {url:?} not opened (scheme)");
        return;
    }
    if let Err(e) = exec(app, &format!("xdg-open {}", sh_quote(url))) {
        eprintln!("luneod: link: {e}");
    }
}

fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// Opens the inline reply field of notification `id` (keyboard mode, row selected).
fn start_reply(app: &mut App, id: &str) {
    if app.core.items.get(id).and_then(|i| i.notif.as_ref()).is_none_or(|n| n.reply.is_none()) {
        return;
    }
    if app.ui.open != Some(Mode::Keyboard) {
        open_panel(app, Mode::Keyboard, None);
    }
    app.ui.sel = app.core.items.sorted().iter().position(|i| i.id == id);
    app.ui.menu = None;
    app.ui.reply = Some((id.to_string(), String::new()));
    refresh_column(app);
}

/// Opens the menu of the selected notification: Open, its actions, Reply, Mute app, Dismiss.
fn open_menu(app: &mut App, id: &str) {
    let Some(it) = app.core.items.get(id) else { return };
    let Some(n) = &it.notif else { return };
    let mut entries = vec![("Open".to_string(), MenuEntry::Open)];
    entries.extend(n.actions.iter().map(|a| (a.label.clone(), MenuEntry::Action(a.key.clone()))));
    if n.reply.is_some() {
        entries.push(("Reply".into(), MenuEntry::Reply));
    }
    if !n.app.is_empty() {
        let muted = crate::notify::rule_for(&app.core.config.notify.rule, &n.app, "").is_some_and(|r| r.mute);
        let label = if muted { format!("Unmute {}", n.app) } else { format!("Mute {}", n.app) };
        entries.push((label, MenuEntry::Mute(n.app.clone())));
    }
    entries.push(("Dismiss".into(), MenuEntry::Dismiss));
    app.ui.menu = Some(Menu { id: id.to_string(), entries, sel: 0 });
    refresh_column(app);
}

fn run_menu(app: &mut App) {
    let Some(m) = app.ui.menu.take() else { return };
    let Some((_, e)) = m.entries.get(m.sel).cloned() else { return };
    match e {
        MenuEntry::Open => activate_and_close(app, &m.id),
        MenuEntry::Action(key) => {
            if let Err(e) = crate::notify::invoke(app, &m.id, &key) {
                eprintln!("luneod: {e}");
            }
            refresh_column(app);
        }
        MenuEntry::Reply => start_reply(app, &m.id),
        MenuEntry::Mute(name) => {
            let muted = crate::notify::rule_for(&app.core.config.notify.rule, &name, "").is_some_and(|r| r.mute);
            let c = luneo_proto::Call { name: "notify.mute".into(), params: json!({ "app": name, "mute": !muted }) };
            if let Err(e) = actions::run(app, c, false, false, true) {
                eprintln!("luneod: mute: {}", e.message);
            }
            refresh_column(app);
        }
        MenuEntry::Dismiss => dismiss(app, &m.id),
    }
}

/// Keys while a reply is typed. True: handled.
fn reply_key(app: &mut App, k: &KeyIn) -> bool {
    let Some((id, text)) = app.ui.reply.clone() else { return false };
    match k.sym {
        Keysym::Escape => app.ui.reply = None,
        Keysym::Return | Keysym::KP_Enter if !text.trim().is_empty() => {
            app.ui.reply = None;
            if let Err(e) = crate::notify::reply(app, &id, &text) {
                eprintln!("luneod: reply: {e}");
            }
        }
        Keysym::BackSpace => {
            let mut t = text;
            if k.ctrl {
                t.clear();
            } else {
                t.pop();
            }
            app.ui.reply = Some((id, t));
        }
        Keysym::v | Keysym::V if k.ctrl => crate::clipboard::read_text(app, move |app, p| {
            if let Some(r) = app.ui.reply.as_mut().filter(|r| r.0 == id) {
                r.1.push_str(&p);
                refresh_column(app);
            }
        }),
        _ => {
            let typed: String = k.text.as_deref().unwrap_or("").chars().filter(|c| !c.is_control()).collect();
            if typed.is_empty() || k.ctrl || k.alt {
                return true;
            }
            app.ui.reply = Some((id, text + &typed));
        }
    }
    refresh_column(app);
    true
}

/// Keys while a notification menu is open. True: handled.
fn menu_key(app: &mut App, k: &KeyIn) -> bool {
    let Some(m) = &mut app.ui.menu else { return false };
    let n = m.entries.len();
    match k.sym {
        Keysym::Escape | Keysym::Tab | Keysym::ISO_Left_Tab | Keysym::Left => app.ui.menu = None,
        Keysym::Down => m.sel = (m.sel + 1) % n,
        Keysym::Up => m.sel = (m.sel + n - 1) % n,
        Keysym::Return | Keysym::KP_Enter => {
            run_menu(app);
            return true;
        }
        _ => return true,
    }
    refresh_column(app);
    true
}

fn pointer_in_panel(app: &App) -> bool {
    app.pointer_at
        .as_ref()
        .is_some_and(|p| matches!(p.role, Role::Strip | Role::Column | Role::Side | Role::Corner(..)))
}

fn corner_hit(app: &mut App, output: Option<String>) {
    let quiet = app.ui.corner_quiet_until.is_some_and(|t| Instant::now() < t);
    if app.ui.open.is_none() && app.core.config.panel.hot_corners && !quiet {
        open_panel(app, Mode::Pointer, output);
    } else if let Some(t) = app.ui.leave_timer.take() {
        app.handle().remove(t);
    }
}

pub fn input(app: &mut App, ev: Input) {
    if crate::capture::input(app, &ev) {
        return;
    }
    match ev {
        Input::Enter(Role::Corner(out, _)) => corner_hit(app, Some(out)),
        // A flush marker (Ember) covers the top-right hot corner: its corner pixels act as one.
        Input::Motion(Role::Marker, x, y) => {
            let flush = panel::marker_margin(&app.theme) == 0;
            let w = app.surface_size(&Role::Marker).map_or(0, |s| s.0) as f32;
            let right_free = app.roles().iter().any(|r| matches!(r, Role::Corner(_, true)));
            if flush && right_free && x >= w - CORNER as f32 && y < CORNER as f32 {
                let out = app.surface_output(&Role::Marker).map(String::from);
                if app.roles().contains(&Role::Corner(out.clone().unwrap_or_default(), true)) {
                    corner_hit(app, out);
                }
            }
        }
        Input::Enter(Role::Strip | Role::Column | Role::Side) => {
            if let Some(t) = app.ui.leave_timer.take() {
                app.handle().remove(t);
            }
        }
        Input::Leave(Role::Strip | Role::Column | Role::Side | Role::Corner(..)) => {
            if app.ui.open == Some(Mode::Pointer) && app.ui.leave_timer.is_none() {
                app.ui.leave_timer = app
                    .handle()
                    .insert_source(Timer::from_duration(LEAVE_GRACE), |_, _, app: &mut App| {
                        app.ui.leave_timer = None;
                        if app.ui.open == Some(Mode::Pointer) && !pointer_in_panel(app) {
                            close_panel(app);
                        }
                        TimeoutAction::Drop
                    })
                    .ok();
            }
        }
        Input::Enter(Role::Toast) => {
            app.ui.toast_hover = true;
            if let Some(t) = app.ui.toast_timer.take() {
                app.handle().remove(t);
            }
        }
        Input::Leave(Role::Toast) => {
            app.ui.toast_hover = false;
            let min = Instant::now() + TOAST_AFTER_HOVER;
            for t in &mut app.ui.toasts {
                if let Some(u) = &mut t.until {
                    *u = (*u).max(min);
                }
            }
            schedule_toast_expiry(app);
        }
        Input::Click(Role::Catcher, ..) => close_panel(app),
        Input::Click(Role::Palette, x, y) => palette::click(app, x, y),
        Input::Scroll(Role::Palette, dy) => palette::scroll(app, dy),
        Input::Key(k) if palette::is_open(app) => palette::key(app, k),
        Input::Click(Role::Toast, x, y) => {
            let h = app.hits(&Role::Toast).and_then(|h| h.at(x, y)).cloned();
            match h {
                Some(Hit::Dismiss(id)) => remove_toast(app, &id),
                Some(Hit::Item(id)) => {
                    match activate(app, &id) {
                        Ok(true) => {
                            if app.core.items.get(&id).is_some_and(|i| i.kind == Kind::Notice && i.notif.is_none()) {
                                app.core.items.remove(&id);
                            }
                        }
                        Ok(false) => {}
                        Err(e) => eprintln!("luneod: item {id}: {e}"),
                    }
                    remove_toast(app, &id);
                    items_changed(app, None);
                }
                Some(Hit::Action(id, key)) => {
                    if let Err(e) = crate::notify::invoke(app, &id, &key) {
                        eprintln!("luneod: {e}");
                    }
                    remove_toast(app, &id);
                }
                Some(Hit::Reply(id)) => start_reply(app, &id),
                Some(Hit::Link(url)) => open_link(app, &url),
                _ => {}
            }
        }
        Input::Scroll(Role::Side, dy) => side_scroll(app, dy),
        Input::Click(role @ (Role::Strip | Role::Column | Role::Side | Role::Marker), x, y) => {
            if let Some(h) = app.hits(&role).and_then(|h| h.at(x, y)).cloned() {
                hit(app, h);
            }
        }
        Input::Key(k) if app.ui.open == Some(Mode::Keyboard) => key(app, k),
        _ => {}
    }
}

fn key(app: &mut App, k: KeyIn) {
    if reply_key(app, &k) || menu_key(app, &k) {
        return;
    }
    if app.ui.side.focus {
        side_key(app, k);
        return;
    }
    let typed: String = k.text.as_deref().unwrap_or("").chars().filter(|c| !c.is_control()).collect();
    let reply_r = k.sym == Keysym::r && app.ui.sel.and_then(|i| app.core.items.sorted().get(i).map(|it| it.notif.is_some())).unwrap_or(false);
    if k.sym == Keysym::Left || (!typed.is_empty() && !typed.starts_with(' ') && !k.ctrl && !k.alt && !reply_r) {
        app.ui.side.focus = true;
        refresh_column(app);
        if k.sym == Keysym::Left {
            refresh_side(app);
        } else {
            side_key(app, k);
        }
        return;
    }
    let sel_notif = app.ui.sel.and_then(|i| app.core.items.sorted().get(i).filter(|it| it.notif.is_some()).map(|it| it.id.clone()));
    if let Some(id) = &sel_notif
        && matches!(k.sym, Keysym::Tab | Keysym::Right)
    {
        open_menu(app, id);
        return;
    }
    if let Some(id) = &sel_notif
        && k.sym == Keysym::r
    {
        start_reply(app, id);
        return;
    }
    let k = k.sym;
    let n = app.core.items.len();
    let sel_id = app.ui.sel.and_then(|i| app.core.items.sorted().get(i).map(|it| it.id.clone()));
    match k {
        Keysym::Escape => close_panel(app),
        Keysym::Down | Keysym::Tab if n > 0 => {
            app.ui.sel = Some(app.ui.sel.map_or(0, |s| (s + 1) % n));
            refresh_column(app);
        }
        Keysym::Up | Keysym::ISO_Left_Tab if n > 0 => {
            app.ui.sel = Some(app.ui.sel.map_or(n - 1, |s| (s + n - 1) % n));
            refresh_column(app);
        }
        Keysym::Return | Keysym::KP_Enter => {
            if let Some(id) = sel_id {
                activate_and_close(app, &id);
            }
        }
        Keysym::Delete | Keysym::BackSpace => {
            if let Some(id) = sel_id {
                dismiss(app, &id);
            }
        }
        _ => {}
    }
}

/// Rows the side column selects over: minimized windows, then filtered lookup rows.
fn side_len(app: &App) -> usize {
    app.ui.min.list.len() + crate::lookup::filter(&app.ui.side.groups, &app.ui.side.query).len()
}

fn clamp_side(app: &mut App) {
    let n = side_len(app);
    if app.ui.side.sel >= n {
        app.ui.side.sel = n.saturating_sub(1);
    }
}

/// Keeps the selected lookup row inside the shown range.
fn follow_side(app: &mut App) {
    let n_min = app.ui.min.list.len();
    let s = &mut app.ui.side;
    if let Some(i) = s.sel.checked_sub(n_min) {
        let fits = s.fits.max(1);
        if i < s.scroll {
            s.scroll = i;
        } else if i >= s.scroll + fits {
            s.scroll = i + 1 - fits;
        }
    } else {
        s.scroll = 0;
    }
}

fn side_scroll(app: &mut App, dy: f32) {
    let rows = crate::lookup::filter(&app.ui.side.groups, &app.ui.side.query).len();
    let steps = (dy / 24.0).round() as i64;
    let steps = if steps == 0 { dy.signum() as i64 } else { steps };
    let max = rows.saturating_sub(app.ui.side.fits.max(1)) as i64;
    let new = (app.ui.side.scroll as i64 + steps).clamp(0, max.max(0)) as usize;
    if new != app.ui.side.scroll {
        app.ui.side.scroll = new;
        refresh_side(app);
    }
}

/// Keys while the side column has the focus.
fn side_key(app: &mut App, k: KeyIn) {
    let n_min = app.ui.min.list.len();
    let n = side_len(app);
    match k.sym {
        Keysym::Escape => {
            if app.ui.side.query.is_empty() {
                close_panel(app);
                return;
            }
            app.ui.side.query.clear();
            app.ui.side.sel = 0;
            app.ui.side.scroll = 0;
        }
        Keysym::Right if !app.core.items.is_empty() => {
            app.ui.side.focus = false;
            if app.ui.sel.is_none() {
                app.ui.sel = Some(0);
            }
            refresh_side(app);
            refresh_column(app);
            return;
        }
        Keysym::Down | Keysym::Tab if n > 0 => app.ui.side.sel = (app.ui.side.sel + 1) % n,
        Keysym::Up | Keysym::ISO_Left_Tab if n > 0 => app.ui.side.sel = (app.ui.side.sel + n - 1) % n,
        Keysym::Next => app.ui.side.sel = (app.ui.side.sel + app.ui.side.fits.max(1)).min(n.saturating_sub(1)),
        Keysym::Prior => app.ui.side.sel = app.ui.side.sel.saturating_sub(app.ui.side.fits.max(1)),
        Keysym::Return | Keysym::KP_Enter => {
            if let Some(m) = app.ui.min.list.get(app.ui.side.sel) {
                let addr = m.address.clone();
                hit(app, Hit::Restore(addr));
            } else {
                run_bind(app);
            }
            return;
        }
        Keysym::Delete => {
            // Closes the selected minimized window (the user's explicit key in the panel).
            if let Some(m) = app.ui.min.list.get(app.ui.side.sel) {
                let c = luneo_proto::Call { name: "window.close".into(), params: json!({ "address": m.address }) };
                if let Err(e) = actions::run(app, c, false, true, true) {
                    eprintln!("luneod: close: {}", e.message);
                }
                crate::minimize::refresh(app);
            }
        }
        Keysym::BackSpace => {
            if k.ctrl {
                app.ui.side.query.clear();
            } else {
                app.ui.side.query.pop();
            }
            app.ui.side.sel = n_min;
            app.ui.side.scroll = 0;
        }
        _ => {
            let typed: String = k.text.as_deref().unwrap_or("").chars().filter(|c| !c.is_control()).collect();
            if typed.is_empty() || k.ctrl || k.alt || app.ui.side.query.chars().count() >= 40 {
                return;
            }
            app.ui.side.query.push_str(&typed);
            app.ui.side.sel = n_min;
            app.ui.side.scroll = 0;
        }
    }
    clamp_side(app);
    follow_side(app);
    refresh_side(app);
}

/// Runs the selected lookup row: closes the panel (it holds the keyboard) and replays the
/// bind's keys through the virtual keyboard once the focus is back.
fn run_bind(app: &mut App) {
    let n_min = app.ui.min.list.len();
    let Some(combo) = crate::side::selected_row(&app.ui.side, n_min).and_then(|r| r.combo.clone()) else { return };
    close_panel(app);
    let _ = app.handle().insert_source(Timer::from_duration(BIND_DELAY), move |_, _, app: &mut App| {
        if let Err(e) = crate::capture::control::press_combo(app, &combo) {
            eprintln!("luneod: lookup {combo}: {e}");
        }
        TimeoutAction::Drop
    });
}

/// Renders strip, column, toasts and marker offscreen as PAM files into `dir` (visual checks
/// while the screen is off). Returns the file names.
pub fn snapshot(app: &mut App, dir: &std::path::Path, scale: f32, query: &str) -> Result<Vec<String>, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let t = app.theme;
    let name = t.name.as_str();
    let out_w = app.output_size(app.output.as_deref()).map_or(1536.0, |s| s.0);
    let mut files = Vec::new();
    let mut save = |file: String, (w, h, px): (u32, u32, Vec<u8>)| -> Result<(), String> {
        let path = dir.join(&file);
        let mut data = format!("P7\nWIDTH {w}\nHEIGHT {h}\nDEPTH 4\nMAXVAL 255\nTUPLTYPE RGB_ALPHA\nENDHDR\n").into_bytes();
        data.extend_from_slice(&px);
        std::fs::write(&path, data).map_err(|e| format!("{}: {e}", path.display()))?;
        files.push(file);
        Ok(())
    };
    let (clock, _) = status::clock();
    app.ui.clock = clock;
    app.ui.load.sample();
    let sh = panel::strip_surface_h(&t) as f32;
    let px = app.snapshot_with(out_w, sh, scale, |app, c| {
        panel::paint_strip(c, &t, &strip_view(app), out_w, 1.0);
    })?;
    save(format!("strip-{name}.pam"), px)?;
    let spec = column_spec(app, None);
    let (x, y) = panel::column_box(&t);
    let sel = if app.ui.side.focus { None } else { app.ui.sel };
    let ru = row_ui(app);
    let px = app.snapshot_with(spec.size.0 as f32, spec.size.1 as f32, scale, |app, c| {
        let items = app.core.items.sorted();
        panel::paint_column(c, &t, &items, sel, x, y, 2000.0, 1.0, &ru);
    })?;
    save(format!("column-{name}.pam"), px)?;
    // Side column (M10), with the current minimized windows and the lookup as at panel open.
    if app.ui.open.is_none() {
        crate::minimize::refresh(app);
        load_lookup(app);
    }
    let sspec = side_spec(app, None);
    let px = app.snapshot_with(sspec.size.0 as f32, sspec.size.1 as f32, scale, |app, c| {
        crate::side::paint(c, &t, &side_view(app), x, y, column_max_h(app, None), 1.0);
    })?;
    save(format!("side-{name}.pam"), px)?;
    let ids: Vec<String> = app.core.items.sorted().iter().take(3).map(|i| i.id.clone()).collect();
    if !ids.is_empty() {
        let (x, y) = panel::toast_box(&t);
        let h = app.measure(scale, |app, c| {
            let items: Vec<_> = ids.iter().filter_map(|id| app.core.items.get(id)).collect();
            panel::paint_toasts(c, &t, &items, x, y, 1.0).0
        });
        let px = app.snapshot_with(panel::column_surface_w(&t) as f32, y + h + 40.0, scale, |app, c| {
            let items: Vec<_> = ids.iter().filter_map(|id| app.core.items.get(id)).collect();
            panel::paint_toasts(c, &t, &items, x, y, 1.0);
        })?;
        save(format!("toast-{name}.pam"), px)?;
        let (_, urgent, count) = app.core.items.pending();
        let dnd = app.core.config.notify.dnd;
        let (w, h) = app.measure(scale, |_, c| panel::marker_size(c, &t, 1 + urgent as usize, count.max(1), dnd));
        let px = app.snapshot_with(w, h, scale, |_, c| {
            panel::paint_marker(c, &t, true, urgent, count.max(1), dnd, false, w, h);
        })?;
        save(format!("marker-{name}.pam"), px)?;
        if crate::media::view(app).is_some() {
            let st = crate::osd::OsdState { kind: crate::osd::OsdKind::Media, value: 0, muted: false };
            let (w, h, px) = app.snapshot_osd(st, scale)?;
            save(format!("osd-media-{name}.pam"), (w, h, px))?;
        }
    }
    for (mode, tag) in [
        (palette::Mode::All, ""),
        (palette::Mode::Themes, "-themes"),
        (palette::Mode::Backgrounds, "-backgrounds"),
        (palette::Mode::Clipboard, "-clipboard"),
        (palette::Mode::Emoji, "-emoji"),
        (palette::Mode::Menu, "-menu"),
    ] {
        if let Some(px) = crate::palette::snapshot_list(app, scale, query, mode)? {
            save(format!("palette{tag}-{name}.pam"), px)?;
        }
    }
    if let Some(px) = crate::palette::snapshot_ai(app, scale)? {
        save(format!("palette-ai-{name}.pam"), px)?;
    }
    Ok(files)
}

/// State for `introspect`.
/// Item ids of the toasts on screen.
pub fn toast_ids(app: &App) -> Vec<String> {
    app.ui.toasts.iter().map(|t| t.id.clone()).collect()
}

pub fn state(app: &App) -> serde_json::Value {
    json!({
        "palette": palette::state(app),
        "panel": { "open": app.ui.open, "output": app.ui.panel_output, "selected": app.ui.sel },
        "side": {
            "focus": app.ui.side.focus,
            "selected": app.ui.side.sel,
            "query": app.ui.side.query,
            "scroll": app.ui.side.scroll,
            "row": crate::side::selected_row(&app.ui.side, app.ui.min.list.len()).map(|r| json!({ "name": r.name, "combo": r.combo })),
            "entries": crate::lookup::count(&app.ui.side.groups),
        },
        "minimized": crate::minimize::state(app),
        "toasts": app.ui.toasts.iter().map(|t| &t.id).collect::<Vec<_>>(),
        "marker": app.is_mapped(&Role::Marker).then(|| app.surface_output(&Role::Marker)),
        "corners": app.roles().iter().filter_map(|r| match r {
            Role::Corner(o, right) => Some(format!("{o}:{}", if *right { "top-right" } else { "top-left" })),
            _ => None,
        }).collect::<Vec<_>>(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mon(name: &str, x: i64, y: i64, w: i64, h: i64, scale: f64) -> hypr::Monitor {
        hypr::Monitor {
            id: 0,
            name: name.into(),
            description: String::new(),
            x,
            y,
            width: w,
            height: h,
            scale,
            refresh: 60.0,
            mirror_of: String::new(),
            active_workspace: hypr::WsRef { id: 1, name: "1".into() },
            focused: false,
        }
    }

    #[test]
    fn corners_on_shared_edges_are_skipped() {
        // KC's layout: DP-2 on top, eDP-1 (scale 1.25) below it.
        let all = [mon("DP-2", 0, 0, 3440, 1440, 1.0), mon("eDP-1", 0, 1440, 2880, 1800, 1.25)];
        assert!(corner_free(&all[0], false, &all));
        assert!(corner_free(&all[0], true, &all));
        assert!(!corner_free(&all[1], false, &all));
        assert!(!corner_free(&all[1], true, &all));
        // Side by side: the inner corners are shared.
        let all = [mon("A", 0, 0, 1920, 1080, 1.0), mon("B", 1920, 0, 1920, 1080, 1.0)];
        assert!(corner_free(&all[0], false, &all));
        assert!(!corner_free(&all[0], true, &all));
        assert!(!corner_free(&all[1], false, &all));
        assert!(corner_free(&all[1], true, &all));
    }
}
