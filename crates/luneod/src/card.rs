//! The panel card (M11a, SPEC 2026-12-04 layout A): one centred card on the focused monitor
//! with the search on top and the dashboard around the main area. Super+Space (CLI/MCP
//! `panel`) is the only trigger; nothing of it is visible while closed.
//!
//! The card has the same size on every output, sized for the internal display (eDP-1, KC 2026-12-04):
//! the search, a status line under it (clock + date, meters/network/battery), then two columns:
//! the main area (workspace row + recent list, results, modes, the AI view) and a side column
//! (media, needs, notifications, quick settings at the bottom). A dimming catcher lies under the
//! card; a click on it closes the card.
//!
//! The search field always has the keyboard. With an empty query the arrow keys move a
//! selection across the areas (within a column up/down, at the edge into the neighbour);
//! typing goes to the query and back to the main list. The query state, the entries and the
//! main list live in [`crate::palette`].

use std::time::{Duration, Instant};

use calloop::RegistrationToken;
use calloop::timer::{TimeoutAction, Timer};
use luneo_render::{Canvas, Rgba};
use serde_json::{Value as Json, json};
use smithay_client_toolkit::seat::keyboard::Keysym;
use smithay_client_toolkit::shell::wlr_layer::{Anchor, KeyboardInteractivity, Layer};

use crate::app::{App, KeyIn, Role, Spec};
use crate::osd::Phase;
use crate::palette::{self, Area, Palette};
use crate::panel::{self, Hit, Hits, RowUi, StatusView};
use crate::status::{self, Load};
use crate::theme::Theme;
use crate::{actions, ipc, ui};

/// Load meter refresh while open.
const LOAD_TICK: Duration = Duration::from_secs(1);
/// After closing, a replayed bind waits this long (the keyboard focus must be back).
const BIND_DELAY: Duration = Duration::from_millis(120);
/// Desktop dimming behind the card.
const DIM: Rgba = Rgba(0, 0, 0, 102);
/// Card size on every output (logical px): what fits KC's internal display (eDP-1, 1280×800 logical at
/// scale 1.5, minus 8 px on each side; KC 2026-12-11: use the notebook screen). Larger outputs get
/// the same card, smaller ones a clipped one.
const CARD_W: f32 = 1264.0;
const CARD_H: f32 = 784.0;
/// Space kept free around the card on each side of a small output.
const CARD_MARGIN: f32 = 8.0;
/// Height of the notifications under the result list (the dashboard gives them the rest).
const LOW_H: f32 = 150.0;
/// Quick setting icon button in the status line.
const QUICK_W: f32 = 34.0;
const SEARCH_H: f32 = 56.0;
/// Clock, switches, chips and ring gauges in one line (KC 2026-12-11: was 92 px with half-circle gauges).
const STATUS_H: f32 = 64.0;
const FOOT_H: f32 = 34.0;
const TILE_H: f32 = 52.0;
/// The clock in the status line (the date goes beside it, two lines).
const CLOCK_FS: f32 = 32.0;

/// A frame kept for visualizer frames: everything under the scene, the player line's text and
/// buttons drawn over it, hits, surface size.
type VizKept = (luneo_render::Kept, luneo_render::Kept, Hits, Option<(u32, u32)>);

/// Card state that outlives one opening, plus the open card's surface state.
#[derive(Default)]
pub struct State {
    pub output: Option<String>,
    phase: Phase,
    anim: Option<RegistrationToken>,
    pub load: Load,
    load_timer: Option<RegistrationToken>,
    clock_timer: Option<RegistrationToken>,
    /// A coalesced repaint is scheduled (refresh_soon).
    soon: bool,
    /// Visualizer of the player line in the last paint (set while painting).
    viz_geo: std::cell::Cell<Option<panel::VizGeo>>,
    /// The last full frame without the visualizer: visualizer frames draw only the scene over it
    /// and put the line's text back on top (layout and text of the whole card cost ~1 ms).
    viz_kept: Option<VizKept>,
    /// "14:32" and "Fri 4 Dec".
    clock: (String, String),
    /// The card's content while it fades out (the palette state is gone by then).
    fading: Option<Box<Palette>>,
    /// Key binds for the lookup (read at every opening: binds change with reloads).
    pub lookup: Vec<crate::lookup::Group>,
    /// The catcher was placed again and still needs its (transparent) frame.
    catcher_dirty: bool,
    /// The panel's AI is using mouse or keyboard (B-040): the card is unmapped, the palette
    /// state and the conversation stay; the hotkey or the end of the turn bring it back.
    pub aside: bool,
    /// Opening → first frame committed (ms), for introspection.
    opened: Option<Instant>,
    /// Clickable region under the pointer (hand cursor, highlight).
    hover: Option<[f32; 4]>,
    pub first_frame_ms: Option<f64>,
    /// The card is the start page (B-199 step 2): it fills the app area of its monitor, whose
    /// apps luneo-wm hid; `start_seen`: luneo-wm reported the start view (until then a view
    /// event without it is the one from before).
    pub start: bool,
    start_seen: bool,
}

/// Layout of the card inside its surface (logical px).
#[derive(Clone, Copy, Debug)]
pub struct Geo {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    /// Room under the card (shadow, enter motion), clipped like x / y to what the output has.
    pub below: f32,
    /// The start page: the whole surface, no card around it.
    pub start: bool,
}

impl Geo {
    fn gap(t: &Theme) -> f32 {
        (t.pad - 2.0).max(8.0)
    }
    /// Top of the body (under the search row and the status line).
    fn body_y(&self) -> f32 {
        self.y + SEARCH_H + STATUS_H
    }
    fn body_h(&self) -> f32 {
        self.y + self.h - FOOT_H - self.body_y()
    }
    /// (x, w) of the main area and the side column.
    fn columns(&self, t: &Theme) -> ((f32, f32), (f32, f32)) {
        let g = Geo::gap(t);
        // Half and half (KC 2026-12-12): the agents on the right, workspaces and notifications left.
        let half = ((self.w - 3.0 * g) / 2.0).floor();
        let mx = self.x + g;
        ((mx, half), (self.x + self.w - g - half, half))
    }
}

/// Card size on an output of logical size `ow`×`oh`: the fixed card, clipped to outputs smaller than it.
fn card_size(ow: f32, oh: f32) -> (f32, f32) {
    let w = CARD_W.min(ow - 2.0 * CARD_MARGIN).max(320.0);
    let h = CARD_H.min(oh - 2.0 * CARD_MARGIN).max(240.0);
    (w.round(), h.round())
}

pub fn geo(t: &Theme, ow: f32, oh: f32) -> Geo {
    let (w, h) = card_size(ow, oh);
    // The shadow room shrinks where the output has no space for it: a surface larger than the
    // output would be clipped (or moved) by the compositor.
    let (side, top, below) = panel::shadow_room(t);
    let below = below.max(t.motion.enter_y);
    let side = side.min(((ow - w) / 2.0).max(0.0));
    let free_v = (oh - h).max(0.0);
    let (top, below) = if top + below > free_v { (top.min(free_v / 2.0), below.min(free_v / 2.0)) } else { (top, below) };
    Geo { x: side, y: top, w, h, below, start: false }
}

/// Pickers that type into the focused app stay a small card over it (B-199 2c: popups).
fn picker(mode: palette::Mode) -> bool {
    matches!(mode, palette::Mode::Emoji | palette::Mode::Clipboard | palette::Mode::Folder)
}

/// Whether the panel opening on `output` is the start page: luneo's frame is there and the
/// palette isn't a picker.
fn wants_start(app: &App, output: Option<&str>) -> bool {
    app.frame_zone(output) != (0.0, 0.0) && app.ui.pal.open.as_ref().is_some_and(|p| !picker(p.mode))
}

/// The open card's layout: the start page fills its surface (the app area).
fn card_geo(app: &App) -> Geo {
    let out = app.ui.card.output.clone();
    let (ow, oh) = out_size(app, out.as_deref());
    if app.ui.card.start {
        return Geo { x: 0.0, y: 0.0, w: ow, h: oh, below: 0.0, start: true };
    }
    geo(&app.theme, ow, oh)
}

/// Surface size for `g`: the card plus shadow room.
fn surface_size(g: &Geo) -> (u32, u32) {
    ((g.w + 2.0 * g.x).ceil() as u32, (g.y + g.h + g.below).ceil() as u32)
}

/// The room the card has: the output without luneo's frame (B-199 S2: the panel lies in the card
/// area, status line and app list stay beside it).
fn out_size(app: &App, output: Option<&str>) -> (f32, f32) {
    let (w, h) = app.output_size(output).unwrap_or((1920.0, 1080.0));
    let (zw, zh) = app.frame_zone(output);
    (w - zw, h - zh)
}

/// The card and its catcher keep out of the frame's zones (0) when the frame is there, else they
/// cover the whole output (-1).
fn keep_out_of_frame(app: &mut App, role: Role, output: Option<&str>) {
    let zone = if app.frame_zone(output) != (0.0, 0.0) { 0 } else { -1 };
    app.set_exclusive_zone(&role, zone);
}

fn spec(app: &App, output: Option<String>) -> Spec {
    if app.ui.card.start {
        // The app area: anchored to every edge, inside the frame's zones.
        return Spec {
            layer: Layer::Top,
            anchor: Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT,
            size: (0, 0),
            margin: [0; 4],
            keyboard: KeyboardInteractivity::Exclusive,
            input: true,
            namespace: "luneo-start",
            output,
            tiny: false,
        };
    }
    let (ow, oh) = out_size(app, output.as_deref());
    let g = geo(&app.theme, ow, oh);
    Spec {
        layer: Layer::Overlay,
        anchor: Anchor::empty(),
        size: surface_size(&g),
        margin: [0; 4],
        // Shared mode: on-demand, so a click on (or with follow_mouse the pointer over) a window
        // hands it the keyboard; a fresh map takes it back (`take_keyboard`).
        keyboard: if app.core.config.panel.shared { KeyboardInteractivity::OnDemand } else { KeyboardInteractivity::Exclusive },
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
        // Not "luneo-…": the `luneo` layer rule (no animation) must not match; Hyprland fades
        // this one in and out itself (layer rule `luneo-dim`), in step with the display.
        namespace: "luneo_dim",
        output,
        tiny: true,
    }
}

pub fn is_open(app: &App) -> bool {
    palette::is_open(app)
}

// ---------------------------------------------------------------------------------------------
// Open / close

/// Shows the card for the freshly created palette state (called by [`palette::open_mode`]).
pub fn open(app: &mut App, output: Option<String>) {
    let t0 = Instant::now();
    if let Some(tk) = app.ui.card.anim.take() {
        app.handle().remove(tk);
    }
    app.ui.card.fading = None;
    app.ui.card.aside = false;
    let start = wants_start(app, output.as_deref());
    let here = app.is_mapped(&Role::Card) && app.ui.card.output == output && app.ui.card.start == start;
    if app.ui.card.start && !here {
        // The start page moves (another monitor) or becomes a picker card: its apps come back.
        leave_start(app);
    }
    app.ui.card.start = start;
    if !here {
        app.unmap(&Role::Card);
        app.unmap(&Role::Catcher);
    }
    app.ui.card.output = output.clone();
    app.ui.card.opened = Some(t0);
    app.ui.sel = None;
    app.ui.menu_clear();
    app.ui.feed.scroll.set(0.0);
    app.ui.feed.target.set(0.0);
    crate::overview::opened(app);
    // Catches sessions whose process died without removing its file.
    crate::agents::scan(app, false);
    app.ui.agent_sel = None;
    // Toasts give way to the card.
    ui::clear_toasts(app);
    app.ui.card.load.reset();
    app.ui.card.load.sample();
    crate::agents::refresh_details(app);
    start_ticks(app);
    if let Some(s) = &mut app.core.sysbus {
        s.refresh_wifi();
    }
    let s = spec(app, output.clone());
    app.place(Role::Card, s);
    let o = app.ui.card.output.clone();
    keep_out_of_frame(app, Role::Card, o.as_deref());
    // Shared mode needs no catcher: clicks beside the on-demand card reach the windows; the
    // start page has none either (it covers the app area), luneo-wm hides that monitor's apps.
    if start {
        app.unmap(&Role::Catcher);
        if !here {
            // A view that is already the start page (luneod restarted) sends no new event.
            let o = output.clone().unwrap_or_default();
            app.ui.card.start_seen = crate::wmc::view_on(&app.core.wm, &o).is_some_and(|v| v.layout == "start");
            crate::wmc::set_start(app, &o, 1);
        }
    } else if app.core.config.panel.shared {
        app.unmap(&Role::Catcher);
    } else {
        app.place(Role::Catcher, catcher_spec(output.clone()));
        keep_out_of_frame(app, Role::Catcher, output.as_deref());
        // Its configure may come after the card's first frame: paint it whenever it is ready.
        app.ui.card.catcher_dirty = true;
    }
    if here {
        app.ui.card.phase = Phase::Entering(app.anim_start());
        frame(app);
    } else {
        app.ui.card.phase = Phase::Pending;
    }
    crate::viz::sync(app);
    ipc::broadcast(app, "panel", json!({ "open": true, "output": output }));
}

