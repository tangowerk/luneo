//! luneod on luneo-wm (B-133, W2): the client side of luneo_wm_v1 (protocols/luneo-wm-v1.xml).
//! luneo-wm owns windows, islands, camera and flights; luneod decides the policy:
//!
//! - which island a window belongs to: a terminal goes to the island of its project (the folder
//!   under ~/projects its shell works in, crate::islands::project), any other window to the island
//!   of the window whose process started it;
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

#[derive(Debug, Clone, Default)]
pub struct Island {
    pub id: u32,
    pub name: String,
    pub index: u32,
    /// islands or grid (luneo_wm_v1 v2).
    pub layout: String,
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

/// Focuses a window on luneo-wm and marks the flight it may cause.
pub fn focus_window(app: &mut App, id: u32) {
    mark_focus_flight(&mut app.core.wm, id);
    if let Some(wm) = &app.core.wm.wm {
        wm.focus_window(id);
    }
}

/// Running on luneo-wm (its socket offers luneo_wm_v1).
pub fn on(app: &App) -> bool {
    app.core.wm.wm.is_some()
}

/// Binds luneo_wm_v1 when luneod runs on luneo-wm.
pub fn start(app: &mut App) {
    if std::env::var_os("LUNEO_WM").is_none() || !app.has_global(INTERFACE) {
        return;
    }
    match app.bind_wm() {
        Ok(wm) => {
            app.core.wm.wm = Some(wm);
            eprintln!("luneod: on luneo-wm");
            send_size(app);
            sync_binds(app);
            // A locker started before luneo_wm_v1 was bound (lock adopted at start).
            if let Some(pid) = crate::lock::locker_pid(app).filter(|_| crate::lock::is_locked(app)) {
                expect_locker(app, pid);
            }
        }
        Err(e) => eprintln!("luneod: luneo_wm_v1: {e}"),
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

/// Config changed: window size and bindings again.
pub fn config_changed(app: &mut App) {
    if !on(app) {
        return;
    }
    send_size(app);
    sync_binds(app);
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

/// What a binding does on luneo-wm.
#[derive(Debug, Clone, PartialEq)]
enum Cmd {
    /// A luneo command (sh -c).
    Shell(String),
    /// A program (`exec = …`, sh -c): its window takes the focus (an xdg-activation token).
    Exec(String),
    Close,
    Go(String),
    /// The focused window to the island of that number (from 1).
    MoveTo(u32),
    /// The focused window floating (luneo_wm_v1 set_floating state: 0 off, 1 on, 2 toggle).
    Float(u32),
    Fullscreen(u32),
    /// Hyprland's fullscreen mode maximized: fills the grid island's tiling area (v5 set_maximized).
    Maximize(u32),
    /// Push-to-talk (`luneo = "dictate start|ai <keysym>"`): run here, not through the CLI, so the
    /// recording exists before luneo-wm's bind_released for the same key can arrive.
    Dictate { hold: String, ai: bool },
    /// The focused window trades places with its neighbour in a direction (l r u d).
    Swap(String),
    /// A pointer binding luneo-wm runs itself (nothing to run here).
    Mouse,
}

/// A mouse bind (`mouse = true`) that moves or resizes the window under the pointer.
fn mouse_action(dsp: &str) -> Option<&'static str> {
    match dsp {
        "window.drag" => Some("move"),
        "window.resize" => Some("resize"),
        _ => None,
    }
}

/// "SUPER + mouse:272" → (mods, button code).
fn parse_button(keys: &str) -> Option<(u32, u32)> {
    let (mods, rest) = keys.rsplit_once('+').map_or(("", keys), |(m, k)| (m, k));
    let button: u32 = rest.trim().strip_prefix("mouse:")?.parse().ok()?;
    let mods = if mods.trim().is_empty() { 0 } else { parse_keys(&format!("{mods} + A"))?.0 };
    Some((mods, button))
}

/// Hyprland's float action argument → set_floating state.
fn float_state(action: Option<&str>) -> u32 {
    match action {
        Some("set" | "float" | "on") => 1,
        Some("unset" | "tile" | "off") => 0,
        _ => 2,
    }
}

/// Hyprland dispatchers of luneo's binds that mean something on luneo-wm (the rest is listed in
/// `State::dropped`: luneo_wm_v1 has no request for it).
fn dsp_cmd(dsp: &str, args: Option<&toml::Value>) -> Option<Cmd> {
    let arg = |k: &str| args.and_then(|a| a.get(k));
    let s = |k: &str| arg(k).and_then(toml::Value::as_str);
    Some(match dsp {
        "window.close" => Cmd::Close,
        "luneo_workspace" => {
            let slot = arg("slot").and_then(toml::Value::as_integer)? as u32;
            if arg("move").and_then(toml::Value::as_bool) == Some(true) { Cmd::MoveTo(slot) } else { Cmd::Go(slot.to_string()) }
        }
        "focus" => match (s("direction"), s("workspace")) {
            (Some(d), _) => Cmd::Go(d.to_string()),
            (_, Some("m+1")) => Cmd::Go("next".into()),
            (_, Some("m-1")) => Cmd::Go("prev".into()),
            _ => return None,
        },
        "window.float" => Cmd::Float(float_state(s("action"))),
        "window.fullscreen" if s("mode").is_none_or(|m| m == "fullscreen") => Cmd::Fullscreen(2),
        "window.fullscreen" if s("mode") == Some("maximized") => Cmd::Maximize(2),
        "window.swap" => match s("direction") {
            Some(d @ ("l" | "r" | "u" | "d")) => Cmd::Swap(d.into()),
            _ => return None,
        },
        "window.cycle_next" => {
            let back = arg("next").and_then(toml::Value::as_bool) == Some(false);
            Cmd::Go(if back { "cycle_prev" } else { "cycle" }.into())
        }
        _ => return None,
    })
}

/// "dsp (keys)" of a key bind on a Hyprland dispatcher luneo-wm has no counterpart for (the bind
/// is dropped there); None for every other bind. Setup → Keys marks these rows.
pub fn unmapped_dsp(b: &toml::Table) -> Option<String> {
    if b.get("luneo").or(b.get("exec")).is_some() || b.get("mouse").and_then(toml::Value::as_bool) == Some(true) {
        return None;
    }
    let d = b.get("dsp").and_then(toml::Value::as_str)?;
    let keys = b.get("keys").and_then(toml::Value::as_str)?;
    dsp_cmd(d, b.get("args")).is_none().then(|| format!("{d} ({keys})"))
}

/// XKB modifier bits as luneo_wm_v1 takes them.
use luneo_wmconf::binds::{MOD_ALT as ALT, MOD_CTRL as CTRL, MOD_SHIFT as SHIFT, MOD_SUPER as SUPER};

/// `dictate start <keysym>` / `dictate ai <keysym>` (a luneo bind's command) → push-to-talk.
fn dictate_cmd(luneo_cmd: &str) -> Option<Cmd> {
    match luneo_cmd.split_whitespace().collect::<Vec<_>>()[..] {
        ["dictate", how @ ("start" | "ai"), key] => Some(Cmd::Dictate { hold: key.to_string(), ai: how == "ai" }),
        _ => None,
    }
}

/// "SUPER + SHIFT + code:10" / "SUPER + W" / "XF86AudioMute" → (mods, keysym, keycode).
pub fn parse_keys(keys: &str) -> Option<(u32, u32, u32)> {
    let mut parts: Vec<&str> = keys.split('+').map(str::trim).filter(|p| !p.is_empty()).collect();
    let key = parts.pop()?;
    let mut mods = 0;
    for m in parts {
        mods |= match m.to_uppercase().as_str() {
            "SUPER" | "MOD4" | "WIN" | "LOGO" => SUPER,
            "SHIFT" => SHIFT,
            "CTRL" | "CONTROL" => CTRL,
            "ALT" | "MOD1" => ALT,
            _ => return None,
        };
    }
    if let Some(code) = key.strip_prefix("code:") {
        return Some((mods, 0, code.parse().ok()?));
    }
    let sym = xkbcommon::xkb::keysym_from_name(key, xkbcommon::xkb::KEYSYM_CASE_INSENSITIVE);
    (sym.raw() != 0).then_some((mods, sym.raw(), 0))
}

/// What luneo-wm registers for one bind.
enum Reg {
    Key { cmd: Cmd, mods: u32, sym: u32, code: u32 },
    Mouse { action: &'static str, mods: u32, button: u32 },
}

/// The registration of a bind, or None when luneo-wm doesn't take it (no command for it, bad
/// keys, a pointer bind without luneo-wm v2).
fn classify(b: &toml::Table, luneo: &str, v2: bool, v5: bool) -> Option<Reg> {
    let keys = b.get("keys").and_then(toml::Value::as_str)?;
    if b.get("mouse").and_then(toml::Value::as_bool) == Some(true) {
        let action = b.get("dsp").and_then(toml::Value::as_str).and_then(mouse_action)?;
        let (mods, button) = parse_button(keys)?;
        return v2.then_some(Reg::Mouse { action, mods, button });
    }
    let cmd = if let Some(c) = b.get("luneo").and_then(toml::Value::as_str) {
        dictate_cmd(c).unwrap_or_else(|| Cmd::Shell(format!("{luneo} {c}")))
    } else if let Some(c) = b.get("exec").and_then(toml::Value::as_str) {
        Cmd::Exec(c.to_string())
    } else if let Some(d) = b.get("dsp").and_then(toml::Value::as_str) {
        dsp_cmd(d, b.get("args"))?
    } else {
        return None;
    };
    // Floating and fullscreen need luneo-wm v2, maximize v5 (run_bind ignores them otherwise).
    if !v2 && matches!(cmd, Cmd::Float(_) | Cmd::Fullscreen(_)) || !v5 && matches!(cmd, Cmd::Maximize(_)) {
        return None;
    }
    let (mods, sym, code) = parse_keys(keys)?;
    Some(Reg::Key { cmd, mods, sym, code })
}

/// The binds luneo-wm really registers, for the key lookup: the first bind on the same keys wins
/// (luneo-wm runs the lowest id), the order is kept; a key bind on one of luneo-wm's own
/// combinations (`luneo_wmconf::binds::intercepted`) never runs and is left out (a bind by key
/// code also by the symbol that key types in the seat's layout: Super+code:10 is luneo-wm's
/// Super+1). Empty without luneo-wm.
pub fn lookup_binds(app: &App) -> Vec<toml::Table> {
    let Some(wm) = app.core.wm.wm.as_ref() else { return Vec::new() };
    let Ok((all, _)) = crate::hyprconf::bind_lists(app) else { return Vec::new() };
    let layout = app.keymap.as_deref().and_then(crate::keymap::Layout::compile);
    registered(&all, &crate::hyprconf::luneo_bin(), wm.version(), layout.as_ref())
}

/// [`lookup_binds`] on a bind list, for luneo-wm of version `version`.
fn registered(all: &[toml::Table], luneo: &str, version: u32, layout: Option<&crate::keymap::Layout>) -> Vec<toml::Table> {
    let ident = |r: &Reg| match r {
        Reg::Key { mods, sym, code, .. } => (false, *mods, *sym, *code),
        Reg::Mouse { mods, button, .. } => (true, *mods, *button, 0),
    };
    let regs: Vec<Option<_>> = all.iter().map(|b| classify(b, luneo, version >= 2, version >= 5).map(|r| ident(&r))).collect();
    all.iter()
        .enumerate()
        .filter(|(i, _)| regs[*i].is_some_and(|id| !regs[..*i].contains(&Some(id))))
        .filter(|(i, _)| match regs[*i] {
            Some((false, mods, sym, code)) => {
                let sym = if sym == 0 { layout.and_then(|l| l.sym(code)).map_or(0, |s| s.raw()) } else { sym };
                luneo_wmconf::binds::intercepted(mods, sym, code).is_none()
            }
            _ => true,
        })
        .map(|(_, b)| b.clone())
        .collect()
}

/// Runs the bind on `combo` ("super+RETURN") as luneo-wm would on the keys: the key lookup's Enter
/// (replayed keys don't reach luneo-wm's binds). False when no registered bind has these keys.
pub fn run_combo(app: &mut App, combo: &str) -> bool {
    let Some(want) = parse_keys(combo) else { return false };
    let Ok((all, _)) = crate::hyprconf::bind_lists(app) else { return false };
    let id = all.iter().enumerate().find_map(|(i, b)| {
        let id = i as u32 + 1;
        let keys = b.get("keys").and_then(toml::Value::as_str)?;
        (matches!(app.core.wm.binds.get(&id), Some(c) if !matches!(c, Cmd::Mouse)) && parse_keys(keys) == Some(want)).then_some(id)
    });
    match id {
        Some(id) => {
            // A replay: no key is held, so no bind_released will come.
            run_bind(app, id, false);
            true
        }
        None => false,
    }
}

/// Registers luneo's binds that run a luneo command or a program.
fn sync_binds(app: &mut App) {
    let Some(wm) = app.core.wm.wm.clone() else { return };
    let (all, _) = match crate::hyprconf::bind_lists(app) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("luneod: luneo-wm binds: {e}");
            return;
        }
    };
    let luneo = crate::hyprconf::luneo_bin();
    let mut next: HashMap<u32, Cmd> = HashMap::new();
    let mut next_keys: HashMap<u32, (u32, u32, u32)> = HashMap::new();
    let mut lock_ok = std::collections::HashSet::new();
    let mut dropped = Vec::new();
    let v2 = wm.version() >= 2;
    let v5 = wm.version() >= 5;
    for (i, b) in all.iter().enumerate() {
        // Ids follow the list order; luneo-wm runs the lowest id of a combination (input.rs client_bind).
        let id = i as u32 + 1;
        match classify(b, &luneo, v2, v5) {
            None => {
                // A dispatcher luneo-wm doesn't know yet (reported in the status, logged once).
                if let Some(d) = unmapped_dsp(b) {
                    dropped.push(d);
                }
            }
            Some(Reg::Mouse { action, mods, button }) => {
                if app.core.wm.binds.get(&id).is_some_and(|c| !matches!(c, Cmd::Mouse)) {
                    wm.unbind(id);
                }
                wm.bind_button(id, mods, button, action.into());
                next.insert(id, Cmd::Mouse);
            }
            Some(Reg::Key { cmd, mods, sym, code }) => {
                // Key and pointer bindings share ids: an older luneo-wm keeps the other
                // kind's entry under the same id.
                if matches!(app.core.wm.binds.get(&id), Some(Cmd::Mouse)) {
                    wm.unbind(id);
                }
                wm.bind(id, mods, sym, code);
                next.insert(id, cmd);
                next_keys.insert(id, (mods, sym, code));
                let locked = runs_while_locked(b);
                if locked {
                    lock_ok.insert(id);
                }
                // luneo-wm passes exactly these through a lock (v4; older ones pass none); the lock
                // bind also through a shortcuts inhibitor (bits 2 and 4, older luneo-wm ignore them).
                if wm.version() >= 4 {
                    let release = v5 && matches!(next.get(&id), Some(Cmd::Dictate { .. }));
                    wm.set_bind_flags(id, bind_flags(b) | if release { RELEASE } else { 0 });
                }
            }
        }
    }
    for id in app.core.wm.binds.keys() {
        if !next.contains_key(id) {
            wm.unbind(*id);
        }
    }
    app.core.wm.binds = next;
    app.core.wm.keys = next_keys;
    app.core.wm.lock_ok = lock_ok;
    for d in &dropped {
        if app.core.wm.dropped_logged.insert(d.clone()) {
            eprintln!("luneod: luneo-wm has no counterpart for the bind {d}: not available on luneo-wm");
        }
    }
    app.core.wm.dropped = dropped;
    // A recording held by a bind that is gone now (keys or command changed) is discarded.
    crate::dictate::binds_synced(app);
}

/// A push-to-talk bind's keys and command, as a held recording remembers them (ids may change
/// on a re-sync; keys and command say whether it is still the same bind).
fn dictation_sig(cmd: &Cmd, keys: (u32, u32, u32)) -> Option<String> {
    let Cmd::Dictate { hold, ai } = cmd else { return None };
    Some(format!("{}/{}/{}/{hold}/{ai}", keys.0, keys.1, keys.2))
}

/// Whether a push-to-talk bind with this signature (`dictation_sig`) is registered.
pub fn has_dictation_bind(app: &App, sig: &str) -> bool {
    has_sig(&app.core.wm.binds, &app.core.wm.keys, sig)
}

fn has_sig(binds: &HashMap<u32, Cmd>, keys: &HashMap<u32, (u32, u32, u32)>, sig: &str) -> bool {
    binds.iter().any(|(id, c)| keys.get(id).and_then(|k| dictation_sig(c, *k)).as_deref() == Some(sig))
}

/// Tells luneo-wm which process is the locker luneod started (0: none): only that one may lock.
pub fn expect_locker(app: &App, pid: u32) {
    if let Some(wm) = app.core.wm.wm.as_ref().filter(|w| w.version() >= 4) {
        wm.expect_locker(pid as i32);
        // Now, not with the loop's next flush: luneo-lock may connect and ask to lock first.
        app.flush_wayland();
    }
}

/// A bind that works while the session is locked: marked `locked = true` (luneo-wm passes only
/// volume, brightness and media keys through a lock in the first place).
fn runs_while_locked(b: &toml::Table) -> bool {
    b.get("locked").and_then(toml::Value::as_bool) == Some(true)
}

/// The lock key: it must work while a window inhibits shortcuts (VMs, remote desktops).
fn runs_always(b: &toml::Table) -> bool {
    b.get("luneo").and_then(toml::Value::as_str).is_some_and(|c| c.split_whitespace().next() == Some("lock"))
}

/// set_bind_flags bit 8 (v5): luneo-wm also sends bind_released when the key goes up.
const RELEASE: u32 = 8;

/// luneo_wm_v1 set_bind_flags bits: 1 locked, 2 always, 4 lock (the bind that locks the
/// session: luneo-wm honours shortcut inhibitors only while a lock + always binding exists).
fn bind_flags(b: &toml::Table) -> u32 {
    let lock = runs_always(b);
    runs_while_locked(b) as u32 | if lock { 2 | 4 } else { 0 }
}

/// Runs bind `id`; `keyed`: pressed on luneo-wm (its key's release follows as an event).
fn run_bind(app: &mut App, id: u32, keyed: bool) {
    let Some(cmd) = app.core.wm.binds.get(&id).cloned() else { return };
    if crate::lock::is_locked(app) && !app.core.wm.lock_ok.contains(&id) {
        return;
    }
    let st = &app.core.wm;
    let Some(wm) = st.wm.clone() else { return };
    match cmd {
        Cmd::Shell(line) => {
            if let Err(e) = crate::spawn::spawn(app, &["sh".into(), "-c".into(), line.clone()], None) {
                eprintln!("luneod: bind {line:?}: {e}");
            }
        }
        Cmd::Exec(line) => {
            if let Err(e) = crate::spawn::spawn_launch(app, &["sh".into(), "-c".into(), line.clone()], None) {
                eprintln!("luneod: bind {line:?}: {e}");
            }
        }
        Cmd::Close => {
            if st.focus.0 != 0 {
                wm.close_window(st.focus.0);
            }
        }
        Cmd::Mouse => {}
        Cmd::Go(t) => wm.go(t),
        Cmd::Float(state) if wm.version() >= 2 => wm.set_floating(0, state),
        Cmd::Fullscreen(state) if wm.version() >= 2 => wm.set_fullscreen(0, state),
        Cmd::Maximize(state) if wm.version() >= 5 => wm.set_maximized(0, state),
        Cmd::Float(_) | Cmd::Fullscreen(_) | Cmd::Maximize(_) => {}
        Cmd::Dictate { ref hold, ai } => {
            let seq_before = crate::dictate::seq(app);
            let sig = st.keys.get(&id).and_then(|k| dictation_sig(&cmd, *k));
            let call = luneo_proto::Call { name: "dictate.start".into(), params: json!({ "hold": hold, "ai": ai }) };
            if let Err(e) = crate::actions::run(app, call, false, false, true) {
                eprintln!("luneod: dictation bind: {}", e.message);
            }
            // The key going up comes as bind_released (flag 8, v5); older luneo-wm: polled as before.
            // Only when this press started the recording (not "already recording" or a stop).
            if keyed
                && wm.version() >= 5
                && let Some(sig) = sig
            {
                crate::dictate::hold_by_event(app, seq_before, crate::dictate::HoldKey { id, sig });
            }
        }
        Cmd::Swap(d) => wm.swap(d),
        Cmd::MoveTo(slot) => {
            if st.focus.0 == 0 {
                return;
            }
            // A number past the last island makes a new one.
            let name = st.islands.iter().find(|i| i.index == slot).map_or_else(|| format!("#new{slot}"), |i| i.name.clone());
            wm.move_window(st.focus.0, name);
        }
    }
}

/// A new window: once its shell settled, it goes to its island.
fn window_new(app: &mut App, id: u32) {
    let _ = app.handle().insert_source(Timer::from_duration(SETTLE), move |_, _, app: &mut App| {
        route(app, id);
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

/// A terminal goes to its project's island (an unnamed island it is alone on takes the name),
/// any other window to the island of the window that started it, unless a window rule placed it.
fn route(app: &mut App, id: u32) {
    let st = &app.core.wm;
    let Some(wm) = st.wm.clone() else { return };
    let Some(w) = st.windows.iter().find(|w| w.id == id).cloned() else { return };
    if w.island == 0 || w.pid <= 0 || placed_by_rule(&app.core.config.window_rule, &w.app_id, &w.title) {
        return;
    }
    // MCP exec with a workspace put this process tree on an island (capture/launch.rs exec_on).
    if app.cap.launch.placed.iter().any(|p| crate::capture::launch::descends(w.pid as u32, *p)) {
        return;
    }
    let here = st.islands.iter().find(|i| i.id == w.island).cloned().unwrap_or_default();
    if !crate::launch::is_terminal(&w.app_id) {
        // The window whose process is an ancestor of this one.
        let mut p = ppid(w.pid as i64);
        let mut hops = 0;
        while let Some(pid) = p {
            if let Some(o) = st.windows.iter().find(|o| o.id != id && o.pid as i64 == pid && o.island != 0) {
                if o.island != w.island
                    && let Some(isl) = st.islands.iter().find(|i| i.id == o.island)
                {
                    wm.move_window(id, isl.name.clone());
                }
                return;
            }
            hops += 1;
            if hops > 32 {
                break;
            }
            p = ppid(pid);
        }
        return;
    }
    let kids = crate::launch::children();
    let Some(proj) = crate::launch::identity(&kids, w.pid as i64).as_deref().and_then(crate::islands::project) else {
        return;
    };
    if here.name == proj {
        return;
    }
    let exists = st.islands.iter().any(|i| i.name == proj);
    let alone = st.windows.iter().filter(|o| o.island == w.island).count() == 1;
    if !exists && unnamed(&here.name) && alone {
        wm.name_island(here.id, proj);
    } else {
        wm.move_window(id, proj);
    }
}

/// The most recently focused window that `matches` (app_id), for launch-or-focus.
pub fn recent_window(st: &State, matches: impl Fn(&str) -> bool) -> Option<&Window> {
    let rank = |id: u32| st.recent.iter().position(|r| *r == id).unwrap_or(usize::MAX);
    st.windows.iter().filter(|w| matches(&w.app_id)).min_by_key(|w| rank(w.id))
}

/// luneo-wm's windows in the shape of Hyprland's client list (address `0x<id>`, workspace = the
/// island, focus_history from the focus order, world coordinates), for code that reads clients.
pub fn clients(app: &App) -> Vec<crate::hypr::Client> {
    let st = &app.core.wm;
    st.windows
        .iter()
        .map(|w| crate::hypr::Client {
            address: format!("0x{:x}", w.id),
            class: w.app_id.clone(),
            title: w.title.clone(),
            workspace: crate::hypr::WsRef {
                id: w.island as i64,
                name: st.islands.iter().find(|i| i.id == w.island).map(|i| i.name.clone()).unwrap_or_default(),
            },
            mapped: true,
            focus_history: st.recent.iter().position(|r| *r == w.id).map_or(-1, |p| p as i64),
            pid: w.pid as i64,
            at: (w.place.0 as i64, w.place.1 as i64),
            size: (w.place.2 as i64, w.place.3 as i64),
            floating: w.floating || w.island == 0,
            pinned: false,
            hidden: false,
            fullscreen: w.fullscreen as i64,
            monitor: 0,
            stable_id: String::new(),
        })
        .collect()
}

/// The windows of either session as Hyprland clients (Hyprland: `j/clients`; empty without a
/// connection).
pub fn any_clients(app: &App) -> Vec<crate::hypr::Client> {
    if on(app) {
        return clients(app);
    }
    app.core.hypr.as_ref().and_then(|h| h.clients().ok()).unwrap_or_default()
}

/// The focused window's address in either session (luneo-wm: `0x<id>`).
pub fn focused_address(app: &App) -> Option<String> {
    if on(app) {
        return Some(app.core.wm.focus.0).filter(|f| *f != 0).map(|f| format!("0x{f:x}"));
    }
    app.core.hypr.as_ref().and_then(|h| h.model.active_window.as_ref()).map(|w| w.address.clone())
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

/// The output the user works on: Hyprland's focused monitor, luneo-wm's active output (its
/// camera event, `App::output`).
pub fn active_output(app: &App) -> Option<String> {
    if on(app) {
        return app.output.clone();
    }
    app.core.hypr.as_ref().and_then(|h| h.model.focused_monitor.clone())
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
        })).collect::<Vec<_>>(),
        "focus": {"window": st.focus.0, "island": st.focus.1},
        "map": st.map,
        "output": app.output,
        "binds": st.binds.len(),
        "binds_dropped": st.dropped,
    })
}

impl Dispatch2<Wm, App> for GlobalData {
    fn event(&self, app: &mut App, _: &Wm, event: ev::Event, _: &Connection, _: &QueueHandle<App>) {
        let st = &mut app.core.wm;
        match event {
            ev::Event::Island { id, name, index } => match st.islands.iter_mut().find(|i| i.id == id) {
                Some(i) => {
                    i.name = name;
                    i.index = index;
                }
                None => st.islands.push(Island { id, name, index, layout: String::new() }),
            },
            ev::Event::IslandRemoved { id } => st.islands.retain(|i| i.id != id),
            ev::Event::Window { id, app_id, title, pid, island } => {
                let new = !st.windows.iter().any(|w| w.id == id);
                match st.windows.iter_mut().find(|w| w.id == id) {
                    Some(w) => {
                        w.app_id = app_id;
                        w.title = title;
                        w.pid = pid;
                        w.island = island;
                    }
                    None => st.windows.push(Window { id, app_id, title, pid, island, ..Default::default() }),
                }
                if new {
                    app.core.wm.windows_changed = true;
                    window_new(app, id);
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
            ev::Event::IslandLayout { id, layout } => {
                if let Some(i) = st.islands.iter_mut().find(|i| i.id == id) {
                    i.layout = layout;
                }
            }
            ev::Event::WindowClosed { id } => {
                st.windows.retain(|w| w.id != id);
                st.recent.retain(|w| *w != id);
                st.windows_changed = true;
            }
            ev::Event::Focus { window, island } => {
                if st.focus != (window, island) {
                    st.fly_until = Some(std::time::Instant::now() + FLIGHT_CAP);
                }
                st.focus = (window, island);
                if window != 0 {
                    st.recent.retain(|w| *w != window);
                    st.recent.insert(0, window);
                }
            }
            ev::Event::MapState { open } => {
                if st.map != (open != 0) {
                    st.fly_until = Some(std::time::Instant::now() + FLIGHT_CAP);
                }
                st.map = open != 0;
            }
            ev::Event::BindPressed { id } => run_bind(app, id, true),
            // Matched against the bind the recording was started by (dictate keeps its id).
            ev::Event::BindReleased { id } => crate::dictate::key_released(app, id),
            ev::Event::Done => {
                st.islands.sort_by_key(|i| i.index);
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
                // screenshots follow it (Hyprland: the focused monitor, hypr.rs).
                app.output = Some(output.clone());
                app.core.wm.camera = (output, x, y, width, height);
            }
            ev::Event::Flight { .. } | ev::Event::WindowUrgent { .. } => {}
            // luneo_wm_v1 v7 (A-10; bound up to v6 so far: never sent yet).
            ev::Event::WindowFlags { .. } | ev::Event::Pointer { .. } => {}
            // luneo_wm_v1 v8 (A-11; bound up to v7 so far: never sent yet).
            ev::Event::KeyCaptured { .. } => {}
            ev::Event::Output { name, description, modes, enabled } => {
                let info = crate::wmout::Info { modes: crate::wmout::proto_modes(&modes), name, desc: description, enabled: enabled != 0 };
                match st.outputs.iter_mut().find(|o| o.name == info.name) {
                    Some(o) => *o = info,
                    None => st.outputs.push(info),
                }
                st.outputs_changed = true;
            }
            ev::Event::OutputRemoved { name } => {
                st.outputs.retain(|o| o.name != name);
                st.outputs_changed = true;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn own_focus_marks_a_flight_unless_already_focused() {
        let mut st = State { focus: (3, 1), ..Default::default() };
        mark_focus_flight(&mut st, 3);
        assert!(!flying(&st), "the window already has the focus");
        mark_focus_flight(&mut st, 4);
        assert!(flying(&st));
    }

    #[test]
    fn unmapped_dispatchers_are_named() {
        let t = |s: &str| s.parse::<toml::Table>().unwrap();
        assert_eq!(unmapped_dsp(&t("keys = 'SUPER + P'\ndsp = 'window.pseudo'")).as_deref(), Some("window.pseudo (SUPER + P)"));
        assert_eq!(unmapped_dsp(&t("keys = 'SUPER + Q'\ndsp = 'window.close'")), None, "mapped");
        assert_eq!(unmapped_dsp(&t("keys = 'SUPER + R'\nluneo = 'panel'")), None, "a command, not a dispatcher");
        assert_eq!(unmapped_dsp(&t("keys = 'SUPER + mouse:272'\ndsp = 'window.drag'\nmouse = true")), None, "pointer bind");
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
        let st = State { islands: vec![Island { id: 7, name: "games".into(), index: 1, layout: String::new() }], ..Default::default() };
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

    #[test]
    fn only_locked_binds_run_while_locked() {
        let cfg = crate::hyprconf::merged(&toml::Table::new()).unwrap();
        let binds: Vec<toml::Table> =
            cfg.get("bind").and_then(|v| v.as_array()).unwrap().iter().filter_map(|v| v.as_table().cloned()).collect();
        let keys = |k: &str| binds.iter().find(|b| b.get("keys").and_then(toml::Value::as_str) == Some(k)).unwrap();
        for k in ["XF86AudioRaiseVolume", "XF86AudioMute", "XF86MonBrightnessUp", "SUPER + CTRL + ESCAPE"] {
            assert!(runs_while_locked(keys(k)), "{k}");
        }
        let unmarked = binds.iter().filter(|b| !runs_while_locked(b)).count();
        assert!(unmarked > 10, "most binds stay off while locked");
        let mut b = toml::Table::new();
        b.insert("keys".into(), "XF86AudioPlay".into());
        b.insert("exec".into(), "some-app".into());
        assert!(!runs_while_locked(&b), "a user's media-key bind without locked = true stays off");
        assert_eq!(bind_flags(keys("SUPER + CTRL + L")), 2 | 4, "the lock key: always + lock");
        assert_eq!(bind_flags(keys("XF86AudioMute")), 1);
        assert_eq!(bind_flags(&b), 0);
    }

    #[test]
    fn dispatchers_map() {
        let t: toml::Table = toml::from_str("slot = 3\nmove = true").unwrap();
        assert_eq!(dsp_cmd("luneo_workspace", Some(&toml::Value::Table(t))), Some(Cmd::MoveTo(3)));
        let t: toml::Table = toml::from_str("workspace = \"m+1\"").unwrap();
        assert_eq!(dsp_cmd("focus", Some(&toml::Value::Table(t))), Some(Cmd::Go("next".into())));
        assert_eq!(dsp_cmd("window.close", None), Some(Cmd::Close));
        assert_eq!(dsp_cmd("window.pseudo", None), None);
        let t: toml::Table = toml::from_str("direction = \"u\"").unwrap();
        assert_eq!(dsp_cmd("window.swap", Some(&toml::Value::Table(t))), Some(Cmd::Swap("u".into())));
        assert_eq!(dsp_cmd("window.swap", None), None);
        let t: toml::Table = toml::from_str("action = \"toggle\"").unwrap();
        assert_eq!(dsp_cmd("window.float", Some(&toml::Value::Table(t))), Some(Cmd::Float(2)));
        let t: toml::Table = toml::from_str("mode = \"fullscreen\"").unwrap();
        assert_eq!(dsp_cmd("window.fullscreen", Some(&toml::Value::Table(t))), Some(Cmd::Fullscreen(2)));
        let t: toml::Table = toml::from_str("mode = \"maximized\"").unwrap();
        assert_eq!(dsp_cmd("window.fullscreen", Some(&toml::Value::Table(t))), Some(Cmd::Maximize(2)));
        assert_eq!(parse_button("SUPER + mouse:272"), Some((SUPER, 272)));
        assert_eq!(parse_button("SUPER + SHIFT + mouse:273"), Some((SUPER | SHIFT, 273)));
        assert_eq!(parse_button("SUPER + Q"), None);
        assert_eq!(mouse_action("window.drag"), Some("move"));
    }

    fn bind(toml_src: &str) -> toml::Table {
        toml::from_str(toml_src).unwrap()
    }

    #[test]
    fn dictation_binds_run_here_and_hear_the_release() {
        assert_eq!(dictate_cmd("dictate start Menu"), Some(Cmd::Dictate { hold: "Menu".into(), ai: false }));
        assert_eq!(dictate_cmd("dictate ai less"), Some(Cmd::Dictate { hold: "less".into(), ai: true }));
        assert_eq!(dictate_cmd("dictate start"), None, "no held key: the CLI as before");
        assert_eq!(dictate_cmd("dictate stop"), None);
        let b = bind("keys = \"code:135\"\nluneo = \"dictate start Menu\"");
        assert!(matches!(classify(&b, "luneo", true, true), Some(Reg::Key { cmd: Cmd::Dictate { .. }, code: 135, .. })));
        let b = bind("keys = \"SUPER + P\"\nluneo = \"palette\"");
        assert!(matches!(classify(&b, "luneo", true, true), Some(Reg::Key { cmd: Cmd::Shell(_), .. })));
    }

    #[test]
    fn a_held_dictation_bind_is_found_by_keys_and_command() {
        let menu = Cmd::Dictate { hold: "Menu".into(), ai: false };
        let sig = dictation_sig(&menu, (0, 0, 135)).unwrap();
        let binds = HashMap::from([(9, menu.clone()), (10, Cmd::Close)]);
        let keys = HashMap::from([(9, (0, 0, 135)), (10, (SUPER, 0x71, 0))]);
        assert!(has_sig(&binds, &keys, &sig));
        // Renumbered by a re-sync: still the same bind.
        let renumbered = (HashMap::from([(3, menu.clone())]), HashMap::from([(3, (0, 0, 135))]));
        assert!(has_sig(&renumbered.0, &renumbered.1, &sig));
        // Other keys, or the AI variant on the same keys: gone.
        assert!(!has_sig(&HashMap::from([(9, menu.clone())]), &HashMap::from([(9, (CTRL, 0, 135))]), &sig));
        let ai = Cmd::Dictate { hold: "Menu".into(), ai: true };
        assert!(!has_sig(&HashMap::from([(9, ai)]), &keys, &sig));
        assert_eq!(dictation_sig(&Cmd::Close, (0, 0, 1)), None);
    }

    #[test]
    fn maximize_needs_v5() {
        let b = bind("keys = \"SUPER + SHIFT + F\"\ndsp = \"window.fullscreen\"\nargs = { mode = \"maximized\" }");
        assert!(matches!(classify(&b, "luneo", true, true), Some(Reg::Key { cmd: Cmd::Maximize(2), .. })));
        assert!(classify(&b, "luneo", true, false).is_none(), "luneo-wm before v5 has no set_maximized");
    }

    #[test]
    fn lookup_drops_luneo_wms_own_combos() {
        let all = vec![
            bind("keys = \"SUPER + LEFT\"\ndsp = \"focus\"\nargs = { direction = \"l\" }"),
            bind("keys = \"SUPER + G\"\nexec = \"gimp\""),
            bind("keys = \"SUPER + code:49\"\nexec = \"x\""),
            bind("keys = \"SUPER + CTRL + ALT + O\"\nexec = \"y\""),
            bind("keys = \"SUPER + RETURN\"\nexec = \"kitty\""),
            bind("keys = \"SUPER + RETURN\"\nexec = \"foot\""),
            bind("keys = \"SUPER + mouse:272\"\nmouse = true\ndsp = \"window.drag\""),
        ];
        let keys: Vec<_> = registered(&all, "luneo", 5, None).iter().map(|b| b.get("exec").or(b.get("dsp")).and_then(toml::Value::as_str).unwrap().to_string()).collect();
        // Super+Left/G/` are luneo-wm's; the test bed's key is not (outside the test bed); the
        // second Super+Return is shadowed by the first.
        assert_eq!(keys, ["y", "kitty", "window.drag"]);
        // Super + the key that types 1 is luneo-wm's go-1: known only with the layout.
        let all = vec![bind("keys = \"SUPER + code:10\"\nexec = \"one\""), bind("keys = \"SUPER + code:20\"\nexec = \"sz\"")];
        assert_eq!(registered(&all, "luneo", 5, None).len(), 2);
        let de = crate::keymap::tests::german();
        let left: Vec<_> = registered(&all, "luneo", 5, Some(&de)).iter().filter_map(|b| b.get("exec")?.as_str().map(String::from)).collect();
        assert_eq!(left, ["sz"]);
    }

    #[test]
    fn keys_parse() {
        assert_eq!(parse_keys("SUPER + code:10"), Some((SUPER, 0, 10)));
        assert_eq!(parse_keys("SUPER + SHIFT + S").map(|k| (k.0, k.2)), Some((SUPER | SHIFT, 0)));
        assert!(parse_keys("SUPER + SHIFT + S").is_some_and(|k| k.1 != 0));
        assert!(parse_keys("XF86AudioMute").is_some_and(|k| k.0 == 0 && k.1 != 0));
        assert_eq!(parse_keys("HYPER + X"), None);
    }
}
