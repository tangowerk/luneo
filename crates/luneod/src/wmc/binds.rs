//! luneo's key and pointer binds on luneo-wm: which of luneo's binds luneo-wm registers, the
//! flags it gets, and what runs when one fires.

use std::collections::HashMap;

use serde_json::json;
use wayland_client::Proxy;

use super::App;

/// What a binding does on luneo-wm.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Cmd {
    /// A luneo command (sh -c).
    Shell(String),
    /// A program (`exec = …`, sh -c): its window takes the focus (an xdg-activation token).
    Exec(String),
    Close,
    Go(String),
    /// The focused window to workspace N (1–9) of the active monitor; the focus follows.
    MoveTo(u32),
    /// The focused window floating (luneo_wm_v1 set_floating state: 0 off, 1 on, 2 toggle).
    Float(u32),
    Fullscreen(u32),
    /// Hyprland's fullscreen mode maximized: fills the workspace's tiling area (set_maximized).
    Maximize(u32),
    /// Pseudo fullscreen: the app hears fullscreen, the window keeps its place (set_pseudo_fullscreen, v21).
    Pseudo(u32),
    /// Window headers on demand: every window's header shown / hidden (show_headers, v22, H1).
    Headers(u32),
    /// Push-to-talk (`luneo = "dictate start|ai <keysym>"`): run here, not through the CLI, so the
    /// recording exists before luneo-wm's bind_released for the same key can arrive.
    Dictate { hold: String, ai: bool },
    /// The focused window trades places with its neighbour in a direction (l r u d).
    Swap(String),
    /// The focused window's tile grows by dx, dy px (grow_window, v27, B-194).
    Grow(i32, i32),
    /// The focused window to the monitor in a direction (l r u d), the focus along (B-194).
    ToMonitor(String),
    /// Escape while a background app's menu is open in the frame.
    TrayClose,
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
        "window.fullscreen" if s("mode") == Some("pseudo") => Cmd::Pseudo(2),
        "window.headers" => Cmd::Headers(2),
        "window.swap" => match s("direction") {
            Some(d @ ("l" | "r" | "u" | "d")) => Cmd::Swap(d.into()),
            _ => return None,
        },
        // A key bind's relative resize (Super ± minus/plus): the tile grows or shrinks.
        "window.resize" if arg("relative").and_then(toml::Value::as_bool) == Some(true) => {
            let n = |k: &str| arg(k).and_then(toml::Value::as_integer).unwrap_or(0) as i32;
            Cmd::Grow(n("x"), n("y"))
        }
        "window.move" => match s("monitor") {
            Some(d @ ("l" | "r" | "u" | "d")) => Cmd::ToMonitor(d.into()),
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
    let Ok((all, _)) = crate::binds::bind_lists(app) else { return Vec::new() };
    let layout = app.keymap.as_deref().and_then(crate::keymap::Layout::compile);
    registered(&all, &crate::binds::luneo_bin(), wm.version(), layout.as_ref())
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
    let Ok((all, _)) = crate::binds::bind_lists(app) else { return false };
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

/// Id of [`Cmd::TrayClose`], far above the list's.
const TRAY_ESC: u32 = 1 << 20;

/// Registers luneo's binds that run a luneo command or a program.
pub(super) fn sync_binds(app: &mut App) {
    let Some(wm) = app.core.wm.wm.clone() else { return };
    let (all, _) = match crate::binds::bind_lists(app) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("luneod: luneo-wm binds: {e}");
            return;
        }
    };
    let luneo = crate::binds::luneo_bin();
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
    if app.ui.tray.has_menu()
        && let Some((mods, sym, code)) = parse_keys("Escape")
    {
        wm.bind(TRAY_ESC, mods, sym, code);
        next.insert(TRAY_ESC, Cmd::TrayClose);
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
pub(super) fn run_bind(app: &mut App, id: u32, keyed: bool) {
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
            if let Err(e) = crate::spawn::spawn_launch(app, &crate::spawn::own_scope(&line), None) {
                eprintln!("luneod: bind {line:?}: {e}");
            }
        }
        Cmd::Close => {
            if st.focus.0 != 0 {
                wm.close_window(st.focus.0);
                let id = st.focus.0;
                crate::quit::asked(app, id);
            }
        }
        Cmd::Mouse => {}
        Cmd::TrayClose => crate::tray::close_menu(app),
        Cmd::Go(t) => wm.go(t),
        Cmd::Float(state) if wm.version() >= 2 => wm.set_floating(0, state),
        Cmd::Fullscreen(state) if wm.version() >= 2 => wm.set_fullscreen(0, state),
        Cmd::Maximize(state) if wm.version() >= 5 => wm.set_maximized(0, state),
        Cmd::Pseudo(state) if wm.version() >= 21 => wm.set_pseudo_fullscreen(0, state),
        Cmd::Headers(state) if wm.version() >= 22 => wm.show_headers(0, state),
        Cmd::Float(_) | Cmd::Fullscreen(_) | Cmd::Maximize(_) | Cmd::Pseudo(_) | Cmd::Headers(_) => {}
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
        Cmd::Grow(dx, dy) if wm.version() >= 27 => wm.grow_window(0, dx, dy),
        Cmd::Grow(..) => {}
        Cmd::ToMonitor(d) => {
            if st.focus.0 == 0 {
                return;
            }
            let from = st.windows.iter().find(|w| w.id == st.focus.0).and_then(|w| st.workspaces.iter().find(|x| x.id == w.workspace));
            if let Some(to) = from.and_then(|f| crate::wmc::neighbour_ws(app, &f.output, &d)) {
                wm.move_window_to(st.focus.0, to, 1);
            }
        }
        Cmd::MoveTo(slot) => {
            if st.focus.0 == 0 {
                return;
            }
            // The active monitor's workspace of that number (SPEC 2026-12-16).
            if let Some(to) = crate::wmc::slot_ws(st, slot) {
                wm.move_window_to(st.focus.0, to.id, 1);
            }
        }
    }
}