/// The panel is open but a window has the keyboard (shared mode), or the card stepped aside
/// for the AI: the hotkey takes it back.
pub fn wants_keyboard(app: &App) -> bool {
    is_open(app) && (app.ui.card.aside || (app.core.config.panel.shared && app.kb_role != Some(Role::Card)))
}

/// Shared mode, a window has the keyboard: a fresh map of the on-demand card gets it back
/// (Hyprland gives a newly mapped on-demand layer the keyboard; it has no dispatcher for it).
pub fn take_keyboard(app: &mut App) {
    if app.ui.card.aside {
        return come_back(app);
    }
    if !app.core.config.panel.shared || app.kb_role == Some(Role::Card) {
        return;
    }
    app.unmap(&Role::Card);
    let sp = spec(app, app.ui.card.output.clone());
    app.place(Role::Card, sp);
    let o = app.ui.card.output.clone();
    keep_out_of_frame(app, Role::Card, o.as_deref());
    app.ui.card.phase = Phase::Pending;
}

/// The panel's AI is about to click or type (B-040): the card gets out of the way (it holds the
/// keyboard and covers the middle of the screen) but stays open with its conversation.
pub fn step_aside(app: &mut App) {
    if !is_open(app) || app.ui.card.aside {
        return;
    }
    app.ui.card.aside = true;
    app.unmap(&Role::Card);
    app.unmap(&Role::Catcher);
    app.ui.card.phase = Phase::Pending;
    ipc::broadcast(app, "panel", json!({ "open": true, "aside": true }));
}

/// The card comes back after [`step_aside`] (the AI's turn ended, or the hotkey).
pub fn come_back(app: &mut App) {
    if !std::mem::take(&mut app.ui.card.aside) || !is_open(app) {
        return;
    }
    let out = app.ui.card.output.clone();
    app.place(Role::Card, spec(app, out.clone()));
    keep_out_of_frame(app, Role::Card, out.as_deref());
    if !app.core.config.panel.shared && !app.ui.card.start {
        app.place(Role::Catcher, catcher_spec(out.clone()));
        keep_out_of_frame(app, Role::Catcher, out.as_deref());
        app.ui.card.catcher_dirty = true;
    }
    app.ui.card.phase = Phase::Pending;
    ipc::broadcast(app, "panel", json!({ "open": true, "output": out }));
}

/// Reads the key binds for the lookup (before the entries are built).
pub fn load_lookup(app: &mut App) {
    // luneo's own bind list is what luneo-wm runs.
    let all = crate::wmc::lookup_binds(app);
    let layout = app.keymap.as_deref().and_then(crate::keymap::Layout::compile);
    let mut groups = crate::lookup::from_binds(&crate::lookup::binds_json(&all), &[], layout.as_ref(), true);
    // luneo-wm's own keys come before the palette prefixes and capture keys.
    let at = groups.iter().position(|g| g.name == "Palette prefixes").unwrap_or(groups.len());
    groups.insert(at, crate::lookup::builtin_group(layout.as_ref()));
    app.ui.card.lookup = groups;
}

/// The palette state was taken (closing): fade the card out with `last` painted, then unmap.
pub fn closed(app: &mut App, last: Box<Palette>) {
    app.ui.card.aside = false;
    stop_ticks(app);
    crate::viz::sync(app);
    crate::setup_keys::closed(app);
    crate::setup_wm::closed(app);
    crate::overview::closed(app);
    crate::chatview::close(app);
    app.ui.menu_clear();
    app.ui.sel = None;
    app.core.items.mark_read();
    if let Some(tk) = app.ui.card.anim.take() {
        app.handle().remove(tk);
    }
    // Shared mode unmaps at once too: an on-demand card waiting for its fade would keep focus.
    let start = std::mem::take(&mut app.ui.card.start);
    if start {
        leave_start(app);
    }
    if start || matches!(app.ui.card.phase, Phase::Pending | Phase::Hidden) || !app.is_mapped(&Role::Card) || app.core.config.panel.shared {
        app.ui.card.phase = Phase::Hidden;
        app.unmap(&Role::Card);
        app.unmap(&Role::Catcher);
        crate::overview::release(app);
    } else {
        // Hand the keyboard back right away, not after the fade: a replayed bind and the user's next
        // keys must reach the window underneath.
        let mut sp = spec(app, app.ui.card.output.clone());
        sp.keyboard = KeyboardInteractivity::None;
        app.place(Role::Card, sp);
        let o = app.ui.card.output.clone();
        keep_out_of_frame(app, Role::Card, o.as_deref());
        app.ui.card.fading = Some(last);
            app.ui.card.phase = Phase::Leaving(app.anim_start());
        frame(app);
    }
    ipc::broadcast(app, "panel", json!({ "open": false }));
}

/// The start page goes: luneo-wm brings back the apps it hid (unless it ended it itself, by
/// showing an app there).
fn leave_start(app: &mut App) {
    let Some(out) = app.ui.card.output.clone() else { return };
    if crate::wmc::view_on(&app.core.wm, &out).is_none_or(|v| v.layout == "start") || !app.ui.card.start_seen {
        crate::wmc::set_start(app, &out, 0);
    }
    app.ui.card.start_seen = false;
}

/// luneo-wm's views changed (B-199 step 2): the start page closes when luneo-wm ended it (an app
/// was shown on its monitor); an active monitor left without apps shows the start page.
pub fn stage_changed(app: &mut App) {
    if is_open(app) {
        if !app.ui.card.start || app.ui.card.aside {
            return;
        }
        let Some(out) = app.ui.card.output.clone() else { return };
        let layout = crate::wmc::view_on(&app.core.wm, &out).map(|v| v.layout.clone());
        match layout.as_deref() {
            Some("start") => app.ui.card.start_seen = true,
            Some(_) if app.ui.card.start_seen => {
                app.ui.card.start = false;
                app.ui.card.start_seen = false;
                close(app);
            }
            _ => {}
        }
        return;
    }
    if !app.core.config.desktop.frame || crate::lock::is_locked(app) {
        return;
    }
    let st = &app.core.wm;
    let Some(v) = st.workspaces.iter().find(|w| w.shown && w.active) else { return };
    let own = std::process::id() as i32;
    let empty = !st.windows.iter().any(|w| w.workspace == v.id && !w.hidden && w.pid != own);
    let out = v.output.clone();
    if empty && !out.is_empty() && app.frame_zone(Some(&out)) != (0.0, 0.0) {
        palette::open(app, Some(out));
    }
}

/// Closes the card (and everything the palette previewed).
pub fn close(app: &mut App) {
    app.ui.quiet_open = false;
    palette::close(app);
}

fn stop_ticks(app: &mut App) {
    for t in [app.ui.card.load_timer.take(), app.ui.card.clock_timer.take()].into_iter().flatten() {
        app.handle().remove(t);
    }
}

fn clock_now() -> ((String, String), u32) {
    let (s, sec) = status::clock();
    // "Fri 4 Dec  14:32"; the card shows the full date ("Friday 4 December").
    let time = s.rsplit_once("  ").map_or(s.clone(), |(_, t)| t.to_string());
    ((time, crate::saver::clock_text().1), sec)
}

/// The time zone changed (Setup → Date & time): show the new time now, not at the next minute.
pub fn clock_changed(app: &mut App) {
    app.ui.card.clock = clock_now().0;
}

fn start_ticks(app: &mut App) {
    stop_ticks(app);
    let (clock, sec) = clock_now();
    app.ui.card.clock = clock;
    // The start page shows no meters: the 1 s tick only keeps agent details live (it may stay
    // open for hours on a monitor without apps).
    if app.ui.card.start && app.core.agents.list.is_empty() {
        return;
    }
    app.ui.card.load_timer = app
        .handle()
        .insert_source(Timer::from_duration(LOAD_TICK), |_, _, app: &mut App| {
            app.ui.card.load.sample();
            crate::agents::refresh_details(app);
            refresh(app);
            TimeoutAction::ToDuration(LOAD_TICK)
        })
        .ok();
    let first = Duration::from_secs((60 - sec.min(59)) as u64) + Duration::from_millis(50);
    app.ui.card.clock_timer = app
        .handle()
        .insert_source(Timer::from_duration(first), |_, _, app: &mut App| {
            let (clock, sec) = clock_now();
            app.ui.card.clock = clock;
            refresh(app);
            TimeoutAction::ToDuration(Duration::from_secs((60 - sec.min(59)) as u64) + Duration::from_millis(50))
        })
        .ok();
}

/// After closing: replays a bind's keys through the virtual keyboard.
/// Closes the card, then runs `call` once Hyprland has the keyboard back: while the card holds
/// the exclusive keyboard, Hyprland refuses to focus a window (clicks in the overview or on an
/// agent did nothing). Failures come as a toast, the card is gone by then.
pub fn close_then(app: &mut App, call: luneo_proto::Call) {
    close(app);
    let mut call = Some(call);
    let _ = app.handle().insert_source(Timer::from_duration(BIND_DELAY), move |_, _, app: &mut App| {
        let Some(call) = call.take() else { return TimeoutAction::Drop };
        let name = call.name.clone();
        if let Err(e) = crate::actions::run(app, call, false, true, true) {
            eprintln!("luneod: {name}: {}", e.message);
            let it = crate::items::needs("card.action", "window", "Couldn't switch there", e.message, crate::items::Urgency::Normal);
            crate::status::set(app, "card.action", Some(it));
        }
        TimeoutAction::Drop
    });
}

pub fn replay_bind(app: &mut App, combo: String) {
    let _ = app.handle().insert_source(Timer::from_duration(BIND_DELAY), move |_, _, app: &mut App| {
        // Replayed keys don't reach luneo-wm's binds: run the bind itself.
        if !crate::wmc::run_combo(app, &combo) {
            eprintln!("luneod: bind {combo}: not a luneo-wm bind");
        }
        TimeoutAction::Drop
    });
}

// ---------------------------------------------------------------------------------------------
// Drawing

/// Repaint after configure / scale change.
pub fn redraw(app: &mut App) {
    frame(app);
}

/// Repaints at most once per SOON_GAP however often it is asked (pointer drags, bursts of
/// Hyprland events): frames committed faster wait in the image pool for Hyprland to release a
/// buffer, and synchronous paints per motion event pile up into slow motion.
#[track_caller]
pub fn refresh_soon(app: &mut App) {
    const SOON_GAP: Duration = Duration::from_millis(16);
    if app.ui.card.soon {
        return;
    }
    app.ui.card.soon = true;
    let at = std::panic::Location::caller();
    let _ = app.handle().insert_source(Timer::from_duration(SOON_GAP), move |_, _, app: &mut App| {
        app.ui.card.soon = false;
        crate::audit::cause(at);
        refresh(app);
        TimeoutAction::Drop
    });
}

/// Visualizer tick: draws only the visualizer over the kept frame; a full paint when there is
/// none (or it no longer fits).
pub fn refresh_viz(app: &mut App) -> bool {
    if !matches!(app.ui.card.phase, Phase::Shown) || !is_open(app) {
        return false;
    }
    let (Some((kept, line, hits, size)), Some(geo)) = (app.ui.card.viz_kept.take(), app.ui.card.viz_geo.get()) else {
        return refresh(app);
    };
    if app.surface_logical(&Role::Card) != size {
        return refresh(app);
    }
    let t = app.theme;
    let drew = app.present_with(&Role::Card, Some((&kept, &[&line])), |app, c, _, _| {
        panel::viz_scene(c, &t, &geo, &crate::viz::view(app));
        c.append(&line);
        hits.clone()
    });
    if drew {
        app.ui.card.viz_kept = Some((kept, line, hits, size));
        true
    } else {
        refresh(app)
    }
}

/// Content changed: a settled card repaints now, an animating one on its next frame.
/// Returns whether it drew.
#[track_caller]
pub fn refresh(app: &mut App) -> bool {
    crate::audit::cause(std::panic::Location::caller());
    matches!(app.ui.card.phase, Phase::Shown) && is_open(app) && paint_now(app, 1.0)
}

