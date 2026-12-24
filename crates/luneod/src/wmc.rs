//! luneod on luneo-wm (B-133, W2): the client side of luneo_wm_v1 (protocols/luneo-wm-v1.xml).
//! luneo-wm owns windows, the workspaces 1–9 of every monitor and the cameras; luneod decides the
//! policy (SPEC 2026-12-16):
//!
//! - nothing about where a window goes: luneo-wm opens it on the active workspace or where a
//!   `[[window_rule]]` says (R2, 2026-12-16: no placing by folder any more);
//! - key bindings: luneo's binds that run a luneo command or a program (`luneo = …`,
//!   `exec = …` in [hypr] binds) are registered with luneo-wm and run here when pressed; of the
//!   Hyprland dispatchers (`dsp = …`) those that mean something on luneo-wm (close, workspace
//!   numbers, focus directions, next/previous, Alt+Tab, floating, fullscreen) do the same on
//!   luneo-wm; the mouse binds that move and resize windows (Super+left/right button) become
//!   luneo-wm pointer bindings (W4).

use std::collections::HashMap;

use serde_json::{Value as Json, json};
use smithay_client_toolkit::dispatch2::Dispatch2;
use wayland_client::{Connection, Proxy, QueueHandle};

use crate::app::{App, GlobalData};

pub mod binds;
pub mod pointer;

use binds::Cmd;
pub use binds::{has_dictation_bind, lookup_binds, parse_keys, run_combo, unmapped_dsp};

#[allow(non_upper_case_globals, non_camel_case_types, unused_imports, missing_docs, dead_code, clippy::all)]
pub mod proto {
    use wayland_client;
    use wayland_client::protocol::*;
    pub mod __interfaces {
        use wayland_client::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!("../../protocols/luneo-wm-v1.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_client_code!("../../protocols/luneo-wm-v1.xml");
}

pub use proto::luneo_wm_v1::{self as ev, LuneoWmV1 as Wm};

pub const INTERFACE: &str = "luneo_wm_v1";


/// A workspace as luneo-wm announces it (SPEC 2026-12-16): 1–9 on every monitor.
#[derive(Debug, Clone, Default)]
pub struct Workspace {
    pub id: u32,
    /// The output it lies on (its home's, or the one it is a guest on).
    pub output: String,
    /// The monitor it belongs to (connector or desc:…).
    pub home: String,
    /// 1–9 on its monitor (Super+1–9; a guest's lies after 9).
    pub slot: u32,
    /// Its folder (empty: none).
    pub name: String,
    /// stage, dual or start (v29: the start page shows there).
    pub layout: String,
    /// Its monitor is gone: it lies on another one for now.
    pub guest: bool,
    /// An output shows it.
    pub shown: bool,
    /// It lies on the active monitor.
    pub active: bool,
}

/// workspace event flags.
const WS_GUEST: u32 = 1;
const WS_SHOWN: u32 = 2;
const WS_ACTIVE: u32 = 4;

/// The luneo_wm_v1 version luneod speaks (v18 started over without islands, v19 headers, v28
/// the stage: B-199, v31 live views: PiP, v32 window live views, v33 live views in luneod's windows).
pub const VERSION: u32 = 35;

#[derive(Debug, Clone, Default)]
pub struct Window {
    pub id: u32,
    pub app_id: String,
    pub title: String,
    pub pid: i32,
    /// Its workspace (0: a dialog floating without one).
    pub workspace: u32,
    pub place: (i32, i32, i32, i32),
    pub floating: bool,
    pub fullscreen: bool,
    /// Fills its workspace's tiling area (window_flags bit 4).
    pub maximized: bool,
    /// Hidden by luneo-wm (window_flags bit 8): not drawn, not placed, no input; it keeps its
    /// workspace and comes back with set_minimized 0 or a focus.
    pub minimized: bool,
    /// What apps pass to the portals as its parent_window (window_handle, v16, B-173).
    pub handles: Vec<String>,
    /// Its content type says game (window_flags bit 16, W10b).
    pub game: bool,
    /// luneo-wm shows its header above it (window_flags bit 32, v19, R3).
    pub header: bool,
    /// Pseudo fullscreen: the app is fullscreen, the window at its place (window_flags bit 64, v21, P1).
    pub pseudo: bool,
    /// Not shown by the stage (window_flags bit 128, v28): a hidden app or a dialog of one.
    pub hidden: bool,
}

/// A window on one of luneod's test monitors (luneo_wm_v1 v27 test_window).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TestWindow {
    pub id: u32,
    /// The test monitor (LUNEO-TEST-n).
    pub output: String,
    pub app_id: String,
    pub title: String,
    pub pid: i32,
}

#[derive(Default)]
pub struct State {
    pub wm: Option<Wm>,
    /// luneo's own windows that were started and have not shown up yet ([`open_own`]).
    starting: Vec<(&'static str, std::time::Instant)>,
    pub workspaces: Vec<Workspace>,
    pub windows: Vec<Window>,
    /// The apps in place order (v28 apps, B-199): window ids, place 1 first.
    pub apps: Vec<u32>,
    /// Windows on luneod's virtual test outputs (v27 test_window, B-194): in no other list.
    pub test_windows: Vec<TestWindow>,
    /// Every connected output as luneo_wm_v1 v6 reports it (empty before v6).
    pub outputs: Vec<crate::wmout::Info>,
    /// An output event came in this batch.
    outputs_changed: bool,
    /// Focused window and the workspace the active monitor shows.
    pub focus: (u32, u32),
    /// The modifiers held on the person's keyboard as bind's mods (v23 mods_held).
    pub mods: u32,
    /// The latency counters' sections (v26 latency, B-197): when each came and its JSON.
    pub latency: [Option<(std::time::Instant, String)>; 3],
    /// Windows by when they last had the focus, most recent first (launch-or-focus picks the
    /// most recent of an app's windows).
    pub recent: Vec<u32>,
    pub map: bool,
    /// map_state or map_card came in this batch.
    map_changed: bool,
    /// luneo-wm sends no camera event while the camera flies (the map's zoom in and out): until the
    /// next one (landing) or this time (cap), cameras are stale. A workspace switch is instant: its
    /// camera event comes in the same batch as the focus.
    pub fly_until: Option<std::time::Instant>,
    /// app.dual asked luneo-wm for a dual view on this output (on/off), not yet answered: a
    /// second toggle right after goes by this, not by the old view (Take 9 #74).
    pub dual_asked: Option<(String, bool, std::time::Instant)>,
    /// A window came or went in this batch.
    windows_changed: bool,
    /// A window was minimized or restored in this batch.
    minimized_changed: bool,
    /// The pointer as luneo-wm last reported it (v7 query_pointer).
    pub pointer: pointer::State,
    /// Events other than `pointer` since the last `done`: a batch that is only a pointer answer
    /// changes nothing else (no refresh, no broadcast).
    batch_events: u32,
    /// The camera at rest: output, world x, y, width, height.
    pub camera: (String, i32, i32, i32, i32),
    /// Every output's camera at rest (output, world x, y, width, height), W7: capture places
    /// windows on screen by them.
    pub cameras: Vec<(String, i32, i32, i32, i32)>,
    /// What the registered bindings do, by id.
    binds: HashMap<u32, Cmd>,
    /// Keys of the registered key bindings (mods, keysym, keycode), by id.
    keys: HashMap<u32, (u32, u32, u32)>,
    /// Binds marked `locked = true` (Hyprland's bindl): the only ones run while locked (W6).
    lock_ok: std::collections::HashSet<u32>,
    /// Desktop zoom factor last sent with set_zoom (v9; 0 or 1: off). luneo-wm forgets it when it
    /// restarts or the last luneod goes, so it starts at 1.0 with every bind.
    pub zoom: f64,
    /// Binds of Hyprland dispatchers luneo-wm has no counterpart for ("dsp (keys)"), for doctor.
    pub dropped: Vec<String>,
    /// Entries of `dropped` already written to the log (once per bind, not at every re-sync).
    dropped_logged: std::collections::HashSet<String>,
}

/// The longest a camera flight is assumed to take after the map opened or closed (0.36 s) when no
/// camera event ends it sooner.
const FLIGHT_CAP: std::time::Duration = std::time::Duration::from_millis(1000);

/// Whether the camera may be flying: cameras are stale, window places on screen not reliable yet.
pub fn flying(st: &State) -> bool {
    st.fly_until.is_some_and(|t| std::time::Instant::now() < t)
}

/// luneo-wm's focus event.
fn focused(st: &mut State, window: u32, ws: u32) {
    st.focus = (window, ws);
    if window != 0 {
        st.recent.retain(|w| *w != window);
        st.recent.insert(0, window);
    }
}

/// A background app's menu opened or closed: Escape is its key meanwhile.
pub fn tray_menu(app: &mut App) {
    binds::sync_binds(app);
}

/// Focuses a window on luneo-wm (its monitor shows its workspace).
pub fn focus_window(app: &mut App, id: u32) {
    if let Some(wm) = &app.core.wm.wm {
        wm.focus_window(id);
    }
}

/// How long a started window of luneo's own may take to show up before another start is allowed.
const START_CAP: std::time::Duration = std::time::Duration::from_secs(4);

/// Whether `id` was started a moment ago and its window is still to come; notes the start otherwise.
fn already_starting(st: &mut State, id: &'static str) -> bool {
    st.starting.retain(|(_, t)| t.elapsed() < START_CAP);
    if st.starting.iter().any(|(a, _)| *a == id) {
        return true;
    }
    st.starting.push((id, std::time::Instant::now()));
    false
}

/// Shows a window of luneo's own (the binary next to luneod, `id` = its name and app id): the open one,
/// else a new one with `args`. Asked twice while it starts, there is still only one.
pub fn open_own(app: &mut App, id: &'static str, args: &str) {
    if let Some(w) = recent_window(&app.core.wm, |a| a == id).map(|w| w.id) {
        return focus_window(app, w);
    }
    if already_starting(&mut app.core.wm, id) {
        return;
    }
    let bin = std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.join(id))).filter(|p| p.exists());
    let bin = bin.unwrap_or_else(|| id.into()).to_string_lossy().replace('\'', "'\\''");
    // In a scope of its own: it stays open while luneod restarts.
    if let Err(e) = crate::ui::exec_app(app, format!("exec '{bin}' {args}").trim_end(), Some(id)) {
        eprintln!("luneod: {id}: {e}");
        app.core.wm.starting.retain(|(a, _)| *a != id);
    }
}

