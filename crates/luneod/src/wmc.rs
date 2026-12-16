//! luneod on luneo-wm (B-133, W2): the client side of luneo_wm_v1 (protocols/luneo-wm-v1.xml).
//! luneo-wm owns windows, the workspaces 1–9 of every monitor and the cameras; luneod decides the
//! policy (SPEC 2026-12-16):
//!
//! - which workspace a window belongs to: the one of the folder it works in (B-159,
//!   crate::wsdir: rules, terminal folder, agent, title, open files, the window it came from);
//! - key bindings: luneo's binds that run a luneo command or a program (`luneo = …`,
//!   `exec = …` in [hypr] binds) are registered with luneo-wm and run here when pressed; of the
//!   Hyprland dispatchers (`dsp = …`) those that mean something on luneo-wm (close, workspace
//!   numbers, focus directions, next/previous, Alt+Tab, floating, fullscreen) do the same on
//!   luneo-wm; the mouse binds that move and resize windows (Super+left/right button) become
//!   luneo-wm pointer bindings (W4).

use std::collections::HashMap;
use std::time::Duration;

use calloop::timer::{TimeoutAction, Timer};
use serde_json::{Value as Json, json};
use smithay_client_toolkit::dispatch2::Dispatch2;
use wayland_client::{Connection, Proxy, QueueHandle};

use crate::app::{App, GlobalData};

mod binds;
mod follow;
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

/// How long after a window appeared its shell has settled in its directory.
const SETTLE: Duration = Duration::from_millis(400);
/// A pid that comes later than this after routing ran without it routes nothing any more.
const LATE_PID: Duration = Duration::from_millis(1600);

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
    /// master, grid, dwindle or columns.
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

/// The luneo_wm_v1 version luneod speaks (v18 started over without islands).
pub const VERSION: u32 = 18;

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
    /// Routing found no pid yet (an X window whose pid came too late, A-11): the workspace it was on
    /// and until when a `window` event bringing the pid routes it once more (not after the user
    /// moved it, not long after it opened).
    pub pid_wait: Option<(u32, std::time::Instant)>,
    /// A terminal's folder as last seen (wmc::follow): None not looked at yet, Some(None) none.
    pub dir: Option<Option<String>>,
    /// A look at its folder is due (wmc::follow).
    pub dir_check: bool,
    /// What apps pass to the portals as its parent_window (window_handle, v16, B-173).
    pub handles: Vec<String>,
    /// Its content type says game (window_flags bit 16, W10b).
    pub game: bool,
}