/// Paints card and catcher at `v`. Returns whether the card drew.
fn paint_now(app: &mut App, v: f32) -> bool {
    let t = app.theme;
    let g = card_geo(app);
    if !matches!(app.ui.card.phase, Phase::Shown) || app.ui.card.catcher_dirty {
        if paint_dim(app) {
            app.ui.card.catcher_dirty = false;
        }
    }
    let view = View::of(app);
    let mut kept = None;
    app.ui.card.viz_geo.set(None);
    let drew = app.present(&Role::Card, |app, c, _, _| {
        let p = app.ui.pal.open.as_deref().or(app.ui.card.fading.as_deref());
        let mut hits = match p {
            Some(p) => paint(c, &t, &g, p, &view, app, v),
            None => Hits::default(),
        };
        // The player line with the visualizer goes last, unclipped: the scene, then its text and
        // buttons; everything before the scene is kept, the text too (redrawn over each frame).
        if let (Some(geo), Some(m)) = (app.ui.card.viz_geo.get(), view.ru.media.as_ref()) {
            c.unclip();
            let mark = c.mark();
            panel::viz_scene(c, &t, &geo, &crate::viz::view(app));
            let line = c.mark();
            let mut mh = Hits::default();
            panel::viz_line(c, &t, m, &geo, &mut mh);
            hits_extend(&mut hits, mh);
            kept = Some((c.keep(mark), c.keep_tail(line), hits.clone()));
        }
        hits
    });
    let size = app.surface_logical(&Role::Card);
    app.ui.card.viz_kept = if drew { kept.map(|(k, l, h)| (k, l, h, size)) } else { None };
    if drew
        && let Some(t0) = app.ui.card.opened.take()
    {
        app.ui.card.first_frame_ms = Some(t0.elapsed().as_secs_f64() * 1000.0);
    }
    drew
}

/// The darkening behind the card, painted once at full strength (`[panel] dim_pct`); Hyprland
/// fades the layer in and out. At 0 % the catcher stays mapped, transparent, for clicks outside.
fn paint_dim(app: &mut App) -> bool {
    let pct = app.core.config.panel.dim_pct.min(90);
    let a = 255.0 * pct as f32 / 100.0;
    let dim = Rgba(DIM.0, DIM.1, DIM.2, a.round() as u8);
    app.present(&Role::Catcher, |_, c, w, h| {
        c.rect(0.0, 0.0, w.max(1.0), h.max(1.0), dim);
        Hits::default()
    })
}

/// The card appears and disappears at once (KC 2026-12-05: no effect, as fast as possible);
/// `phase` only tracks whether its first frame is still waiting for the configure.
fn frame(app: &mut App) {
    if let Some(tk) = app.ui.card.anim.take() {
        app.handle().remove(tk);
    }
    match app.ui.card.phase {
        Phase::Hidden => {}
        Phase::Leaving(_) => {
            app.ui.card.phase = Phase::Hidden;
            app.ui.card.fading = None;
            app.unmap(&Role::Card);
            app.unmap(&Role::Catcher);
            crate::overview::release(app);
        }
        _ => {
            if paint_now(app, 1.0) {
                app.ui.card.phase = Phase::Shown;
            }
        }
    }
}

/// Everything the card shows besides the palette state (copied for painting).
pub struct View {
    clock: (String, String),
    load: Load,
    sys: Option<crate::sysbus::SysState>,
    quick: Vec<palette::Entry>,
    ru: RowUi,
    sel: Option<usize>,
}

impl View {
    fn of(app: &App) -> View {
        View {
            clock: app.ui.card.clock.clone(),
            load: app.ui.card.load.clone(),
            sys: app.core.sysbus.as_ref().map(|s| s.state.clone()),
            quick: palette::quick_entries(app),
            ru: ui::row_ui(app),
            sel: app.ui.sel,
        }
    }
}

/// A block: a framed area of the body.
fn block(c: &mut Canvas, t: &Theme, x: f32, y: f32, w: f32, h: f32) {
    let r = t.radius;
    if !t.label_upper {
        c.rrect(x, y, w, h, r, t.surface_2);
    }
    c.border(x, y, w, h, r, t.border.max(1.0), t.line);
}

/// Section title at the top of a block; returns the y below it.
fn section(c: &mut Canvas, t: &Theme, x: f32, y: f32, title: &str, count: Option<&str>) -> f32 {
    let lf = panel::ui(t, t.fs_label, false);
    let cy = y + t.pad + 6.0;
    let tw = c.text(x + t.pad, cy, &panel::label(t, title), lf, t.muted);
    if let Some(n) = count {
        c.text(x + t.pad + tw + 8.0, cy, n, panel::num(t, t.fs_label, false), t.faint);
    }
    cy + 12.0
}

#[allow(clippy::too_many_arguments)]
fn paint(c: &mut Canvas, t: &Theme, g: &Geo, p: &Palette, v: &View, app: &App, vis: f32) -> Hits {
    let mut hits = Hits::default();
    // Set again below only where the agents column shows; a stale one caught the wheel in other modes.
    app.ui.agent_rect.set([0.0; 4]);
    app.ui.feed_rect.set([0.0; 4]);
    panel::enter(c, t, vis);
    let start = c.mark();
    let gap = Geo::gap(t);
    let ((mx, mw), (rx, rw)) = g.columns(t);
    let ai = palette::ai_model(app);

    // Setup: the search on top, the setup body, the footer (no status line).
    if p.mode == palette::Mode::Setup {
        palette::paint_input(c, t, p, g.x + gap, g.y, g.w - 2.0 * gap, SEARCH_H, crate::dictate::mic(app));
        search_hits(app, g, gap, &mut hits);
        c.rect(g.x, g.y + SEARCH_H, g.w, t.border, t.line);
        let by = g.y + SEARCH_H + t.border;
        crate::setup::paint(c, t, app, g.x, by, g.w, g.y + g.h - FOOT_H - by, &mut hits);
        let fy = g.y + g.h - FOOT_H;
        c.rect(g.x, fy, g.w, t.border, t.line);
        let (_, note, _) = palette::footer(p, None, Area::Main);
        let ff = panel::ui(t, t.fs_small, false);
        let (s, col) = match note {
            Some((s, err)) => (s, if err { t.warn } else { t.accent }),
            None => (crate::setup::hint(app).to_string(), t.muted),
        };
        let s = panel::fit(c, &s, ff, g.w - 4.0 * gap);
        c.text(g.x + gap + 8.0, fy + FOOT_H / 2.0, &s, ff, col);
        hover_overlay(c, t, app, &hits);
        card_box(c, t, g, start, &mut hits);
        panel::leave(c);
        return hits;
    }

    // Chats (B-116): the search filters the chat list; list and chat fill the body.
    if p.mode == palette::Mode::Chats {
        let caret = app.ui.chats.focus != crate::chats::Focus::Chat;
        palette::paint_input_caret(c, t, p, g.x + gap, g.y, g.w - 2.0 * gap, SEARCH_H, crate::dictate::mic(app), caret);
        search_hits(app, g, gap, &mut hits);
        c.rect(g.x, g.y + SEARCH_H, g.w, t.border, t.line);
        let by = g.y + SEARCH_H + t.border;
        crate::chats::paint(c, t, app, g.x, by, g.w, g.y + g.h - FOOT_H - by, &mut hits);
        let fy = g.y + g.h - FOOT_H;
        c.rect(g.x, fy, g.w, t.border, t.line);
        let ff = panel::ui(t, t.fs_small, false);
        let s = panel::fit(c, &crate::chats::hint(app), ff, g.w - 4.0 * gap);
        c.text(g.x + gap + 8.0, fy + FOOT_H / 2.0, &s, ff, t.muted);
        hover_overlay(c, t, app, &hits);
        card_box(c, t, g, start, &mut hits);
        panel::leave(c);
        return hits;
    }

    if g.start {
        return paint_start(c, t, g, p, v, app, start, ai.as_ref());
    }

    // Top: the search, then a status line (clock + date, meters/network/battery).
    let date_f = panel::ui(t, t.fs_body, false);
    let clock_col = if t.accent_figures { t.accent } else { t.text };
    let sv = StatusView { load: &v.load, sys: v.sys.as_ref() };
    palette::paint_input(c, t, p, g.x + gap, g.y, g.w - 2.0 * gap, SEARCH_H, crate::dictate::mic(app));
    search_hits(app, g, gap, &mut hits);
    c.rect(g.x, g.y + SEARCH_H, g.w, t.border, t.line);
    let cy = g.y + SEARCH_H + STATUS_H / 2.0;
    let lx = g.x + gap + 8.0;
    // The clock, the date beside it in two lines (KC 2026-12-11, mockups/panel-notebook).
    let cf = panel::num(t, CLOCK_FS, false);
    let cw = c.text(lx, cy, &v.clock.0, cf, clock_col);
    let (day, rest) = v.clock.1.split_once(' ').unwrap_or((v.clock.1.as_str(), ""));
    let df = panel::ui(t, t.fs_small, false);
    let _ = date_f;
    let dx = lx + cw + 12.0;
    let dw = c.text(dx, cy - 8.0, day, df, t.text).max(c.text(dx, cy + 9.0, rest, df, t.muted));
    let status_left = panel::paint_status(c, t, &sv, g.x + g.w - gap - 8.0, cy);
    let sep_x = dx + dw + 18.0;
    c.rect(sep_x, cy - QUICK_W / 2.0, t.border.max(1.0), QUICK_W, t.line);
    // Quick settings (M14: the side column belongs to the agents): on/off switches as outlined
    // squares, then chips with a view (audio, network, Bluetooth): icon + short value, a click
    // opens the view, a right click or Space their quick action (mute, Wi-Fi, power). The
    // battery is a chip of the same shape at their end (no view).
    let mut qx = sep_x + 18.0;
    let mut chips = false;
    for (i, e) in v.quick.iter().enumerate() {
        let sel = p.area == Area::Left && p.left_sel == i;
        let chip = palette::quick_opens(e).then(|| quick_chip(app, e)).flatten();
        if chip.is_some() && !chips {
            chips = true;
            qx += 8.0;
        }
        let y0 = cy - QUICK_W / 2.0;
        let w = match &chip {
            Some(ch) => {
                let w = chip_width(c, t, ch);
                if qx + w > status_left - 16.0 {
                    break;
                }
                paint_chip(c, t, ch, qx, y0, w, sel);
                w
            }
            None => {
                if qx + QUICK_W > status_left - 16.0 {
                    break;
                }
                quick_button(c, t, e, qx, y0, sel);
                QUICK_W
            }
        };
        hits.push(qx, y0, w, QUICK_W, Hit::Quick(i));
        qx += w + 6.0;
    }
    if let Some(b) = v.sys.as_ref().and_then(|s| s.battery.as_ref()) {
        let low = !b.plugged && b.percent <= 15;
        let ch = Chip { glyph: panel::battery_icon(b.percent, b.charging), text: format!("{} %", b.percent), off: false, bad: low, badge: false };
        let w = chip_width(c, t, &ch);
        if qx + w <= status_left - 16.0 {
            paint_chip(c, t, &ch, qx, cy - QUICK_W / 2.0, w, false);
        }
    }
    c.rect(g.x, g.y + SEARCH_H + STATUS_H, g.w, t.border, t.line);

    // Body.
    let by = g.body_y() + gap;
    let bh = g.body_h() - 2.0 * gap;
    let keyboard_area = p.area;
    // Left: on the dashboard the workspaces (what they need, at most about half) and the
    // notifications under them; otherwise the main list with the notifications under it.
    // Right: the agents, the media player as one line under them (KC 2026-12-11).
    let dash = palette::dashboard(app, p);
    let feed_y = if dash {
        let st = &app.ui.ov;
        let wsel = if keyboard_area == Area::Ws { st.sel.as_ref() } else { None };
        let pad = t.pad + 6.0;
        let mark = c.mark();
        let ty = palette::main_section(c, t, mx, by, "Apps");
        let max_h = (bh * 0.55 - (ty - by)).max(60.0);
        let (wx, ww) = (mx + pad, mw - 2.0 * pad);
        let used = if app.core.config.panel.window_previews {
            crate::overview::paint(c, t, &st.ov, wsel, st.drag.as_ref(), wx, ty + 4.0, ww, max_h, &mut hits)
        } else {
            crate::overview::paint_list(c, t, &st.ov, wsel, st.drag.as_ref(), wx, ty + 4.0, ww, max_h, &mut hits)
        };
        let wh = (ty - by) + 4.0 + used + t.pad;
        c.under(mark, |c| block(c, t, mx, by, mw, wh));
        by + wh + gap
    } else {
        let main_h = bh - LOW_H.min(bh * 0.4) - gap;
        block(c, t, mx, by, mw, main_h);
        palette::paint_main(c, t, p, ai.as_ref(), None, mx, by, mw, main_h, &mut hits);
        by + main_h + gap
    };
    let feed_h = by + bh - feed_y;
    block(c, t, mx, feed_y, mw, feed_h);
    let items = ui::feed(app);
    let sel = if keyboard_area == Area::Right { v.sel } else { None };
    let mut fhits = Hits::default();
    panel::paint_feed(c, t, &items, sel, mx, feed_y, mw, feed_h, &v.ru, &app.ui.feed, &mut fhits);
    hits_extend(&mut hits, fhits);
    app.ui.feed_rect.set([mx, feed_y, mw, feed_h]);

    // Right: the agents, the media line at the bottom.
    let mut ah_total = bh;
    if let Some(m) = &v.ru.media {
        let mark = c.mark();
        let mut mh = Hits::default();
        if crate::viz::enabled(app) {
            // The visualizer's scene and the line on it are drawn last (paint_now).
            let h = panel::VIZ_H;
            let my = by + bh - h;
            block(c, t, rx, my, rw, h);
            app.ui.card.viz_geo.set(Some(panel::viz_geo(t, m, rx, my, rw, h)));
            ah_total = bh - h - gap;
        } else {
            // Painted once to learn its height, then placed at the bottom of the column.
            let h = panel::media_row(c, t, m, rx, by, rw, &mut Hits::default());
            c.discard(mark);
            let my = by + bh - h;
            let mark = c.mark();
            panel::media_row(c, t, m, rx, my, rw, &mut mh);
            c.under(mark, |c| block(c, t, rx, my, rw, h));
            hits_extend(&mut hits, mh);
            ah_total = bh - h - gap;
        }
    }
    block(c, t, rx, by, rw, ah_total);
    let all_agents = &app.core.agents.list;
    // The column below the title (section: title line at by + pad + 6, content 12 px under it).
    let (ty0, sel_a) = (by + t.pad + 18.0, if keyboard_area == Area::Right { app.ui.agent_sel } else { None });
    let ah = by + ah_total - ty0 - t.pad * 0.5 - crate::lanes::height(app);
    let (first, rows) = crate::agents::visible(app, all_agents, sel_a, ah);
    let (above, below) = (first, all_agents.len() - first - rows.len());
    let waiting = all_agents.iter().filter(|s| s.phase == crate::agents::Phase::NeedsYou).count();
    let mut cnt = match waiting {
        0 => all_agents.len().to_string(),
        w => format!("{} · {w} need you", all_agents.len()),
    };
    if above + below > 0 {
        cnt.push_str(&format!(" · {}{}scroll", if above > 0 { format!("↑{above} ") } else { String::new() }, if below > 0 { format!("↓{below} ") } else { String::new() }));
    }
    let lanes_n = app.core.lanes.list.len();
    if lanes_n > 0 {
        let l = format!("{lanes_n} {}", if lanes_n == 1 { "lane" } else { "lanes" });
        cnt = if all_agents.is_empty() { l } else { format!("{l} · {cnt}") };
    }
    let ty = section(c, t, rx, by, "Agents", Some(&cnt));
    // Agent lanes (B-196) on top, the user's own sessions below.
    let lanes_h = crate::lanes::paint(app, c, t, rx, ty, rw, &mut hits);
    let ty = ty + lanes_h;
    if all_agents.is_empty() {
        if lanes_n == 0 {
            let sf = panel::ui(t, t.fs_small, false);
            c.text(rx + t.pad, ty + 14.0, "No Claude Code sessions running · agent <task> starts a lane", sf, t.faint);
        }
    } else {
        app.ui.agent_rect.set([rx, by + lanes_h, rw, ah_total - lanes_h]);
        crate::agents::paint(app, c, t, all_agents, sel_a, &rows, rx, ty, rw, &mut hits);
    }

    // Footer: hints and the note.
    let fy = g.y + g.h - FOOT_H;
    c.rect(g.x, fy, g.w, t.border, t.line);
    let (mut hint, note, mut count) = palette::footer(p, ai.as_ref(), keyboard_area);
    // The dashboard lists nothing under the search: no "1–8 of 47".
    if dash {
        count.clear();
    }
    if keyboard_area == Area::Ws && app.ui.ov.armed.is_some() {
        hint = "del again closes the window · any other key keeps it".into();
    }
    if keyboard_area == Area::Right
        && app.ui.agent_sel.is_none()
        && app.ui.sel.and_then(|i| ui::feed(app).get(i).map(|it| ui::can_reply(app, &it.id))).unwrap_or(false)
    {
        hint = hint.replacen("enter open", "enter open · ctrl+enter reply", 1);
    }
    // The quick buttons have no labels: the selected one is named here.
    if keyboard_area == Area::Left
        && let Some(e) = v.quick.get(p.left_sel)
    {
        hint = match (palette::quick_opens(e), e.alt.is_some()) {
            (true, true) => format!("{} · {} · enter toggle · tab open · ←→ move · esc close", e.title, e.detail),
            (true, false) => format!("{} · {} · enter open · ←→ move · esc close", e.title, e.detail),
            _ => format!("{} · {} · enter toggle · ←→ move · esc close", e.title, e.detail),
        };
    }
    let ff = panel::ui(t, t.fs_small, false);
    let cy = fy + FOOT_H / 2.0;
    let mut right = g.x + g.w - gap - 8.0;
    if !count.is_empty() {
        let cw = c.measure(&count, ff);
        c.text(right - cw, cy, &count, ff, t.faint);
        right -= cw + 18.0;
    }
    match note {
        Some((s, err)) => {
            let s = panel::fit(c, &s, ff, right - g.x - 2.0 * gap);
            c.text(g.x + gap + 8.0, cy, &s, ff, if err { t.warn } else { t.accent });
        }
        None => {
            let s = panel::fit(c, &hint, ff, right - g.x - 2.0 * gap);
            c.text(g.x + gap + 8.0, cy, &s, ff, t.muted);
        }
    }

    hover_overlay(c, t, app, &hits);
    card_box(c, t, g, start, &mut hits);
    panel::leave(c);
    hits
}