/// window_flags bits.
const FLAG_FLOATING: u32 = 1;
const FLAG_FULLSCREEN: u32 = 2;
const FLAG_MAXIMIZED: u32 = 4;
const FLAG_MINIMIZED: u32 = 8;
const FLAG_GAME: u32 = 16;
const FLAG_HEADER: u32 = 32;
const FLAG_PSEUDO: u32 = 64;
const FLAG_HIDDEN: u32 = 128;

/// A window's states from its window_flags.
fn apply_flags(w: &mut Window, flags: u32) {
    w.floating = flags & FLAG_FLOATING != 0;
    w.fullscreen = flags & FLAG_FULLSCREEN != 0;
    w.maximized = flags & FLAG_MAXIMIZED != 0;
    w.minimized = flags & FLAG_MINIMIZED != 0;
    w.game = flags & FLAG_GAME != 0;
    w.header = flags & FLAG_HEADER != 0;
    w.pseudo = flags & FLAG_PSEUDO != 0;
    w.hidden = flags & FLAG_HIDDEN != 0;
}

/// Shows an app on monitor `output` ('' the active one; v28 show_app): in place of the focused
/// half, or `beside` it as a dual view. A hidden app comes back, one on another monitor moves.
pub fn show_app(app: &mut App, id: u32, output: &str, beside: bool) {
    if let Some(wm) = &app.core.wm.wm {
        wm.show_app(id, output.to_string(), beside as u32);
    }
}

/// The view `output` shows (B-199: one per monitor).
pub fn view_on<'a>(st: &'a State, output: &str) -> Option<&'a Workspace> {
    st.workspaces.iter().find(|w| w.shown && w.output == output)
}

