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

pub mod shadow;
mod front;
pub use front::LeadKey;
use crate::panel::{self, Hit, Hits, RowUi};
use crate::status::{self, Load};
use crate::theme::Theme;
use crate::{actions, ipc, ui};

/// Load meter refresh while open.
const LOAD_TICK: Duration = Duration::from_secs(1);
/// After closing, a replayed bind waits this long (the keyboard focus must be back).
const BIND_DELAY: Duration = Duration::from_millis(120);
/// Popup size (B-199 2c: emoji, clipboard, folder over the focused app); smaller app areas clip it.
const CARD_W: f32 = 760.0;
const CARD_H: f32 = 540.0;
/// Space kept free around the card on each side of a small output.
const CARD_MARGIN: f32 = 8.0;
const SEARCH_H: f32 = 56.0;
const FOOT_H: f32 = 34.0;
const TILE_H: f32 = 52.0;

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
    /// The monitor whose start view luneod just ended (set_start 0 sent, luneo-wm's answer not yet
    /// in): its view still says "start", which is the old one. Reopening right after a close took
    /// that for the new start view and closed the page again on the answer (Take 9 fixes).
    start_left: Option<(String, Instant)>,
    /// The next close unmaps at once (luneo-wm ended the start page: no fade over the new app).
    gone_now: bool,
    /// The start page stays on its monitor while another one is active (a click there): it
    /// takes no keyboard until it is clicked or Super+Space asks for it there. Empty monitors
    /// show still copies of it (`shadow`).
    pub quiet: bool,
    /// The still copies repaint at the next idle moment (`shadow::touch`).
    shadow_due: bool,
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
    /// A luneo app (B-199 2b): the whole surface, opaque, without the start page's cockpit.
    pub page: bool,
}

impl Geo {
    fn gap(t: &Theme) -> f32 {
        (t.pad - 2.0).max(8.0)
    }
}

/// Card size on an output of logical size `ow`×`oh`: the fixed card, clipped to outputs smaller than it.
fn card_size(ow: f32, oh: f32, want_h: f32) -> (f32, f32) {
    let w = CARD_W.min(ow - 2.0 * CARD_MARGIN).max(320.0);
    let h = want_h.min(oh - 2.0 * CARD_MARGIN).max(240.0);
    (w.round(), h.round())
}

/// The chat popup over an app (Super+I; B-208 step 4) is a little taller than a picker.
const POPUP_H: f32 = 600.0;

pub fn geo(t: &Theme, ow: f32, oh: f32) -> Geo {
    geo_h(t, ow, oh, CARD_H)
}

/// The open picker card's or chat popup's layout.
fn popup_geo(app: &App, ow: f32, oh: f32) -> Geo {
    let popup = app.ui.pal.open.as_ref().is_some_and(|p| p.popup);
    geo_h(&app.theme, ow, oh, if popup { POPUP_H } else { CARD_H })
}

fn geo_h(t: &Theme, ow: f32, oh: f32, want_h: f32) -> Geo {
    let (w, h) = card_size(ow, oh, want_h);
    // The shadow room shrinks where the output has no space for it: a surface larger than the
    // output would be clipped (or moved) by the compositor.
    let (side, top, below) = panel::shadow_room(t);
    let below = below.max(t.motion.enter_y);
    let side = side.min(((ow - w) / 2.0).max(0.0));
    let free_v = (oh - h).max(0.0);
    let (top, below) = if top + below > free_v { (top.min(free_v / 2.0), below.min(free_v / 2.0)) } else { (top, below) };
    Geo { x: side, y: top, w, h, below, start: false, page: false }
}

/// Pickers that type into the focused app stay a small card over it (B-199 2c: popups); the System
/// menu too (B-208: the frame's Power chip, the start page has no System box any more).
fn picker(mode: palette::Mode) -> bool {
    matches!(
        mode,
        palette::Mode::Emoji
            | palette::Mode::Clipboard
            | palette::Mode::Folder
            | palette::Mode::Menu
            | palette::Mode::History
            | palette::Mode::Models
    )
}

/// Whether the panel opening on `output` is the start page: luneo's frame is there and the
/// palette isn't a picker.
fn wants_start(app: &App, output: Option<&str>) -> bool {
    app.frame_zone(output) != (0.0, 0.0) && app.ui.pal.open.as_ref().is_some_and(|p| !picker(p.mode) && !p.popup)
}

