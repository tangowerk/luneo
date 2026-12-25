//! The lid on luneo-wm (W8, b-06): logind's `LidClosed` (org.freedesktop.login1.Manager, read by
//! sysbus).
//!
//! - Closed while another output is on and `[desktop] lid_docked = "display-off"` (the default):
//!   the internal panel goes off through luneo_wm_v1 v6 `disable_output` (runtime only; nothing
//!   is written to luneo.toml). Opened, or the last other output gone: back on.
//! - `lid_docked = "lock"`: locks once when the lid closes while docked.
//! - Closed with no other output: nothing here; logind decides (HandleLidSwitch, suspend by
//!   default), and the lock before sleep already works.
//! - Displays switched off for idle: logind counts only outputs that are on as "docked", so with the
//!   lid closed it would suspend at its next look, past any sleep inhibitor (LidSwitchIgnoreInhibited).
//!   While an external monitor is connected luneod holds `handle-lid-switch` for that time; unplugged,
//!   logind decides again.
//! - While the session is locked nothing is turned off (only what logind does); the state is
//!   checked again after unlocking. Turning the panel back on is allowed while locked.
//! - A lid change counts after it held for [`DEBOUNCE`]; output changes are looked at after
//!   [`SETTLE`] (a dock brings several outputs at once).
//!
//! Test switch (debug builds in a test guest only, like luneo-wm's): `LUNEO_TEST_LID_FILE=<path>`
//! reads the lid from that file instead of logind (the guest would otherwise see the host's real
//! lid): "closed" or "open", optionally followed by the output that plays the laptop panel
//! ("closed LUNEO-1"; the guest's outputs are no eDP). Release builds don't contain the name
//! (scripts/check-test-switches-release.sh).

use std::time::Duration;

use calloop::RegistrationToken;
use calloop::timer::{TimeoutAction, Timer};
use serde_json::{Value as Json, json};

use crate::app::App;

pub const DEBOUNCE: Duration = Duration::from_millis(500);
pub const SETTLE: Duration = Duration::from_millis(300);
/// The displays need a frame to be on again before logind may look.
const LIGHT_UP: Duration = Duration::from_secs(5);