/// A window by id.
pub fn window(st: &State, id: u32) -> Option<&Window> {
    st.windows.iter().find(|w| w.id == id)
}

/// The apps a monitor shows side by side, left first (tiled ones; floating apps excluded).
pub fn tiles(st: &State, output: &str) -> Vec<u32> {
    let mut t: Vec<&Window> = st
        .apps
        .iter()
        .filter_map(|id| window(st, *id))
        .filter(|w| !w.floating && !w.hidden && w.workspace != 0 && st.workspaces.iter().any(|s| s.id == w.workspace && s.output == output))
        .collect();
    t.sort_by_key(|w| w.place.0);
    t.iter().map(|w| w.id).collect()
}

/// An app's identity (v28 set_app_key): luneo-wm keeps its place by it.
pub fn set_app_key(app: &App, id: u32, key: &str) {
    if let Some(wm) = &app.core.wm.wm {
        wm.set_app_key(id, key.to_string());
    }
}

/// A window belongs to another one (v30 set_parent): it lies over it, shown with it.
pub fn set_parent(app: &App, id: u32, parent: u32, size: (u32, u32)) {
    if let Some(wm) = &app.core.wm.wm {
        wm.set_parent(id, parent, size.0, size.1);
    }
}

/// App `id` becomes a tab of the app with `group` (v35, B-217); `group` 0: it leaves its app.
pub fn set_tab(app: &App, id: u32, group: u32, show: bool) {
    if let Some(wm) = &app.core.wm.wm {
        wm.set_tab(id, group, show as u32);
    }
}

/// App `id` moves to place `n` of the list (1-based).
pub fn move_place(app: &App, id: u32, n: u32) {
    if let Some(wm) = &app.core.wm.wm {
        wm.move_place(id, n);
    }
}

/// The app with hidden tab `id` shows it (v35, B-217).
pub fn show_tab(app: &App, id: u32) {
    if let Some(wm) = &app.core.wm.wm {
        wm.show_tab(id);
    }
}

/// Whether the window with this address (`0x<id>`) is minimized.
pub fn minimized(st: &State, addr: &str) -> bool {
    let id = u32::from_str_radix(addr.trim_start_matches("0x"), 16).unwrap_or(0);
    st.windows.iter().any(|w| w.id == id && w.minimized)
}

/// Whether window `addr` is minimized or an app no monitor shows (v28: hidden, its place is only its last one).
pub fn off_stage(st: &State, addr: &str) -> bool {
    let id = u32::from_str_radix(addr.trim_start_matches("0x"), 16).unwrap_or(0);
    st.windows.iter().any(|w| w.id == id && (w.minimized || w.hidden))
}

/// Whether luneo-wm takes the window requests of luneo_wm_v1 v7 and later (set_minimized,
/// set_window_geometry, query_pointer, focus_window_quiet): always since v18.
pub fn v7(app: &App) -> bool {
    app.core.wm.wm.is_some()
}

/// Focuses a window for an agent (focus_window_quiet): not the person's move (their
/// xdg-activation tokens stay good); an open map stays open; a minimized window comes back.
pub fn focus_window_quiet(app: &mut App, id: u32) {
    if let Some(wm) = &app.core.wm.wm {
        wm.focus_window_quiet(id);
    }
}

/// Focuses a window for whoever runs the action: quietly for an agent (MCP), as the person's
/// choice otherwise (palette, binds, the panel).
pub fn focus_window_for(app: &mut App, id: u32) {
    if crate::actions::for_agent() { focus_window_quiet(app, id) } else { focus_window(app, id) }
}

/// luneo_wm_v1 is bound: false only while luneod starts (wl_output events of the first
/// roundtrip come before [`start`]).
pub fn bound(app: &App) -> bool {
    app.core.wm.wm.is_some()
}

/// Binds luneo_wm_v1; luneod has nothing to do without it.
pub fn start(app: &mut App) -> Result<(), String> {
    if !app.has_global(INTERFACE) {
        return Err(format!("the compositor offers no {INTERFACE}: luneod runs only on luneo-wm"));
    }
    match app.bind_wm() {
        Ok(wm) => {
            app.core.wm.wm = Some(wm);
            app.core.wm.zoom = 1.0;
            eprintln!("luneod: on luneo-wm");
            crate::capture::testseat::opt_in(app);
            binds::sync_binds(app);
            crate::sessenv::apply(app);
            crate::sessenv::autostart_once(app);
            // A locker started before luneo_wm_v1 was bound (lock adopted at start).
            if let Some(pid) = crate::lock::locker_pid(app).filter(|_| crate::lock::is_locked(app)) {
                expect_locker(app, pid);
            }
            Ok(())
        }
        // An older luneo-wm (before v18, islands) still runs: `luneo restart-wm` or a new login
        // starts the one installed with this luneod.
        Err(e) => Err(format!("luneo_wm_v1 v{VERSION}: {e} (an older luneo-wm runs: luneo restart-wm or log in again)")),
    }
}

/// Turns an output off for now (`off`) or back on (luneo_wm_v1 v6 disable_output; the docked
/// lid). False when luneo-wm is older than v6.
pub fn disable_output(app: &App, name: &str, off: bool) -> bool {
    let Some(wm) = app.core.wm.wm.as_ref().filter(|w| w.version() >= 6) else { return false };
    wm.disable_output(name.to_string(), off as u32);
    app.flush_wayland();
    true
}

/// Desktop zoom (luneo_wm_v1 v9 set_zoom): `factor` on the output the pointer is on, following the
/// pointer to another output, like Hyprland's cursor:zoom_factor. False before v9.
pub fn set_zoom(app: &mut App, factor: f64) -> bool {
    let Some(wm) = app.core.wm.wm.clone().filter(|w| w.version() >= 9) else { return false };
    wm.set_zoom(String::new(), factor);
    app.flush_wayland();
    app.core.wm.zoom = factor;
    true
}

/// The desktop zoom factor on luneo-wm (1.0: off).
pub fn zoom(st: &State) -> f64 {
    st.zoom.max(1.0)
}

/// Config changed: bindings again.
pub fn config_changed(app: &mut App) {
    binds::sync_binds(app);
    crate::sessenv::apply(app);
}