/// Start page sizes (B-199 step 2, mockups/b199-views "Startseite").
const START_SEARCH_H: f32 = 64.0;
const START_SEARCH_W: f32 = 920.0;
const COCKPIT_W: f32 = 380.0;
const POWER_H: f32 = 52.0;
/// The System box's power buttons: icon, label, action.
const POWER: [(&str, &str, &str); 4] = [
    ("\u{f033e}", "Lock", "lock"),
    ("\u{f0343}", "Log out", "system.logout"),
    ("\u{f0709}", "Restart", "system.reboot"),
    ("\u{f0425}", "Shut down", "system.shutdown"),
];

/// The start page (B-199 step 2): the big search on top; left "Running" (every app as a tile)
/// with the agents under it, or the results while typing; right the day cockpit (System with
/// switches and power, music, notifications); the footer with hints.
#[allow(clippy::too_many_arguments)]
fn paint_start(c: &mut Canvas, t: &Theme, g: &Geo, p: &Palette, v: &View, app: &App, start: usize, ai: Option<&palette::AiView>) -> Hits {
    let mut hits = Hits::default();
    let small = g.w < 1300.0;
    let pad = if small { 16.0 } else { 28.0 };
    let gap = Geo::gap(t);
    // Search.
    let sw = (g.w - 2.0 * pad).min(START_SEARCH_W);
    let (sx, sy) = (g.x + ((g.w - sw) / 2.0).round(), g.y + pad);
    let sr = (t.radius * 1.1).min(16.0);
    c.rrect(sx, sy, sw, START_SEARCH_H, sr, t.surface_2);
    c.border(sx, sy, sw, START_SEARCH_H, sr, t.border.max(1.0), if p.area == Area::Main { t.accent } else { t.line_strong });
    palette::paint_input(c, t, p, sx, sy, sw, START_SEARCH_H, crate::dictate::mic(app));
    hits.push(sx, sy, sw, START_SEARCH_H, Hit::Search);
    if crate::dictate::mic(app).is_some() {
        hits.push(sx + sw - palette::MIC_W, sy + 4.0, palette::MIC_W, START_SEARCH_H - 8.0, Hit::Mic);
    }
    // Columns.
    let by = sy + START_SEARCH_H + pad * 0.75;
    let fy = g.y + g.h - FOOT_H;
    let bh = fy - by - pad * 0.5;
    let rw = if small { (g.w * 0.32).clamp(260.0, 340.0) } else { COCKPIT_W };
    let rx = g.x + g.w - pad - rw;
    let (mx, mw) = (g.x + pad, rx - gap - (g.x + pad));
    let area = p.area;

    // Left: Running + agents on the dashboard, else the results.
    if palette::dashboard(app, p) {
        let lanes_n = app.core.lanes.list.len();
        let agents = &app.core.agents.list;
        let with_agents = lanes_n > 0 || !agents.is_empty();
        let ty = palette::main_section(c, t, mx, by, "Running");
        let grid_max = if with_agents { (bh * 0.62 - (ty - by)).max(120.0) } else { by + bh - ty - 8.0 };
        let wsel = if area == Area::Ws { app.ui.ov.sel.as_ref() } else { None };
        let used = crate::overview::paint_grid(app, c, t, &app.ui.ov.ov, wsel, mx, ty + 6.0, mw, grid_max, &mut hits);
        if with_agents {
            let ay = ty + 6.0 + used + gap * 2.0;
            let ah_total = by + bh - ay;
            block(c, t, mx, ay, mw, ah_total);
            let sel_a = if area == Area::Right { app.ui.agent_sel } else { None };
            let ty0 = ay + t.pad + 18.0;
            let ah = ay + ah_total - ty0 - t.pad * 0.5 - crate::lanes::height(app);
            let (first, rows) = crate::agents::visible(app, agents, sel_a, ah);
            let (above, below) = (first, agents.len() - first - rows.len());
            let mut cnt = agents.len().to_string();
            if above + below > 0 {
                cnt.push_str(&format!(" · {}{}scroll", if above > 0 { format!("↑{above} ") } else { String::new() }, if below > 0 { format!("↓{below} ") } else { String::new() }));
            }
            if lanes_n > 0 {
                let l = format!("{lanes_n} {}", if lanes_n == 1 { "lane" } else { "lanes" });
                cnt = if agents.is_empty() { l } else { format!("{l} · {cnt}") };
            }
            let ty = section(c, t, mx, ay, "Agents", Some(&cnt));
            let lanes_h = crate::lanes::paint(app, c, t, mx, ty, mw, &mut hits);
            if !agents.is_empty() {
                app.ui.agent_rect.set([mx, ay + lanes_h, mw, ah_total - lanes_h]);
                crate::agents::paint(app, c, t, agents, sel_a, &rows, mx, ty + lanes_h, mw, &mut hits);
            }
        }
    } else {
        block(c, t, mx, by, mw, bh);
        palette::paint_main(c, t, p, ai, None, mx, by, mw, bh, &mut hits);
    }

    // Right: the day cockpit. System: switches and chips (wrapping), then the power buttons.
    let mark = c.mark();
    let sy0 = section(c, t, rx, by, "System", None);
    let inner = rw - 2.0 * t.pad;
    let (x0, mut qx, mut qy) = (rx + t.pad, rx + t.pad, sy0 + 2.0);
    for (i, e) in v.quick.iter().enumerate() {
        let sel = area == Area::Left && p.left_sel == i;
        let chip = palette::quick_opens(e).then(|| quick_chip(app, e)).flatten();
        let w = match &chip {
            Some(ch) => chip_width(c, t, ch).min(inner),
            None => QUICK_W,
        };
        if qx + w > x0 + inner && qx > x0 {
            qx = x0;
            qy += QUICK_W + 6.0;
        }
        match &chip {
            Some(ch) => paint_chip(c, t, ch, qx, qy, w, sel),
            None => quick_button(c, t, e, qx, qy, sel),
        }
        hits.push(qx, qy, w, QUICK_W, Hit::Quick(i));
        qx += w + 6.0;
    }
    if let Some(b) = v.sys.as_ref().and_then(|s| s.battery.as_ref()) {
        let ch = Chip { glyph: panel::battery_icon(b.percent, b.charging), text: format!("{} %", b.percent), off: false, bad: !b.plugged && b.percent <= 15, badge: false };
        let w = chip_width(c, t, &ch);
        if qx + w > x0 + inner && qx > x0 {
            qx = x0;
            qy += QUICK_W + 6.0;
        }
        paint_chip(c, t, &ch, qx, qy, w, false);
    }
    let py = qy + QUICK_W + 10.0;
    let pw = ((inner - 3.0 * 6.0) / 4.0).floor();
    let ifn = panel::icon(16.0);
    let lf = panel::ui(t, t.fs_small, false);
    for (k, (icon, label, call)) in POWER.iter().enumerate() {
        let bx = x0 + k as f32 * (pw + 6.0);
        let r = (t.radius * 0.6).min(10.0);
        c.rrect(bx, py, pw, POWER_H, r, t.surface_2);
        c.border(bx, py, pw, POWER_H, r, t.border.max(1.0), t.line);
        let iw = c.measure(icon, ifn);
        c.text(bx + (pw - iw) / 2.0, py + 17.0, icon, ifn, t.text);
        let l = panel::fit(c, label, lf, pw - 6.0);
        let lw = c.measure(&l, lf);
        c.text(bx + (pw - lw) / 2.0, py + POWER_H - 14.0, &l, lf, t.muted);
        hits.push(bx, py, pw, POWER_H, Hit::Power(call));
    }
    let sys_h = py + POWER_H + t.pad - by;
    c.under(mark, |c| block(c, t, rx, by, rw, sys_h));
    let mut cy = by + sys_h + gap;
    // Music.
    if let Some(m) = &v.ru.media {
        let mark = c.mark();
        let mut mh = Hits::default();
        let h = panel::media_row(c, t, m, rx, cy, rw, &mut mh);
        c.under(mark, |c| block(c, t, rx, cy, rw, h));
        hits_extend(&mut hits, mh);
        cy += h + gap;
    }
    // Notifications: the rest of the column.
    let feed_h = (by + bh - cy).max(0.0);
    if feed_h > 60.0 {
        block(c, t, rx, cy, rw, feed_h);
        let items = ui::feed(app);
        let sel = if area == Area::Right && app.ui.agent_sel.is_none() { v.sel } else { None };
        let mut fhits = Hits::default();
        panel::paint_feed(c, t, &items, sel, rx, cy, rw, feed_h, &v.ru, &app.ui.feed, &mut fhits);
        hits_extend(&mut hits, fhits);
        app.ui.feed_rect.set([rx, cy, rw, feed_h]);
    }

    // Footer: hints and the note.
    let (mut hint, note, _) = palette::footer(p, ai, area);
    if area == Area::Ws && app.ui.ov.armed.is_some() {
        hint = "del again closes the app · any other key keeps it".into();
    }
    let ff = panel::ui(t, t.fs_small, false);
    let cyf = fy + FOOT_H / 2.0;
    match note {
        Some((s, err)) => {
            let s = panel::fit(c, &s, ff, g.w - 2.0 * pad);
            c.text(g.x + pad, cyf, &s, ff, if err { t.warn } else { t.accent });
        }
        None => {
            let s = panel::fit(c, &hint, ff, g.w - 2.0 * pad);
            c.text(g.x + pad, cyf, &s, ff, t.faint);
        }
    }
    hover_overlay(c, t, app, &hits);
    card_box(c, t, g, start, &mut hits);
    panel::leave(c);
    hits
}