#[derive(Default)]
pub struct State {
    pub wm: Option<Wm>,
    pub workspaces: Vec<Workspace>,
    pub windows: Vec<Window>,
    /// Every connected output as luneo_wm_v1 v6 reports it (empty before v6).
    pub outputs: Vec<crate::wmout::Info>,
    /// An output event came in this batch.
    outputs_changed: bool,
    /// Focused window and the workspace the active monitor shows.
    pub focus: (u32, u32),
    /// Windows by when they last had the focus, most recent first (launch-or-focus picks the
    /// most recent of an app's windows).
    pub recent: Vec<u32>,
    pub map: bool,
    /// luneo-wm sends no camera event while the camera flies (the map's zoom in and out): until the
    /// next one (landing) or this time (cap), cameras are stale. A workspace switch is instant: its
    /// camera event comes in the same batch as the focus.
    pub fly_until: Option<std::time::Instant>,
    /// A window came or went in this batch.
    windows_changed: bool,
    /// The first `done` came: windows announced before it were there before luneod (a restart)
    /// and keep their workspaces; only later ones are routed.
    synced: bool,
    /// A window was minimized or restored in this batch.
    minimized_changed: bool,
    /// Windows that changed workspace in this batch: they take their folder's name along
    /// (wmc::follow::claim) once the batch's workspace names are in.
    moved: Vec<u32>,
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

/// Focuses a window on luneo-wm (its monitor shows its workspace).
pub fn focus_window(app: &mut App, id: u32) {
    if let Some(wm) = &app.core.wm.wm {
        wm.focus_window(id);
    }
}

/// window_flags bits.
const FLAG_FLOATING: u32 = 1;
const FLAG_FULLSCREEN: u32 = 2;
const FLAG_MAXIMIZED: u32 = 4;
const FLAG_MINIMIZED: u32 = 8;
const FLAG_GAME: u32 = 16;

/// A window's states from its window_flags.
fn apply_flags(w: &mut Window, flags: u32) {
    w.floating = flags & FLAG_FLOATING != 0;
    w.fullscreen = flags & FLAG_FULLSCREEN != 0;
    w.maximized = flags & FLAG_MAXIMIZED != 0;
    w.minimized = flags & FLAG_MINIMIZED != 0;
    w.game = flags & FLAG_GAME != 0;
}

/// Whether the window with this address (`0x<id>`) is minimized.
pub fn minimized(st: &State, addr: &str) -> bool {
    let id = u32::from_str_radix(addr.trim_start_matches("0x"), 16).unwrap_or(0);
    st.windows.iter().any(|w| w.id == id && w.minimized)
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

/// A free workspace (empty, no name) on monitor `sel` (connector or desc:…), lowest slot first.
fn free_on(st: &State, sel: &str) -> Option<u32> {
    let sel = sel.trim();
    let out = st.outputs.iter().filter(|o| o.enabled).find(|o| {
        o.name == sel || sel.strip_prefix("desc:").is_some_and(|d| !o.desc.is_empty() && o.desc.starts_with(d.trim()))
    })?;
    let mut free: Vec<&Workspace> = st
        .workspaces
        .iter()
        .filter(|w| w.output == out.name && !w.guest && w.name.is_empty())
        .filter(|w| !st.windows.iter().any(|x| x.workspace == w.id))
        .collect();
    free.sort_by_key(|w| w.slot);
    free.first().map(|w| w.id)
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

/// Tells luneo-wm which process is the locker luneod started (0: none): only that one may lock.
pub fn expect_locker(app: &App, pid: u32) {
    if let Some(wm) = app.core.wm.wm.as_ref() {
        wm.expect_locker(pid as i32);
        // Now, not with the loop's next flush: luneo-lock may connect and ask to lock first.
        app.flush_wayland();
    }
}

/// A new window: once its shell settled, it goes to its workspace (`route`: false for the windows
/// luneo-wm lists when luneod connects; they stay where they are, the user may have moved them).
fn window_new(app: &mut App, id: u32, route_it: bool) {
    let _ = app.handle().insert_source(Timer::from_duration(SETTLE), move |_, _, app: &mut App| {
        if route_it {
            route(app, id);
        }
        // Its folder from now on (a terminal follows a `cd`).
        follow::soon(app, id);
        TimeoutAction::Drop
    });
}

fn ppid(pid: i64) -> Option<i64> {
    let st = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    st.rsplit_once(')')?.1.split_whitespace().nth(1)?.parse().ok().filter(|&p: &i64| p > 1)
}

/// Whether a `[[window_rule]]` places this window (workspace or output): luneo-wm put it there,
/// so luneod's routing leaves it alone.
pub fn placed_by_rule(rules: &[luneo_wmconf::WindowRule], app_id: &str, title: &str) -> bool {
    rules.iter().any(|r| r.applies(app_id, title) && (r.workspace.is_some() || r.output.is_some()))
}

/// Where a new window goes (B-159, SPEC 2026-12-16): the workspace of its folder. The first
/// source that names one wins: `[[workspace.rule]]`, a terminal's folder (its agent's first), an
/// agent session in it, a path in its title, the files it has open, the window it came from.
/// Nothing found: it stays where luneo-wm put it (the active workspace); alone on a workspace
/// without a name it names it Home (unless Home is elsewhere). Later only a terminal's `cd`
/// moves it (wmc::follow).
fn route(app: &mut App, id: u32) {
    let st = &mut app.core.wm;
    let Some(wm) = st.wm.clone() else { return };
    let Some(w) = st.windows.iter_mut().find(|w| w.id == id) else { return };
    // An X window whose pid luneo-wm couldn't learn in time: routed when it comes.
    w.pid_wait = (w.pid <= 0).then(|| (w.workspace, std::time::Instant::now() + LATE_PID));
    let w = w.clone();
    if w.workspace == 0 || placed_by_rule(&app.core.config.window_rule, &w.app_id, &w.title) {
        return;
    }
    // MCP exec with a workspace put this process tree there (capture/launch.rs exec_on).
    if w.pid > 0 && app.cap.launch.placed.iter().any(|p| crate::capture::launch::descends(w.pid as u32, *p)) {
        return;
    }
    let rule = crate::wsdir::rule_of(&app.core.config.workspace.rule, &w.app_id, &w.title);
    let monitor = rule.map(|r| r.monitor.clone()).filter(|m| !m.trim().is_empty());
    let layout = rule.map(|r| r.layout.trim().to_string()).filter(|l| !l.is_empty());
    let to = match crate::wsdir::rule(&app.core.config.workspace.rule, &w.app_id, &w.title) {
        Some(crate::wsdir::Choice::Focused) => return,
        Some(crate::wsdir::Choice::Dir(d)) => Some(Dest::Dir(d)),
        None => {
            // A terminal's folder: where it goes, and what it follows from here (wmc::follow).
            let term = follow::term_dir(&w);
            if crate::launch::is_terminal(&w.app_id)
                && let Some(x) = app.core.wm.windows.iter_mut().find(|x| x.id == id)
            {
                x.dir = Some(term.clone());
            }
            // Starting in ~ or ~/projects says nothing (Super+Enter opens every terminal in ~).
            match term.filter(|d| d != crate::wsdir::HOME && d != "~/projects") {
                Some(d) => Some(Dest::Dir(d)),
                None => dest(app, &w),
            }
        }
    };
    let st = &app.core.wm;
    let here = st.workspaces.iter().find(|x| x.id == w.workspace).cloned().unwrap_or_default();
    let alone = st.windows.iter().filter(|o| o.workspace == w.workspace).count() == 1;
    let to = match to {
        Some(Dest::Ws(i)) => {
            if i != w.workspace {
                wm.move_window_to(id, i, 1);
            }
            return;
        }
        Some(Dest::Dir(d)) => d,
        // Nothing names a folder: a window alone on a workspace without a name names it Home,
        // unless Home is elsewhere already.
        None if alone && here.name.is_empty() && !st.workspaces.iter().any(|x| x.name == crate::wsdir::HOME) => {
            wm.name_workspace(here.id, crate::wsdir::HOME.into());
            return;
        }
        None => return,
    };
    go(app, id, to, monitor.as_deref(), layout.as_deref());
}

/// Puts window `id` on the workspace of folder `to`: alone on a workspace without a name it names
/// that one, else it moves there (luneo-wm: the workspace of that name, else the lowest free one
/// of the active monitor, which takes the name). `monitor` (a rule's): a new workspace for the
/// folder lies on that monitor when it is connected and has a free one; `layout` (a rule's): a new
/// workspace for the folder starts with it.
fn go(app: &mut App, id: u32, to: String, monitor: Option<&str>, layout: Option<&str>) {
    let st = &app.core.wm;
    let Some(wm) = st.wm.clone() else { return };
    let Some(w) = st.windows.iter().find(|w| w.id == id) else { return };
    let here = st.workspaces.iter().find(|x| x.id == w.workspace).cloned().unwrap_or_default();
    if here.name == to {
        return;
    }
    let alone = st.windows.iter().filter(|o| o.workspace == w.workspace).count() == 1;
    let exists = st.workspaces.iter().any(|x| x.name == to);
    let pinned = monitor.filter(|_| !exists).and_then(|m| free_on(st, m));
    let lay = |ws: u32| {
        if let Some(l) = layout {
            wm.set_layout(ws, l.to_string());
        }
    };
    match pinned {
        Some(free) if free != here.id || !alone => {
            wm.name_workspace(free, to);
            lay(free);
            wm.move_window_to(id, free, 1);
        }
        _ if !exists && here.name.is_empty() && alone => {
            wm.name_workspace(here.id, to);
            lay(here.id);
        }
        // A new workspace with the rule's layout: the one luneo-wm would take (the lowest free
        // one of the active monitor), named and laid out before the window comes.
        _ if !exists && layout.is_some() => match active_monitor(st).and_then(|m| free_on(st, &m)) {
            Some(free) => {
                wm.name_workspace(free, to);
                lay(free);
                wm.move_window_to(id, free, 1);
            }
            None => wm.move_window(id, to),
        },
        _ => wm.move_window(id, to),
    }
}

/// Workspaces named after their project by an older luneod ("luneo") take their folder's name
/// ("~/projects/luneo") when that folder exists and no workspace has it yet.
fn rename_old(st: &State) {
    let Some(wm) = st.wm.as_ref() else { return };
    for x in &st.workspaces {
        if let Some(to) = crate::wsdir::migrated_key(&x.name).filter(|k| !st.workspaces.iter().any(|o| &o.name == k)) {
            wm.name_workspace(x.id, to);
        }
    }
}

/// A window's workspace as routing finds it.
#[derive(Debug, PartialEq)]
enum Dest {
    /// The workspace of this folder name.
    Dir(String),
    /// The workspace of the window it came from (luneo-wm's id).
    Ws(u32),
}

/// luneo's own guesses for a window's workspace (after the rules and a terminal's folder).
fn dest(app: &App, w: &Window) -> Option<Dest> {
    use crate::wsdir::{auto, of_open_files, of_title};
    let st = &app.core.wm;
    let addr = format!("0x{:x}", w.id);
    if let Some(s) = app.core.agents.list.iter().find(|s| s.window.as_deref() == Some(addr.as_str()))
        && let Some(d) = auto(&crate::wsdir::expand(&s.dir))
    {
        return Some(Dest::Dir(d));
    }
    if let Some(d) = of_title(&w.title).and_then(|d| auto(&d)) {
        return Some(Dest::Dir(d));
    }
    if w.pid <= 0 {
        return None;
    }
    if let Some(d) = of_open_files(w.pid as i64).and_then(|d| auto(&d)) {
        return Some(Dest::Dir(d));
    }
    // The window whose process is an ancestor of this one.
    let mut p = ppid(w.pid as i64);
    for _ in 0..32 {
        let pid = p?;
        if let Some(o) = st.windows.iter().find(|o| o.id != w.id && o.pid as i64 == pid && o.workspace != 0) {
            return Some(Dest::Ws(o.workspace));
        }
        p = ppid(pid);
    }
    None
}

/// Sets a window's pid from a `window` event (its workspace already updated); true when routing
/// waited for it (it ran while the pid was 0) and it came now, in time, with the window still on
/// the workspace it was on then (a window the user moved meanwhile stays): route once more. The
/// wait ends with the first real pid either way.
fn pid_came(w: &mut Window, pid: i32, now: std::time::Instant) -> bool {
    let fresh = w.pid <= 0 && pid > 0;
    w.pid = pid;
    if !fresh {
        return false;
    }
    w.pid_wait.take().is_some_and(|(ws, until)| ws == w.workspace && now <= until)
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

/// The focused window's address in either session (luneo-wm: `0x<id>`).
pub fn focused_address(app: &App) -> Option<String> {
    Some(app.core.wm.focus.0).filter(|f| *f != 0).map(|f| format!("0x{f:x}"))
}

/// A workspace named by its id → its id; else by its name → that workspace's id, or None (moving
/// a window to a name no workspace has takes the lowest free one, which takes the name).
pub fn ws_by(st: &State, ws: &str) -> Option<u32> {
    match ws.parse::<u32>() {
        Ok(n) => st.workspaces.iter().any(|w| w.id == n).then_some(n),
        Err(_) => st.workspaces.iter().find(|w| w.name == ws).map(|w| w.id),
    }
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
    st.windows.iter().filter(|w| w.fullscreen).any(|w| {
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
            "maximized": w.maximized, "minimized": w.minimized,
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
                | ev::Event::KeyboardRouted { .. }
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
                    Some(w) => {
                        let old = std::mem::replace(w, ws).name;
                        if old != name {
                            crate::wsnotes::renamed(app, id, &old, &name);
                        }
                    }
                    None => st.workspaces.push(ws),
                }
            }
            ev::Event::WorkspaceRemoved { id } => st.workspaces.retain(|w| w.id != id),
            ev::Event::Window { id, app_id, title, pid, workspace } => {
                let new = !st.windows.iter().any(|w| w.id == id);
                let mut reroute = false;
                match st.windows.iter_mut().find(|w| w.id == id) {
                    Some(w) => {
                        w.app_id = app_id;
                        w.title = title;
                        if w.workspace != workspace && workspace != 0 && !st.moved.contains(&id) {
                            st.moved.push(id);
                        }
                        w.workspace = workspace;
                        reroute = pid_came(w, pid, std::time::Instant::now());
                    }
                    None => st.windows.push(Window { id, app_id, title, pid, workspace, ..Default::default() }),
                }
                if new {
                    app.core.wm.windows_changed = true;
                    let synced = app.core.wm.synced;
                    window_new(app, id, synced);
                    crate::winpill::changed(app);
                } else {
                    crate::winpill::title_changed(app, &format!("0x{id:x}"));
                    // A shell sets the title at its prompt: maybe after a `cd`.
                    follow::soon(app, id);
                }
                if reroute {
                    route(app, id);
                }
            }
            ev::Event::WindowPlace { id, x, y, width, height } => {
                if let Some(w) = st.windows.iter_mut().find(|w| w.id == id) {
                    w.place = (x, y, width, height);
                    // Window pills follow moves on this event (no poll).
                    crate::winpill::geometry_changed(app);
                }
            }
            ev::Event::WindowState { id, floating, fullscreen } => {
                if let Some(w) = st.windows.iter_mut().find(|w| w.id == id) {
                    w.floating = floating != 0;
                    w.fullscreen = fullscreen != 0;
                    crate::winpill::changed(app);
                }
            }
            ev::Event::WindowClosed { id } => {
                if st.windows.iter().any(|w| w.id == id && w.minimized) {
                    st.minimized_changed = true;
                }
                st.windows.retain(|w| w.id != id);
                st.recent.retain(|w| *w != id);
                st.windows_changed = true;
                crate::winpill::changed(app);
            }
            ev::Event::Focus { window, workspace } => {
                let moved = st.focus != (window, workspace);
                focused(st, window, workspace);
                if moved && window != 0 {
                    crate::winpill::focused(app, &format!("0x{window:x}"));
                } else if moved {
                    crate::winpill::changed(app);
                }
            }
            ev::Event::MapState { open } => {
                if st.map != (open != 0) {
                    st.fly_until = Some(std::time::Instant::now() + FLIGHT_CAP);
                }
                st.map = open != 0;
                crate::winpill::changed(app);
            }
            ev::Event::BindPressed { id } => binds::run_bind(app, id, true),
            // Matched against the bind the recording was started by (dictate keeps its id).
            ev::Event::BindReleased { id } => crate::dictate::key_released(app, id),
            ev::Event::Done => {
                st.synced = true;
                // Only a pointer answer or a captured key (or nothing): nothing to refresh.
                if std::mem::take(&mut st.batch_events) == 0 {
                    return;
                }
                st.workspaces.sort_by(|a, b| (&a.home, a.slot).cmp(&(&b.home, b.slot)));
                rename_old(st);
                for id in std::mem::take(&mut st.moved) {
                    follow::claim(app, id);
                }
                if crate::card::is_open(app) {
                    crate::overview::refresh(app);
                    crate::card::refresh(app);
                }
                crate::ipc::broadcast(app, "wm.changed", json!(null));
                // Agents find their windows by process: again when windows came or went.
                if std::mem::take(&mut app.core.wm.windows_changed) {
                    crate::agents::scan(app, false);
                }
                crate::corners::wm_changed(app);
                crate::games::sync(app);
                // The panel's side column and the palette list minimized windows.
                if std::mem::take(&mut app.core.wm.minimized_changed) {
                    crate::minimize::refresh(app);
                    crate::ui::minimized_changed(app);
                }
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
                crate::winpill::geometry_changed(app);
            }
            ev::Event::WindowUrgent { .. } => {}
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
                    crate::winpill::changed(app);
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
    fn a_late_x11_pid_routes_once() {
        let t = std::time::Instant::now();
        let until = t + LATE_PID;
        // Before routing ran (inside the settle time) the pid just comes: the settle routes it.
        let mut w = Window { id: 1, pid: 0, workspace: 2, ..Default::default() };
        assert!(!pid_came(&mut w, 0, t));
        assert!(!pid_came(&mut w, 4242, t));
        // Routing ran while the pid was 0: the first real pid routes again, once.
        let mut w = Window { id: 1, pid: 0, workspace: 2, pid_wait: Some((2, until)), ..Default::default() };
        assert!(!pid_came(&mut w, 0, t), "still 0");
        assert!(pid_came(&mut w, 4242, t));
        assert_eq!(w.pid, 4242);
        assert!(!pid_came(&mut w, 4242, t), "title change: no new routing");
        assert!(!pid_came(&mut w, 0, t));
        assert!(!pid_came(&mut w, 4243, t), "only once");
        // The user moved it meanwhile: it stays where it is.
        let mut w = Window { id: 1, pid: 0, workspace: 3, pid_wait: Some((2, until)), ..Default::default() };
        assert!(!pid_came(&mut w, 4242, t));
        assert!(w.pid_wait.is_none());
        // Too late: nothing moves any more.
        let mut w = Window { id: 1, pid: 0, workspace: 2, pid_wait: Some((2, until)), ..Default::default() };
        assert!(!pid_came(&mut w, 4242, until + Duration::from_millis(1)));
    }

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
    }

    #[test]
    fn a_rules_monitor_gives_the_lowest_free_workspace_there() {
        let ws = |id, output: &str, slot, name: &str| Workspace { id, output: output.into(), slot, name: name.into(), ..Default::default() };
        let out = |name: &str, desc: &str| crate::wmout::Info { name: name.into(), desc: desc.into(), enabled: true, ..Default::default() };
        let st = State {
            outputs: vec![out("DP-1", "Dell U1"), out("DP-2", "LG X")],
            workspaces: vec![ws(1, "DP-1", 1, ""), ws(2, "DP-2", 1, ""), ws(3, "DP-2", 2, "chat"), ws(4, "DP-2", 3, ""), ws(5, "DP-2", 4, "")],
            windows: vec![Window { id: 9, workspace: 2, ..Default::default() }],
            ..Default::default()
        };
        assert_eq!(free_on(&st, "DP-2"), Some(4), "slot 1 has a window, slot 2 a name");
        assert_eq!(free_on(&st, "desc:LG"), Some(4));
        assert_eq!(free_on(&st, "HDMI-A-1"), None, "not connected");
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

    #[test]
    fn rules_with_workspace_or_output_stop_routing() {
        let c = crate::config::Config::parse(
            "[[window_rule]]\nname = \"g\"\nmatch = { app_id = \"game\" }\nworkspace = \"games\"\n\
             [[window_rule]]\nname = \"f\"\nmatch = { app_id = \"calc\" }\nfloating = true\n\
             [[window_rule]]\nname = \"o\"\nenabled = false\nmatch = { title = \"off\" }\noutput = \"DP-1\"\n",
        )
        .unwrap();
        assert!(placed_by_rule(&c.window_rule, "game", "x"));
        assert!(!placed_by_rule(&c.window_rule, "calc", "x"), "floating only: still routed");
        assert!(!placed_by_rule(&c.window_rule, "kitty", "off"), "disabled rule");
    }

}