/// A workspace's dividers back to the default: the master at 55 %, a grid's tiles equal (0: the
/// active monitor's).
pub fn reset_layout(app: &App, ws: u32) -> bool {
    let Some(wm) = app.core.wm.wm.as_ref() else { return false };
    wm.reset_layout(ws);
    true
}

/// The active monitor shows workspace `ws` (its window gets the keyboard).
pub fn show_workspace(app: &App, ws: u32) -> bool {
    let Some(wm) = app.core.wm.wm.as_ref() else { return false };
    wm.show_workspace(ws);
    true
}

/// The workspace of slot `slot` (1–9) on the active monitor.
pub fn slot_ws(st: &State, slot: u32) -> Option<&Workspace> {
    st.workspaces.iter().find(|w| w.active && w.slot == slot && !w.guest)
}

/// A workspace's key: its slot on its monitor (Super+N there).
pub fn ws_key(st: &State, id: u32) -> String {
    st.workspaces.iter().find(|w| w.id == id).map_or_else(|| id.to_string(), |w| w.slot.to_string())
}

/// The output keys and new windows act on (the active monitor, SPEC 2026-12-15): a workspace's
/// output marked active, else the active camera's.
pub fn active_monitor(st: &State) -> Option<String> {
    st.workspaces
        .iter()
        .find(|w| w.active && !w.output.is_empty())
        .map(|w| w.output.clone())
        .or_else(|| Some(st.camera.0.clone()).filter(|o| !o.is_empty()))
}

/// Ends (0) luneo-wm's start view on `output` (v29: it hid the monitor's apps for the start page luneod had until
/// 2026-12-22).
pub fn set_start(app: &App, output: &str, state: u32) {
    if let Some(wm) = &app.core.wm.wm {
        wm.set_start(output.to_string(), state);
    }
}

/// Tells luneo-wm which process is the locker luneod started (0: none): only that one may lock.
pub fn expect_locker(app: &App, pid: u32) {
    if let Some(wm) = app.core.wm.wm.as_ref() {
        wm.expect_locker(pid as i32);
        // Now, not with the loop's next flush: luneo-lock may connect and ask to lock first.
        app.flush_wayland();
    }
}

/// Starts (`on`) or ends luneo-wm's key capture for Setup → Keys record mode (v8, A-11): the
/// next combination comes as `key_captured` instead of reaching a window or a binding.
pub fn capture_key(app: &App, on: bool) -> bool {
    let Some(wm) = app.core.wm.wm.as_ref() else { return false };
    if on {
        wm.capture_next_key();
    } else {
        wm.cancel_capture();
    }
    app.flush_wayland();
    true
}

/// The most recently focused window that `matches` (app_id), for launch-or-focus.
pub fn recent_window(st: &State, matches: impl Fn(&str) -> bool) -> Option<&Window> {
    let rank = |id: u32| st.recent.iter().position(|r| *r == id).unwrap_or(usize::MAX);
    st.windows.iter().filter(|w| matches(&w.app_id)).min_by_key(|w| rank(w.id))
}

/// luneo-wm's fullscreen flags as the neutral state (the client list never carried "maximized").
pub(crate) fn fullscreen_of(w: &Window) -> crate::wintypes::Fullscreen {
    if w.fullscreen { crate::wintypes::Fullscreen::Full } else { crate::wintypes::Fullscreen::Off }
}

/// luneo-wm's windows in the shape of Hyprland's client list (address `0x<id>`, place = the
/// workspace, focus_history from the focus order, world coordinates), for code that reads clients.
pub fn clients(app: &App) -> Vec<crate::wintypes::Client> {
    let st = &app.core.wm;
    st.windows
        .iter()
        .map(|w| crate::wintypes::Client {
            address: format!("0x{:x}", w.id),
            class: w.app_id.clone(),
            title: w.title.clone(),
            workspace: crate::wintypes::WsRef::none(),
            mapped: true,
            focus_history: st.recent.iter().position(|r| *r == w.id).map_or(-1, |p| p as i64),
            pid: w.pid as i64,
            at: (w.place.0 as i64, w.place.1 as i64),
            size: (w.place.2 as i64, w.place.3 as i64),
            floating: w.floating || w.workspace == 0,
            pinned: false,
            hidden: w.minimized,
            fullscreen: w.fullscreen as i64,
            monitor: 0,
            stable_id: String::new(),
            output: String::new(),
            place: crate::wintypes::Place::of_ws(w.workspace),
            full: fullscreen_of(w),
        })
        .collect()
}

/// Window id → luneod's address of it (`0x<id>`).
/// The workspace shown on the monitor next to `from` in direction `dir` (l r u d, or left,
/// right, up, down), by the monitors' places in the screen layout: the nearest one whose centre
/// lies that way (B-194). None at the edge.
pub fn neighbour_ws(app: &App, from: &str, dir: &str) -> Option<u32> {
    let outs = crate::capture::user_outputs(app);
    let me = outs.iter().find(|o| o.name == from)?;
    let c = |o: &crate::capture::Out| (o.x + o.w / 2.0, o.y + o.h / 2.0);
    let (mx, my) = c(me);
    let way: (f64, f64) = match dir {
        "l" | "left" => (-1.0, 0.0),
        "r" | "right" => (1.0, 0.0),
        "u" | "up" => (0.0, -1.0),
        "d" | "down" => (0.0, 1.0),
        _ => return None,
    };
    let to = outs
        .iter()
        .filter(|o| o.name != me.name)
        .filter_map(|o| {
            let (x, y) = c(o);
            let (dx, dy) = (x - mx, y - my);
            // Mostly that way: further along the direction than across it.
            let along = dx * way.0 + dy * way.1;
            let across = (dx * way.1 - dy * way.0).abs();
            (along > 0.0 && along >= across).then_some((o, along + across))
        })
        .min_by(|a, b| a.1.total_cmp(&b.1))?
        .0;
    app.core.wm.workspaces.iter().find(|w| w.output == to.name && w.shown).map(|w| w.id)
}