/// The search field and, with dictation on, its microphone at the right end.
fn search_hits(app: &App, g: &Geo, gap: f32, hits: &mut Hits) {
    hits.push(g.x + gap, g.y, g.w - 2.0 * gap, SEARCH_H, Hit::Search);
    if crate::dictate::mic(app).is_some() {
        hits.push(g.x + g.w - gap - palette::MIC_W, g.y + 4.0, palette::MIC_W, SEARCH_H - 8.0, Hit::Mic);
    }
}

/// What reacts to a click: everything but the card's background and the AI's text lines.
fn clickable(h: &Hit) -> bool {
    !matches!(h, Hit::Open | Hit::Search | Hit::AiLine(_))
}

/// A light veil over the clickable region under the pointer.
fn hover_overlay(c: &mut Canvas, t: &Theme, app: &App, hits: &Hits) {
    if app.ui.card.hover.is_none() {
        return;
    }
    let Some(p) = app.pointer_at.as_ref().filter(|p| p.role == Role::Card) else { return };
    let Some((r, _)) = hits.at_rect(p.x as f32, p.y as f32).filter(|(_, h)| clickable(h)) else { return };
    c.rrect(r[0], r[1], r[2], r[3], (t.radius * 0.6).min(8.0), Rgba(t.text.0, t.text.1, t.text.2, 34));
}

/// The pointer moved over the card (x < 0: it left): the hand cursor and the highlight follow
/// the clickable region under it; repaints only when that region changes.
pub fn hover(app: &mut App, x: f32, y: f32) {
    let r = app.hits(&Role::Card).and_then(|h| h.at_rect(x, y)).filter(|(_, h)| clickable(h)).map(|(r, _)| r);
    app.set_hand(r.is_some());
    if r != app.ui.card.hover {
        app.ui.card.hover = r;
        if is_open(app) {
            refresh_soon(app);
        }
    }
}

/// The card box beneath everything painted since `start`.
fn card_box(c: &mut Canvas, t: &Theme, g: &Geo, start: usize, hits: &mut Hits) {
    if g.start {
        // The start page: a calm veil over the luneo surface behind it (its picture shows through).
        let s = t.surface;
        c.under(start, |c| c.rect(g.x, g.y, g.w, g.h, Rgba(s.0, s.1, s.2, 150)));
        hits.push_under(g.x, g.y, g.w, g.h, Hit::Open);
        return;
    }
    let r = (t.radius * 1.25).min(20.0);
    c.under(start, |c| {
        if let Some(s) = t.shadow {
            c.shadow(g.x, g.y + s.dy, g.w, g.h, r, s.blur * 0.5, s.color);
        }
        c.rrect(g.x, g.y, g.w, g.h, r, t.surface);
        c.border(g.x, g.y, g.w, g.h, r, t.border.max(1.0), t.line_strong);
    });
    hits.push_under(g.x, g.y, g.w, g.h, Hit::Open);
}

fn hits_extend(into: &mut Hits, from: Hits) {
    for (r, h) in from.into_vec() {
        into.push(r[0], r[1], r[2], r[3], h);
    }
}

/// A quick setting as an icon button (status line); its name shows in the footer when selected.
/// Same shape as the chips beside it: "on" shows as an accent icon and edge (KC 2026-12-11: the
/// filled squares looked restless).
fn quick_button(c: &mut Canvas, t: &Theme, e: &palette::Entry, x: f32, y: f32, sel: bool) {
    let on = e.on;
    let r = t.radius.min(6.0);
    let (bg, fg, line) = if on { (t.surface, t.accent, t.accent) } else { (t.surface, t.muted, t.line_strong) };
    c.rrect(x, y, QUICK_W, QUICK_W, r, bg);
    c.border(x, y, QUICK_W, QUICK_W, r, t.border.max(1.0), line);
    if sel {
        c.border(x - 3.0, y - 3.0, QUICK_W + 6.0, QUICK_W + 6.0, r + 2.0, 2.0, t.accent);
    }
    let g = palette::entry_glyph(e);
    let gf = panel::icon(16.0);
    let gw = c.measure(g, gf);
    c.text(x + (QUICK_W - gw) / 2.0, y + QUICK_W / 2.0, g, gf, fg);
}

/// A chip of the status line: what it shows.
struct Chip {
    glyph: String,
    text: String,
    /// Switched off (muted, Bluetooth off): icon and text recede.
    off: bool,
    /// Something wrong (offline): warning colour.
    bad: bool,
    /// A small shield after the icon (VPN up).
    badge: bool,
}

/// The chip of a quick entry that opens a view.
fn quick_chip(app: &App, e: &palette::Entry) -> Option<Chip> {
    match e.key.as_str() {
        "menu:audio" => {
            let l = app.core.audio.as_ref().and_then(|a| a.level(crate::audio::Target::Output))?;
            Some(if l.muted {
                Chip { glyph: "\u{f0581}".into(), text: "muted".into(), off: true, bad: false, badge: false }
            } else {
                Chip { glyph: "\u{f057e}".into(), text: format!("{} %", l.percent), off: false, bad: false, badge: false }
            })
        }
        "menu:network" => {
            let wifi_off = app.core.network.as_ref().is_some_and(|n| n.radio.iface.is_some() && !n.radio.enabled);
            let (glyph, text, bad, vpn) = panel::net_chip(app.core.sysbus.as_ref().map(|s| &s.state), wifi_off);
            Some(Chip { glyph: glyph.into(), text, off: false, bad, badge: vpn })
        }
        "menu:bluetooth" => {
            let b = app.core.bluetooth.as_ref()?;
            let powered = b.adapter.as_ref().is_some_and(|a| a.powered);
            let dev = b.devices.iter().find(|d| d.connected).map(|d| d.name.clone());
            Some(match (powered, dev) {
                (true, Some(d)) => Chip { glyph: "\u{f00b1}".into(), text: d, off: false, bad: false, badge: false },
                (true, None) => Chip { glyph: "\u{f00af}".into(), text: "on".into(), off: false, bad: false, badge: false },
                (false, _) => Chip { glyph: "\u{f00b2}".into(), text: "off".into(), off: true, bad: false, badge: false },
            })
        }
        _ => None,
    }
}

const CHIP_TEXT_MAX: f32 = 130.0;

fn chip_width(c: &mut Canvas, t: &Theme, ch: &Chip) -> f32 {
    let tf = panel::ui(t, t.fs_small, false);
    let text = panel::fit(c, &ch.text, tf, CHIP_TEXT_MAX);
    let badge = if ch.badge { c.measure(panel::VPN_GLYPH, panel::icon(14.0)) + 3.0 } else { 0.0 };
    9.0 + c.measure(&ch.glyph, panel::icon(16.0)) + badge + 7.0 + c.measure(&text, tf) + 11.0
}

fn paint_chip(c: &mut Canvas, t: &Theme, ch: &Chip, x: f32, y: f32, w: f32, sel: bool) {
    let r = t.radius.min(6.0);
    let line = if ch.bad { t.warn } else { t.line_strong };
    c.rrect(x, y, w, QUICK_W, r, t.surface);
    c.border(x, y, w, QUICK_W, r, t.border.max(1.0), line);
    if sel {
        c.border(x - 3.0, y - 3.0, w + 6.0, QUICK_W + 6.0, r + 2.0, 2.0, t.accent);
    }
    let cy = y + QUICK_W / 2.0;
    let (gcol, tcol) = if ch.bad { (t.warn, t.warn) } else if ch.off { (t.faint, t.muted) } else { (t.accent, t.text) };
    let mut tx = x + 9.0;
    tx += c.text(tx, cy, &ch.glyph, panel::icon(16.0), gcol);
    if ch.badge {
        tx += 3.0;
        tx += c.text(tx, cy, panel::VPN_GLYPH, panel::icon(14.0), t.accent);
    }
    tx += 7.0;
    let tf = panel::ui(t, t.fs_small, false);
    let text = panel::fit(c, &ch.text, tf, CHIP_TEXT_MAX);
    c.text(tx, cy, &text, tf, tcol);
}

#[allow(dead_code)]
fn tile(c: &mut Canvas, t: &Theme, e: &palette::Entry, x: f32, y: f32, w: f32, sel: bool) {
    let on = e.on;
    let r = t.radius;
    let (bg, fg, sub) = if on { (t.accent, t.on_accent, t.on_accent) } else { (t.surface, t.text, t.muted) };
    c.rrect(x, y, w, TILE_H, r, bg);
    c.border(x, y, w, TILE_H, r, t.border.max(1.0), if on { t.accent } else { t.line });
    if sel {
        c.border(x - 3.0, y - 3.0, w + 6.0, TILE_H + 6.0, r + 2.0, 2.0, t.accent);
    }
    let cy = y + TILE_H / 2.0;
    let g = palette::entry_glyph(e);
    let gf = panel::icon(16.0);
    let gw = c.measure(g, gf);
    c.text(x + 12.0 + (20.0 - gw) / 2.0, cy, g, gf, if on { t.on_accent } else { t.muted });
    let tx = x + 42.0;
    let tf = panel::ui(t, t.fs_body, true);
    let sf = panel::ui(t, t.fs_small, false);
    let title = panel::fit(c, &e.title, tf, w - 50.0);
    c.text(tx, cy - 8.0, &title, tf, fg);
    let d = panel::fit(c, &e.detail, sf, w - 50.0);
    c.text(tx, cy + 9.0, &d, sf, sub);
}