#[derive(Default)]
pub struct State {
    /// The last raw value (logind or the test file), before the debounce.
    raw: Option<bool>,
    /// The lid as it counts (debounced).
    pub closed: bool,
    /// The lid closed since the last check (for `lid_docked = "lock"`: lock once).
    edge: bool,
    /// The internal output this luneod turned off (luneo-wm confirmed it: a v6 `output` event
    /// with enabled 0).
    pub off: Option<String>,
    /// disable_output sent for it, not confirmed yet.
    asked: Option<String>,
    confirm: Option<RegistrationToken>,
    debounce: Option<RegistrationToken>,
    settle: Option<RegistrationToken>,
    /// Where the lid comes from: "logind" or "test".
    source: &'static str,
    /// luneod switched the displays off (idle).
    screens_off: bool,
    /// luneo-wm is older than v6: said once.
    told_old: bool,
    /// Test switch: the output that plays the laptop panel.
    test_internal: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Act {
    Nothing,
    /// Turn this internal output off.
    Off(String),
    /// Turn it on again.
    On(String),
    /// The output we turned off is gone (unplugged): forget it.
    Forget,
    Lock,
}

/// What to do now. `outs`: connected outputs (name, on), test monitors left out; `off`: the one this luneod turned off;
/// `edge`: the lid just closed; `internal` names the laptop panel (the test guest's outputs are no eDP).
pub fn decide_with(
    closed: bool,
    edge: bool,
    locked: bool,
    policy: &str,
    outs: &[(String, bool)],
    off: Option<&str>,
    internal: impl Fn(&str) -> bool,
) -> Act {
    let external = outs.iter().any(|(n, on)| *on && !internal(n));
    if let Some(o) = off {
        if !outs.iter().any(|(n, _)| n == o) {
            return Act::Forget;
        }
        return if !closed || !external || policy != "display-off" { Act::On(o.to_string()) } else { Act::Nothing };
    }
    if !closed || !external {
        return Act::Nothing;
    }
    match policy {
        "display-off" if !locked => outs.iter().find(|(n, on)| *on && internal(n)).map_or(Act::Nothing, |(n, _)| Act::Off(n.clone())),
        "lock" if edge && !locked => Act::Lock,
        _ => Act::Nothing,
    }
}

/// Keep logind's lid handling off: the displays are only switched off and an external one is connected.
fn hold(screens_off: bool, outs: &[(String, bool)], internal: impl Fn(&str) -> bool) -> bool {
    screens_off && outs.iter().any(|(n, on)| *on && !internal(n))
}

/// The displays go off for idle (call before they do) or are on again.
pub fn screens(app: &mut App, off: bool) {
    app.core.lid.screens_off = off;
    if off {
        sync_hold(app);
    } else if crate::lock::lid_held(app) {
        let _ = app.handle().insert_source(Timer::from_duration(LIGHT_UP), |_, _, app: &mut App| {
            sync_hold(app);
            TimeoutAction::Drop
        });
    }
}

fn sync_hold(app: &mut App) {
    let outs: Vec<(String, bool)> = crate::wmout::outputs(app).into_iter().map(|o| (o.name, o.enabled)).collect();
    let want = hold(app.core.lid.screens_off, &outs, crate::system::is_internal);
    if want != crate::lock::lid_held(app) {
        crate::lock::hold_lid(app, want);
    }
}

/// A raw lid value from logind (ignored in a test guest: that is the host's lid).
pub fn logind(app: &mut App, closed: bool) {
    if crate::guest() {
        return;
    }
    app.core.lid.source = "logind";
    raw(app, closed);
}

fn raw(app: &mut App, closed: bool) {
    let l = &mut app.core.lid;
    if l.raw == Some(closed) {
        return;
    }
    let first = l.raw.is_none();
    l.raw = Some(closed);
    if first {
        // The state at start counts at once (no edge: an already closed lid doesn't lock).
        l.closed = closed;
        check_soon(app);
        return;
    }
    if let Some(t) = l.debounce.take() {
        app.handle().remove(t);
    }
    let t = app.handle().insert_source(Timer::from_duration(DEBOUNCE), |_, _, app: &mut App| {
        let l = &mut app.core.lid;
        l.debounce = None;
        let now = l.raw.unwrap_or(false);
        if now != l.closed {
            l.closed = now;
            l.edge = now;
            eprintln!("luneod: lid {}", if now { "closed" } else { "opened" });
            check(app);
        }
        TimeoutAction::Drop
    });
    app.core.lid.debounce = t.ok();
}

/// Outputs came, went or changed: check again once they settled.
pub fn outputs_changed(app: &mut App) {
    if app.core.lid.raw.is_some() {
        check_soon(app);
    }
}

/// luneo_wm_v1 v6 reported outputs: a requested off is confirmed at once.
pub fn wm_outputs(app: &mut App) {
    if app.core.lid.asked.is_some() {
        confirm_off(app);
        if app.core.lid.off.is_some() {
            crate::ipc::broadcast(app, "lid", state(app));
        }
    }
}

/// The session was unlocked: what was held back may apply now.
pub fn unlocked(app: &mut App) {
    if app.core.lid.raw.is_some() {
        check_soon(app);
    }
}

fn check_soon(app: &mut App) {
    if app.core.lid.settle.is_some() {
        return;
    }
    let t = app.handle().insert_source(Timer::from_duration(SETTLE), |_, _, app: &mut App| {
        app.core.lid.settle = None;
        check(app);
        TimeoutAction::Drop
    });
    app.core.lid.settle = t.ok();
}

fn check(app: &mut App) {
    let outs: Vec<(String, bool)> = crate::wmout::outputs(app).into_iter().map(|o| (o.name, o.enabled)).collect();
    confirm_off(app);
    if app.core.lid.screens_off {
        sync_hold(app);
    }
    let l = &app.core.lid;
    let policy = app.core.config.desktop.lid_docked.clone();
    let ti = l.test_internal.clone();
    let internal = |n: &str| ti.as_deref().map_or_else(|| crate::system::is_internal(n), |t| t == n);
    // Asked but not confirmed yet counts as off (no second request; opening turns it on).
    let off = l.off.as_deref().or(l.asked.as_deref());
    let act = decide_with(l.closed, l.edge, crate::lock::is_locked(app), &policy, &outs, off, internal);
    app.core.lid.edge = false;
    match act {
        Act::Nothing => {}
        Act::Forget => {
            app.core.lid.off = None;
            app.core.lid.asked = None;
        }
        Act::Off(name) => {
            if crate::wmc::disable_output(app, &name, true) {
                eprintln!("luneod: lid closed while docked: asked luneo-wm to turn {name} off");
                app.core.lid.asked = Some(name);
                wait_confirm(app);
            } else if !std::mem::replace(&mut app.core.lid.told_old, true) {
                eprintln!("luneod: lid closed while docked: luneo-wm has no disable_output (luneo_wm_v1 < 6), {name} stays on");
            }
        }
        Act::On(name) => {
            crate::wmc::disable_output(app, &name, false);
            eprintln!("luneod: lid: {name} on again");
            app.core.lid.off = None;
            app.core.lid.asked = None;
        }
        Act::Lock => {
            if let Err(e) = crate::lock::lock(app) {
                eprintln!("luneod: lid: {e}");
            }
        }
    }
    crate::ipc::broadcast(app, "lid", state(app));
}

/// How long luneo-wm has to report a turned-off output (v6 `output`, enabled 0).
const CONFIRM: Duration = Duration::from_secs(2);

/// The output asked off is reported off by luneo-wm: it counts as off now.
fn confirm_off(app: &mut App) {
    let l = &mut app.core.lid;
    let Some(name) = l.asked.clone() else { return };
    if app.core.wm.outputs.iter().any(|o| o.name == name && !o.enabled) {
        eprintln!("luneod: lid: {name} is off");
        l.off = Some(name);
        l.asked = None;
        if let Some(t) = l.confirm.take() {
            app.handle().remove(t);
        }
    }
}

/// No confirmation within [`CONFIRM`]: warn. The request stays `asked` (not `off`): opening the lid
/// still sends the "on" (harmless if luneo-wm never turned it off), and no second request is sent
/// while the lid stays closed.
fn wait_confirm(app: &mut App) {
    if let Some(t) = app.core.lid.confirm.take() {
        app.handle().remove(t);
    }
    let t = app.handle().insert_source(Timer::from_duration(CONFIRM), |_, _, app: &mut App| {
        app.core.lid.confirm = None;
        confirm_off(app);
        if let Some(name) = app.core.lid.asked.clone() {
            eprintln!("luneod: lid: luneo-wm didn't report {name} off within {} s; it may still be on", CONFIRM.as_secs());
        }
        crate::ipc::broadcast(app, "lid", state(app));
        TimeoutAction::Drop
    });
    app.core.lid.confirm = t.ok();
}

pub fn state(app: &App) -> Json {
    let l = &app.core.lid;
    json!({ "known": l.raw.is_some(), "closed": l.closed, "raw": l.raw, "off": l.off, "asked": l.asked, "source": l.source, "held": crate::lock::lid_held(app) })
}

// ---------------------------------------------------------------------------------------------
// Test switch

/// Starts the test lid when this is a debug build in a test guest with LUNEO_TEST_LID_FILE set.
#[cfg(debug_assertions)]
pub fn start_test(app: &mut App) {
    let Some(path) = std::env::var_os("LUNEO_TEST_LID_FILE").filter(|_| crate::guest()) else { return };
    eprintln!("luneod: test guest: the lid comes from {} (LUNEO_TEST_LID_FILE), not logind", path.to_string_lossy());
    app.core.lid.source = "test";
    let _ = app.handle().insert_source(Timer::immediate(), move |_, _, app: &mut App| {
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        let mut words = text.split_whitespace();
        let closed = words.next() == Some("closed");
        app.core.lid.test_internal = words.next().map(str::to_string);
        raw(app, closed);
        TimeoutAction::ToDuration(Duration::from_millis(100))
    });
}

#[cfg(not(debug_assertions))]
pub fn start_test(_: &mut App) {}

#[cfg(test)]
mod tests {
    use super::*;