/// Where a window is on the stage, for agents (B-199: apps, not workspaces): "shown on eDP-1,
/// place 2", "hidden, place 3 in the app list", a dialog "floating on eDP-1".
pub fn stage_where(st: &State, id: u32) -> String {
    let w = st.windows.iter().find(|w| w.id == id);
    let shown_on = w.and_then(|w| st.workspaces.iter().find(|v| v.id == w.workspace && v.shown && !w.hidden)).map(|v| v.output.clone());
    match (st.apps.iter().position(|a| *a == id).map(|i| i + 1), shown_on) {
        (Some(n), Some(o)) => format!("shown on {o}, place {n}"),
        (Some(n), None) => format!("hidden, place {n} in the app list"),
        (None, Some(o)) => format!("floating on {o}"),
        (None, None) => "not shown".into(),
    }
}

pub fn addr(id: u32) -> String {
    format!("0x{id:x}")
}

/// The windows on a workspace (dialogs without one left out) as clients, `mapped` when placed and
/// `hidden` when minimized; focus_history 0 marks the focused one (capture's layout).
pub fn placed_clients(app: &App) -> Vec<crate::wintypes::Client> {
    let st = &app.core.wm;
    st.windows
        .iter()
        .filter(|w| w.workspace != 0)
        .map(|w| crate::wintypes::Client {
            address: addr(w.id),
            class: w.app_id.clone(),
            title: w.title.clone(),
            workspace: crate::wintypes::WsRef::none(),
            mapped: w.place.2 > 0 && w.place.3 > 0,
            focus_history: if st.focus.0 == w.id { 0 } else { 1 },
            pid: w.pid as i64,
            at: (w.place.0 as i64, w.place.1 as i64),
            size: (w.place.2 as i64, w.place.3 as i64),
            floating: w.floating,
            pinned: false,
            hidden: w.minimized,
            fullscreen: w.fullscreen as i64,
            monitor: 0,
            stable_id: addr(w.id),
            output: String::new(),
            place: crate::wintypes::Place::of_ws(w.workspace),
            full: fullscreen_of(w),
        })
        .collect()
}

/// The windows of either session as Hyprland clients (Hyprland: `j/clients`; empty without a
/// connection).
pub fn any_clients(app: &App) -> Vec<crate::wintypes::Client> {
    clients(app)
}

/// The window with the keyboard.
pub fn focused_id(st: &State) -> Option<u32> {
    Some(st.focus.0).filter(|f| *f != 0)
}

/// The focused window's address in either session (luneo-wm: `0x<id>`).
pub fn focused_address(app: &App) -> Option<String> {
    Some(app.core.wm.focus.0).filter(|f| *f != 0).map(|f| format!("0x{f:x}"))
}

/// A workspace named by its id → its id; by monitor and number as desktop_state shows it
/// ("DP-2 3" or "DP-2:3") → that one; else by its name → that workspace's id, or None (moving a
/// window to a name no workspace has takes the lowest free one, which takes the name).
pub fn ws_by(st: &State, ws: &str) -> Option<u32> {
    if let Ok(n) = ws.parse::<u32>() {
        return st.workspaces.iter().any(|w| w.id == n).then_some(n);
    }
    let on = ws.rsplit_once([' ', ':']).and_then(|(o, n)| Some((o.trim(), n.parse::<u32>().ok()?)));
    if let Some((o, n)) = on
        && let Some(w) = st.workspaces.iter().find(|w| (w.output == o || w.home == o) && w.slot == n)
    {
        return Some(w.id);
    }
    st.workspaces.iter().find(|w| w.name == ws).map(|w| w.id)
}

/// The window `id` trades places with when it swaps in direction `d` (l r u d): the one luneo-wm
/// picks (crates/wm wspaces.rs `toward`, here on the placed rectangles).
pub fn neighbour(st: &State, id: u32, d: &str) -> Option<u32> {
    let (dx, dy) = match d {
        "l" => (-1.0, 0.0),
        "r" => (1.0, 0.0),
        "u" => (0.0, -1.0),
        "d" => (0.0, 1.0),
        _ => return None,
    };
    let center = |w: &Window| (w.place.0 as f64 + w.place.2 as f64 / 2.0, w.place.1 as f64 + w.place.3 as f64 / 2.0);
    // A fullscreen window's place is the screen, not its tile: neither side of a swap.
    let me = st.windows.iter().find(|w| w.id == id && w.workspace != 0 && !w.fullscreen)?;
    let (fx, fy) = center(me);
    let mut best = None;
    let mut bs = f64::INFINITY;
    for w in st.windows.iter().filter(|w| w.id != id && w.workspace == me.workspace && !w.floating) {
        let (vx, vy) = (center(w).0 - fx, center(w).1 - fy);
        let along = vx * dx + vy * dy;
        let across = (vx * dy - vy * dx).abs();
        if along > 1.0 && along + across * 2.0 < bs {
            bs = along + across * 2.0;
            best = Some(w);
        }
    }
    // luneo-wm's toward() would pick a fullscreen window too: then no swap (its place is the
    // screen, not a tile), rather than a different partner than luneo-wm's.
    best.filter(|w| !w.fullscreen).map(|w| w.id)
}

/// The output whose camera shows world point (x, y).
pub fn output_at(st: &State, x: i64, y: i64) -> Option<String> {
    let inside = |c: &&(String, i32, i32, i32, i32)| {
        let (cx, cy, cw, ch) = (c.1 as i64, c.2 as i64, c.3 as i64, c.4 as i64);
        x >= cx && x < cx + cw && y >= cy && y < cy + ch
    };
    st.cameras.iter().find(inside).map(|c| c.0.clone())
}

/// A fullscreen window on the workspace `output` shows (its middle inside the output's camera).
pub fn fullscreen_on(st: &State, output: &str) -> bool {
    let Some(&(_, cx, cy, cw, ch)) = st.cameras.iter().find(|c| c.0 == output) else { return false };
    st.windows.iter().filter(|w| w.fullscreen && !w.hidden && !w.minimized).any(|w| {
        let (mx, my) = (w.place.0 + w.place.2 / 2, w.place.1 + w.place.3 / 2);
        mx >= cx && mx < cx + cw && my >= cy && my < cy + ch
    })
}