// ---------------------------------------------------------------------------------------------
// Input

/// The card's clickable rows as agents see them (panel:rows): list rows and agent sessions with
/// a stable `ref` (mouse tools resolve it to the row's place at the moment of the click) and
/// their global logical rectangle.
pub fn rows(app: &App) -> Vec<Json> {
    // The hits of a closed (or not yet repainted) card are stale: a click there would land in
    // whatever window is underneath now.
    if !palette::is_open(app) || !app.surface_shown(&Role::Card) {
        return Vec::new();
    }
    let (Some(hits), Some((gx, gy))) = (app.hits(&Role::Card), app.surface_global(&Role::Card)) else { return Vec::new() };
    let mut out = Vec::new();
    let quick = palette::quick_entries(app);
    let quick_name = |i: usize| quick.get(i).map(|e| (e.key.trim_start_matches("menu:").to_string(), e.title.clone()));
    let agent = |pid: i64| app.core.agents.list.iter().find(|s| s.pid == pid);
    let clients = crate::wmc::clients(app);
    let window = |a: &str| clients.iter().find(|c| c.address == a).map_or_else(|| format!("Window {a}"), |c| format!("{} \"{}\"", c.class, c.title));
    for (r, h) in hits.regions() {
        let rect = json!([(gx + r[0] as f64).round(), (gy + r[1] as f64).round(), r[2].round(), r[3].round()]);
        let mut push = |rf: String, title: String, group: &str, extra: Json| {
            let mut v = json!({ "ref": rf, "title": title, "group": group, "rect": rect });
            if let (Some(m), Some(e)) = (v.as_object_mut(), extra.as_object()) {
                m.extend(e.clone());
            }
            out.push(v);
        };
        match h {
            Hit::Row(i) => {
                if let Some((key, title, group, sel)) = palette::row_info(app, *i) {
                    push(format!("panel:row:{key}"), title, &group, json!({ "selected": sel }));
                }
            }
            Hit::Agent(pid) => {
                if let Some(s) = agent(*pid) {
                    push(format!("panel:agent:{}", s.name), s.name.clone(), "Agents", json!({ "dir": s.dir }));
                }
            }
            Hit::AgentBtn(pid, b) => {
                if let Some(s) = agent(*pid) {
                    let l = b.label();
                    push(format!("panel:agent:{}:{}", s.name, l.to_lowercase()), format!("{l} ({})", s.name), "Agents", json!({}));
                }
            }
            Hit::Lane(id) => {
                if let Some(l) = app.core.lanes.list.iter().find(|l| l.id == *id) {
                    push(format!("panel:lane:{id}"), format!("lane {}: {}", l.name(), l.task), "Agents", json!({ "phase": l.phase.label() }));
                }
            }
            Hit::LaneBtn(id, b) => {
                let l = b.label();
                push(format!("panel:lane:{id}:{}", l.to_lowercase()), format!("{l} (lane {id})"), "Agents", json!({}));
            }
            Hit::Search => push("panel:search".into(), "Search field".into(), "Search", json!({})),
            Hit::Mic => push(
                "panel:mic".into(),
                "Dictate: empty field = AI request, a mode = search, an open reply = the reply".into(),
                "Search",
                json!({ "recording": crate::dictate::mic(app) == Some(true) }),
            ),
            Hit::Quick(i) => {
                if let Some((k, title)) = quick_name(*i) {
                    let opens = palette::quick_entries(app).get(*i).is_some_and(palette::quick_opens);
                    if opens {
                        // A chip opens its view; `:open` stays as an alias of older clients.
                        push(format!("panel:quick:{k}:open"), format!("{title} (open its view)"), "Quick settings", json!({}));
                    }
                    push(format!("panel:quick:{k}"), title, "Quick settings", json!({}));
                }
            }
            Hit::QuickMenu(i) => {
                if let Some((k, title)) = quick_name(*i) {
                    push(format!("panel:quick:{k}:open"), format!("{title} (open its view)"), "Quick settings", json!({}));
                }
            }
            Hit::Level(i, ..) => {
                if let Some((key, title, group, _)) = palette::row_info(app, *i) {
                    let note = "a click at the centre sets 50 %; ref panel:level:<key>@N clicks at N %";
                    push(format!("panel:level:{key}"), format!("{title} volume"), &group, json!({ "note": note }));
                }
            }
            Hit::Workspace(id) => push(format!("panel:workspace:{id}"), format!("Monitor view {id}"), "Apps", json!({ "id": id })),
            Hit::OvWin(a) => push(format!("panel:window:{a}"), window(a), "Overview", json!({})),
            Hit::Media(cmd) => {
                let n = format!("{cmd:?}").to_lowercase();
                push(format!("panel:media:{n}"), n, "Media", json!({}));
            }
            Hit::Item(id) => push(format!("panel:item:{id}"), format!("Notification {id}"), "Notifications", json!({})),
            Hit::Dismiss(id) => push(format!("panel:dismiss:{id}"), format!("Dismiss {id}"), "Notifications", json!({})),
            Hit::Reply(id) => push(format!("panel:reply:{id}"), format!("Reply to {id}"), "Notifications", json!({})),
            Hit::Action(id, k) => push(format!("panel:action:{id}:{k}"), format!("Action {k}"), "Notifications", json!({})),
            Hit::ClearAll => push("panel:clear_all".into(), "Clear all".into(), "Notifications", json!({})),
            Hit::QuietFold => push("panel:quiet".into(), "Quiet notifications (fold)".into(), "Notifications", json!({})),
            Hit::Summarize => push("panel:summarize".into(), "Summarize".into(), "Notifications", json!({})),
            Hit::SetupNav(i) => {
                if let Some((id, label)) = crate::setup::nav_info(*i) {
                    push(format!("panel:setup:{id}"), label.into(), "Setup", json!({}));
                }
            }
            Hit::SetupRow(i) => push(format!("panel:setup_row:{i}"), format!("Setup row {i}"), "Setup", json!({})),
            _ => {}
        }
    }
    out
}

/// A `panel:…` ref (from panel:rows) → the centre of that row now (global logical). A level ref
/// with `@N` (panel:level:<key>@35) points at N % of its bar.
/// How long after an agent's input panel refs and panel:rows give the card to settle: a click
/// that closes the panel and opens it again in another mode (Theme picker), or a mode switch
/// whose rows appear with the next paint.
const SETTLE_AFTER_INPUT: Duration = Duration::from_millis(1200);

/// Runs `f` with the result of `get` once it succeeds, or with its error when the card isn't
/// expected to change: no agent input was that recent and no panel is on its way to the screen
/// (polls every 50 ms, at most [`SETTLE_AFTER_INPUT`]).
pub fn settled<T: 'static>(
    app: &mut App,
    get: impl Fn(&App) -> Result<T, String> + 'static,
    f: impl FnOnce(&mut App, Result<T, String>) + 'static,
) {
    settle_poll(app, Instant::now() + SETTLE_AFTER_INPUT, get, f);
}

fn settle_poll<T: 'static>(
    app: &mut App,
    until: Instant,
    get: impl Fn(&App) -> Result<T, String> + 'static,
    f: impl FnOnce(&mut App, Result<T, String>) + 'static,
) {
    let r = get(app);
    let recent = crate::capture::control::since_input(app).is_some_and(|d| d < SETTLE_AFTER_INPUT);
    let opening = palette::is_open(app) && !app.surface_shown(&Role::Card);
    if r.is_ok() || !(recent || opening) || Instant::now() >= until {
        return f(app, r);
    }
    crate::capture::control::later(app, Duration::from_millis(50), move |app| settle_poll(app, until, get, f));
}

pub fn ref_point(app: &App, r: &str) -> Result<(f64, f64), String> {
    let (base, pct) = match r.rsplit_once('@') {
        Some((b, n)) if r.starts_with("panel:level:") => {
            (b, Some(n.trim_end_matches('%').parse::<f64>().map_err(|_| format!("{r}: @ takes a percentage"))?.clamp(0.0, 100.0)))
        }
        _ => (r, None),
    };
    let row = rows(app).into_iter().find(|v| v["ref"] == base).ok_or_else(|| {
        if palette::is_open(app) {
            format!("{base} is not on screen now (scrolled away, filtered out or gone): read panel:rows again")
        } else {
            "the panel is closed".to_string()
        }
    })?;
    let f = |i: usize| row["rect"][i].as_f64().unwrap_or(0.0);
    let (x, y) = (f(0) + f(2) / 2.0, f(1) + f(3) / 2.0);
    let Some(pct) = pct else { return Ok((x, y)) };
    // The bar inside the level's region (the region adds 8 px on each side).
    let (bx, bw) = (f(0) + 8.0, (f(2) - 16.0).max(1.0));
    Ok((bx + bw * pct / 100.0, y))
}

/// A right click on the card: a status chip's quick action (mute, Wi-Fi, Bluetooth power).
pub fn right_click(app: &mut App, x: f32, y: f32) {
    match app.hits(&Role::Card).and_then(|h| h.at(x, y)).cloned() {
        Some(Hit::Quick(i)) => {
            if let Some(p) = app.ui.pal.open.as_mut() {
                p.area = Area::Left;
                p.left_sel = i;
            }
            run_quick(app, i, true);
        }
        // C1: a message's actions.
        Some(Hit::ChatMsg(id) | Hit::ChatMedia(id)) => {
            crate::chats::menu_on(app, &id);
            refresh(app);
        }
        // A notification (`[notify] right_click`): remove it, or its menu.
        Some(Hit::Item(id)) => match app.core.config.notify.right_click.as_str() {
            "dismiss" => crate::ui::dismiss(app, &id),
            "menu" => crate::ui::open_menu(app, &id),
            _ => {}
        },
        _ => {}
    }
}

/// A click on the card.
pub fn click(app: &mut App, x: f32, y: f32) {
    match app.hits(&Role::Card).and_then(|h| h.at(x, y)).cloned() {
        Some(Hit::Row(i)) => palette::click_row(app, i),
        Some(Hit::AiLine(i)) => palette::click_ai_line(app, i),
        Some(Hit::Workspace(id)) => {
            focus_workspace(app, id);
        }
        Some(Hit::OvWin(a)) => crate::overview::press(app, a, x, y),
        Some(Hit::OvMin(a)) => crate::overview::click_min(app, a),
        Some(Hit::Agent(pid)) => crate::agents::jump(app, pid),
        Some(Hit::AgentBtn(pid, b)) => crate::agents::press(app, pid, b),
        Some(Hit::LaneBtn(id, b)) => crate::lanes::press(app, id, b),
        Some(Hit::Quick(i)) => {
            if let Some(p) = app.ui.pal.open.as_mut() {
                p.area = Area::Left;
                p.left_sel = i;
            }
            // A switch switches, a chip opens its view (its quick action: right click or Space).
            run_quick(app, i, false);
        }
        Some(Hit::Level(i, bx, bw)) => palette::level_press(app, i, x, bx, bw),
        Some(Hit::QuickMenu(i)) => {
            if let Some(p) = app.ui.pal.open.as_mut() {
                p.area = Area::Left;
                p.left_sel = i;
            }
            run_quick(app, i, false);
        }
        Some(Hit::Open) => {}
        Some(Hit::Power(name)) => close_then(app, luneo_proto::Call { name: name.into(), params: json!({}) }),
        Some(Hit::Mic) => {
            crate::dictate::mic_toggle(app);
            refresh(app);
        }
        Some(Hit::Search) => {
            if let Some(p) = app.ui.pal.open.as_mut()
                && p.area != Area::Main
            {
                p.area = Area::Main;
                refresh(app);
            }
        }
        Some(h @ (Hit::SetupNav(_) | Hit::SetupRow(_) | Hit::SetupToggle(_) | Hit::SetupMenu(_) | Hit::SetupMon(_) | Hit::SetupField(_))) => {
            crate::setup::click(app, &h, x, y);
            refresh(app);
        }
        Some(h @ (Hit::ViewerClose | Hit::ViewerPrev | Hit::ViewerNext | Hit::ViewerPlay | Hit::ViewerSeek)) => {
            let h = h.clone();
            crate::chatview::click(app, &h);
        }
        Some(h @ (Hit::ChatRow(..) | Hit::ChatInput | Hit::ChatVoice | Hit::ChatSuggest | Hit::ChatMedia(_) | Hit::ChatMsg(_) | Hit::ChatAttach(_) | Hit::ChatShrink(_) | Hit::ChatSendFiles | Hit::ChatEmoji | Hit::ChatFile | Hit::ChatEmojiCell(_) | Hit::ChatEmojiPanel | Hit::ChatPop(_))) => {
            crate::chats::press(app, &h, x, y);
            refresh(app);
        }
        Some(h) => ui::feed_hit(app, h),
        // Shadow room around the card: outside.
        None => close(app),
    }
}

