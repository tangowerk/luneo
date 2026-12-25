//! The panel: the surface with the search on top and the dashboard around the main area, on the focused monitor.
//! Super+Space (CLI/MCP `panel`) opens it; nothing of it is visible while closed. It hangs from the top of the app
//! area; the pickers (emoji, clipboard, folder, System menu) are the same surface as a small popup in the middle, and a
//! luneo app ([`crate::pages`]) paints through here with its own window as the host.
//!
//! A catcher over the whole monitor lies under the panel: a click on it closes the panel.
//!
//! The search field always has the keyboard. With an empty query the arrow keys move a selection across the areas
//! (within a column up/down, at the edge into the neighbour); typing goes to the query and back to the main list. The
//! query, the entries and the main list live in [`crate::search`].

use std::time::{Duration, Instant};

use calloop::RegistrationToken;
use calloop::timer::{TimeoutAction, Timer};
use luneo_render::{Canvas, Rgba};
use serde_json::{Value as Json, json};
use smithay_client_toolkit::seat::keyboard::Keysym;
use smithay_client_toolkit::shell::wlr_layer::{Anchor, KeyboardInteractivity, Layer};

use crate::draw;
use crate::app::{App, Input, KeyIn, Role, Spec};
use crate::surface::{SILENT, Surface};
use crate::osd::Phase;
use crate::search::{self, Area, Search};

pub mod empty;
mod front;
use crate::hits::{FeedHit, Hit, Hits, SetupHit};
use crate::toasts::RowUi;
use crate::status::{self, Load};
use crate::theme::Theme;
use crate::{ipc, ui};

/// Load meter refresh while open.
const LOAD_TICK: Duration = Duration::from_secs(1);
/// After closing, a replayed bind waits this long (the keyboard focus must be back).
const BIND_DELAY: Duration = Duration::from_millis(120);
/// Popup size (B-199 2c: emoji, clipboard, folder over the focused app); smaller app areas clip it.
const PANEL_W: f32 = 760.0;
const PANEL_H: f32 = 540.0;
/// Space kept free around the panel on each side of a small output.
const PANEL_MARGIN: f32 = 8.0;
const SEARCH_H: f32 = 56.0;
const FOOT_H: f32 = 34.0;
const TILE_H: f32 = 52.0;

/// Panel state that outlives one opening, plus the open panel's surface state.
#[derive(Default)]
pub struct State {
    pub output: Option<String>,
    phase: Phase,
    anim: Option<RegistrationToken>,
    pub load: Load,
    load_timer: Option<RegistrationToken>,
    clock_timer: Option<RegistrationToken>,
    /// Repaints that wait a moment ([`refresh_soon`], [`repaint_soon`]).
    soon: Soon,
    /// "14:32" and "Fri 4 Dec".
    clock: (String, String),
    /// The panel's content while it fades out (the search state is gone by then).
    fading: Option<Box<Search>>,
    /// Key binds for the lookup (read at every opening: binds change with reloads).
    pub lookup: Vec<crate::lookup::Group>,
    /// The catcher was placed again and still needs its (transparent) frame.
    catcher_dirty: bool,
    /// The panel's AI is using mouse or keyboard (B-040): the panel is unmapped, the search
    /// state and the conversation stay; the hotkey or the end of the turn bring it back.
    pub aside: bool,
    /// Opening → first frame committed (ms), for introspection.
    opened: Option<Instant>,
    /// Clickable region under the pointer (hand cursor, highlight).
    hover: Option<[f32; 4]>,
    pub first_frame_ms: Option<f64>,
    /// The panel (search, AI) and not a small picker: it hangs from the top edge of the app area,
    /// across its whole width.
    pub big: bool,
    /// It opened by itself (its monitor lost its last app): an app that shows up there closes it
    /// while nothing was typed.
    auto: bool,
    /// Monitors known to be without apps: the panel opens by itself only when one becomes empty.
    empties: std::collections::BTreeSet<String>,
}

/// Layout of the panel inside its surface (logical px).
#[derive(Clone, Copy, Debug)]
pub struct Geo {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    /// Room under the panel (shadow, enter motion), clipped like x / y to what the output has.
    pub below: f32,
    /// The panel: from the top edge, the full width, only the lower corners round.
    pub big: bool,
    /// A luneo app (B-199 2b): the whole surface, opaque.
    pub page: bool,
}

impl Geo {
    fn gap(t: &Theme) -> f32 {
        (t.pad - 2.0).max(8.0)
    }
}

/// Panel size on an output of logical size `ow`×`oh`: fixed, smaller on outputs that lack the room.
fn panel_size(ow: f32, oh: f32, want_h: f32) -> (f32, f32) {
    let w = PANEL_W.min(ow - 2.0 * PANEL_MARGIN).max(320.0);
    let h = want_h.min(oh - 2.0 * PANEL_MARGIN).max(240.0);
    (w.round(), h.round())
}

/// The panel's height with the search, and the most it takes with the AI's conversation.
const BIG_H: f32 = 440.0;

/// The panel's height on an app area `oh` high.
fn big_h(oh: f32) -> f32 {
    BIG_H.min(oh - 24.0).max(240.0).round()
}

pub fn geo(t: &Theme, ow: f32, oh: f32) -> Geo {
    geo_h(t, ow, oh, PANEL_H)
}

fn geo_h(t: &Theme, ow: f32, oh: f32, want_h: f32) -> Geo {
    let (w, h) = panel_size(ow, oh, want_h);
    // The shadow room shrinks where the output has no space for it: a surface larger than the
    // output would be clipped (or moved) by the compositor.
    let (side, top, below) = draw::shadow_room(t);
    let below = below.max(t.motion.enter_y);
    let side = side.min(((ow - w) / 2.0).max(0.0));
    let free_v = (oh - h).max(0.0);
    let (top, below) = if top + below > free_v { (top.min(free_v / 2.0), below.min(free_v / 2.0)) } else { (top, below) };
    Geo { x: side, y: top, w, h, below, big: false, page: false }
}

/// Pickers that type into the focused app stay a small popup over it (B-199 2c: popups); the System
/// menu too (B-208: the frame's Power chip, the panel has no System box any more).
fn picker(mode: search::Mode) -> bool {
    matches!(
        mode,
        search::Mode::Emoji
            | search::Mode::Clipboard
            | search::Mode::Folder
            | search::Mode::Menu
    )
}

/// The open panel's layout: the panel hangs from the top, a picker lies in the middle, a luneo app
/// fills its surface.
fn panel_geo(app: &App) -> Geo {
    if crate::pages::hosting(app).is_some() {
        let (w, h) = app.surface_logical(&crate::pages::host(app)).unwrap_or((1200, 800));
        return Geo { x: 0.0, y: 0.0, w: w as f32, h: h as f32, below: 0.0, big: false, page: true };
    }
    let out = app.ui.panel.output.clone();
    let (ow, oh) = out_size(app, out.as_deref());
    if app.ui.panel.big {
        return big_geo(&app.theme, ow, oh);
    }
    geo(&app.theme, ow, oh)
}

fn big_geo(t: &Theme, ow: f32, oh: f32) -> Geo {
    let h = big_h(oh);
    Geo { x: 0.0, y: 0.0, w: ow, h, below: draw::shadow_room(t).2.min(oh - h), big: true, page: false }
}

/// Surface size for `g`: the panel plus shadow room.
fn surface_size(g: &Geo) -> (u32, u32) {
    ((g.w + 2.0 * g.x).ceil() as u32, (g.y + g.h + g.below).ceil() as u32)
}