/// The window a portal's `parent_window` names (`wayland:<xdg-foreign handle>` or `x11:<hex id>`,
/// window_handle), None for an empty or unknown one.
pub fn window_of_handle(app: &App, parent: &str) -> Option<u32> {
    let want = portal_handle(parent)?;
    app.core.wm.windows.iter().find(|w| w.handles.iter().any(|h| portal_handle(h).as_ref() == Some(&want))).map(|w| w.id)
}

/// A parent_window in one spelling: X ids as numbers (apps write them with or without 0x, in
/// either case).
fn portal_handle(h: &str) -> Option<(bool, String)> {
    match h.split_once(':')? {
        ("wayland", w) if !w.is_empty() => Some((false, w.to_string())),
        ("x11", x) => u32::from_str_radix(x.trim_start_matches("0x"), 16).ok().filter(|n| *n != 0).map(|n| (true, n.to_string())),
        _ => None,
    }
}

/// The output the user works on: Hyprland's focused monitor, luneo-wm's active output (its
/// camera event, `App::output`).
pub fn active_output(app: &App) -> Option<String> {
    app.output.clone()
}

/// luneod's view of luneo-wm for `luneo introspect` and the MCP.
pub fn state(app: &App) -> Json {
    let st = &app.core.wm;
    json!({
        "connected": st.wm.is_some(),
        "workspaces": st.workspaces.iter().map(|w| json!({
            "id": w.id, "output": w.output, "home": w.home, "slot": w.slot, "name": w.name, "layout": w.layout,
            "guest": w.guest, "shown": w.shown, "active": w.active,
        })).collect::<Vec<_>>(),
        "windows": st.windows.iter().map(|w| json!({
            "id": w.id, "app_id": w.app_id, "title": w.title, "pid": w.pid, "workspace": w.workspace,
            "at": [w.place.0, w.place.1], "size": [w.place.2, w.place.3],
            "floating": w.floating, "fullscreen": w.fullscreen,
            "maximized": w.maximized, "minimized": w.minimized, "pseudo_fullscreen": w.pseudo,
        })).collect::<Vec<_>>(),
        "focus": {"window": st.focus.0, "workspace": st.focus.1},
        "map": st.map,
        "zoom": zoom(st),
        "output": app.output,
        "binds": st.binds.len(),
        "binds_dropped": st.dropped,
    })
}