    fn outs(v: &[(&str, bool)]) -> Vec<(String, bool)> {
        v.iter().map(|(n, on)| (n.to_string(), *on)).collect()
    }

    /// [`decide_with`] for a real laptop (its panel is the internal output).
    fn decide(closed: bool, edge: bool, locked: bool, policy: &str, outs: &[(String, bool)], off: Option<&str>) -> Act {
        decide_with(closed, edge, locked, policy, outs, off, crate::system::is_internal)
    }

    #[test]
    fn docked_lid_turns_the_panel_off_and_on() {
        let both = outs(&[("eDP-1", true), ("DP-2", true)]);
        assert_eq!(decide(true, true, false, "display-off", &both, None), Act::Off("eDP-1".into()));
        // Off now (v6 reports it turned off): nothing more while closed and docked.
        let off = outs(&[("eDP-1", false), ("DP-2", true)]);
        assert_eq!(decide(true, false, false, "display-off", &off, Some("eDP-1")), Act::Nothing);
        assert_eq!(decide(false, false, false, "display-off", &off, Some("eDP-1")), Act::On("eDP-1".into()));
        // The external monitor unplugged with the lid closed: the panel comes back.
        assert_eq!(decide(true, false, false, "display-off", &outs(&[("eDP-1", false)]), Some("eDP-1")), Act::On("eDP-1".into()));
        // Opened while locked: on again all the same.
        assert_eq!(decide(false, false, true, "display-off", &off, Some("eDP-1")), Act::On("eDP-1".into()));
        // The panel's connector gone.
        assert_eq!(decide(false, false, false, "display-off", &outs(&[("DP-2", true)]), Some("eDP-1")), Act::Forget);
    }