fn focus_workspace(app: &mut App, id: i64) {
    let st = &app.core.wm;
    let Some(w) = st.apps.iter().copied().find(|a| st.windows.iter().any(|w| w.id == *a && w.workspace as i64 == id)) else { return close(app) };
    let c = luneo_proto::Call { name: "window.focus".into(), params: json!({ "address": crate::wmc::addr(w) }) };
    if let Err(e) = actions::run(app, c, false, false, true) {
        eprintln!("luneod: workspace {id}: {}", e.message);
    }
    close(app);
}

/// Runs quick setting `i`: toggles stay open (the tile shows the new state), the audio output
/// opens its list in the main area.
fn run_quick(app: &mut App, i: usize, toggle: bool) {
    palette::run_quick(app, i, toggle);
    refresh(app);
}

/// Keys of the open card.
pub fn key(app: &mut App, k: KeyIn) {
    // Notification reply field and menu take the keys first.
    if ui::reply_key(app, &k) || ui::menu_key(app, &k) {
        refresh(app);
        return;
    }
    let Some(p) = app.ui.pal.open.as_ref() else { return };
    // A hidden input (an API key from Setup → AI) takes the keys before any mode.
    if palette::secret_open(app) {
        palette::key(app, k);
        refresh(app);
        return;
    }
    // F1 anywhere in the panel: the keys of this view (not while Setup records a key combination).
    if k.sym == Keysym::F1 && !k.ctrl && !k.alt && !k.shift && p.mode != palette::Mode::Keys && !crate::setup_keys::recording(app) {
        palette::show_keys(app);
        refresh(app);
        return;
    }
    if p.mode == palette::Mode::Chats {
        if crate::chats::key(app, &k) {
            refresh(app);
        } else {
            let before = palette::query_of(app);
            palette::key(app, k);
            if palette::query_of(app) != before {
                crate::chats::query_changed(app);
                refresh(app);
            }
        }
        return;
    }
    if p.mode == palette::Mode::Setup {
        if crate::setup::key(app, &k) {
            refresh(app);
        } else {
            let before = palette::query_of(app);
            palette::key(app, k);
            if palette::query_of(app) != before {
                crate::setup::query_changed(app);
                refresh(app);
            }
        }
        return;
    }
    let area = p.area;
    if area == Area::Ws && !palette::sub_open(app) && crate::overview::key(app, &k) {
        feed_follow(app);
        refresh(app);
        return;
    }
    let typed = k.text.as_deref().is_some_and(|t| !t.is_empty() && !t.chars().any(char::is_control))
        && !k.ctrl
        && !k.alt
        // Space toggles a quick settings tile.
        && !(area == Area::Left && k.sym == Keysym::space);
    if area != Area::Main && !typed && area_key(app, area, &k) {
        feed_follow(app);
        refresh(app);
        return;
    }
    if area != Area::Main
        && let Some(p) = app.ui.pal.open.as_mut()
    {
        // Typing (or an unhandled key) goes back to the search and the main list.
        p.area = Area::Main;
        app.ui.sel = None;
        app.ui.agent_sel = None;
    }
    if palette::dashboard(app, app.ui.pal.open.as_deref().expect("open")) && dash_key(app, &k) {
        refresh(app);
        return;
    }
    palette::key(app, k);
}

/// Keys in the search field on the dashboard (nothing is listed under the empty search since
/// 2026-12-11): ↑↓ go to the workspaces, → to the agents and notifications; Enter and Tab do
/// nothing (they would act on an invisible row). True: handled.
fn dash_key(app: &mut App, k: &KeyIn) -> bool {
    let first = crate::overview::first_target(app);
    let area = match k.sym {
        Keysym::Right => Area::Right,
        Keysym::Up | Keysym::Down if first.is_some() => Area::Ws,
        Keysym::Down => Area::Right,
        Keysym::Up | Keysym::Return | Keysym::KP_Enter | Keysym::Tab => return true,
        _ => return false,
    };
    if let Some(p) = app.ui.pal.open.as_mut() {
        p.area = area;
    }
    if area == Area::Right {
        first_feed(app);
    } else {
        app.ui.ov.sel = first;
    }
    true
}

/// Logical px per wheel unit over the notifications (as in the chat view).
const FEED_WHEEL_PX: f32 = 4.0;

/// Eases the notifications' offset towards its target, one step per frame.
fn feed_animate(app: &mut App) {
    if app.ui.feed.animating.get() {
        return;
    }
    app.ui.feed.animating.set(true);
    let r = app.handle().insert_source(calloop::timer::Timer::immediate(), |_, _, app: &mut App| {
        let f = &app.ui.feed;
        let target = f.target.get().min(f.max.get().max(0.0));
        let d = target - f.scroll.get();
        if d.abs() < 0.75 || !palette::is_open(app) {
            f.scroll.set(target);
            f.animating.set(false);
            refresh(app);
            return calloop::timer::TimeoutAction::Drop;
        }
        f.scroll.set(f.scroll.get() + d * 0.35);
        refresh(app);
        calloop::timer::TimeoutAction::ToDuration(std::time::Duration::from_millis(16))
    });
    if r.is_err() {
        app.ui.feed.animating.set(false);
        app.ui.feed.scroll.set(app.ui.feed.target.get());
    }
}

/// Scrolls the notifications (smoothly) so that the selected one is in view.
fn feed_follow(app: &mut App) {
    let Some(sel) = app.ui.sel else { return };
    let f = &app.ui.feed;
    let Some(&(_, top, h)) = f.rows.borrow().iter().find(|r| r.0 == sel) else { return };
    let (view, cur) = (f.view.get(), f.target.get());
    let t = if top < cur { top } else if top + h > cur + view { top + h - view } else { return };
    f.target.set(t.clamp(0.0, f.max.get().max(0.0)));
    feed_animate(app);
}

/// Selects the first feed row (none: stays on the empty feed).
/// Selects the top of the right column: the first agent session, else the first feed row.
pub fn first_feed(app: &mut App) {
    if app.core.agents.list.is_empty() {
        app.ui.agent_sel = None;
        app.ui.sel = (ui::feed_len(app) > 0).then_some(0);
    } else {
        app.ui.agent_sel = Some(0);
        app.ui.agent_btn = 0;
        app.ui.sel = None;
    }
}

/// Keys on the agents column. Tab / Shift+Tab move between the card's buttons, Enter presses
/// the focused one (Jump by default). True: handled.
fn agent_key(app: &mut App, i: usize, k: &KeyIn) -> bool {
    let na = app.core.agents.list.len();
    let i = i.min(na.saturating_sub(1));
    let btns = app.core.agents.list.get(i).map(|s| crate::agents::buttons(app, s)).unwrap_or_default();
    let nb = btns.len().max(1);
    let shift = k.shift;
    match k.sym {
        Keysym::Up if i > 0 => {
            app.ui.agent_sel = Some(i - 1);
            app.ui.agent_btn = 0;
        }
        Keysym::Up => {}
        Keysym::Down if i + 1 < na => {
            app.ui.agent_sel = Some(i + 1);
            app.ui.agent_btn = 0;
        }
        // Past the last session: the notifications (under the main area).
        Keysym::Down if ui::feed_len(app) > 0 => {
            app.ui.agent_sel = None;
            app.ui.sel = Some(0);
        }
        Keysym::Down => {}
        Keysym::Tab | Keysym::ISO_Left_Tab if shift || k.sym == Keysym::ISO_Left_Tab => {
            app.ui.agent_btn = (app.ui.agent_btn + nb - 1) % nb;
        }
        Keysym::Tab | Keysym::Right => app.ui.agent_btn = (app.ui.agent_btn + 1) % nb,
        Keysym::Left if app.ui.agent_btn > 0 => app.ui.agent_btn -= 1,
        Keysym::Left => {
            app.ui.agent_sel = None;
            if let Some(p) = app.ui.pal.open.as_mut() {
                p.area = Area::Main;
            }
        }
        Keysym::Return | Keysym::KP_Enter => {
            if let Some(pid) = app.core.agents.list.get(i).map(|s| s.pid) {
                let b = btns.get(app.ui.agent_btn).copied().unwrap_or(crate::agents::Btn::Jump);
                crate::agents::press(app, pid, b);
            }
        }
        Keysym::Escape => close(app),
        _ => return false,
    }
    true
}

/// Keys while the selection is outside the main list. True: handled.
fn area_key(app: &mut App, area: Area, k: &KeyIn) -> bool {
    let nq = palette::quick_entries(app).len();
    let n = ui::feed_len(app);
    let set = |app: &mut App, a: Area| {
        if let Some(p) = app.ui.pal.open.as_mut() {
            p.area = a;
        }
    };
    match area {
        Area::Ws => return crate::overview::key(app, k),
        Area::Left => {
            // One row of icon buttons in the status line (M14).
            let cols = nq.max(1);
            let i = app.ui.pal.open.as_ref().map_or(0, |p| p.left_sel).min(nq.saturating_sub(1));
            let put = |app: &mut App, j: usize| app.ui.pal.open.as_mut().expect("open").left_sel = j;
            match k.sym {
                Keysym::Left if i % cols > 0 => put(app, i - 1),
                Keysym::Right if i % cols + 1 < cols && i + 1 < nq => put(app, i + 1),
                Keysym::Left => set(app, Area::Main),
                Keysym::Right => {}
                Keysym::Down if i + cols < nq => put(app, i + cols),
                Keysym::Down => {}
                Keysym::Up if i >= cols => put(app, i - cols),
                Keysym::Up if n > 0 => {
                    set(app, Area::Right);
                    app.ui.sel = Some(n - 1);
                }
                Keysym::Up if !app.core.agents.list.is_empty() => {
                    set(app, Area::Right);
                    app.ui.agent_sel = Some(app.core.agents.list.len() - 1);
                }
                Keysym::Up => {}
                // Like a click: a switch switches, a chip opens its view; Space its quick action.
                Keysym::Return | Keysym::KP_Enter => run_quick(app, i, false),
                Keysym::Tab if palette::quick_entries(app).get(i).is_some_and(palette::quick_opens) => run_quick(app, i, false),
                Keysym::space => run_quick(app, i, true),
                Keysym::Escape => close(app),
                _ => return false,
            }
        }
        Area::Right => {
            if let Some(i) = app.ui.agent_sel {
                return agent_key(app, i, k);
            }
            let sel_notif =
                app.ui.sel.and_then(|i| ui::feed(app).get(i).filter(|it| it.notif.is_some()).map(|it| it.id.clone()));
            let sel_id = app.ui.sel.and_then(|i| ui::feed(app).get(i).map(|it| it.id.clone()));
            let fold = ui::fold_selected(app);
            match k.sym {
                Keysym::Left => {
                    set(app, Area::Main);
                    app.ui.sel = None;
                }
                // On the dashboard the workspaces are above the notifications.
                Keysym::Up
                    if app.ui.sel.is_none_or(|s| s == 0)
                        && app.ui.pal.open.as_deref().is_some_and(|p| palette::dashboard(app, p))
                        && crate::overview::first_target(app).is_some() =>
                {
                    app.ui.sel = None;
                    set(app, Area::Ws);
                    app.ui.ov.sel = crate::overview::first_target(app);
                }
                Keysym::Up if app.ui.sel.is_none_or(|s| s == 0) && !app.core.agents.list.is_empty() => {
                    app.ui.sel = None;
                    app.ui.agent_sel = Some(app.core.agents.list.len() - 1);
                }
                Keysym::Down if app.ui.sel.is_some_and(|s| s + 1 < n) => app.ui.sel = app.ui.sel.map(|s| s + 1),
                Keysym::Down if nq > 0 => {
                    set(app, Area::Left);
                    app.ui.sel = None;
                }
                Keysym::Down => {}
                Keysym::Up if app.ui.sel.is_some_and(|s| s > 0) => app.ui.sel = app.ui.sel.map(|s| s - 1),
                Keysym::Up => {}
                Keysym::Return | Keysym::KP_Enter | Keysym::Right if fold => ui::toggle_quiet(app),
                Keysym::Tab | Keysym::Right => {
                    if let Some(id) = &sel_notif {
                        ui::open_menu(app, id);
                    }
                }
                // Ctrl+Enter: reply inline, when the notification takes replies (B-080; plain
                // letters go to the search, so no `r`; Shift+Enter only means a new line).
                Keysym::Return | Keysym::KP_Enter if k.ctrl && sel_notif.as_deref().is_some_and(|id| ui::can_reply(app, id)) => {
                    if let Some(id) = &sel_notif {
                        ui::start_reply(app, id);
                    }
                }
                Keysym::Return | Keysym::KP_Enter => {
                    if let Some(id) = sel_id {
                        ui::activate_and_close(app, &id);
                    }
                }
                Keysym::Delete | Keysym::BackSpace => {
                    if let Some(id) = sel_id {
                        ui::dismiss(app, &id);
                        let n = ui::feed_len(app);
                        app.ui.sel = app.ui.sel.filter(|_| n > 0).map(|s| s.min(n - 1));
                    }
                }
                Keysym::Escape => close(app),
                _ => return false,
            }
        }
        Area::Main => return false,
    }
    true
}