impl Dispatch2<Wm, App> for GlobalData {
    fn event(&self, app: &mut App, _: &Wm, event: ev::Event, _: &Connection, _: &QueueHandle<App>) {
        let st = &mut app.core.wm;
        if !matches!(
            event,
            ev::Event::Done | ev::Event::Pointer { .. } | ev::Event::KeyCaptured { .. } | ev::Event::ClaimDone { .. }
                | ev::Event::TestSeat { .. }
                | ev::Event::TestDisplay { .. }
                | ev::Event::KeyboardRouted { .. }
                | ev::Event::SuperHeld { .. }
                | ev::Event::ModsHeld { .. }
                | ev::Event::Latency { .. }
                // Test monitors' windows: nothing the person's panel shows.
                | ev::Event::TestWindow { .. }
                | ev::Event::TestWindowClosed { .. }
                // A key press changes nothing luneod shows: its done must not redraw the open panel
                // before the bind's request goes out (2-5 ms per Super+F, 2026-12-18).
                | ev::Event::BindPressed { .. }
                | ev::Event::BindReleased { .. }
        ) {
            st.batch_events += 1;
        }
        match event {
            ev::Event::Workspace { id, output, home, slot, name, layout, flags } => {
                let ws = Workspace {
                    id,
                    output,
                    home,
                    slot,
                    name: name.clone(),
                    layout,
                    guest: flags & WS_GUEST != 0,
                    shown: flags & WS_SHOWN != 0,
                    active: flags & WS_ACTIVE != 0,
                };
                match st.workspaces.iter_mut().find(|w| w.id == id) {
                    Some(w) => *w = ws,
                    None => st.workspaces.push(ws),
                }
            }
            ev::Event::WorkspaceRemoved { id } => st.workspaces.retain(|w| w.id != id),
            ev::Event::Window { id, app_id, title, pid, workspace } => {
                st.starting.retain(|(a, _)| *a != app_id);
                let new = !st.windows.iter().any(|w| w.id == id);
                match st.windows.iter_mut().find(|w| w.id == id) {
                    Some(w) => {
                        w.app_id = app_id;
                        w.title = title;
                        w.workspace = workspace;
                        w.pid = pid;
                    }
                    None => st.windows.push(Window { id, app_id, title, pid, workspace, ..Default::default() }),
                }
                if new {
                    app.core.wm.windows_changed = true;
                } else {
                }
            }
            ev::Event::WindowPlace { id, x, y, width, height } => {
                if let Some(w) = st.windows.iter_mut().find(|w| w.id == id) {
                    w.place = (x, y, width, height);
                }
            }
            ev::Event::WindowState { id, floating, fullscreen } => {
                if let Some(w) = st.windows.iter_mut().find(|w| w.id == id) {
                    w.floating = floating != 0;
                    w.fullscreen = fullscreen != 0;
                }
            }
            ev::Event::WindowClosed { id } => {
                crate::clipboard::window_closed(app, id);
                let st = &mut app.core.wm;
                if st.windows.iter().any(|w| w.id == id && w.minimized) {
                    st.minimized_changed = true;
                }
                st.windows.retain(|w| w.id != id);
                st.recent.retain(|w| *w != id);
                st.windows_changed = true;
            }
            ev::Event::Focus { window, workspace } => {
                let other = st.focus.0 != window;
                focused(st, window, workspace);
                if other && app.ui.tray.has_menu() {
                    crate::tray::close_menu(app);
                }
            }
            ev::Event::MapState { open } => {
                if st.map != (open != 0) {
                    st.fly_until = Some(std::time::Instant::now() + FLIGHT_CAP);
                }
                st.map = open != 0;
                st.map_changed = true;
            }
            ev::Event::MapCard { .. } => {}
            ev::Event::BindPressed { id } => {
                if !crate::browser::keys::pressed(app, id) {
                    binds::run_bind(app, id, true);
                }
                // Out now, not after whatever else this batch of events makes luneod do.
                app.flush_wayland();
            }
            // Matched against the bind the recording was started by (dictate keeps its id).
            ev::Event::BindReleased { id } => crate::dictate::key_released(app, id),
            ev::Event::Done => {
                st.map_changed = false;
                // Only a pointer answer or a captured key (or nothing): nothing to refresh.
                if std::mem::take(&mut st.batch_events) == 0 {
                    return;
                }
                st.workspaces.sort_by(|a, b| (&a.home, a.slot).cmp(&(&b.home, b.slot)));
                crate::card::stage_changed(app);
                if crate::card::is_open(app) {
                    crate::card::refresh_soon(app);
                }
                crate::ipc::broadcast(app, "wm.changed", json!(null));
                crate::events::wm_changed(app);
                // Agents find their windows by process: again when windows came or went.
                if std::mem::take(&mut app.core.wm.windows_changed) {
                    crate::agents::windows_changed(app);
                }
                crate::corners::wm_changed(app);
                crate::browser::wm_changed(app);
                crate::agents::views::wm_changed(app);
                crate::frame::wm_changed(app);
                crate::pip::sync(app);
                crate::dualview::wm_changed(app);
                crate::settle::wm_changed(app);
                crate::pages::wm_changed(app);
                crate::games::sync(app);
                crate::stream::windows_changed(app);
                app.core.wm.minimized_changed = false;
                if std::mem::take(&mut app.core.wm.outputs_changed) {
                    crate::monitors::changed(app);
                    crate::lid::wm_outputs(app);
                }
            }
            ev::Event::Camera { output, x, y, width, height } => {
                st.fly_until = None;
                st.cameras.retain(|c| c.0 != output);
                st.cameras.push((output.clone(), x, y, width, height));
                // luneo-wm sends the active output's camera last: OSD, toasts, panel, polkit and
                // screenshots follow it.
                app.output = Some(output.clone());
                app.core.wm.camera = (output, x, y, width, height);
            }
            ev::Event::WindowUrgent { .. } => {}
            ev::Event::TestWindow { id, output, app_id, title, pid } => {
                let w = TestWindow { id, output, app_id, title, pid };
                match st.test_windows.iter_mut().find(|t| t.id == id) {
                    Some(t) => *t = w,
                    None => st.test_windows.push(w),
                }
                // The first window on an agent's test monitor brings its PiP (B-211).
                crate::pip::test_sync(app);
            }
            ev::Event::TestWindowClosed { id } => {
                st.test_windows.retain(|t| t.id != id);
                crate::pip::test_sync(app);
            }
            ev::Event::Apps { windows } => {
                st.apps = windows.chunks_exact(4).map(|c| u32::from_ne_bytes([c[0], c[1], c[2], c[3]])).collect();
            }
            ev::Event::SuperHeld { .. } => {}
            ev::Event::ModsHeld { mods } => app.core.wm.mods = mods,
            ev::Event::Latency { section, data } => {
                if let Some(s) = app.core.wm.latency.get_mut(section as usize) {
                    *s = Some((std::time::Instant::now(), data));
                }
            }
            ev::Event::WindowHandle { id, handle } => {
                if let Some(w) = st.windows.iter_mut().find(|w| w.id == id).filter(|w| !w.handles.contains(&handle)) {
                    w.handles.push(handle);
                }
            }
            ev::Event::WindowFlags { id, flags } => {
                if let Some(w) = st.windows.iter_mut().find(|w| w.id == id) {
                    let minimized = flags & FLAG_MINIMIZED != 0;
                    if w.minimized != minimized {
                        st.minimized_changed = true;
                    }
                    apply_flags(w, flags);
                }
            }
            ev::Event::Pointer { output, x, y, world_x, world_y } => {
                pointer::answered(app, pointer::Pointer { output, x, y, world_x, world_y });
            }
            ev::Event::KeyCaptured { mods, keysym, code } => crate::setup_keys::captured(app, mods, keysym, code),
            ev::Event::Output { name, description, modes, enabled } => {
                let info = crate::wmout::Info { modes: crate::wmout::proto_modes(&modes), name, desc: description, enabled: enabled != 0 };
                match st.outputs.iter_mut().find(|o| o.name == info.name) {
                    Some(o) => *o = info,
                    None => st.outputs.push(info),
                }
                st.outputs_changed = true;
            }
            ev::Event::ClaimDone { name, pid, ok } => crate::capture::testwm::claim_done(app, &name, pid, ok != 0),
            ev::Event::TestSeat { name, seat } => crate::capture::testseat::announced(app, &name, &seat),
            ev::Event::TestDisplay { name, display } => crate::capture::testwm::x_display(app, &name, &display),
            // A-16: luneod doesn't wait for the route's answer (a refused route drops the
            // keyboard: its keys go nowhere).
            ev::Event::KeyboardRouted { .. } => {}
            ev::Event::OutputRemoved { name } => {
                st.outputs.retain(|o| o.name != name);
                st.outputs_changed = true;
            }
        }
    }
}

/// Whether an update replaced the luneo-wm that runs: it may refuse a file with new settings.
pub fn outdated() -> bool {
    let var = |k| std::env::var_os(k).filter(|v| !v.is_empty()).map(std::path::PathBuf::from);
    let (Some(dir), Some(display)) = (var("XDG_RUNTIME_DIR"), var("WAYLAND_DISPLAY")) else { return false };
    let Ok(s) = std::os::unix::net::UnixStream::connect(dir.join(display)) else { return false };
    crate::ipc::cred_pid(std::os::fd::AsRawFd::as_raw_fd(&s))
        .and_then(|pid| std::fs::read_link(format!("/proc/{pid}/exe")).ok())
        .is_some_and(|p| p.to_string_lossy().ends_with(" (deleted)"))
}

#[cfg(test)]
mod tests {
    #[test]
    fn portal_handles_match_in_any_spelling() {
        assert_eq!(super::portal_handle("x11:3a00004"), super::portal_handle("x11:0x3A00004"));
        assert_eq!(super::portal_handle("wayland:ab12"), Some((false, "ab12".into())));
        assert_eq!(super::portal_handle(""), None);
        assert_eq!(super::portal_handle("wayland:"), None);
        assert_eq!(super::portal_handle("x11:0"), None);
    }

