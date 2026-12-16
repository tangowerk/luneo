//! luneod on luneo-wm (B-133, W2): the client side of luneo_wm_v1 (protocols/luneo-wm-v1.xml).
//! luneo-wm owns windows, islands, camera and flights; luneod decides the policy:
//!
//! - which island a window belongs to: the island of the folder it works in (B-159,
//!   crate::islandir: rules, terminal folder, agent, title, open files, the window it came from);
//! - the size of island windows (`[desktop] island_size` characters);
//! - key bindings: luneo's binds that run a luneo command or a program (`luneo = …`,
//!   `exec = …` in [hypr] binds) are registered with luneo-wm and run here when pressed; of the
//!   Hyprland dispatchers (`dsp = …`) those that mean something on islands (close, workspace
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

#[derive(Debug, Clone, Default)]
pub struct Island {
    pub id: u32,
    pub name: String,
    pub index: u32,
    /// islands or grid (luneo_wm_v1 v2).
    pub layout: String,
    /// v15 (SPEC 2026-12-15): the output whose strip it lies on, the monitor it belongs to
    /// (connector or desc:…), a guest there (its monitor is gone), its place on the strip from 1
    /// (Super+1–9) and whether that is the active monitor. Older luneo-wm: empty, 0.
    pub output: String,
    pub home: String,
    pub guest: bool,
    pub slot: u32,
    pub active: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Window {
    pub id: u32,
    pub app_id: String,
    pub title: String,
    pub pid: i32,
    pub island: u32,
    pub place: (i32, i32, i32, i32),
    pub floating: bool,
    pub fullscreen: bool,
    /// Fills its grid island's tiling area (window_flags bit 4, v7).
    pub maximized: bool,
    /// Hidden by luneo-wm (window_flags bit 8, v7): not drawn, not placed, no input; it keeps its
    /// island and comes back with set_minimized 0 or a focus.
    pub minimized: bool,
    /// Routing found no pid yet (an X window whose pid came too late, A-11): the island it was on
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
    pub islands: Vec<Island>,
    pub windows: Vec<Window>,
    /// Every connected output as luneo_wm_v1 v6 reports it (empty before v6).
    pub outputs: Vec<crate::wmout::Info>,
    /// An output event came in this batch.
    outputs_changed: bool,
    /// Focused window and the island the camera is on.
    pub focus: (u32, u32),
    /// Windows by when they last had the focus, most recent first (launch-or-focus picks the
    /// most recent of an app's windows).
    pub recent: Vec<u32>,
    pub map: bool,
    /// luneo-wm sends no camera event while the camera flies (focus change, map open/close): until
    /// the next one (landing) or this time (cap), cameras are stale. The `flight` event (v5) isn't
    /// bound yet.
    pub fly_until: Option<std::time::Instant>,
    /// A window came or went in this batch.
    windows_changed: bool,
    /// The first `done` came: windows announced before it were there before luneod (a restart)
    /// and keep their islands; only later ones are routed.
    synced: bool,
    /// A window was minimized or restored in this batch.
    minimized_changed: bool,
    /// The pointer as luneo-wm last reported it (v7 query_pointer).
    pub pointer: pointer::State,
    /// Events other than `pointer` since the last `done`: a batch that is only a pointer answer
    /// changes nothing else (no refresh, no broadcast).
    batch_events: u32,
    /// A quiet focus (focus_window_quiet) of this window that moves no camera: its focus event
    /// marks no flight.
    quiet: Option<u32>,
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
    /// Island window size last sent.
    size: (i32, i32),
    /// Desktop zoom factor last sent with set_zoom (v9; 0 or 1: off). luneo-wm forgets it when it
    /// restarts or the last luneod goes, so it starts at 1.0 with every bind.
    pub zoom: f64,
    /// Binds of Hyprland dispatchers luneo-wm has no counterpart for ("dsp (keys)"), for doctor.
    pub dropped: Vec<String>,
    /// Entries of `dropped` already written to the log (once per bind, not at every re-sync).
    dropped_logged: std::collections::HashSet<String>,
}

/// The longest a camera flight is assumed to take after a focus or map change (focus flies 0.55 s,
/// map close 0.36 s) when no camera event ends it sooner.
const FLIGHT_CAP: std::time::Duration = std::time::Duration::from_millis(1000);

/// Whether the camera may be flying: cameras are stale, window places on screen not reliable yet.
pub fn flying(st: &State) -> bool {
    st.fly_until.is_some_and(|t| std::time::Instant::now() < t)
}

/// Marks a camera flight when luneod itself focuses window `id` (the `Focus` event comes later;
/// until then the cameras would look at rest).
pub fn mark_focus_flight(st: &mut State, id: u32) {
    if st.focus.0 != id {
        st.fly_until = Some(std::time::Instant::now() + FLIGHT_CAP);
    }
}

/// luneo-wm's focus event: a change marks a camera flight, unless it is the quiet focus luneod
/// asked for without one.
fn focused(st: &mut State, window: u32, island: u32) {
    let quiet = st.quiet.take().is_some_and(|q| q == window);
    // An ordinary focus always hops the camera (focus_view centres the window, also when it is
    // fully visible); only a floating window an output shows whole stays still.
    let still = st.windows.iter().any(|w| w.id == window && (w.floating || w.island == 0)) && shown_whole(st, window);
    if st.focus != (window, island) && !quiet && !still {
        st.fly_until = Some(std::time::Instant::now() + FLIGHT_CAP);
    }
    st.focus = (window, island);
    if window != 0 {
        st.recent.retain(|w| *w != window);
        st.recent.insert(0, window);
    }
}

/// Focuses a window on luneo-wm and marks the flight it may cause.
pub fn focus_window(app: &mut App, id: u32) {
    mark_focus_flight(&mut app.core.wm, id);
    if let Some(wm) = &app.core.wm.wm {
        wm.focus_window(id);
    }
}

/// window_flags bits (luneo_wm_v1 v7).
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

/// Whether luneo-wm takes the v7 window requests (set_minimized, set_window_geometry,
/// query_pointer, focus_window_quiet).
pub fn v7(app: &App) -> bool {
    app.core.wm.wm.as_ref().is_some_and(|w| w.version() >= 7)
}

/// Whether an output's camera shows all of window `id` (not minimized).
fn shown_whole(st: &State, id: u32) -> bool {
    let Some(w) = st.windows.iter().find(|w| w.id == id && !w.minimized) else { return false };
    let (x, y, ww, wh) = w.place;
    ww > 0 && wh > 0 && st.cameras.iter().any(|&(_, cx, cy, cw, ch)| x >= cx && y >= cy && x + ww <= cx + cw && y + wh <= cy + ch)
}

/// Focuses a window for an agent (luneo_wm_v1 v7 focus_window_quiet): not the person's move
/// (their xdg-activation tokens stay good), and the camera stays when an output shows the window
/// whole or the map is open; a minimized window comes back. Before v7: focus_window.
pub fn focus_window_quiet(app: &mut App, id: u32) {
    let st = &mut app.core.wm;
    let Some(wm) = st.wm.clone().filter(|w| w.version() >= 7) else { return focus_window(app, id) };
    if st.map || shown_whole(st, id) {
        // No flight: the focus event that follows must not mark one either.
        st.quiet = Some(id);
    } else {
        mark_focus_flight(st, id);
    }
    wm.focus_window_quiet(id);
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
            send_size(app);
            binds::sync_binds(app);
            crate::sessenv::apply(app);
            crate::sessenv::autostart_once(app);
            // A locker started before luneo_wm_v1 was bound (lock adopted at start).
            if let Some(pid) = crate::lock::locker_pid(app).filter(|_| crate::lock::is_locked(app)) {
                expect_locker(app, pid);
            }
            Ok(())
        }
        Err(e) => Err(format!("luneo_wm_v1: {e}")),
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

/// Config changed: window size and bindings again.
pub fn config_changed(app: &mut App) {
    send_size(app);
    binds::sync_binds(app);
    crate::sessenv::apply(app);
}

/// Island windows are a terminal of `[desktop] island_size` characters.
fn send_size(app: &mut App) {
    let (cw, ch) = crate::islands::cell(app);
    let [cols, rows] = app.core.config.desktop.island_size;
    let w = (cols.clamp(40, 400) as f32 * cw).round() as i32 + 24;
    let h = (rows.clamp(10, 200) as f32 * ch).round() as i32 + 24;
    if app.core.wm.size == (w, h) {
        return;
    }
    app.core.wm.size = (w, h);
    if let Some(wm) = &app.core.wm.wm {
        wm.set_window_size(w, h);
    }
}

/// An island window back to the island's size, or its grid's dividers back to equal (luneo_wm_v1
/// v14 reset_window_size, B-160). False when luneo-wm is older.
pub fn reset_window_size(app: &App, id: u32) -> bool {
    let Some(wm) = app.core.wm.wm.as_ref().filter(|w| w.version() >= 14) else { return false };
    wm.reset_window_size(id);
    true
}

/// Island `id` (0: the focused one) moves to monitor `output` (connector or desc:…; luneo_wm_v1
/// v15, SPEC 2026-12-15). False when luneo-wm is older.
pub fn set_island_output(app: &App, id: u32, output: &str) -> bool {
    let Some(wm) = app.core.wm.wm.as_ref().filter(|w| w.version() >= 15) else { return false };
    wm.set_island_output(id, output.to_string());
    true
}

/// `[[island.rule]]` with a monitor (SPEC 2026-12-15): the rule's island goes back to that
/// monitor whenever it lies elsewhere and the monitor is connected.
fn pin_islands(app: &mut App) {
    let st = &app.core.wm;
    if st.wm.as_ref().is_none_or(|w| w.version() < 15) {
        return;
    }
    let mut moves = Vec::new();
    for r in app.core.config.island.rule.iter().filter(|r| !r.monitor.trim().is_empty()) {
        let Some(name) = crate::islandir::rule_island(r) else { continue };
        let Some(isl) = st.islands.iter().find(|i| i.name == name) else { continue };
        let sel = r.monitor.trim();
        let out = st.outputs.iter().filter(|o| o.enabled).find(|o| {
            o.name == sel || sel.strip_prefix("desc:").is_some_and(|d| !o.desc.is_empty() && o.desc.starts_with(d.trim()))
        });
        if let Some(o) = out.filter(|o| o.name != isl.output || isl.guest) {
            moves.push((isl.id, o.name.clone()));
        }
    }
    for (id, out) in moves {
        set_island_output(app, id, &out);
    }
}

/// The output keys and new windows act on (the active monitor, SPEC 2026-12-15): an island's
/// output marked active, else the active camera's.
pub fn active_monitor(st: &State) -> Option<String> {
    st.islands.iter().find(|i| i.active && !i.output.is_empty()).map(|i| i.output.clone()).or_else(|| Some(st.camera.0.clone()).filter(|o| !o.is_empty()))
}

/// Tells luneo-wm which process is the locker luneod started (0: none): only that one may lock.
pub fn expect_locker(app: &App, pid: u32) {
    if let Some(wm) = app.core.wm.wm.as_ref().filter(|w| w.version() >= 4) {
        wm.expect_locker(pid as i32);
        // Now, not with the loop's next flush: luneo-lock may connect and ask to lock first.
        app.flush_wayland();
    }
}

/// A new window: once its shell settled, it goes to its island (`route`: false for the windows
/// luneo-wm lists when luneod connects; they stay where they are, the user may have moved them).
fn window_new(app: &mut App, id: u32, route_it: bool) {
    let _ = app.handle().insert_source(Timer::from_duration(SETTLE), move |_, _, app: &mut App| {
        if route_it {
            route(app, id);
        }
        // Its folder from now on (a terminal follows a `cd`).
        follow::soon(app, id);
        crate::isleworld::opened(app, id);
        TimeoutAction::Drop
    });
}

fn ppid(pid: i64) -> Option<i64> {
    let st = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    st.rsplit_once(')')?.1.split_whitespace().nth(1)?.parse().ok().filter(|&p: &i64| p > 1)
}

/// Whether an island's name is luneo-wm's placeholder (`#<id>`).
fn unnamed(name: &str) -> bool {
    name.starts_with('#')
}

/// Whether a `[[window_rule]]` places this window (island or output): luneo-wm put it there, so
/// luneod's routing leaves it alone.
pub fn placed_by_rule(rules: &[luneo_wmconf::WindowRule], app_id: &str, title: &str) -> bool {
    rules.iter().any(|r| r.applies(app_id, title) && (r.island.is_some() || r.output.is_some()))
}

/// Where a new window goes (B-159, SPEC 2026-12-14): the island of its folder. The first
/// source that names one wins: `[[island.rule]]`, a terminal's folder (its agent's first), an
/// agent session in it, a path in its title, the files it has open, the window it came from.
/// Nothing found: it stays where luneo-wm put it (the focused island); alone on a fresh island
/// (there was none) it becomes Home. Later only a terminal's `cd` moves it (wmc::follow).
fn route(app: &mut App, id: u32) {
    let st = &mut app.core.wm;
    let Some(wm) = st.wm.clone() else { return };
    let Some(w) = st.windows.iter_mut().find(|w| w.id == id) else { return };
    // An X window whose pid luneo-wm couldn't learn in time: routed when it comes.
    w.pid_wait = (w.pid <= 0).then(|| (w.island, std::time::Instant::now() + LATE_PID));
    let w = w.clone();
    if w.island == 0 || placed_by_rule(&app.core.config.window_rule, &w.app_id, &w.title) {
        return;
    }
    // MCP exec with a workspace put this process tree on an island (capture/launch.rs exec_on).
    if w.pid > 0 && app.cap.launch.placed.iter().any(|p| crate::capture::launch::descends(w.pid as u32, *p)) {
        return;
    }
    let to = match crate::islandir::rule(&app.core.config.island.rule, &w.app_id, &w.title) {
        Some(crate::islandir::Choice::Focused) => return,
        Some(crate::islandir::Choice::Dir(d)) => Some(Dest::Dir(d)),
        None => {
            // A terminal's folder: where it goes, and what it follows from here (wmc::follow).
            let term = follow::term_dir(&w);
            if crate::launch::is_terminal(&w.app_id)
                && let Some(x) = app.core.wm.windows.iter_mut().find(|x| x.id == id)
            {
                x.dir = Some(term.clone());
            }
            // Starting in ~ or ~/projects says nothing (Super+Enter opens every terminal in ~).
            match term.filter(|d| d != crate::islandir::HOME && d != "~/projects") {
                Some(d) => Some(Dest::Dir(d)),
                None => dest(app, &w),
            }
        }
    };
    let st = &app.core.wm;
    let here = st.islands.iter().find(|i| i.id == w.island).cloned().unwrap_or_default();
    let alone = st.windows.iter().filter(|o| o.island == w.island).count() == 1;
    let to = match to {
        Some(Dest::Island(i)) => {
            if i != w.island
                && let Some(isl) = st.islands.iter().find(|x| x.id == i)
            {
                wm.move_window(id, isl.name.clone());
            }
            return;
        }
        Some(Dest::Dir(d)) => d,
        // Nothing names a folder: a window alone on an island nobody named (luneo-wm made it,
        // there was none) makes it Home, unless Home is elsewhere already.
        None if alone && unnamed(&here.name) && !st.islands.iter().any(|i| i.name == crate::islandir::HOME) => {
            wm.name_island(here.id, crate::islandir::HOME.into());
            return;
        }
        None => return,
    };
    go(app, id, to);
}

/// Puts window `id` on the island of folder `to`: a window alone on an island nobody named
/// gives it that name, else it moves (onto that folder's island, a new one if there is none).
fn go(app: &mut App, id: u32, to: String) {
    let st = &app.core.wm;
    let Some(wm) = st.wm.clone() else { return };
    let Some(w) = st.windows.iter().find(|w| w.id == id) else { return };
    let here = st.islands.iter().find(|i| i.id == w.island).cloned().unwrap_or_default();
    if here.name == to {
        return;
    }
    let alone = st.windows.iter().filter(|o| o.island == w.island).count() == 1;
    let exists = st.islands.iter().any(|i| i.name == to);
    if !exists && unnamed(&here.name) && alone {
        wm.name_island(here.id, to);
    } else {
        wm.move_window(id, to);
    }
}

/// Islands named after their project by an older luneod ("luneo") take their folder's name
/// ("~/projects/luneo") when that folder exists and no island has it yet.
fn rename_old_islands(st: &State) {
    let Some(wm) = st.wm.as_ref() else { return };
    for i in &st.islands {
        if let Some(to) = crate::islandir::migrated_key(&i.name).filter(|k| !st.islands.iter().any(|o| &o.name == k)) {
            wm.name_island(i.id, to);
        }
    }
}

/// A window's island as routing finds it.
#[derive(Debug, PartialEq)]
enum Dest {
    /// The island of this folder name.
    Dir(String),
    /// The island of the window it came from (luneo-wm's id).
    Island(u32),
}

/// luneo's own guesses for a window's island (after the rules and a terminal's folder).
fn dest(app: &App, w: &Window) -> Option<Dest> {
    use crate::islandir::{auto, of_open_files, of_title};
    let st = &app.core.wm;
    let addr = format!("0x{:x}", w.id);
    if let Some(s) = app.core.agents.list.iter().find(|s| s.window.as_deref() == Some(addr.as_str()))
        && let Some(d) = auto(&crate::islandir::expand(&s.dir))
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
        if let Some(o) = st.windows.iter().find(|o| o.id != w.id && o.pid as i64 == pid && o.island != 0) {
            return Some(Dest::Island(o.island));
        }
        p = ppid(pid);
    }
    None
}