/// The open card's layout: the start page fills its surface (the app area).
fn card_geo(app: &App) -> Geo {
    if crate::pages::hosting(app).is_some() {
        let (w, h) = app.surface_logical(&crate::pages::host(app)).unwrap_or((1200, 800));
        return Geo { x: 0.0, y: 0.0, w: w as f32, h: h as f32, below: 0.0, start: true, page: true };
    }
    let out = app.ui.card.output.clone();
    let (ow, oh) = out_size(app, out.as_deref());
    if app.ui.card.start {
        return Geo { x: 0.0, y: 0.0, w: ow, h: oh, below: 0.0, start: true, page: false };
    }
    popup_geo(app, ow, oh)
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
            keyboard: if app.ui.card.quiet { KeyboardInteractivity::None } else { KeyboardInteractivity::Exclusive },
            input: true,
            namespace: "luneo-start",
            output,
            tiny: false,
        };
    }
    let (ow, oh) = out_size(app, output.as_deref());
    let g = popup_geo(app, ow, oh);
    Spec {
        layer: Layer::Overlay,
        anchor: Anchor::empty(),
        size: surface_size(&g),
        margin: [0; 4],
        // Shared mode: on-demand, so a click on (or with follow_mouse the pointer over) a window
        // hands it the keyboard; a fresh map takes it back (`take_keyboard`).
        keyboard: KeyboardInteractivity::Exclusive,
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
    if here && start && app.ui.card.quiet {
        // Asked for on its own monitor: the quiet start page takes the keyboard.
        return wake(app);
    }
    if app.ui.card.start && !here {
        // The start page moves (another monitor) or becomes a picker card: its apps come back.
        leave_start(app);
    }
    app.ui.card.start = start;
    app.ui.card.quiet = false;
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
    // Its monitor's still copy goes, another monitor left empty gets one.
    shadow::sync(app);
    crate::browser::keys::sync(app);
    crate::agents::thumb::sync(app);
    // Shared mode needs no catcher: clicks beside the on-demand card reach the windows; the
    // start page has none either (it covers the app area), luneo-wm hides that monitor's apps.
    if start {
        app.unmap(&Role::Catcher);
        if !here {
            // A view that is already the start page (luneod restarted) sends no new event.
            let o = output.clone().unwrap_or_default();
            app.ui.card.start_seen = start_shows(app, &o);
            crate::wmc::set_start(app, &o, 1);
        }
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
    is_open(app) && app.ui.card.aside
}

/// Shared mode, a window has the keyboard: a fresh map of the on-demand card gets it back
/// (Hyprland gives a newly mapped on-demand layer the keyboard; it has no dispatcher for it).
pub fn take_keyboard(app: &mut App) {
    if app.ui.card.aside {
        return come_back(app);
    }
    if app.kb_role == Some(Role::Card) {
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
    if !app.ui.card.start {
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
    let now = std::mem::take(&mut app.ui.card.gone_now);
    if start || now || matches!(app.ui.card.phase, Phase::Pending | Phase::Hidden) || !app.is_mapped(&Role::Card) {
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
    shadow::sync(app);
    crate::browser::keys::sync(app);
    crate::agents::thumb::sync(app);
}

/// The start page is open but quiet (another monitor is the active one): a toggle asks for it
/// on the active monitor instead of closing it.
pub fn quiet(app: &App) -> bool {
    is_open(app) && app.ui.card.start && app.ui.card.quiet
}

/// A quiet start page asked for on its own monitor takes the keyboard.
pub fn wake_if_quiet(app: &mut App) {
    if quiet(app) {
        wake(app);
    }
}

/// A quiet start page is clicked: it takes the keyboard, and luneo-wm makes its view the start
/// view (its monitor becomes the active one).
fn wake(app: &mut App) {
    app.ui.card.quiet = false;
    let sp = spec(app, app.ui.card.output.clone());
    app.place(Role::Card, sp);
    let o = app.ui.card.output.clone().unwrap_or_default();
    keep_out_of_frame(app, Role::Card, Some(&o));
    app.ui.card.start_seen = start_shows(app, &o);
    crate::wmc::set_start(app, &o, 1);
    frame(app);
    crate::browser::keys::sync(app);
}

/// The start page goes: luneo-wm brings back the apps it hid (unless it ended it itself, by
/// showing an app there).
fn leave_start(app: &mut App) {
    app.ui.card.quiet = false;
    let Some(out) = app.ui.card.output.clone() else { return };
    if crate::wmc::view_on(&app.core.wm, &out).is_none_or(|v| v.layout == "start") || !app.ui.card.start_seen {
        crate::wmc::set_start(app, &out, 0);
        if crate::wmc::view_on(&app.core.wm, &out).is_some_and(|v| v.layout == "start") {
            app.ui.card.start_left = Some((out, Instant::now()));
        }
    }
    app.ui.card.start_seen = false;
}

/// luneo-wm ended the start view (an app was shown on its monitor): the page goes in the same
/// moment, not with a fade that lay over the new app for ~100 ms (its first fade frame alone took
/// that long; 2026-12-21 Chrome measurement).
fn ended_by_wm(app: &mut App) {
    app.ui.card.start = false;
    app.ui.card.start_seen = false;
    app.ui.card.gone_now = true;
    close(app);
    app.ui.card.gone_now = false;
    app.flush_wayland();
}

/// luneo-wm shows the start view on `out`, and it isn't the one luneod just ended.
fn start_shows(app: &App, out: &str) -> bool {
    !just_left(app, out) && crate::wmc::view_on(&app.core.wm, out).is_some_and(|v| v.layout == "start")
}

/// luneod ended the start view on `out` and luneo-wm hasn't answered yet (at most a second: an
/// answer folded into a newer one must not keep the page from noticing its end).
fn just_left(app: &App, out: &str) -> bool {
    app.ui.card.start_left.as_ref().is_some_and(|(o, at)| o == out && at.elapsed() < Duration::from_secs(1))
}

/// luneo-wm's views changed (B-199 step 2): the start page closes when luneo-wm ended it (an app
/// was shown on its monitor); an active monitor left without apps shows the start page; every
/// other monitor without apps shows a still copy (`shadow`).
pub fn stage_changed(app: &mut App) {
    views_changed(app);
    shadow::sync(app);
}

fn views_changed(app: &mut App) {
    // luneo-wm answered the end of a start view: from now on its views are current again.
    if let Some((o, _)) = app.ui.card.start_left.clone()
        && (!just_left(app, &o) || crate::wmc::view_on(&app.core.wm, &o).is_none_or(|v| v.layout != "start"))
    {
        app.ui.card.start_left = None;
    }
    if is_open(app) && app.ui.card.start && app.ui.card.quiet {
        // A quiet start page gives way to the active monitor when that one is left empty.
        let Some(out) = app.ui.card.output.clone() else { return };
        let st = &app.core.wm;
        let has_app = |o: &str| {
            st.workspaces.iter().filter(|w| w.shown && w.output == o).any(|v| {
                st.windows.iter().any(|w| w.workspace == v.id && !w.hidden && crate::pages::is_app_window(w))
            })
        };
        let active_empty = st.workspaces.iter().find(|w| w.shown && w.active && w.output != out).map(|v| v.output.clone()).filter(|o| !has_app(o));
        // luneo-wm ended it (an app was shown on its monitor).
        let ended = crate::wmc::view_on(st, &out).is_some_and(|v| v.layout != "start") && app.ui.card.start_seen;
        if ended {
            ended_by_wm(app);
            return views_changed(app);
        }
        if let Some(o) = active_empty.filter(|o| app.frame_zone(Some(o)) != (0.0, 0.0)) {
            palette::open(app, Some(o));
        }
        return;
    }
    if is_open(app) {
        if !app.ui.card.start || app.ui.card.aside {
            return;
        }
        let Some(out) = app.ui.card.output.clone() else { return };
        // Another monitor became the active one (a click there): the start page stays but goes
        // quiet, the keyboard goes to that monitor's app.
        let st = &app.core.wm;
        if st.workspaces.iter().any(|w| w.shown && w.active && !w.output.is_empty() && w.output != out) {
            app.ui.card.quiet = true;
            let sp = spec(app, Some(out.clone()));
            app.place(Role::Card, sp);
            keep_out_of_frame(app, Role::Card, Some(&out));
            return;
        }
        let layout = crate::wmc::view_on(&app.core.wm, &out).map(|v| v.layout.clone());
        match layout.as_deref() {
            Some("start") if !just_left(app, &out) => app.ui.card.start_seen = true,
            Some(_) if app.ui.card.start_seen => ended_by_wm(app),
            _ => {}
        }
        return;
    }
    if crate::lock::is_locked(app) {
        return;
    }
    let st = &app.core.wm;
    let Some(v) = st.workspaces.iter().find(|w| w.shown && w.active) else { return };
    let empty = !st.windows.iter().any(|w| w.workspace == v.id && !w.hidden && crate::pages::is_app_window(w));
    let out = v.output.clone();
    if empty && !out.is_empty() && app.frame_zone(Some(&out)) != (0.0, 0.0) && !crate::pages::pending(app) {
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
    let host = crate::pages::host(app);
    if !matches!(app.ui.card.phase, Phase::Shown) || !is_open(app) {
        return false;
    }
    let (Some((kept, line, hits, size)), Some(geo)) = (app.ui.card.viz_kept.take(), app.ui.card.viz_geo.get()) else {
        return refresh(app);
    };
    if app.surface_logical(&host) != size {
        return refresh(app);
    }
    let t = app.theme;
    let drew = app.present_with(&host, Some((&kept, &[&line])), |app, c, _, _| {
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
    if crate::pages::hosting(app).is_some() {
        return paint_page(app);
    }
    let t0 = std::time::Instant::now();
    let drew = matches!(app.ui.card.phase, Phase::Shown) && is_open(app) && paint_now(app, 1.0);
    let t1 = std::time::Instant::now();
    // What changed may show on an open luneo app too (levels, devices, messages).
    crate::pages::refresh_all(app);
    if crate::audit::on() {
        eprintln!("luneod: audit refresh paint {:?} pages {:?}", t1 - t0, t1.elapsed());
    }
    drew
}

/// Paints the hosting luneo app (inside `pages::with`) once its toplevel is configured.
pub fn paint_page(app: &mut App) -> bool {
    let host = crate::pages::host(app);
    let drew = app.surface_logical(&host).is_some_and(|(w, h)| w > 0 && h > 0) && is_open(app) && paint_now(app, 1.0);
    // The Agents app's live picture goes where the preview painted its place.
    crate::agents::thumb::live_sync(app);
    drew
}

/// Paints card and catcher at `v`. Returns whether the card drew.
fn paint_now(app: &mut App, v: f32) -> bool {
    let host = crate::pages::host(app);
    let t = app.theme;
    let g = card_geo(app);
    if !g.page && (!matches!(app.ui.card.phase, Phase::Shown) || app.ui.card.catcher_dirty) {
        if paint_dim(app) {
            app.ui.card.catcher_dirty = false;
        }
    }
    let view = View::of(app);
    let mut kept = None;
    app.ui.card.viz_geo.set(None);
    let drew = app.present(&host, |app, c, _, _| {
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
    let size = app.surface_logical(&host);
    app.ui.card.viz_kept = if drew { kept.map(|(k, l, h)| (k, l, h, size)) } else { None };
    if drew
        && !g.page
        && let Some(t0) = app.ui.card.opened.take()
    {
        app.ui.card.first_frame_ms = Some(t0.elapsed().as_secs_f64() * 1000.0);
    }
    drew
}

/// The catcher under a popup: transparent, it only takes clicks beside the popup (they close it).
fn paint_dim(app: &mut App) -> bool {
    app.present(&Role::Catcher, |_, c, w, h| {
        c.rect(0.0, 0.0, w.max(1.0), h.max(1.0), Rgba(0, 0, 0, 0));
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
    ru: RowUi,
    sel: Option<usize>,
}

impl View {
    fn of(app: &App) -> View {
        View {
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

#[allow(clippy::too_many_arguments)]
fn paint(c: &mut Canvas, t: &Theme, g: &Geo, p: &Palette, v: &View, app: &App, vis: f32) -> Hits {
    let mut hits = Hits::default();
    // Set again below only where the agents column shows; a stale one caught the wheel in other modes.
    app.ui.agent_rect.set([0.0; 4]);
    app.ui.feed_rect.set([0.0; 4]);
    panel::enter(c, t, vis);
    let start = c.mark();
    let gap = Geo::gap(t);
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

    if g.page {
        return paint_page_list(c, t, g, p, app, start, ai.as_ref());
    }
    if g.start {
        return front::paint(c, t, g, p, v, app, start, ai.as_ref());
    }

    if p.popup && p.mode == palette::Mode::All {
        return front::paint_popup(c, t, g, p, app, start, ai.as_ref());
    }
    // The picker card (emoji, clipboard, folder; B-199 2c makes them popups): search, list, footer.
    paint_page_list(c, t, g, p, app, start, ai.as_ref())
}

/// A luneo app with a list (Audio, Network, Bluetooth, Music, Themes, Keys): the
/// search on top, the list below, the footer.
fn paint_page_list(c: &mut Canvas, t: &Theme, g: &Geo, p: &Palette, app: &App, start: usize, ai: Option<&palette::AiView>) -> Hits {
    let mut hits = Hits::default();
    let gap = Geo::gap(t);
    palette::paint_input(c, t, p, g.x + gap, g.y, g.w - 2.0 * gap, SEARCH_H, crate::dictate::mic(app));
    search_hits(app, g, gap, &mut hits);
    c.rect(g.x, g.y + SEARCH_H, g.w, t.border, t.line);
    let mut by = g.y + SEARCH_H + t.border;
    // The music page: "Now playing" above its list.
    if p.mode == palette::Mode::Music && !palette::in_sub(p) && palette::music::shows(app) {
        by += palette::music::paint_now(c, t, app, g.x, by, g.w, &mut hits);
    }
    let fy = g.y + g.h - FOOT_H;
    palette::paint_main(c, t, p, ai, g.x + gap, by + gap, g.w - 2.0 * gap, fy - by - 2.0 * gap, &mut hits);
    c.rect(g.x, fy, g.w, t.border, t.line);
    let (hint, note, _) = palette::footer(p, ai, p.area);
    let ff = panel::ui(t, t.fs_small, false);
    let (s, col) = match note {
        Some((s, err)) => (s, if err { t.warn } else { t.accent }),
        None => (hint, t.faint),
    };
    let s = panel::fit(c, &s, ff, g.w - 4.0 * gap);
    c.text(g.x + gap + 8.0, fy + FOOT_H / 2.0, &s, ff, col);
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
    let host = crate::pages::host(app);
    if app.ui.card.hover.is_none() {
        return;
    }
    let Some(p) = app.pointer_at.as_ref().filter(|p| p.role == host) else { return };
    let Some((r, _)) = hits.at_rect(p.x as f32, p.y as f32).filter(|(_, h)| clickable(h)) else { return };
    c.rrect(r[0], r[1], r[2], r[3], (t.radius * 0.6).min(8.0), Rgba(t.text.0, t.text.1, t.text.2, 34));
}

/// The pointer moved over the card (x < 0: it left): the hand cursor and the highlight follow
/// the clickable region under it; repaints only when that region changes.
pub fn hover(app: &mut App, x: f32, y: f32) {
    let host = crate::pages::host(app);
    let r = app.hits(&host).and_then(|h| h.at_rect(x, y)).filter(|(_, h)| clickable(h)).map(|(r, _)| r);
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
    if g.page {
        // A luneo app: opaque like any app.
        c.under(start, |c| c.rect(g.x, g.y, g.w, g.h, t.surface));
        hits.push_under(g.x, g.y, g.w, g.h, Hit::Open);
        return;
    }
    if g.start {
        // The start page: the frame's colour, over the luneo surface of the same colour.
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
    let mut out = card_rows(app);
    out.extend(frame_rows(app));
    out
}

/// The frame's clickable spots (B-199 column, Take 9 #63): `panel:frame:…/OUTPUT`
/// on every monitor (Take 10 #77: a name that changed with the active monitor broke sequences);
/// [`ref_point`] takes the plain form as the active monitor's.
fn frame_rows(app: &App) -> Vec<Json> {
    use crate::frame::FHit;
    let active = crate::wmc::active_monitor(&app.core.wm);
    let mut roles: Vec<Role> = app.roles().into_iter().filter(|r| matches!(r, Role::FrameList(_))).collect();
    roles.sort_by_key(|r| match r {
        Role::FrameList(o) => Some(o) != active.as_ref(),
        _ => true,
    });
    let st = &app.core.wm;
    let place = |id: u32| st.apps.iter().position(|a| *a == id).map(|i| i + 1);
    let name = |id: u32| st.windows.iter().find(|w| w.id == id).map_or_else(|| crate::wmc::addr(id), |w| if w.title.is_empty() { w.app_id.clone() } else { format!("{} \"{}\"", w.app_id, w.title) });
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for role in roles {
        let Role::FrameList(o) = &role else { continue };
        if !app.surface_shown(&role) {
            continue;
        }
        let (Some(hits), Some((gx, gy))) = (app.hits(&role), app.surface_global(&role)) else { continue };
        let suffix = format!("/{o}");
        for (r, h) in hits.regions() {
            let Hit::Frame(f) = h else { continue };
            let (key, title, note) = match f {
                FHit::Clock => ("clock".to_string(), "Clock: opens the start page".to_string(), ""),
                FHit::Chip(c) => (format!("chip:{c}"), format!("Status chip {c}: opens its view"), ""),
                FHit::Music => ("music".into(), "Music: opens the Music app".into(), ""),
                FHit::MusicPlay => ("music:play".into(), "Music: play or pause".into(), ""),
                FHit::MusicPrev => ("music:previous".into(), "Music: previous track".into(), ""),
                FHit::MusicNext => ("music:next".into(), "Music: next track".into(), ""),
                FHit::Agents => ("agents".into(), "Agent sessions (dots): opens the Agents app".into(), ""),
                FHit::Question => ("question".into(), "Questions waiting: shows them now".into(), ""),
                FHit::App(id) => match place(*id) {
                    Some(n) => (format!("app:{n}"), format!("{} (place {n})", name(*id)), "click: show it here; shift+click: beside the focused app"),
                    None => (format!("app:{}", crate::wmc::addr(*id)), name(*id), "click: show it here"),
                },
                FHit::Close(id) => (format!("close:{}", crate::wmc::addr(*id)), format!("Close {}", name(*id)), "shows while the pointer is over the app"),
                FHit::Pip(id) => (format!("pip:{}", crate::wmc::addr(*id)), format!("Picture-in-picture of {}", name(*id)), "shows while the pointer is over the app or its PiP is on"),
                FHit::Note(id, n) => (
                    format!("note:{}:{}", crate::wmc::addr(*id), n.map_or("new".to_string(), |n| n.to_string())),
                    format!("Note of {}", name(*id)),
                    "",
                ),
                FHit::WebBack(_) => ("web:back".into(), "Browser: back".into(), ""),
                FHit::WebForward(_) => ("web:forward".into(), "Browser: forward".into(), ""),
                FHit::WebReload(_) => ("web:reload".into(), "Browser: reload".into(), ""),
                FHit::WebAddress(_) => ("web:address".into(), "Browser: address (type a URL or a search)".into(), ""),
                FHit::WebStar(_) => ("web:star".into(), "Browser: bookmark".into(), ""),
                FHit::WebTab(w) => (format!("web:tab:{}", crate::wmc::addr(*w)), format!("Tab {}", name(*w)), "click: show this tab"),
                FHit::WebTabClose(w) => (format!("web:tab-close:{}", crate::wmc::addr(*w)), "Close this tab".into(), ""),
                FHit::WebNewTab(_) => ("web:new-tab".into(), "New tab (address popup)".into(), ""),
                FHit::WebMore(_) => ("web:more-tabs".into(), "All tabs of this app (address popup)".into(), ""),
                FHit::TabOwn(w) => (format!("web:tab-own:{}", crate::wmc::addr(*w)), "Open as own app (tab menu)".into(), ""),
                FHit::TabMenuClose(w) => (format!("web:tab-menu-close:{}", crate::wmc::addr(*w)), "Close (tab menu)".into(), ""),
                FHit::Clip => ("clipboard".into(), "Clipboard card".into(), "click: edit the clipboard's content"),
                FHit::ClipAct => ("clipboard:act".into(), "Clipboard card button (open / folder / text / edit)".into(), ""),
                FHit::ClipCopy => ("clipboard:copy".into(), "Copy (in the window with the keyboard)".into(), ""),
                FHit::ClipPaste => ("clipboard:paste".into(), "Paste (in the window with the keyboard)".into(), ""),
            };
            let rf = format!("panel:frame:{key}{suffix}");
            if !seen.insert(rf.clone()) {
                continue;
            }
            let rect = json!([(gx + r[0] as f64).round(), (gy + r[1] as f64).round(), r[2].round(), r[3].round()]);
            let mut v = json!({ "ref": rf, "title": title, "group": format!("Frame {o}"), "rect": rect });
            if !note.is_empty() {
                v["click"] = json!(note);
            }
            out.push(v);
        }
    }
    out
}

/// The start page's, picker card's or focused luneo app's clickable spots.
fn card_rows(app: &App) -> Vec<Json> {
    // The start page (or picker card) when it shows, else the luneo app with the keyboard.
    let host = if crate::pages::hosting(app).is_some() {
        crate::pages::host(app)
    } else if palette::is_open(app) && app.surface_shown(&Role::Card) {
        Role::Card
    } else {
        match crate::pages::focused(app) {
            Some(m) => crate::pages::role(m),
            None => return Vec::new(),
        }
    };
    // The hits of a closed (or not yet repainted) card are stale: a click there would land in
    // whatever window is underneath now.
    if !app.surface_shown(&host) {
        return Vec::new();
    }
    let pal = crate::pages::palette_on(app, &host);
    let (Some(hits), Some((gx, gy))) = (app.hits(&host), app.surface_global(&host)) else { return Vec::new() };
    let mut out: Vec<Json> = Vec::new();
    // A session's buttons show twice on the start page (the lead and the register):
    // one row per ref, the first (the lead's).
    let mut seen = std::collections::HashSet::new();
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
            if seen.insert(v["ref"].as_str().unwrap_or_default().to_string()) {
                out.push(v);
            }
        };
        match h {
            Hit::Row(i) => {
                if let Some((key, title, group, sel)) = pal.and_then(|p| palette::row_info(app, p, *i)) {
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
                    push(format!("panel:agent:{}:{}", s.name, l.to_lowercase().replace(' ', "-")), format!("{l} ({})", s.name), "Agents", json!({}));
                }
            }
            Hit::Search => push("panel:search".into(), "Search field".into(), "Search", json!({})),
            Hit::AskField => push("panel:ask".into(), "Ask luneo field".into(), "Chat", json!({})),
            Hit::ChatModels => push("panel:chat:models".into(), "Model".into(), "Chat", json!({})),
            Hit::ChatHistory => push("panel:chat:history".into(), "History".into(), "Chat", json!({})),
            Hit::AiDeny => push("panel:ai:deny".into(), "Not now".into(), "Chat", json!({})),
            Hit::ChatBig => push("panel:chat:big".into(), "Big".into(), "Chat", json!({})),
            Hit::ChatChip(i) => push(format!("panel:chat:chip:{i}"), "Context chip".into(), "Chat", json!({ "chip": i })),
            Hit::AiUndo => push("panel:ai:undo".into(), "Undo all".into(), "Chat", json!({})),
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
                if let Some((key, title, group, _)) = pal.and_then(|p| palette::row_info(app, p, *i)) {
                    let note = "a click at the centre sets 50 %; ref panel:level:<key>@N clicks at N %";
                    push(format!("panel:level:{key}"), format!("{title} volume"), &group, json!({ "note": note }));
                }
            }
            Hit::Workspace(id) => push(format!("panel:workspace:{id}"), format!("Monitor view {id}"), "Apps", json!({ "id": id })),
            Hit::OvWin(a) | Hit::OvMin(a) => {
                push(format!("panel:window:{a}"), window(a), "On stage", json!({ "click": "show this app" }));
            }
            Hit::Power(call) => push(format!("panel:power:{call}"), format!("System: {call}"), "System", json!({})),
            Hit::NewChat => push("panel:newchat".into(), "New chat".into(), "Chat", json!({})),
            Hit::Media(cmd) => {
                let n = format!("{cmd:?}").to_lowercase();
                push(format!("panel:media:{n}"), n, "Media", json!({}));
            }
            Hit::MediaBar(kind, ..) => {
                let n = format!("{kind:?}").to_lowercase();
                let note = "a click at the centre goes to 50 %; ref panel:mediabar:<seek|volume>@N clicks at N %";
                push(format!("panel:mediabar:{n}"), format!("{n} bar"), "Media", json!({ "note": note }));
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
        Some((b, n)) if r.starts_with("panel:level:") || r.starts_with("panel:mediabar:") => {
            (b, Some(n.trim_end_matches('%').parse::<f64>().map_err(|_| format!("{r}: @ takes a percentage"))?.clamp(0.0, 100.0)))
        }
        _ => (r, None),
    };
    // A frame ref without its monitor means the active one's.
    let full;
    let base = match base.strip_prefix("panel:frame:") {
        Some(k) if !k.contains('/') => {
            full = format!("{base}/{}", crate::wmc::active_monitor(&app.core.wm).unwrap_or_default());
            full.as_str()
        }
        _ => base,
    };
    let row = rows(app).into_iter().find(|v| v["ref"] == base).ok_or_else(|| {
        if base.starts_with("panel:frame:") {
            format!("{base} is not in the frame now: read panel:rows again")
        } else if palette::is_open(app) {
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
    let host = crate::pages::host(app);
    match app.hits(&host).and_then(|h| h.at(x, y)).cloned() {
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
    // A quiet start page clicked: it takes the keyboard and its monitor becomes the active one.
    if app.ui.card.quiet && app.ui.card.start {
        return wake(app);
    }
    let host = crate::pages::host(app);
    match app.hits(&host).and_then(|h| h.at(x, y)).cloned() {
        Some(Hit::Row(i)) => palette::click_row(app, i),
        Some(Hit::AiLine(i)) => palette::click_ai_line(app, i),
        Some(Hit::Workspace(id)) => {
            focus_workspace(app, id);
        }
        Some(Hit::OvWin(a)) => crate::overview::press(app, a, x, y),
        Some(Hit::OvMin(a)) => crate::overview::click_min(app, a),
        Some(Hit::Agent(pid)) => crate::agents::jump(app, pid),
        Some(Hit::AgentBtn(pid, b)) => crate::agents::press(app, pid, b),
        Some(Hit::Quick(i)) => {
            if let Some(p) = app.ui.pal.open.as_mut() {
                p.area = Area::Left;
                p.left_sel = i;
            }
            // A switch switches, a chip opens its view (its quick action: right click or Space).
            run_quick(app, i, false);
        }
        Some(Hit::Level(i, bx, bw)) => palette::level_press(app, i, x, bx, bw),
        Some(Hit::MediaBar(kind, bx, bw)) => palette::music::bar_click(app, kind, x, bx, bw),
        Some(Hit::QuickMenu(i)) => {
            if let Some(p) = app.ui.pal.open.as_mut() {
                p.area = Area::Left;
                p.left_sel = i;
            }
            run_quick(app, i, false);
        }
        Some(Hit::Open) => {}
        Some(Hit::Power(name)) => close_then(app, luneo_proto::Call { name: name.into(), params: json!({}) }),
        Some(Hit::ChatBig) => palette::go_big(app),
        Some(Hit::ChatChip(i)) => {
            palette::chatctx::toggle(app, i);
            refresh(app);
        }
        Some(Hit::AiUndo) => {
            palette::undo_answer(app);
            refresh(app);
        }
        Some(Hit::AiDeny) => {
            crate::ai::decline_one(app, "the user declined");
            refresh(app);
        }
        Some(h @ (Hit::ChatModels | Hit::ChatHistory)) => {
            palette::open_chat_picker(app, if h == Hit::ChatModels { palette::Mode::Models } else { palette::Mode::History });
            refresh(app);
        }
        Some(Hit::NewChat) => {
            palette::new_chat(app);
            refresh(app);
        }
        Some(Hit::Mic) => {
            crate::dictate::mic_toggle(app);
            refresh(app);
        }
        Some(h @ (Hit::Search | Hit::AskField)) => palette::focus_field(app, h == Hit::AskField),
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
    // The conversation on the start page: ↑ with an empty field (nothing to confirm) goes to
    // the apps' pictures above it (B-208 step 3).
    if k.sym == Keysym::Up
        && !k.shift
        && palette::chat_page(app, app.ui.pal.open.as_deref().expect("open"))
        && !palette::ai_has_rows(app)
        && let Some(first) = first_tile(app)
    {
        if let Some(p) = app.ui.pal.open.as_mut() {
            p.area = Area::Ws;
        }
        app.ui.ov.sel = Some(first);
        refresh(app);
        return;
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
    let first = first_tile(app);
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

/// The first picture on the start page's stage (its apps are hidden while it shows, so the
/// overview's focused workspace is empty and no target on the page).
fn first_tile(app: &App) -> Option<crate::overview::Target> {
    use crate::overview::Target;
    match app.ui.ov.ov.run.first() {
        Some(r) if r.monitor.is_empty() => Some(Target::Min(r.address.clone())),
        Some(r) => Some(Target::Win(r.address.clone())),
        None => crate::overview::first_target(app),
    }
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
    // The start page shows no agents column any more (B-208: the frame's dots and the Agents app).
    app.ui.agent_sel = None;
    app.ui.sel = (ui::feed_len(app) > 0).then_some(0);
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
                        && first_tile(app).is_some() =>
                {
                    app.ui.sel = None;
                    set(app, Area::Ws);
                    app.ui.ov.sel = first_tile(app);
                }
                Keysym::Down if app.ui.sel.is_some_and(|s| s + 1 < n) => app.ui.sel = app.ui.sel.map(|s| s + 1),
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
    let host = crate::pages::host(app);
    // Over the notifications: one notification per notch (the paint keeps it in range).
    let r = app.ui.feed_rect.get();
    if let Some(p) = app.pointer_at.as_ref().filter(|p| p.role == host)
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
    if let Some(p) = app.pointer_at.as_ref().filter(|p| p.role == host)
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
        && let Some(p) = app.pointer_at.as_ref().filter(|p| p.role == host)
        && let Some(Hit::Level(i, ..)) = app.hits(&host).and_then(|h| h.at(p.x as f32, p.y as f32)).cloned()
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
        let (px, py) = app.pointer_at.as_ref().filter(|p| p.role == host).map_or((0.0, 0.0), |p| (p.x as f32, p.y as f32));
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
        "keyboard": app.kb_role.as_ref().map(|r| format!("{r:?}")),
        "binds": crate::lookup::count(&app.ui.card.lookup),
    })
}