    use super::*;

    #[test]
    fn flags_make_the_window_model() {
        let mut w = Window::default();
        apply_flags(&mut w, FLAG_FLOATING | FLAG_MINIMIZED);
        assert!(w.floating && w.minimized && !w.fullscreen && !w.maximized);
        apply_flags(&mut w, FLAG_MAXIMIZED | 64);
        assert!(w.maximized && !w.floating && !w.minimized, "unknown later bits are ignored");
        apply_flags(&mut w, FLAG_FULLSCREEN);
        assert!(w.fullscreen && !w.maximized);
        let st = State { windows: vec![Window { id: 5, minimized: true, ..Default::default() }, Window { id: 6, ..Default::default() }], ..Default::default() };
        assert!(minimized(&st, "0x5"));
        assert!(!minimized(&st, "0x6"));
        assert!(!minimized(&st, "0x7"));
        let mut st = st;
        apply_flags(&mut st.windows[1], FLAG_HIDDEN);
        assert!(!minimized(&st, "0x6") && off_stage(&st, "0x6"), "an app no monitor shows isn't on screen");
        assert!(off_stage(&st, "0x5") && !off_stage(&st, "0x7"));
    }

    #[test]
    fn flight_ends_at_the_cap() {
        let mut st = State::default();
        assert!(!flying(&st));
        st.fly_until = Some(std::time::Instant::now() + FLIGHT_CAP);
        assert!(flying(&st));
        st.fly_until = Some(std::time::Instant::now() - std::time::Duration::from_millis(1));
        assert!(!flying(&st), "past the cap the cameras count again");
    }

    #[test]
    fn fullscreen_by_camera() {
        let w = |id, x, fullscreen| Window { id, place: (x, 0, 800, 600), fullscreen, ..Default::default() };
        let mut st = State { cameras: vec![("A".into(), 0, 0, 800, 600), ("B".into(), 2000, 0, 800, 600)], ..Default::default() };
        st.windows = vec![w(1, 0, false), w(2, 2000, true)];
        assert!(!fullscreen_on(&st, "A"));
        assert!(fullscreen_on(&st, "B"));
        assert!(!fullscreen_on(&st, "C"));
        assert_eq!(output_at(&st, 2100, 10).as_deref(), Some("B"));
        assert_eq!(output_at(&st, 1000, 10), None);
    }

    #[test]
    fn swap_neighbours() {
        let w = |id, workspace, x, y| Window { id, workspace, place: (x, y, 100, 100), ..Default::default() };
        let st = State { windows: vec![w(1, 1, 0, 0), w(2, 1, 200, 0), w(3, 1, 200, 300), w(4, 2, -300, 0)], ..Default::default() };
        assert_eq!(neighbour(&st, 1, "r"), Some(2));
        assert_eq!(neighbour(&st, 1, "l"), None, "another workspace's window doesn't count");
        assert_eq!(neighbour(&st, 2, "d"), Some(3));
        assert_eq!(neighbour(&st, 1, "u"), None);
        let mut st = st;
        st.windows[1].fullscreen = true;
        assert_eq!(neighbour(&st, 1, "r"), None, "the nearest one is fullscreen: no swap (as luneo-wm picks it)");
        assert_eq!(neighbour(&st, 2, "d"), None, "a fullscreen window doesn't swap");
    }

    #[test]
    fn workspaces_by_id_or_name() {
        let st = State { workspaces: vec![Workspace { id: 7, name: "games".into(), slot: 1, ..Default::default() }], ..Default::default() };
        assert_eq!(ws_by(&st, "7"), Some(7));
        assert_eq!(ws_by(&st, "games"), Some(7));
        assert_eq!(ws_by(&st, "9"), None, "an unknown id");
        assert_eq!(ws_by(&st, "~/x"), None, "a name no workspace has");
        let ws = |id, output: &str, slot| Workspace { id, output: output.into(), home: output.into(), slot, ..Default::default() };
        let st = State { workspaces: vec![ws(1, "DP-2", 1), ws(10, "eDP-1", 1), ws(12, "eDP-1", 3)], ..Default::default() };
        assert_eq!(ws_by(&st, "eDP-1 3"), Some(12), "monitor and number as desktop_state shows them");
        assert_eq!(ws_by(&st, "eDP-1:1"), Some(10));
        assert_eq!(ws_by(&st, "DP-2 4"), None, "a number that monitor doesn't have in the list");
    }

    #[test]
    fn own_windows_start_once() {
        let mut st = State::default();
        assert!(!already_starting(&mut st, "luneo-chats"));
        assert!(already_starting(&mut st, "luneo-chats"), "asked again while it starts");
        assert!(!already_starting(&mut st, "luneo-podcasts"), "another program");
        st.starting[0].1 -= START_CAP;
        assert!(!already_starting(&mut st, "luneo-chats"), "it never came: try again");
    }

    #[test]
    fn recent_window_prefers_last_focused() {
        let w = |id, app_id: &str| Window { id, app_id: app_id.into(), ..Default::default() };
        let st = State { windows: vec![w(1, "firefox"), w(2, "kitty"), w(3, "firefox")], recent: vec![2, 3, 1], ..Default::default() };
        assert_eq!(recent_window(&st, |a| a == "firefox").map(|w| w.id), Some(3));
        assert_eq!(recent_window(&st, |a| a == "gimp").map(|w| w.id), None);
        let st = State { windows: vec![w(5, "firefox")], ..Default::default() };
        assert_eq!(recent_window(&st, |a| a == "firefox").map(|w| w.id), Some(5), "never focused still counts");
    }

}

/// Asks luneo-wm for its latency counters (v26, B-197); the answers arrive with the event loop
/// into `latency`. False before v26.
pub fn ask_latency(app: &App) -> bool {
    let Some(wm) = app.core.wm.wm.as_ref().filter(|w| w.version() >= 26) else { return false };
    for s in 0..3 {
        wm.get_latency(s);
    }
    app.flush_wayland();
    true
}