/// Whether one of luneo's key binds is on this combination (mods as bind bits; keysym compared
/// without case, or the bind's key code). Agents' keys come from a virtual keyboard, which
/// luneo-wm's key filter never sees (B-194): such a combination goes as test_key instead.
pub fn bound(app: &App, mods: u32, keysym: u32, code: u32) -> bool {
    let low = |k: u32| char::from_u32(xkbcommon::xkb::keysym_to_utf32(xkbcommon::xkb::Keysym::new(k))).map(|c| c.to_lowercase().next());
    app.core.wm.keys.values().any(|&(m, sym, kc)| {
        m == mods && ((sym != 0 && (sym == keysym || (low(sym).flatten().is_some() && low(sym) == low(keysym)))) || (kc != 0 && kc == code))
    })
}

/// Runs a combination the way a key press on the person's keyboard would (luneo-wm's test_key):
/// luneo's binds and luneo-wm's own keys.
pub fn test_key(app: &mut App, mods: u32, keysym: u32, code: u32) -> bool {
    let Some(wm) = app.core.wm.wm.clone() else { return false };
    wm.test_key(mods, keysym, code);
    app.flush_wayland();
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unmapped_dispatchers_are_named() {
        let t = |s: &str| s.parse::<toml::Table>().unwrap();
        assert_eq!(unmapped_dsp(&t("keys = 'SUPER + P'\ndsp = 'window.pseudo'")).as_deref(), Some("window.pseudo (SUPER + P)"));
        assert_eq!(unmapped_dsp(&t("keys = 'SUPER + Q'\ndsp = 'window.close'")), None, "mapped");
        assert_eq!(unmapped_dsp(&t("keys = 'SUPER + R'\nluneo = 'panel'")), None, "a command, not a dispatcher");
        assert_eq!(unmapped_dsp(&t("keys = 'SUPER + mouse:272'\ndsp = 'window.drag'\nmouse = true")), None, "pointer bind");
    }

    #[test]
    fn only_locked_binds_run_while_locked() {
        let binds = crate::binds::defaults().unwrap();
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
        let t: toml::Table = toml::from_str("mode = \"pseudo\"").unwrap();
        assert_eq!(dsp_cmd("window.fullscreen", Some(&toml::Value::Table(t))), Some(Cmd::Pseudo(2)));
        assert_eq!(dsp_cmd("window.headers", None), Some(Cmd::Headers(2)));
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
            bind("keys = \"SUPER + L\"\nexec = \"gimp\""),
            bind("keys = \"SUPER + code:49\"\nexec = \"x\""),
            bind("keys = \"SUPER + CTRL + ALT + O\"\nexec = \"y\""),
            bind("keys = \"SUPER + RETURN\"\nexec = \"kitty\""),
            bind("keys = \"SUPER + RETURN\"\nexec = \"foot\""),
            bind("keys = \"SUPER + mouse:272\"\nmouse = true\ndsp = \"window.drag\""),
        ];
        let keys: Vec<_> = registered(&all, "luneo", 5, None).iter().map(|b| b.get("exec").or(b.get("dsp")).and_then(toml::Value::as_str).unwrap().to_string()).collect();
        // Super+Left is luneo-wm's (Super+L and Super+` are free since B-199); the test bed's key
        // is not (outside the test bed); the second Super+Return is shadowed by the first.
        assert_eq!(keys, ["gimp", "x", "y", "kitty", "window.drag"]);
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