/// The room the panel has: the output without luneo's frame (B-199 S2: the panel lies in the app
/// area, status line and app list stay beside it).
fn out_size(app: &App, output: Option<&str>) -> (f32, f32) {
    let (w, h) = app.output_size(output).unwrap_or((1920.0, 1080.0));
    let (zw, zh) = app.frame_zone(output);
    (w - zw, h - zh)
}

/// The panel and its catcher keep out of the frame's zones (0) when the frame is there, else they
/// cover the whole output (-1).
fn keep_out_of_frame(app: &mut App, role: Role, output: Option<&str>) {
    let zone = if app.frame_zone(output) != (0.0, 0.0) { 0 } else { -1 };
    app.set_exclusive_zone(&role, zone);
}

fn spec(app: &App, output: Option<String>) -> Spec {
    let (ow, oh) = out_size(app, output.as_deref());
    // The panel's surface always has the room of the conversation: Tab switches without a resize.
    let (anchor, size) = if app.ui.panel.big {
        let g = big_geo(&app.theme, ow, oh);
        (Anchor::TOP | Anchor::LEFT | Anchor::RIGHT, (0, surface_size(&g).1))
    } else {
        (Anchor::empty(), surface_size(&geo(&app.theme, ow, oh)))
    };
    Spec {
        layer: Layer::Overlay,
        anchor,
        size,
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
    search::is_open(app)
}

// ---------------------------------------------------------------------------------------------
// Open / close

/// Shows the panel for the freshly created search state (called by [`search::open_mode`]).
pub fn open(app: &mut App, output: Option<String>) {
    let t0 = Instant::now();
    if let Some(tk) = app.ui.panel.anim.take() {
        app.handle().remove(tk);
    }
    app.ui.panel.fading = None;
    app.ui.panel.aside = false;
    let big = app.ui.search.open.as_ref().is_some_and(|p| !picker(p.mode));
    let here = app.is_mapped(&Role::Panel) && app.ui.panel.output == output && app.ui.panel.big == big;
    app.ui.panel.big = big;
    app.ui.panel.auto = false;
    if !here {
        app.unmap(&Role::Panel);
        app.unmap(&Role::Catcher);
    }
    app.ui.panel.output = output.clone();
    app.ui.panel.opened = Some(t0);
    app.ui.sel = None;
    app.ui.menu_clear();
    app.ui.feed.scroll.set(0.0);
    app.ui.feed.target.set(0.0);
    app.ui.agent_sel = None;
    // Toasts give way to the panel.
    ui::clear_toasts(app);
    app.ui.panel.load.reset();
    app.ui.panel.load.sample();
    crate::agents::panel(app, true);
    start_ticks(app);
    if let Some(s) = &mut app.core.sysbus {
        s.refresh_wifi();
    }
    let s = spec(app, output.clone());
    app.place(Role::Panel, s);
    let o = app.ui.panel.output.clone();
    keep_out_of_frame(app, Role::Panel, o.as_deref());
    crate::browser::keys::sync(app);
    app.place(Role::Catcher, catcher_spec(output.clone()));
    keep_out_of_frame(app, Role::Catcher, output.as_deref());
    // Its configure may come after the panel's first frame: paint it whenever it is ready.
    app.ui.panel.catcher_dirty = true;
    if here {
        app.ui.panel.phase = Phase::Entering(app.anim_start());
        frame(app);
    } else {
        app.ui.panel.phase = Phase::Pending;
    }
    ipc::broadcast(app, "panel", json!({ "open": true, "output": output }));
}

/// The panel is open but a window has the keyboard (shared mode), or the panel stepped aside
/// for the AI: the hotkey takes it back.
pub fn wants_keyboard(app: &App) -> bool {
    is_open(app) && app.ui.panel.aside
}

/// The panel is open on another monitor than the active one, where a window has the keyboard: the hotkey opens it here.
pub fn elsewhere(app: &App) -> bool {
    is_open(app) && !app.ui.panel.aside && app.kb_role != Some(Role::Panel) && app.output.is_some() && app.ui.panel.output != app.output
}

/// Shared mode, a window has the keyboard: a fresh map of the on-demand panel gets it back
/// (Hyprland gives a newly mapped on-demand layer the keyboard; it has no dispatcher for it).
pub fn take_keyboard(app: &mut App) {
    if app.ui.panel.aside {
        return come_back(app);
    }
    if app.kb_role == Some(Role::Panel) {
        return;
    }
    app.unmap(&Role::Panel);
    let sp = spec(app, app.ui.panel.output.clone());
    app.place(Role::Panel, sp);
    let o = app.ui.panel.output.clone();
    keep_out_of_frame(app, Role::Panel, o.as_deref());
    app.ui.panel.phase = Phase::Pending;
}

/// The panel's AI is about to click or type (B-040): the panel gets out of the way (it holds the
/// keyboard and covers the middle of the screen) but stays open with its conversation.
pub fn step_aside(app: &mut App) {
    if !is_open(app) || app.ui.panel.aside {
        return;
    }
    app.ui.panel.aside = true;
    app.unmap(&Role::Panel);
    app.unmap(&Role::Catcher);
    app.ui.panel.phase = Phase::Pending;
    ipc::broadcast(app, "panel", json!({ "open": true, "aside": true }));
}

/// The panel comes back after [`step_aside`] (the AI's turn ended, or the hotkey).
pub fn come_back(app: &mut App) {
    if !std::mem::take(&mut app.ui.panel.aside) || !is_open(app) {
        return;
    }
    let out = app.ui.panel.output.clone();
    app.place(Role::Panel, spec(app, out.clone()));
    keep_out_of_frame(app, Role::Panel, out.as_deref());
    app.place(Role::Catcher, catcher_spec(out.clone()));
    keep_out_of_frame(app, Role::Catcher, out.as_deref());
    app.ui.panel.catcher_dirty = true;
    app.ui.panel.phase = Phase::Pending;
    ipc::broadcast(app, "panel", json!({ "open": true, "output": out }));
}

/// Reads the key binds for the lookup (before the entries are built).
pub fn load_lookup(app: &mut App) {
    // luneo's own bind list is what luneo-wm runs.
    let all = crate::wmc::lookup_binds(app);
    let layout = app.keymap.as_deref().and_then(crate::keymap::Layout::compile);
    let mut groups = crate::lookup::from_binds(&crate::lookup::binds_json(&all), &[], layout.as_ref(), true);
    // luneo-wm's own keys come before the search prefixes and capture keys.
    let at = groups.iter().position(|g| g.name == "Search prefixes").unwrap_or(groups.len());
    groups.insert(at, crate::lookup::builtin_group(layout.as_ref()));
    app.ui.panel.lookup = groups;
}

/// The search state was taken (closing): fade the panel out with `last` painted, then unmap.
pub fn closed(app: &mut App, last: Box<Search>) {
    app.ui.panel.aside = false;
    stop_ticks(app);
    crate::setup::closed(app);
    app.ui.menu_clear();
    app.ui.sel = None;
    app.core.items.mark_read();
    if let Some(tk) = app.ui.panel.anim.take() {
        app.handle().remove(tk);
    }
    app.ui.panel.auto = false;
    if matches!(app.ui.panel.phase, Phase::Pending | Phase::Hidden) || !app.is_mapped(&Role::Panel) {
        app.ui.panel.phase = Phase::Hidden;
        app.unmap(&Role::Panel);
        app.unmap(&Role::Catcher);
    } else {
        // Hand the keyboard back right away, not after the fade: a replayed bind and the user's next
        // keys must reach the window underneath.
        let mut sp = spec(app, app.ui.panel.output.clone());
        sp.keyboard = KeyboardInteractivity::None;
        app.place(Role::Panel, sp);
        let o = app.ui.panel.output.clone();
        keep_out_of_frame(app, Role::Panel, o.as_deref());
        app.ui.panel.fading = Some(last);
            app.ui.panel.phase = Phase::Leaving(app.anim_start());
        frame(app);
    }
    crate::agents::panel(app, false);
    ipc::broadcast(app, "panel", json!({ "open": false }));
    crate::browser::keys::sync(app);
}

/// luneo-wm's views changed: monitors without apps get their calm surface, and the panel opens by
/// itself when the active monitor has become empty (also after the login). Esc leaves the surface.
pub fn stage_changed(app: &mut App) {
    // Left behind by an older luneod's start page: the apps it hid come back.
    let left: Vec<String> = app.core.wm.workspaces.iter().filter(|v| v.shown && v.layout == "start").map(|v| v.output.clone()).collect();
    if !left.is_empty() {
        for o in left {
            crate::wmc::set_start(app, &o, 0);
        }
        return;
    }
    empty::sync(app);
    if crate::lock::is_locked(app) {
        return;
    }
    let now: std::collections::BTreeSet<String> = empty::outputs(app).into_iter().collect();
    // It opened by itself and an app shows up under it: nothing typed yet, it gives way.
    if app.ui.panel.auto
        && app.ui.panel.output.as_ref().is_some_and(|o| !now.contains(o))
        && app.ui.search.open.as_ref().is_some_and(|p| p.query.is_empty())
    {
        close(app);
    }
    // A luneo app is on its way to the screen: its monitor isn't empty for long.
    if crate::pages::pending(app) {
        app.ui.panel.empties.retain(|o| now.contains(o));
        return;
    }
    let active = crate::wmc::active_monitor(&app.core.wm).filter(|o| now.contains(o) && !app.ui.panel.empties.contains(o));
    app.ui.panel.empties = now;
    if let Some(out) = active.filter(|_| !is_open(app)) {
        search::open(app, Some(out));
        app.ui.panel.auto = true;
    }
}

/// Closes the panel (and everything the search previewed).
pub fn close(app: &mut App) {
    app.ui.quiet_open = false;
    search::close(app);
}

fn stop_ticks(app: &mut App) {
    for t in [app.ui.panel.load_timer.take(), app.ui.panel.clock_timer.take()].into_iter().flatten() {
        app.handle().remove(t);
    }
}

fn clock_now() -> ((String, String), u32) {
    let (s, sec) = status::clock();
    // "Fri 4 Dec  14:32"; the panel shows the full date ("Friday 4 December").
    let time = s.rsplit_once("  ").map_or(s.clone(), |(_, t)| t.to_string());
    ((time, crate::saver::clock_text().1), sec)
}

/// The time zone changed (Setup → Date & time): show the new time now, not at the next minute.
pub fn clock_changed(app: &mut App) {
    app.ui.panel.clock = clock_now().0;
}

fn start_ticks(app: &mut App) {
    stop_ticks(app);
    let (clock, sec) = clock_now();
    app.ui.panel.clock = clock;
    // The panel shows no meters: the 1 s tick only keeps the agents' times right.
    if app.ui.panel.big && app.core.agents.list.is_empty() {
        return;
    }
    app.ui.panel.load_timer = app
        .handle()
        .insert_source(Timer::from_duration(LOAD_TICK), |_, _, app: &mut App| {
            repaint(app);
            TimeoutAction::ToDuration(LOAD_TICK)
        })
        .ok();
    let first = Duration::from_secs((60 - sec.min(59)) as u64) + Duration::from_millis(50);
    app.ui.panel.clock_timer = app
        .handle()
        .insert_source(Timer::from_duration(first), |_, _, app: &mut App| {
            let (clock, sec) = clock_now();
            app.ui.panel.clock = clock;
            repaint(app);
            TimeoutAction::ToDuration(Duration::from_secs((60 - sec.min(59)) as u64) + Duration::from_millis(50))
        })
        .ok();
}

/// After closing: replays a bind's keys through the virtual keyboard.
/// Closes the panel, then runs `call` once luneo-wm gave the keyboard back: while the panel holds
/// the exclusive keyboard, Hyprland refuses to focus a window (clicks in the overview or on an
/// agent did nothing). Failures come as a toast, the panel is gone by then.
pub fn close_then(app: &mut App, call: luneo_proto::Call) {
    close(app);
    let mut call = Some(call);
    let _ = app.handle().insert_source(Timer::from_duration(BIND_DELAY), move |_, _, app: &mut App| {
        let Some(call) = call.take() else { return TimeoutAction::Drop };
        let name = call.name.clone();
        if let Err(e) = crate::actions::run(app, call, false, true, true) {
            eprintln!("luneod: {name}: {}", e.message);
            let it = crate::items::needs("panel.action", "window", "Couldn't switch there", e.message, crate::items::Urgency::Normal);
            crate::status::set(app, "panel.action", Some(it));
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

/// Repaints that wait for the end of [`SOON_GAP`], and whose they are.
#[derive(Default)]
struct Soon {
    timer: bool,
    all: bool,
    /// None: the panel; Some: that luneo app.
    hosts: Vec<Option<search::Mode>>,
}

/// Frames committed faster wait in the image pool for the compositor to release a buffer, and synchronous paints per motion
/// event pile up into slow motion.
const SOON_GAP: Duration = Duration::from_millis(16);

/// [`refresh`], at most once per [`SOON_GAP`] however often it is asked (bursts of events).
#[track_caller]
pub fn refresh_soon(app: &mut App) {
    app.ui.panel.soon.all = true;
    soon(app, std::panic::Location::caller());
}

/// [`repaint`] of the panel or the luneo app that hosts its code now, at most once per [`SOON_GAP`] (pointer drags).
#[track_caller]
pub fn repaint_soon(app: &mut App) {
    let host = crate::pages::hosting(app);
    if !app.ui.panel.soon.hosts.contains(&host) {
        app.ui.panel.soon.hosts.push(host);
    }
    soon(app, std::panic::Location::caller());
}

fn soon(app: &mut App, at: &'static std::panic::Location<'static>) {
    if app.ui.panel.soon.timer {
        return;
    }
    app.ui.panel.soon.timer = true;
    let _ = app.handle().insert_source(Timer::from_duration(SOON_GAP), move |_, _, app: &mut App| {
        // What a key or a click painted meanwhile isn't in it any more.
        let due = std::mem::take(&mut app.ui.panel.soon);
        if due.all {
            crate::audit::cause(at);
            refresh(app);
            return TimeoutAction::Drop;
        }
        for host in due.hosts {
            crate::audit::cause(at);
            match host {
                None => {
                    repaint(app);
                }
                Some(mode) => crate::pages::repaint(app, mode),
            }
        }
        TimeoutAction::Drop
    });
}

/// What luneod knows has changed (a level, a device, a setting, a message): the panel draws again, and every luneo app that
/// may show it. Inside a luneo app's own handlers: that app, as [`repaint`]. Returns whether it drew.
#[track_caller]
pub fn refresh(app: &mut App) -> bool {
    crate::audit::cause(std::panic::Location::caller());
    if crate::pages::hosting(app).is_some() {
        return repaint(app);
    }
    let t0 = std::time::Instant::now();
    app.ui.panel.soon.all = false;
    let drew = repaint(app);
    let t1 = std::time::Instant::now();
    crate::pages::refresh_all(app);
    if crate::audit::on() {
        eprintln!("luneod: audit refresh paint {:?} pages {:?}", t1 - t0, t1.elapsed());
    }
    drew
}

/// Somebody did something on this surface that shows nowhere else (typed, scrolled, pointed, unfolded): the panel draws again,
/// inside a luneo app's handlers that app. An animating panel draws on its next frame. Returns whether it drew.
#[track_caller]
pub fn repaint(app: &mut App) -> bool {
    crate::audit::cause(std::panic::Location::caller());
    let host = crate::pages::hosting(app);
    app.ui.panel.soon.hosts.retain(|h| *h != host);
    if host.is_some() {
        return paint_page(app);
    }
    matches!(app.ui.panel.phase, Phase::Shown) && is_open(app) && paint_now(app, 1.0)
}

/// Paints the hosting luneo app (inside `pages::with`) once its toplevel is configured.
pub fn paint_page(app: &mut App) -> bool {
    let host = crate::pages::host(app);
    let drew = app.surface_logical(&host).is_some_and(|(w, h)| w > 0 && h > 0) && is_open(app) && paint_now(app, 1.0);
    drew
}

/// Paints panel and catcher at `v`. Returns whether the panel drew.
fn paint_now(app: &mut App, v: f32) -> bool {
    let host = crate::pages::host(app);
    let t = app.theme;
    let g = panel_geo(app);
    if !g.page && (!matches!(app.ui.panel.phase, Phase::Shown) || app.ui.panel.catcher_dirty) {
        if paint_dim(app) {
            app.ui.panel.catcher_dirty = false;
        }
    }
    let view = View::of(app);
    let drew = app.present(&host, |app, c, _, _| {
        let p = app.ui.search.open.as_deref().or(app.ui.panel.fading.as_deref());
        match p {
            Some(p) => paint(c, &t, &g, p, &view, app, v),
            None => Hits::default(),
        }
    });
    if drew
        && !g.page
        && let Some(t0) = app.ui.panel.opened.take()
    {
        app.ui.panel.first_frame_ms = Some(t0.elapsed().as_secs_f64() * 1000.0);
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

/// The panel appears and disappears at once (2026-12-05: no effect, as fast as possible);
/// `phase` only tracks whether its first frame is still waiting for the configure.
fn frame(app: &mut App) {
    if let Some(tk) = app.ui.panel.anim.take() {
        app.handle().remove(tk);
    }
    match app.ui.panel.phase {
        Phase::Hidden => {}
        Phase::Leaving(_) => {
            app.ui.panel.phase = Phase::Hidden;
            app.ui.panel.fading = None;
            app.unmap(&Role::Panel);
            app.unmap(&Role::Catcher);
        }
        _ => {
            if paint_now(app, 1.0) {
                app.ui.panel.phase = Phase::Shown;
            }
        }
    }
}

/// Everything the panel shows besides the search state (copied for painting).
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

#[allow(clippy::too_many_arguments)]
fn paint(c: &mut Canvas, t: &Theme, g: &Geo, p: &Search, v: &View, app: &App, vis: f32) -> Hits {
    let mut hits = Hits::default();
    // Set again below only where the agents column shows; a stale one caught the wheel in other modes.
    app.ui.feed_rect.set([0.0; 4]);
    draw::enter(c, t, vis);
    let start = c.mark();
    let gap = Geo::gap(t);

    // Setup: the search on top, the setup body, the footer (no status line).
    if p.mode == search::Mode::Setup {
        search::paint_input(c, t, p, g.x + gap, g.y, g.w - 2.0 * gap, SEARCH_H, crate::dictate::mic(app));
        search_hits(app, g, gap, &mut hits);
        c.rect(g.x, g.y + SEARCH_H, g.w, t.border, t.line);
        let by = g.y + SEARCH_H + t.border;
        crate::setup::paint(c, t, app, g.x, by, g.w, g.y + g.h - FOOT_H - by, &mut hits);
        let fy = g.y + g.h - FOOT_H;
        c.rect(g.x, fy, g.w, t.border, t.line);
        let (_, note, _) = search::footer(p, Area::Main);
        let ff = draw::ui(t, t.fs_small, false);
        let (s, col) = match note {
            Some((s, err)) => (s, if err { t.warn } else { t.accent }),
            None => (crate::setup::hint(app).to_string(), t.muted),
        };
        let s = draw::fit(c, &s, ff, g.w - 4.0 * gap);
        c.text(g.x + gap + 8.0, fy + FOOT_H / 2.0, &s, ff, col);
        hover_overlay(c, t, app, &hits);
        panel_box(c, t, g, start, &mut hits);
        draw::leave(c);
        return hits;
    }

    if g.page {
        return paint_page_list(c, t, g, p, app, start);
    }
    if g.big {
        return front::paint(c, t, g, p, v, app, start);
    }

    // The picker (emoji, clipboard, folder; B-199 2c makes them popups): search, list, footer.
    paint_page_list(c, t, g, p, app, start)
}

/// A luneo app with a list (Audio, Network, Bluetooth, Music, Themes, Keys): the
/// search on top, the list below, the footer.
fn paint_page_list(c: &mut Canvas, t: &Theme, g: &Geo, p: &Search, app: &App, start: usize) -> Hits {
    let mut hits = Hits::default();
    let gap = Geo::gap(t);
    search::paint_input(c, t, p, g.x + gap, g.y, g.w - 2.0 * gap, SEARCH_H, crate::dictate::mic(app));
    search_hits(app, g, gap, &mut hits);
    c.rect(g.x, g.y + SEARCH_H, g.w, t.border, t.line);
    let by = g.y + SEARCH_H + t.border;
    let fy = g.y + g.h - FOOT_H;
    search::paint_main(c, t, p, g.x + gap, by + gap, g.w - 2.0 * gap, fy - by - 2.0 * gap, &mut hits);
    c.rect(g.x, fy, g.w, t.border, t.line);
    let (hint, note, count) = search::footer(p, p.area);
    let ff = draw::ui(t, t.fs_small, false);
    let (s, col) = match note {
        Some((s, err)) => (s, if err { t.warn } else { t.accent }),
        None => (hint, t.faint),
    };
    let cw = c.measure(&count, ff);
    c.text(g.x + g.w - gap - 8.0 - cw, fy + FOOT_H / 2.0, &count, ff, t.muted);
    let s = draw::fit(c, &s, ff, g.w - 4.0 * gap - cw);
    c.text(g.x + gap + 8.0, fy + FOOT_H / 2.0, &s, ff, col);
    hover_overlay(c, t, app, &hits);
    panel_box(c, t, g, start, &mut hits);
    draw::leave(c);
    hits
}

/// The search field and, with dictation on, its microphone at the right end.
fn search_hits(app: &App, g: &Geo, gap: f32, hits: &mut Hits) {
    hits.push(g.x + gap, g.y, g.w - 2.0 * gap, SEARCH_H, Hit::Search);
    if crate::dictate::mic(app).is_some() {
        hits.push(g.x + g.w - gap - search::MIC_W, g.y + 4.0, search::MIC_W, SEARCH_H - 8.0, Hit::Mic);
    }
}

/// What reacts to a click: everything but the panel's background.
fn clickable(h: &Hit) -> bool {
    !matches!(h, Hit::Open | Hit::Search)
}

/// A light veil over the clickable region under the pointer.
fn hover_overlay(c: &mut Canvas, t: &Theme, app: &App, hits: &Hits) {
    let host = crate::pages::host(app);
    if app.ui.panel.hover.is_none() {
        return;
    }
    let Some(p) = app.pointer_at.as_ref().filter(|p| p.role == host) else { return };
    let Some((r, _)) = hits.at_rect(p.x as f32, p.y as f32).filter(|(_, h)| clickable(h)) else { return };
    c.rrect(r[0], r[1], r[2], r[3], (t.radius * 0.6).min(8.0), Rgba(t.text.0, t.text.1, t.text.2, 34));
}

pub static PANEL: Surface = Surface {
    draw: |app, _| frame(app),
    pointer,
    closed: |app, _| surface_closed(app),
    images: |app| {
        if app.is_mapped(&Role::Panel) {
            frame(app);
        }
    },
    ..SILENT
};

/// The dimmed desktop under the panel: a click on it closes the panel.
pub static CATCHER: Surface = Surface {
    draw: |app, _| frame(app),
    pointer: |app, ev| {
        if let Input::Click(..) = ev {
            close(app);
        }
    },
    closed: |app, _| surface_closed(app),
    ..SILENT
};

/// The pointer on the panel or on the luneo app that hosts its code.
pub fn pointer(app: &mut App, ev: &Input) {
    match *ev {
        Input::Click(_, x, y) => click(app, x, y),
        Input::RightClick(_, x, y) => right_click(app, x, y),
        Input::Motion(_, x, y) if crate::setup::dragging(app) => {
            crate::setup::drag_motion(app, x, y);
            repaint_soon(app);
        }
        Input::Release(_, x, y) if crate::setup::dragging(app) => {
            crate::setup::drag_end(app, x, y);
            repaint(app);
        }
        Input::Motion(_, x, _) if search::level_dragging(app) => {
            search::level_drag_motion(app, x);
            repaint_soon(app);
        }
        Input::Release(..) if search::level_dragging(app) => search::level_drag_end(app),
        Input::Motion(_, x, y) => hover(app, x, y),
        Input::Leave(_) => hover(app, -1.0, -1.0),
        Input::Scroll(_, dy) => scroll(app, dy),
        _ => {}
    }
}

/// The pointer moved over the panel (x < 0: it left): the hand cursor and the highlight follow
/// the clickable region under it; repaints only when that region changes.
pub fn hover(app: &mut App, x: f32, y: f32) {
    let host = crate::pages::host(app);
    let r = app.hits(&host).and_then(|h| h.at_rect(x, y)).filter(|(_, h)| clickable(h)).map(|(r, _)| r);
    app.set_hand(r.is_some());
    if r != app.ui.panel.hover {
        app.ui.panel.hover = r;
        if is_open(app) {
            repaint_soon(app);
        }
    }
}

/// The panel box beneath everything painted since `start`.
fn panel_box(c: &mut Canvas, t: &Theme, g: &Geo, start: usize, hits: &mut Hits) {
    if g.page {
        // A luneo app: opaque like any app.
        c.under(start, |c| c.rect(g.x, g.y, g.w, g.h, t.surface));
        hits.push_under(g.x, g.y, g.w, g.h, Hit::Open);
        return;
    }
    let r = (t.radius * 1.25).min(20.0);
    // The panel's upper corners lie above its surface.
    let (y, h) = if g.big { (g.y - r - 2.0, g.h + r + 2.0) } else { (g.y, g.h) };
    c.under(start, |c| {
        if let Some(s) = t.shadow {
            c.shadow(g.x, y + s.dy, g.w, h, r, s.blur * 0.5, s.color);
        }
        c.rrect(g.x, y, g.w, h, r, t.surface);
        c.border(g.x, y, g.w, h, r, t.border.max(1.0), t.line_strong);
    });
    hits.push_under(g.x, g.y, g.w, g.h, Hit::Open);
}

fn hits_extend(into: &mut Hits, from: Hits) {
    for (r, h) in from.into_vec() {
        into.push(r[0], r[1], r[2], r[3], h);
    }
}

#[allow(dead_code)]
fn tile(c: &mut Canvas, t: &Theme, e: &search::Entry, x: f32, y: f32, w: f32, sel: bool) {
    let on = e.on;
    let r = t.radius;
    let (bg, fg, sub) = if on { (t.accent, t.on_accent, t.on_accent) } else { (t.surface, t.text, t.muted) };
    c.rrect(x, y, w, TILE_H, r, bg);
    c.border(x, y, w, TILE_H, r, t.border.max(1.0), if on { t.accent } else { t.line });
    if sel {
        c.border(x - 3.0, y - 3.0, w + 6.0, TILE_H + 6.0, r + 2.0, 2.0, t.accent);
    }
    let cy = y + TILE_H / 2.0;
    let g = search::entry_glyph(e);
    let gf = draw::icon(16.0);
    let gw = c.measure(g, gf);
    c.text(x + 12.0 + (20.0 - gw) / 2.0, cy, g, gf, if on { t.on_accent } else { t.muted });
    let tx = x + 42.0;
    let tf = draw::ui(t, t.fs_body, true);
    let sf = draw::ui(t, t.fs_small, false);
    let title = draw::fit(c, &e.title, tf, w - 50.0);
    c.text(tx, cy - 8.0, &title, tf, fg);
    let d = draw::fit(c, &e.detail, sf, w - 50.0);
    c.text(tx, cy + 9.0, &d, sf, sub);
}

// ---------------------------------------------------------------------------------------------
// Input

/// The panel's clickable rows as agents see them (panel:rows): list rows and agent sessions with
/// a stable `ref` (mouse tools resolve it to the row's place at the moment of the click) and
/// their global logical rectangle.
pub fn rows(app: &App) -> Vec<Json> {
    let mut out = panel_rows(app);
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
                FHit::Clock => ("clock".to_string(), "Clock: opens the panel".to_string(), ""),
                FHit::Chip(c) => (format!("chip:{}", c.key()), format!("Status chip {}: opens its view", c.key()), ""),
                FHit::Music => ("music".into(), "Music: opens what plays".into(), ""),
                FHit::MusicPlay => ("music:play".into(), "Music: play or pause".into(), ""),
                FHit::MusicPrev => ("music:previous".into(), "Music: previous track".into(), ""),
                FHit::MusicNext => ("music:next".into(), "Music: next track".into(), ""),
                FHit::Agents => ("agents".into(), "Agent sessions (dots): opens their window".into(), ""),
                FHit::Question => ("question".into(), "Questions waiting: shows them now".into(), ""),
                FHit::Unfold(id) => ("unfold".into(), format!("Tabs of {}: folds them out", name(*id)), ""),
                FHit::Fold => continue,
                FHit::Item(id) => (format!("item:{id}"), format!("Notification {id}"), "click: open it"),
                FHit::ItemClose(id) => (format!("item-close:{id}"), "Remove this notification".into(), ""),
                FHit::ItemFold(id) => (format!("item-text:{id}"), "The notification's whole text".into(), ""),
                FHit::ItemsClear => ("items:clear".into(), "Clear all notifications".into(), ""),
                FHit::ItemsQuiet => ("items:quiet".into(), "Quiet notifications: show or hide".into(), ""),
                FHit::App(id) => match place(*id) {
                    Some(n) => (format!("app:{n}"), format!("{} (place {n})", name(*id)), "click: show it here; shift+click: beside the focused app"),
                    None => (format!("app:{}", crate::wmc::addr(*id)), name(*id), "click: show it here"),
                },
                FHit::Close(id) => (format!("close:{}", crate::wmc::addr(*id)), format!("Close {}", name(*id)), "shows while the pointer is over the app"),
                FHit::Pip(id) => (format!("pip:{}", crate::wmc::addr(*id)), format!("Picture-in-picture of {}", name(*id)), "shows while the pointer is over the app or its PiP is on"),
                FHit::AllNotes => ("notes:all".into(), "All notes: opens the Notes window".into(), ""),
                FHit::Note(key, n) => (
                    format!("note:{key}:{}", n.map_or("new".to_string(), |n| n.to_string())),
                    format!("Note of {key}"),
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
                FHit::ItemAct(id, k) => (format!("item:{id}:{k}"), format!("{k} (this notification)"), ""),
                FHit::ClipCopy => ("clipboard:copy".into(), "Copy (in the window with the keyboard)".into(), ""),
                FHit::Tray(id) => (format!("background:{id}"), format!("Background app {}", crate::tray::name(app, *id)), "click: open it; right-click: its menu"),
                FHit::TrayMore => ("background:more".into(), "All background apps".into(), ""),
                FHit::TrayMenu => continue,
                FHit::TrayBack => ("background:menu-back".into(), "Back (background app's menu)".into(), ""),
                FHit::TrayEntry(id) => (format!("background:menu:{id}"), format!("{} (background app's menu)", crate::tray::entry_name(app, *id)), ""),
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

/// The panel's, picker's or focused luneo app's clickable spots.
fn panel_rows(app: &App) -> Vec<Json> {
    // The panel (or a picker) when it shows, else the luneo app with the keyboard.
    let host = if crate::pages::hosting(app).is_some() {
        crate::pages::host(app)
    } else if search::is_open(app) && app.surface_shown(&Role::Panel) {
        Role::Panel
    } else {
        match crate::pages::focused(app) {
            Some(m) => crate::pages::role(m),
            None => return Vec::new(),
        }
    };
    // The hits of a closed (or not yet repainted) panel are stale: a click there would land in
    // whatever window is underneath now.
    if !app.surface_shown(&host) {
        return Vec::new();
    }
    let pal = crate::pages::search_on(app, &host);
    let (Some(hits), Some((gx, gy))) = (app.hits(&host), app.surface_global(&host)) else { return Vec::new() };
    let mut out: Vec<Json> = Vec::new();
    // A session's buttons show twice on the panel (the lead and the register):
    // one row per ref, the first (the lead's).
    let mut seen = std::collections::HashSet::new();
    let quick = search::quick_entries(app);
    let quick_name = |i: usize| quick.get(i).map(|e| (e.key.trim_start_matches("menu:").to_string(), e.title.clone()));
    let agent = |pid: i64| app.core.agents.list.iter().find(|s| s.pid == pid);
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
                if let Some((key, title, group, sel)) = pal.and_then(|p| search::row_info(p, *i)) {
                    push(format!("panel:row:{key}"), title, &group, json!({ "selected": sel }));
                }
            }
            Hit::Agent(pid) => {
                if let Some(s) = agent(*pid) {
                    push(format!("panel:agent:{}", s.name), s.name.clone(), "Agents", json!({ "dir": s.dir }));
                }
            }
            Hit::Search => push("panel:search".into(), "Search field".into(), "Search", json!({})),
            Hit::AskField => push("panel:ask".into(), "AI (its window)".into(), "Search", json!({})),
            Hit::Idle(i) => {
                if let Some(e) = pal.and_then(|p| p.idle.list.get(*i)) {
                    let group = if *i < pal.map_or(0, |p| p.idle.apps) { "Often used" } else { "Recent files" };
                    push(format!("panel:idle:{}", e.key), e.title.clone(), group, json!({}));
                }
            }
            Hit::RowAction(i) => push(format!("panel:action:{i}"), format!("Action {} of the selected row", i + 1), "Actions", json!({})),
            Hit::Mic => push(
                "panel:mic".into(),
                "Dictate: empty field = AI request, a mode = search, an open reply = the reply".into(),
                "Search",
                json!({ "recording": crate::dictate::mic(app) == Some(true) }),
            ),
            Hit::Quick(i) => {
                if let Some((k, title)) = quick_name(*i) {
                    let opens = search::quick_entries(app).get(*i).is_some_and(search::quick_opens);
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
                if let Some((key, title, group, _)) = pal.and_then(|p| search::row_info(p, *i)) {
                    let note = "a click at the centre sets 50 %; ref panel:level:<key>@N clicks at N %";
                    push(format!("panel:level:{key}"), format!("{title} volume"), &group, json!({ "note": note }));
                }
            }
            Hit::Power(call) => push(format!("panel:power:{call}"), format!("System: {call}"), "System", json!({})),
            Hit::Feed(FeedHit::Item(id)) => push(format!("panel:item:{id}"), format!("Notification {id}"), "Notifications", json!({})),
            Hit::Feed(FeedHit::Dismiss(id)) => push(format!("panel:dismiss:{id}"), format!("Dismiss {id}"), "Notifications", json!({})),
            Hit::Feed(FeedHit::Reply(id)) => push(format!("panel:reply:{id}"), format!("Reply to {id}"), "Notifications", json!({})),
            Hit::Feed(FeedHit::Action(id, k)) => push(format!("panel:action:{id}:{k}"), format!("Action {k}"), "Notifications", json!({})),
            Hit::Feed(FeedHit::ClearAll) => push("panel:clear_all".into(), "Clear all".into(), "Notifications", json!({})),
            Hit::Feed(FeedHit::QuietFold) => push("panel:quiet".into(), "Quiet notifications (fold)".into(), "Notifications", json!({})),
            Hit::Feed(FeedHit::Summarize) => push("panel:summarize".into(), "Summarize".into(), "Notifications", json!({})),
            Hit::Setup(SetupHit::Back) => push("panel:setup:back".into(), "All settings".into(), "Setup", json!({})),
            Hit::Setup(SetupHit::Nav(i)) => {
                if let Some((id, label)) = crate::setup::nav_info(*i) {
                    push(format!("panel:setup:{id}"), label.into(), "Setup", json!({}));
                }
            }
            Hit::Setup(SetupHit::Row(i)) => push(format!("panel:setup_row:{i}"), format!("Setup row {i}"), "Setup", json!({})),
            _ => {}
        }
    }
    out
}

/// A `panel:…` ref (from panel:rows) → the centre of that row now (global logical). A level ref
/// with `@N` (panel:level:<key>@35) points at N % of its bar.
/// How long after an agent's input panel refs and panel:rows give the panel to settle: a click
/// that closes the panel and opens it again in another mode (Themes), or a mode switch
/// whose rows appear with the next paint.
const SETTLE_AFTER_INPUT: Duration = Duration::from_millis(1200);

/// Runs `f` with the result of `get` once it succeeds, or with its error when the panel isn't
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
    let opening = search::is_open(app) && !app.surface_shown(&Role::Panel);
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
        } else if search::is_open(app) {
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

/// A right click on the panel: a status chip's quick action (mute, Wi-Fi, Bluetooth power).
pub fn right_click(app: &mut App, x: f32, y: f32) {
    let host = crate::pages::host(app);
    match app.hits(&host).and_then(|h| h.at(x, y)).cloned() {
        Some(Hit::Quick(i)) => {
            if let Some(p) = app.ui.search.open.as_mut() {
                p.area = Area::Left;
                p.left_sel = i;
            }
            run_quick(app, i, true);
        }
        // A notification (`[notify] right_click`): remove it, or its menu.
        Some(Hit::Feed(FeedHit::Item(id))) => match app.core.config.notify.right_click.as_str() {
            "dismiss" => crate::ui::dismiss(app, &id),
            "menu" => crate::ui::open_menu(app, &id),
            _ => {}
        },
        _ => {}
    }
}

/// A click on the panel.
pub fn click(app: &mut App, x: f32, y: f32) {
    let host = crate::pages::host(app);
    match app.hits(&host).and_then(|h| h.at(x, y)).cloned() {
        Some(Hit::Row(i)) => search::click_row(app, i),
        Some(Hit::Agent(pid)) => crate::agents::attend(app, pid),
        Some(Hit::Quick(i)) => {
            if let Some(p) = app.ui.search.open.as_mut() {
                p.area = Area::Left;
                p.left_sel = i;
            }
            // A switch switches, a chip opens its view (its quick action: right click or Space).
            run_quick(app, i, false);
        }
        Some(Hit::Level(i, bx, bw)) => search::level_press(app, i, x, bx, bw),
        Some(Hit::QuickMenu(i)) => {
            if let Some(p) = app.ui.search.open.as_mut() {
                p.area = Area::Left;
                p.left_sel = i;
            }
            run_quick(app, i, false);
        }
        Some(Hit::Open) => {}
        Some(Hit::Power(name)) => close_then(app, luneo_proto::Call { name: name.into(), params: json!({}) }),
        Some(Hit::Idle(i)) => search::idle::run_at(app, i),
        Some(Hit::RowAction(i)) => search::run_action(app, i),
        Some(Hit::Mic) => {
            crate::dictate::mic_toggle(app);
            repaint(app);
        }
        Some(Hit::Search) => search::focus_field(app),
        Some(Hit::AskField) => search::to_ai(app),
        Some(Hit::Setup(h)) => {
            crate::setup::click(app, &h, x, y);
            repaint(app);
        }
        Some(Hit::Feed(h)) => ui::feed_hit(app, h),
        // Other surfaces' regions.
        Some(Hit::Frame(_) | Hit::CapBar(_) | Hit::Preview | Hit::Keep(_) | Hit::Approve(_) | Hit::AddrRow(_)) => {}
        // Shadow room around the panel: outside.
        None => close(app),
    }
}

/// Runs quick setting `i`: toggles stay open (the tile shows the new state), the audio output
/// opens its list in the main area.
fn run_quick(app: &mut App, i: usize, toggle: bool) {
    search::run_quick(app, i, toggle);
    repaint(app);
}

/// Keys of the open panel.
pub fn key(app: &mut App, k: KeyIn) {
    // Notification reply field and menu take the keys first.
    if ui::reply_key(app, &k) || ui::menu_key(app, &k) {
        repaint(app);
        return;
    }
    let Some(p) = app.ui.search.open.as_ref() else { return };
    // A hidden input (an API key from Setup → AI) takes the keys before any mode.
    if search::secret_open(app) {
        search::key(app, k);
        repaint(app);
        return;
    }
    // F1 anywhere in the panel: the keys of this view (not while Setup records a key combination).
    if k.sym == Keysym::F1 && !k.ctrl && !k.alt && !k.shift && p.mode != search::Mode::Keys && !crate::setup_keys::recording(app) {
        search::show_keys(app);
        repaint(app);
        return;
    }
    if p.mode == search::Mode::Setup {
        if crate::setup::key(app, &k) {
            repaint(app);
        } else {
            let before = search::query_of(app);
            search::key(app, k);
            if search::query_of(app) != before {
                crate::setup::query_changed(app);
                repaint(app);
            }
        }
        return;
    }
    let area = p.area;
    let typed = k.text.as_deref().is_some_and(|t| !t.is_empty() && !t.chars().any(char::is_control))
        && !k.ctrl
        && !k.alt
        // Space toggles a quick settings tile.
        && !(area == Area::Left && k.sym == Keysym::space);
    if area != Area::Main && !typed && area_key(app, area, &k) {
        feed_follow(app);
        repaint(app);
        return;
    }
    if area != Area::Main
        && let Some(p) = app.ui.search.open.as_mut()
    {
        // Typing (or an unhandled key) goes back to the search and the main list.
        p.area = Area::Main;
        app.ui.sel = None;
        app.ui.agent_sel = None;
    }
    if search::dashboard(app.ui.search.open.as_deref().expect("open")) && dash_key(app, &k) {
        repaint(app);
        return;
    }
    search::key(app, k);
}

/// Keys in the empty search field: the arrows walk over the often used apps, the recent files and
/// (→ past them) what needs the user and the notifications; Enter opens. True: handled.
fn dash_key(app: &mut App, k: &KeyIn) -> bool {
    use search::idle::Step;
    let step = match k.sym {
        _ if k.ctrl || k.alt || k.shift => return false,
        Keysym::Left => Step::Left,
        Keysym::Right => Step::Right,
        Keysym::Up => Step::Up,
        Keysym::Down => Step::Down,
        Keysym::Return | Keysym::KP_Enter => {
            search::idle::run_selected(app);
            return true;
        }
        _ => return false,
    };
    if !search::idle::step(app, step) && step == Step::Right && (ui::feed_len(app) > 0 || !front::waiting_at(app).is_empty()) {
        if let Some(p) = app.ui.search.open.as_mut() {
            p.area = Area::Right;
        }
        first_feed(app);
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
        if d.abs() < 0.75 || !search::is_open(app) {
            f.scroll.set(target);
            f.animating.set(false);
            repaint(app);
            return calloop::timer::TimeoutAction::Drop;
        }
        f.scroll.set(f.scroll.get() + d * 0.35);
        repaint(app);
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

/// Selects the top of the right column: the first waiting agent, else the first feed row.
pub fn first_feed(app: &mut App) {
    app.ui.agent_sel = front::waiting_at(app).first().copied();
    app.ui.sel = (app.ui.agent_sel.is_none() && ui::feed_len(app) > 0).then_some(0);
}

/// Keys on the waiting agents above the notifications; Enter jumps into the session. True: handled.
fn agent_key(app: &mut App, i: usize, k: &KeyIn) -> bool {
    let list = front::waiting_at(app);
    let at = list.iter().position(|x| *x == i).unwrap_or(0);
    match k.sym {
        Keysym::Up => app.ui.agent_sel = list.get(at.saturating_sub(1)).copied(),
        Keysym::Down if at + 1 < list.len() => app.ui.agent_sel = Some(list[at + 1]),
        // Past the last one: the notifications.
        Keysym::Down if ui::feed_len(app) > 0 => {
            app.ui.agent_sel = None;
            app.ui.sel = Some(0);
        }
        Keysym::Down | Keysym::Right | Keysym::Tab | Keysym::ISO_Left_Tab => {}
        Keysym::Left => {
            app.ui.agent_sel = None;
            if let Some(p) = app.ui.search.open.as_mut() {
                p.area = Area::Main;
            }
        }
        Keysym::Return | Keysym::KP_Enter => {
            if let Some(pid) = list.get(at).and_then(|i| app.core.agents.list.get(*i)).map(|s| s.pid) {
                crate::agents::attend(app, pid);
            }
        }
        Keysym::Escape => close(app),
        _ => return false,
    }
    true
}

/// Keys while the selection is outside the main list. True: handled.
fn area_key(app: &mut App, area: Area, k: &KeyIn) -> bool {
    let nq = search::quick_entries(app).len();
    let n = ui::feed_len(app);
    let set = |app: &mut App, a: Area| {
        if let Some(p) = app.ui.search.open.as_mut() {
            p.area = a;
        }
    };
    match area {
        Area::Left => {
            // One row of icon buttons in the status line (M14).
            let cols = nq.max(1);
            let i = app.ui.search.open.as_ref().map_or(0, |p| p.left_sel).min(nq.saturating_sub(1));
            let put = |app: &mut App, j: usize| app.ui.search.open.as_mut().expect("open").left_sel = j;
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
                Keysym::Up if !front::waiting_at(app).is_empty() => {
                    set(app, Area::Right);
                    app.ui.agent_sel = front::waiting_at(app).last().copied();
                }
                Keysym::Up => {}
                // Like a click: a switch switches, a chip opens its view; Space its quick action.
                Keysym::Return | Keysym::KP_Enter => run_quick(app, i, false),
                Keysym::Tab if search::quick_entries(app).get(i).is_some_and(search::quick_opens) => run_quick(app, i, false),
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
                // The waiting agents are above the notifications.
                Keysym::Up if app.ui.sel.is_none_or(|s| s == 0) && !front::waiting_at(app).is_empty() => {
                    app.ui.sel = None;
                    app.ui.agent_sel = front::waiting_at(app).last().copied();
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
    // Audio view: the wheel over a volume bar changes that volume, one step per notch (over the
    // rest of the list it scrolls).
    if app.ui.search.open.as_ref().is_some_and(|p| p.mode == search::Mode::Audio)
        && let Some(p) = app.pointer_at.as_ref().filter(|p| p.role == host)
        && let Some(Hit::Level(i, ..)) = app.hits(&host).and_then(|h| h.at(p.x as f32, p.y as f32)).cloned()
        && search::has_level(app, i)
    {
        let Some(pal) = app.ui.search.open.as_mut() else { return };
        pal.wheel += dy;
        let steps = (pal.wheel / 15.0).trunc() as i32;
        if steps != 0 {
            pal.wheel -= steps as f32 * 15.0;
            // Wheel down turns it down.
            search::level_step(app, i, -steps);
        }
        return;
    }
    if app.ui.search.open.as_ref().is_some_and(|p| p.mode == search::Mode::Setup) {
        // One row per wheel notch (dy in px, ~15 per notch).
        let rows = (dy / 15.0).round() as i64;
        if rows != 0 {
            crate::setup::scroll(app, rows);
            repaint(app);
        }
        return;
    }
    search::scroll(app, dy);
}

// ---------------------------------------------------------------------------------------------
// Hooks

/// Items changed while the panel is open: keep the feed selection valid.
pub fn items_changed(app: &mut App) {
    let n = ui::feed_len(app);
    if let Some(s) = app.ui.sel {
        app.ui.sel = (n > 0).then(|| s.min(n - 1));
    }
    if crate::pages::hosting(app).is_some() {
        refresh(app);
        return;
    }
    if matches!(app.ui.panel.phase, Phase::Shown) && is_open(app) {
        paint_now(app, 1.0);
    }
    crate::pages::refresh_later(app);
}

pub fn theme_changed(app: &mut App) {
    empty::recolour(app);
    if !is_open(app) {
        return;
    }
    let out = app.ui.panel.output.clone();
    let s = spec(app, out);
    let same = app.surface_spec(&Role::Panel) == Some(&s);
    app.place(Role::Panel, s);
    let o = app.ui.panel.output.clone();
    keep_out_of_frame(app, Role::Panel, o.as_deref());
    if same {
        refresh(app);
    }
}

/// The compositor closed the panel or the catcher.
pub fn surface_closed(app: &mut App) {
    if let Some(tk) = app.ui.panel.anim.take() {
        app.handle().remove(tk);
    }
    app.ui.panel.phase = Phase::Hidden;
    app.ui.panel.fading = None;
    if is_open(app) {
        search::close(app);
    }
    app.unmap(&Role::Panel);
    app.unmap(&Role::Catcher);
}

// ---------------------------------------------------------------------------------------------
// Snapshot and state

/// Renders the panel offscreen as PAM files into `dir` for each mode:
/// visual checks while the screen is off. Returns the file names.
pub fn snapshot(app: &mut App, scale: f32, query: &str) -> Result<Vec<(String, (u32, u32, Vec<u8>))>, String> {
    if is_open(app) {
        return Err("close the panel first".into());
    }
    let (clock, _) = clock_now();
    app.ui.panel.clock = clock;
    app.ui.panel.load.sample();
    load_lookup(app);
    let t = app.theme;
    let name = t.name.as_str().to_string();
    let out = app.output.clone();
    let (ow, oh) = out_size(app, out.as_deref());
    let mut files = Vec::new();
    let mut shots: Vec<(String, search::Mode, String, (f32, f32))> = vec![
        ("dash".into(), search::Mode::All, String::new(), (ow, oh)),
        ("themes".into(), search::Mode::Themes, String::new(), (ow, oh)),
        ("clipboard".into(), search::Mode::Clipboard, String::new(), (ow, oh)),
        ("emoji".into(), search::Mode::Emoji, String::new(), (ow, oh)),
        ("menu".into(), search::Mode::Menu, String::new(), (ow, oh)),
        ("bluetooth".into(), search::Mode::Bluetooth, String::new(), (ow, oh)),
        ("audio".into(), search::Mode::Audio, String::new(), (ow, oh)),
        ("network".into(), search::Mode::Network, String::new(), (ow, oh)),
        ("keys".into(), search::Mode::Keys, String::new(), (ow, oh)),
        ("setup".into(), search::Mode::Setup, String::new(), (ow, oh)),
        ("setup-search".into(), search::Mode::Setup, "blur".into(), (ow, oh)),
    ];
    shots.extend(crate::setup::snapshots().map(|v| (format!("setup-{v}"), search::Mode::Setup, String::new(), (ow, oh))));
    if !query.is_empty() {
        shots.insert(1, ("query".into(), search::Mode::All, query.to_string(), (ow, oh)));
    }
    for (tag, mode, q, (w, h)) in shots {
        search::snapshot_begin(app, mode, &q);
        crate::setup::query_changed(app);
        if let Some(v) = tag.strip_prefix("setup-") {
            crate::setup::snapshot_state(app, v);
        }
        let g = if picker(mode) || crate::pages::is_page(mode) { geo(&t, w, h) } else { big_geo(&t, w, h) };
        let (sw, sh) = surface_size(&g);
        let view = View::of(app);
        let px = app.snapshot_with(sw as f32, sh as f32, scale, |app, c| {
            if let Some(p) = app.ui.search.open.as_deref() {
                paint(c, &t, &g, p, &view, app, 1.0);
            }
        });
        search::snapshot_end(app);
        files.push((format!("panel-{tag}-{name}.pam"), px?));
    }
    Ok(files)
}

/// State for `introspect`.
pub fn state(app: &App) -> Json {
    let p = app.ui.search.open.as_deref();
    json!({
        "open": is_open(app),
        "big": app.ui.panel.big,
        "auto": app.ui.panel.auto,
        "idle": p.map(|p| p.idle.state()),
        "output": app.ui.panel.output,
        "phase": format!("{:?}", app.ui.panel.phase).split('(').next().unwrap_or("").to_lowercase(),
        "area": p.map(|p| format!("{:?}", p.area).to_lowercase()),
        "quick": p.filter(|p| p.area == Area::Left).map(|p| p.left_sel),
        "feed": app.ui.sel,
        "first_frame_ms": app.ui.panel.first_frame_ms,
        "keyboard": app.kb_role.as_ref().map(|r| format!("{r:?}")),
        "binds": crate::lookup::count(&app.ui.panel.lookup),
    })
}