    #[test]
    fn alone_locked_or_other_policies() {
        // Alone: logind decides.
        assert_eq!(decide(true, true, false, "display-off", &outs(&[("eDP-1", true)]), None), Act::Nothing);
        // An external output that is itself off doesn't count.
        assert_eq!(decide(true, true, false, "display-off", &outs(&[("eDP-1", true), ("DP-2", false)]), None), Act::Nothing);
        // Locked: nothing is turned off (checked again after unlocking).
        let both = outs(&[("eDP-1", true), ("DP-2", true)]);
        assert_eq!(decide(true, true, true, "display-off", &both, None), Act::Nothing);
        assert_eq!(decide(true, false, false, "display-off", &both, None), Act::Off("eDP-1".into()));
        assert_eq!(decide(true, true, false, "lock", &both, None), Act::Lock);
        assert_eq!(decide(true, false, false, "lock", &both, None), Act::Nothing, "only when it closes");
        assert_eq!(decide(true, true, true, "lock", &both, None), Act::Nothing);
        assert_eq!(decide(true, true, false, "nothing", &both, None), Act::Nothing);
        // Opened: nothing to undo.
        assert_eq!(decide(false, false, false, "display-off", &both, None), Act::Nothing);
    }


    #[test]
    fn displays_off_for_idle_are_not_undocked() {
        let h = |off, v: &[(&str, bool)]| hold(off, &outs(v), crate::system::is_internal);
        assert!(h(true, &[("eDP-1", false), ("DP-2", true)]));
        assert!(h(true, &[("eDP-1", true), ("DP-2", true)]));
        assert!(!h(false, &[("eDP-1", false), ("DP-2", true)]), "displays on: logind sees them itself");
        assert!(!h(true, &[("eDP-1", true)]), "unplugged: logind decides");
        assert!(!h(true, &[("eDP-1", true), ("DP-2", false)]), "turned off for good doesn't count");
    }

    #[test]
    fn logind_property_changes() {
        // PropertiesChanged of login1.Manager carries LidClosed among others, or invalidates it.
        let mut changed = dbus::arg::PropMap::new();
        changed.insert("LidClosed".into(), dbus::arg::Variant(Box::new(true)));
        assert_eq!(crate::sysbus::lid_from_changed(&changed), Some(true));
        changed.clear();
        changed.insert("Docked".into(), dbus::arg::Variant(Box::new(true)));
        assert_eq!(crate::sysbus::lid_from_changed(&changed), None);
    }
}