/// Sets a window's pid from a `window` event (its island already updated); true when routing
/// waited for it (it ran while the pid was 0) and it came now, in time, with the window still on
/// the island it was on then (a window the user moved meanwhile stays): route once more. The
/// wait ends with the first real pid either way.
fn pid_came(w: &mut Window, pid: i32, now: std::time::Instant) -> bool {
    let fresh = w.pid <= 0 && pid > 0;
    w.pid = pid;
    if !fresh {
        return false;
    }
    w.pid_wait.take().is_some_and(|(island, until)| island == w.island && now <= until)
}

/// Starts (`on`) or ends luneo-wm's key capture for Setup → Keys record mode (v8, A-11): the
/// next combination comes as `key_captured` instead of reaching a window or a binding. False
/// when luneo-wm is older than v8.
pub fn capture_key(app: &App, on: bool) -> bool {
    let Some(wm) = app.core.wm.wm.as_ref().filter(|w| w.version() >= 8) else { return false };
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
/// island, focus_history from the focus order, world coordinates), for code that reads clients.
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
            floating: w.floating || w.island == 0,
            pinned: false,
            hidden: w.minimized,
            fullscreen: w.fullscreen as i64,
            monitor: 0,
            stable_id: String::new(),
            output: String::new(),
            place: crate::wintypes::Place::of_island(w.island),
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

/// An island named by its id or its name → its name (a name no island has stays: moving a
/// window there makes a new island).
pub fn island_name(st: &State, ws: &str) -> String {
    ws.parse::<u32>().ok().and_then(|n| st.islands.iter().find(|i| i.id == n)).map_or_else(|| ws.to_string(), |i| i.name.clone())
}

/// The island window `id` trades places with when it swaps in direction `d` (l r u d): the one
/// luneo-wm picks (crates/wm isles.rs `toward`, here on the placed rectangles).
pub fn neighbour(st: &State, id: u32, d: &str) -> Option<u32> {
    let (dx, dy) = match d {
        "l" => (-1.0, 0.0),
        "r" => (1.0, 0.0),
        "u" => (0.0, -1.0),
        "d" => (0.0, 1.0),
        _ => return None,
    };
    let center = |w: &Window| (w.place.0 as f64 + w.place.2 as f64 / 2.0, w.place.1 as f64 + w.place.3 as f64 / 2.0);
    // A fullscreen window's place is the screen, not its cell: neither side of a swap.
    let me = st.windows.iter().find(|w| w.id == id && w.island != 0 && !w.fullscreen)?;
    let (fx, fy) = center(me);
    let mut best = None;
    let mut bs = f64::INFINITY;
    for w in st.windows.iter().filter(|w| w.id != id && w.island == me.island && !w.floating) {
        let (vx, vy) = (center(w).0 - fx, center(w).1 - fy);
        let along = vx * dx + vy * dy;
        let across = (vx * dy - vy * dx).abs();
        if along > 1.0 && along + across * 2.0 < bs {
            bs = along + across * 2.0;
            best = Some(w);
        }
    }
    // luneo-wm's toward() would pick a fullscreen window too: then no swap (its place is the
    // screen, not a cell), rather than a different partner than luneo-wm's.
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

/// A fullscreen window on the island `output` shows (its middle inside the output's camera).
pub fn fullscreen_on(st: &State, output: &str) -> bool {
    let Some(&(_, cx, cy, cw, ch)) = st.cameras.iter().find(|c| c.0 == output) else { return false };
    st.windows.iter().filter(|w| w.fullscreen).any(|w| {
        let (mx, my) = (w.place.0 + w.place.2 / 2, w.place.1 + w.place.3 / 2);
        mx >= cx && mx < cx + cw && my >= cy && my < cy + ch
    })
}

/// The window a portal's `parent_window` names (`wayland:<xdg-foreign handle>` or `x11:<hex id>`,
/// luneo_wm_v1 v16), None for an empty or unknown one.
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
        "islands": st.islands.iter().map(|i| json!({"id": i.id, "name": i.name, "index": i.index, "layout": i.layout})).collect::<Vec<_>>(),
        "windows": st.windows.iter().map(|w| json!({
            "id": w.id, "app_id": w.app_id, "title": w.title, "pid": w.pid, "island": w.island,
            "at": [w.place.0, w.place.1], "size": [w.place.2, w.place.3],
            "floating": w.floating, "fullscreen": w.fullscreen,
            "maximized": w.maximized, "minimized": w.minimized,
        })).collect::<Vec<_>>(),
        "focus": {"window": st.focus.0, "island": st.focus.1},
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
            ev::Event::IslandOutput { id, output, home, guest, slot, active } => {
                if let Some(i) = st.islands.iter_mut().find(|i| i.id == id) {
                    (i.output, i.home, i.guest, i.slot, i.active) = (output, home, guest != 0, slot, active != 0);
                }
            }
            ev::Event::Island { id, name, index } => match st.islands.iter_mut().find(|i| i.id == id) {
                Some(i) => {
                    let old = std::mem::replace(&mut i.name, name.clone());
                    i.index = index;
                    if old != name {
                        crate::islecanvas::island_renamed(app, id, &old, &name);
                    }
                }
                None => st.islands.push(Island { id, name, index, ..Default::default() }),
            },
            ev::Event::IslandRemoved { id } => st.islands.retain(|i| i.id != id),
            ev::Event::Window { id, app_id, title, pid, island } => {
                let new = !st.windows.iter().any(|w| w.id == id);
                let mut reroute = false;
                match st.windows.iter_mut().find(|w| w.id == id) {
                    Some(w) => {
                        w.app_id = app_id;
                        w.title = title;
                        w.island = island;
                        reroute = pid_came(w, pid, std::time::Instant::now());
                    }
                    None => st.windows.push(Window { id, app_id, title, pid, island, ..Default::default() }),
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
            ev::Event::IslandLayout { id, layout } => {
                if let Some(i) = st.islands.iter_mut().find(|i| i.id == id) {
                    i.layout = layout;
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
            ev::Event::Focus { window, island } => {
                let moved = st.focus != (window, island);
                focused(st, window, island);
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
                st.islands.sort_by_key(|i| i.index);
                rename_old_islands(st);
                pin_islands(app);
                if crate::card::is_open(app) {
                    crate::overview::refresh(app);
                    crate::card::refresh(app);
                }
                crate::ipc::broadcast(app, "wm.changed", json!(null));
                // Agents find their windows by process: again when windows came or went.
                if std::mem::take(&mut app.core.wm.windows_changed) {
                    crate::agents::scan(app, false);
                }
                crate::isleworld::changed(app);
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
            ev::Event::Flight { .. } | ev::Event::WindowUrgent { .. } => {}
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
            // v13 (A-16): luneod doesn't wait for the route's answer (a refused route drops the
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
        let mut w = Window { id: 1, pid: 0, island: 2, ..Default::default() };
        assert!(!pid_came(&mut w, 0, t));
        assert!(!pid_came(&mut w, 4242, t));
        // Routing ran while the pid was 0: the first real pid routes again, once.
        let mut w = Window { id: 1, pid: 0, island: 2, pid_wait: Some((2, until)), ..Default::default() };
        assert!(!pid_came(&mut w, 0, t), "still 0");
        assert!(pid_came(&mut w, 4242, t));
        assert_eq!(w.pid, 4242);
        assert!(!pid_came(&mut w, 4242, t), "title change: no new routing");
        assert!(!pid_came(&mut w, 0, t));
        assert!(!pid_came(&mut w, 4243, t), "only once");
        // The user moved it meanwhile: it stays where it is.
        let mut w = Window { id: 1, pid: 0, island: 3, pid_wait: Some((2, until)), ..Default::default() };
        assert!(!pid_came(&mut w, 4242, t));
        assert!(w.pid_wait.is_none());
        // Too late: nothing moves any more.
        let mut w = Window { id: 1, pid: 0, island: 2, pid_wait: Some((2, until)), ..Default::default() };
        assert!(!pid_came(&mut w, 4242, until + Duration::from_millis(1)));
    }

    #[test]
    fn own_focus_marks_a_flight_unless_already_focused() {
        let mut st = State { focus: (3, 1), ..Default::default() };
        mark_focus_flight(&mut st, 3);
        assert!(!flying(&st), "the window already has the focus");
        mark_focus_flight(&mut st, 4);
        assert!(flying(&st));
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
    fn quiet_focus_on_screen_marks_no_flight() {
        let w = |id, x| Window { id, island: 1, place: (x, 0, 400, 300), ..Default::default() };
        let mut st = State { cameras: vec![("A".into(), 0, 0, 1000, 800)], windows: vec![w(1, 10), w(2, 900)], focus: (1, 1), ..Default::default() };
        assert!(shown_whole(&st, 1));
        assert!(!shown_whole(&st, 2), "only partly on screen: the camera may move");
        st.windows[0].minimized = true;
        assert!(!shown_whole(&st, 1), "a minimized window comes back: the camera may move");
        st.windows[0].minimized = false;
        st.focus = (2, 1);
        st.quiet = Some(1);
        focused(&mut st, 1, 1);
        assert!(!flying(&st), "the quiet focus luneod asked for");
        assert_eq!(st.quiet, None);
        focused(&mut st, 2, 1);
        assert!(flying(&st), "another focus change flies as before");
        assert_eq!(st.recent, [2, 1]);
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
    fn only_a_floating_window_shown_whole_focuses_without_flight() {
        let w = |id, x, floating| Window { id, island: 1, floating, place: (x, 0, 400, 300), ..Default::default() };
        let mut st = State { cameras: vec![("A".into(), 0, 0, 800, 600)], windows: vec![w(1, 0, false), w(2, 100, true), w(3, 2000, true)], ..Default::default() };
        focused(&mut st, 1, 1);
        assert!(flying(&st), "an ordinary focus hops even when the window is fully visible");
        st.fly_until = None;
        focused(&mut st, 2, 1);
        assert!(!flying(&st), "a floating window shown whole: no flight");
        focused(&mut st, 3, 1);
        assert!(flying(&st), "a floating window off the camera: it flies");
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
        let w = |id, island, x, y| Window { id, island, place: (x, y, 100, 100), ..Default::default() };
        let st = State { windows: vec![w(1, 1, 0, 0), w(2, 1, 200, 0), w(3, 1, 200, 300), w(4, 2, -300, 0)], ..Default::default() };
        assert_eq!(neighbour(&st, 1, "r"), Some(2));
        assert_eq!(neighbour(&st, 1, "l"), None, "another island's window doesn't count");
        assert_eq!(neighbour(&st, 2, "d"), Some(3));
        assert_eq!(neighbour(&st, 1, "u"), None);
        let mut st = st;
        st.windows[1].fullscreen = true;
        assert_eq!(neighbour(&st, 1, "r"), None, "the nearest one is fullscreen: no swap (as luneo-wm picks it)");
        assert_eq!(neighbour(&st, 2, "d"), None, "a fullscreen window doesn't swap");
    }

    #[test]
    fn island_names() {
        let st = State { islands: vec![Island { id: 7, name: "games".into(), index: 1, ..Default::default() }], ..Default::default() };
        assert_eq!(island_name(&st, "7"), "games");
        assert_eq!(island_name(&st, "games"), "games");
        assert_eq!(island_name(&st, "9"), "9", "an unknown id is a new island's name");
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
    fn rules_with_island_or_output_stop_routing() {
        let c = crate::config::Config::parse(
            "[[window_rule]]\nname = \"g\"\nmatch = { app_id = \"game\" }\nisland = \"games\"\n\
             [[window_rule]]\nname = \"f\"\nmatch = { app_id = \"calc\" }\nfloating = true\n\
             [[window_rule]]\nname = \"o\"\nenabled = false\nmatch = { title = \"off\" }\noutput = \"DP-1\"\n",
        )
        .unwrap();
        assert!(placed_by_rule(&c.window_rule, "game", "x"));
        assert!(!placed_by_rule(&c.window_rule, "calc", "x"), "floating only: still routed");
        assert!(!placed_by_rule(&c.window_rule, "kitty", "off"), "disabled rule");
    }

}