pub fn scroll(app: &mut App, dy: f32) {
    // Over the notifications: one notification per notch (the paint keeps it in range).
    let r = app.ui.feed_rect.get();
    if let Some(p) = app.pointer_at.as_ref().filter(|p| p.role == Role::Card)
        && (p.x as f32) >= r[0]
        && (p.x as f32) < r[0] + r[2]
        && (p.y as f32) >= r[1]
        && (p.y as f32) < r[1] + r[3]
    {
        // In pixels, also the small steps of fine wheels and touchpads; eased towards the target.
        let f = &app.ui.feed;
        f.target.set((f.target.get() + dy * FEED_WHEEL_PX).clamp(0.0, f.max.get().max(0.0)));
        feed_animate(app);
        return;
    }
    // Over the agents column: it scrolls by whole sessions.
    let r = app.ui.agent_rect.get();
    if let Some(p) = app.pointer_at.as_ref().filter(|p| p.role == Role::Card)
        && (p.x as f32) >= r[0]
        && (p.x as f32) < r[0] + r[2]
        && (p.y as f32) >= r[1]
        && (p.y as f32) < r[1] + r[3]
    {
        let Some(pal) = app.ui.pal.open.as_mut() else { return };
        pal.wheel += dy;
        let steps = (pal.wheel / 15.0).trunc() as i64;
        if steps == 0 {
            return;
        }
        pal.wheel -= steps as f32 * 15.0;
        crate::agents::scroll(app, steps);
        app.ui.agent_sel = None;
        refresh(app);
        return;
    }
    // Audio view: the wheel over a volume bar changes that volume, one step per notch (over the
    // rest of the list it scrolls).
    if app.ui.pal.open.as_ref().is_some_and(|p| p.mode == palette::Mode::Audio)
        && let Some(p) = app.pointer_at.as_ref().filter(|p| p.role == Role::Card)
        && let Some(Hit::Level(i, ..)) = app.hits(&Role::Card).and_then(|h| h.at(p.x as f32, p.y as f32)).cloned()
        && palette::has_level(app, i)
    {
        let Some(pal) = app.ui.pal.open.as_mut() else { return };
        pal.wheel += dy;
        let steps = (pal.wheel / 15.0).trunc() as i32;
        if steps != 0 {
            pal.wheel -= steps as f32 * 15.0;
            // Wheel down turns it down.
            palette::level_step(app, i, -steps);
        }
        return;
    }
    if app.ui.pal.open.as_ref().is_some_and(|p| p.mode == palette::Mode::Chats) {
        let (px, py) = app.pointer_at.as_ref().filter(|p| p.role == Role::Card).map_or((0.0, 0.0), |p| (p.x as f32, p.y as f32));
        let right = app.ui.chats.list_right.get();
        crate::chats::scroll(app, px, py, dy, right);
        refresh(app);
        return;
    }
    if app.ui.pal.open.as_ref().is_some_and(|p| p.mode == palette::Mode::Setup) {
        // One row per wheel notch (dy in px, ~15 per notch).
        let rows = (dy / 15.0).round() as i64;
        if rows != 0 {
            crate::setup::scroll(app, rows);
            refresh(app);
        }
        return;
    }
    palette::scroll(app, dy);
}

// ---------------------------------------------------------------------------------------------
// Hooks

/// Items changed while the card is open: keep the feed selection valid.
pub fn items_changed(app: &mut App) {
    let n = ui::feed_len(app);
    if let Some(s) = app.ui.sel {
        app.ui.sel = (n > 0).then(|| s.min(n - 1));
    }
    refresh(app);
}

pub fn theme_changed(app: &mut App) {
    if !is_open(app) {
        return;
    }
    let out = app.ui.card.output.clone();
    let s = spec(app, out);
    let same = app.surface_spec(&Role::Card) == Some(&s);
    app.place(Role::Card, s);
    let o = app.ui.card.output.clone();
    keep_out_of_frame(app, Role::Card, o.as_deref());
    if same {
        refresh(app);
    }
}

/// The compositor closed the card or the catcher.
pub fn surface_closed(app: &mut App) {
    if let Some(tk) = app.ui.card.anim.take() {
        app.handle().remove(tk);
    }
    app.ui.card.phase = Phase::Hidden;
    app.ui.card.fading = None;
    if is_open(app) {
        palette::close(app);
    }
    app.unmap(&Role::Card);
    app.unmap(&Role::Catcher);
    crate::overview::release(app);
}

// ---------------------------------------------------------------------------------------------
// Snapshot and state

/// Renders the card offscreen as PAM files into `dir` for each mode:
/// visual checks while the screen is off. Returns the file names.
pub fn snapshot(app: &mut App, scale: f32, query: &str) -> Result<Vec<(String, (u32, u32, Vec<u8>))>, String> {
    if is_open(app) {
        return Err("close the panel first".into());
    }
    let (clock, _) = clock_now();
    app.ui.card.clock = clock;
    app.ui.card.load.sample();
    crate::agents::refresh_details(app);
    load_lookup(app);
    // Window snapshots arrive asynchronously: they show from the second snapshot on.
    if app.ui.ov.snap_keys().next().is_none() {
        crate::overview::opened(app);
    } else {
        crate::overview::refresh(app);
    }
    let t = app.theme;
    let name = t.name.as_str().to_string();
    let out = app.output.clone();
    let (ow, oh) = out_size(app, out.as_deref());
    let mut files = Vec::new();
    let mut shots: Vec<(String, palette::Mode, String, (f32, f32))> = vec![
        ("dash".into(), palette::Mode::All, String::new(), (ow, oh)),
        ("themes".into(), palette::Mode::Themes, String::new(), (ow, oh)),
        ("backgrounds".into(), palette::Mode::Backgrounds, String::new(), (ow, oh)),
        ("clipboard".into(), palette::Mode::Clipboard, String::new(), (ow, oh)),
        ("emoji".into(), palette::Mode::Emoji, String::new(), (ow, oh)),
        ("menu".into(), palette::Mode::Menu, String::new(), (ow, oh)),
        ("bluetooth".into(), palette::Mode::Bluetooth, String::new(), (ow, oh)),
        ("audio".into(), palette::Mode::Audio, String::new(), (ow, oh)),
        ("music".into(), palette::Mode::Music, String::new(), (ow, oh)),
        ("chats".into(), palette::Mode::Chats, String::new(), (ow, oh)),
        ("network".into(), palette::Mode::Network, String::new(), (ow, oh)),
        ("keys".into(), palette::Mode::Keys, String::new(), (ow, oh)),
        ("setup".into(), palette::Mode::Setup, String::new(), (ow, oh)),
        ("setup-colour".into(), palette::Mode::Setup, String::new(), (ow, oh)),
        ("setup-menu".into(), palette::Mode::Setup, String::new(), (ow, oh)),
        ("setup-search".into(), palette::Mode::Setup, "blur".into(), (ow, oh)),
        ("setup-monitors".into(), palette::Mode::Setup, String::new(), (ow, oh)),
        ("setup-monitors-mode".into(), palette::Mode::Setup, String::new(), (ow, oh)),
        ("setup-keys".into(), palette::Mode::Setup, String::new(), (ow, oh)),
        ("setup-keys-edit".into(), palette::Mode::Setup, String::new(), (ow, oh)),
        ("setup-rules".into(), palette::Mode::Setup, String::new(), (ow, oh)),
        ("setup-rules-edit".into(), palette::Mode::Setup, String::new(), (ow, oh)),
        ("setup-workspaces".into(), palette::Mode::Setup, String::new(), (ow, oh)),
        ("setup-autostart".into(), palette::Mode::Setup, String::new(), (ow, oh)),
        ("setup-env".into(), palette::Mode::Setup, String::new(), (ow, oh)),
        ("setup-animations".into(), palette::Mode::Setup, String::new(), (ow, oh)),
        ("setup-animations-edit".into(), palette::Mode::Setup, String::new(), (ow, oh)),
        ("setup-desktop".into(), palette::Mode::Setup, String::new(), (ow, oh)),
        ("setup-desktop-effects".into(), palette::Mode::Setup, String::new(), (ow, oh)),
        ("setup-desktop-power".into(), palette::Mode::Setup, String::new(), (ow, oh)),
        ("setup-desktop-agents".into(), palette::Mode::Setup, String::new(), (ow, oh)),
        ("setup-idle".into(), palette::Mode::Setup, String::new(), (ow, oh)),
        ("setup-idle-saver".into(), palette::Mode::Setup, String::new(), (ow, oh)),
        ("setup-dictation".into(), palette::Mode::Setup, String::new(), (ow, oh)),
        ("setup-dictation-replace".into(), palette::Mode::Setup, String::new(), (ow, oh)),
        ("setup-whatsapp".into(), palette::Mode::Setup, String::new(), (ow, oh)),
        ("setup-whatsapp-armed".into(), palette::Mode::Setup, String::new(), (ow, oh)),
        ("chats".into(), palette::Mode::Chats, String::new(), (ow, oh)),
        ("setup-system".into(), palette::Mode::Setup, String::new(), (ow, oh)),
        ("setup-updates".into(), palette::Mode::Setup, String::new(), (ow, oh)),
        ("setup-battery".into(), palette::Mode::Setup, String::new(), (ow, oh)),
        ("setup-fingerprint".into(), palette::Mode::Setup, String::new(), (ow, oh)),
        ("setup-desktop-end".into(), palette::Mode::Setup, String::new(), (ow, oh)),
    ];
    if !query.is_empty() {
        shots.insert(1, ("query".into(), palette::Mode::All, query.to_string(), (ow, oh)));
    }
    if app.core.ai.session.as_ref().is_some_and(|s| !s.turns.is_empty()) {
        shots.push(("ai".into(), palette::Mode::All, "<".into(), (ow, oh)));
    }
    for (tag, mode, q, (w, h)) in shots {
        palette::snapshot_begin(app, mode, &q);
        crate::setup::query_changed(app);
        if let Some(v) = tag.strip_prefix("setup-") {
            crate::setup::snapshot_state(app, v);
        }
        if mode == palette::Mode::Chats {
            // Messages arrive from luneo-wa: the second snapshot shows them.
            crate::chats::enter(app);
        }
        let g = geo(&t, w, h);
        let (sw, sh) = surface_size(&g);
        let view = View::of(app);
        let px = app.snapshot_with(sw as f32, sh as f32, scale, |app, c| {
            if let Some(p) = app.ui.pal.open.as_deref() {
                paint(c, &t, &g, p, &view, app, 1.0);
            }
        });
        palette::snapshot_end(app);
        files.push((format!("card-{tag}-{name}.pam"), px?));
    }
    Ok(files)
}

/// State for `introspect`.
pub fn state(app: &App) -> Json {
    let p = app.ui.pal.open.as_deref();
    json!({
        "open": is_open(app),
        "start": app.ui.card.start,
        "output": app.ui.card.output,
        "phase": format!("{:?}", app.ui.card.phase).split('(').next().unwrap_or("").to_lowercase(),
        "area": p.map(|p| format!("{:?}", p.area).to_lowercase()),
        "workspace": p.filter(|p| p.area == Area::Ws).map(|_| format!("{:?}", app.ui.ov.sel)),
        "quick": p.filter(|p| p.area == Area::Left).map(|p| p.left_sel),
        "feed": app.ui.sel,
        "first_frame_ms": app.ui.card.first_frame_ms,
        "shared": app.core.config.panel.shared,
        "keyboard": app.kb_role.as_ref().map(|r| format!("{r:?}")),
        "binds": crate::lookup::count(&app.ui.card.lookup),
    })
}
