//! Desktop behaviour from KC's old Hyprland Lua (M12f, SPEC 2026-12-05), configured in
//! `[desktop]` (Setup → Desktop): the lid, zoom, universal copy/paste and re-centring popped
//! windows. Workspaces per monitor live in `wsmap`.

use std::time::Duration;

use calloop::timer::{TimeoutAction, Timer};
use serde::Deserialize;
use toml::{Table, Value};

use crate::app::App;
use crate::hypr::lua_str;

/// Laptop panels by connector name.
pub fn internal(name: &str) -> bool {
    name.starts_with("eDP") || name.starts_with("LVDS") || name.starts_with("DSI")
}

#[derive(Default)]
pub struct State {
    /// The internal display this luneod turned off for a closed lid.
    pub lid_off: Option<String>,
}

// ---------------------------------------------------------------------------------------------
// Lid

/// `closed`: the lid switch turned on. Returns what was done.
pub fn lid(app: &mut App, closed: bool) -> Result<String, String> {
    let h = app.core.hypr.as_ref().ok_or("no Hyprland connection")?;
    if !closed {
        let Some(name) = app.core.desktop.lid_off.take() else { return Ok("lid opened".into()) };
        // Back to the configured rule for that monitor (or Hyprland's preferred mode).
        let rule = monitor_rule(app, &name);
        let h = app.core.hypr.as_ref().ok_or("no Hyprland connection")?;
        h.request(&format!("eval hl.monitor({})", crate::hyprconf::lua_inline(&rule)))?;
        return Ok(format!("lid opened: {name} on"));
    }
    let mons = &h.model.monitors;
    let inside = mons.iter().find(|m| internal(&m.name)).map(|m| m.name.clone());
    let external = mons.iter().any(|m| !internal(&m.name) && !crate::capture::testmon::is_test(&m.name));
    let d = app.core.config.desktop.clone();
    let what = if external { d.lid_docked.as_str() } else { d.lid_alone.as_str() };
    match (what, inside) {
        ("display-off", Some(name)) if external => {
            h.request(&format!("eval hl.monitor({{ output = {}, disabled = true }})", lua_str(&name)))?;
            app.core.desktop.lid_off = Some(name.clone());
            Ok(format!("lid closed: {name} off"))
        }
        ("lock", _) => crate::lock::lock(app).map(|_| "lid closed: locked".into()),
        ("suspend", _) => crate::lock::power(app, "Suspend").map(|_| "lid closed: suspend".into()),
        _ => Ok("lid closed: nothing to do".into()),
    }
}

/// The monitor rule for `name` from the merged `[hypr]` (connector or `desc:` match).
fn monitor_rule(app: &App, name: &str) -> Table {
    let desc = app
        .core
        .hypr
        .as_ref()
        .and_then(|h| h.query::<Vec<crate::hypr::Monitor>>("monitors all").ok())
        .and_then(|ms| ms.into_iter().find(|m| m.name == name).map(|m| m.description))
        .unwrap_or_default();
    let cfg = crate::hyprconf::merged(&app.core.config.hypr).unwrap_or_default();
    let mut rule = crate::hyprconf::list(cfg.get("monitor").unwrap_or(&Value::Array(Vec::new())))
        .into_iter()
        .find(|r| r.get("output").and_then(Value::as_str).is_some_and(|o| crate::monitors::rule_matches(o, name, &desc)))
        .unwrap_or_else(|| {
            let mut t = Table::new();
            t.insert("mode".into(), Value::String("preferred".into()));
            t.insert("position".into(), Value::String("auto".into()));
            t.insert("scale".into(), Value::String("auto".into()));
            t
        });
    rule.insert("output".into(), Value::String(name.to_string()));
    rule.remove("disabled");
    rule
}

// ---------------------------------------------------------------------------------------------
// Zoom

#[derive(Deserialize)]
struct FloatOpt {
    #[serde(default)]
    float: f64,
}

pub fn zoom(app: &mut App, step: &str) -> Result<String, String> {
    let h = app.core.hypr.as_ref().ok_or("no Hyprland connection")?;
    let cur = h.query::<FloatOpt>("getoption cursor:zoom_factor").map(|o| o.float).unwrap_or(1.0).max(1.0);
    let s = app.core.config.desktop.zoom_step.clamp(0.1, 10.0);
    let v = match step {
        "in" => cur + s,
        "out" => (cur - s).max(1.0),
        "reset" => 1.0,
        _ => return Err(format!("step must be in, out or reset, not {step:?}")),
    };
    let v = (v.min(20.0) * 100.0).round() / 100.0;
    let r = h.request(&format!("eval hl.config({{ cursor = {{ zoom_factor = {v} }} }})"))?;
    if r.trim() != "ok" {
        return Err(r.trim().to_string());
    }
    Ok(format!("zoom {cur} → {v}"))
}

// ---------------------------------------------------------------------------------------------
// Universal copy / paste

#[derive(Deserialize, Default)]
struct ActiveTags {
    #[serde(default)]
    tags: Vec<String>,
}

/// Super+C/V/X/A: Ctrl+C/V/X/A to the focused surface, Ctrl+Shift+C/V in terminals (tag
/// `terminal`). Sent as key states without a window target, so layer surfaces get them too; the
/// release comes 50 ms later (send_shortcut sometimes leaves a key stuck).
pub fn universal(app: &mut App, what: &str) -> Result<String, String> {
    let h = app.core.hypr.as_ref().ok_or("no Hyprland connection")?;
    let terminal = h
        .query::<ActiveTags>("activewindow")
        .unwrap_or_default()
        .tags
        .iter()
        .any(|t| t.trim_end_matches('*') == "terminal");
    let (key, term_shift) = match what {
        "copy" => ("C", true),
        "paste" => ("V", true),
        "cut" => ("X", false),
        "all" => ("A", false),
        _ => return Err(format!("what must be copy, paste, cut or all, not {what:?}")),
    };
    let mods = if terminal && term_shift { "CTRL SHIFT" } else { "CTRL" };
    let state = |s: &str| format!("hl.dsp.send_key_state({{ mods = {}, key = {}, state = {} }})", lua_str(mods), lua_str(key), lua_str(s));
    h.dispatch(&state("down"))?;
    let up = state("up");
    let _ = app.handle().insert_source(Timer::from_duration(Duration::from_millis(50)), move |_, _, app: &mut App| {
        if let Some(h) = &app.core.hypr
            && let Err(e) = h.dispatch(&up)
        {
            eprintln!("luneod: universal {e}");
        }
        TimeoutAction::Drop
    });
    Ok(format!("{what}: {} {key}", mods.replace(' ', "+")))
}

// ---------------------------------------------------------------------------------------------
// Popped windows

#[derive(Deserialize)]
struct Win {
    address: String,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    floating: bool,
    #[serde(default)]
    monitor: i64,
}

/// `movewindowv2>>addr,wsid,wsname`: a popped window that lands on another monitor is centred
/// there (Hyprland keeps its offset, which can put it off a smaller screen).
pub fn window_moved(app: &mut App, data: &str) {
    if !app.core.config.desktop.pop_center {
        return;
    }
    let mut parts = data.splitn(3, ',');
    let (Some(a), Some(_), Some(ws)) = (parts.next(), parts.next(), parts.next()) else { return };
    let Some(h) = &app.core.hypr else { return };
    let addr = if a.starts_with("0x") { a.to_string() } else { format!("0x{a}") };
    let Some(target) = h.model.workspaces.iter().find(|w| w.name == ws).map(|w| w.monitor.clone()) else { return };
    let Some(target_id) = h.model.monitors.iter().find(|m| m.name == target).map(|m| m.id) else { return };
    let Ok(clients) = h.query::<Vec<Win>>("clients") else { return };
    let Some(w) = clients.into_iter().find(|w| w.address == addr) else { return };
    if !w.floating || !w.tags.iter().any(|t| t.trim_end_matches('*') == "pop") || w.monitor == target_id {
        return;
    }
    let lua = format!("hl.dsp.window.center({{ window = \"address:{addr}\" }})");
    let _ = app.handle().insert_source(Timer::from_duration(Duration::from_millis(30)), move |_, _, app: &mut App| {
        if let Some(h) = &app.core.hypr {
            let _ = h.dispatch(&lua);
        }
        TimeoutAction::Drop
    });
}

// ---------------------------------------------------------------------------------------------
// Monitor recovery (B-046)

#[derive(Debug, PartialEq)]
enum Recover {
    Nothing,
    /// luneo turned the internal panel off for a closed lid and the last external screen left:
    /// turn it back on, then do what a closed lid without a monitor does.
    LidAlone(String),
    /// No screen is on at all: turn this (disabled) internal panel on.
    Enable(String),
}

/// `on`: connected, enabled monitors (not test monitors); `disabled`: connected but disabled ones.
fn recover(lid_off: Option<&str>, on: &[&str], disabled: &[&str]) -> Recover {
    let external = on.iter().any(|m| !internal(m));
    if let Some(name) = lid_off
        && !external
    {
        return Recover::LidAlone(name.to_string());
    }
    if on.is_empty()
        && let Some(i) = disabled.iter().find(|m| internal(m))
    {
        return Recover::Enable(i.to_string());
    }
    Recover::Nothing
}

#[derive(Deserialize)]
struct MonAll {
    name: String,
    #[serde(default)]
    disabled: bool,
}

/// Monitors came or went: never leave the user without a screen (Omarchy's
/// recover-internal-monitor did this).
pub fn layout_changed(app: &mut App) {
    let Some(h) = &app.core.hypr else { return };
    let all = h.query::<Vec<MonAll>>("monitors all").unwrap_or_default();
    let on: Vec<&str> = all.iter().filter(|m| !m.disabled && !crate::capture::testmon::is_test(&m.name)).map(|m| m.name.as_str()).collect();
    let off: Vec<&str> = all.iter().filter(|m| m.disabled).map(|m| m.name.as_str()).collect();
    match recover(app.core.desktop.lid_off.as_deref(), &on, &off) {
        Recover::Nothing => {}
        Recover::LidAlone(name) => {
            app.core.desktop.lid_off = None;
            eprintln!("luneod: last external monitor gone with the lid closed: {name} on");
            enable(app, &name);
            let what = app.core.config.desktop.lid_alone.clone();
            let r = match what.as_str() {
                "lock" => crate::lock::lock(app).map(|_| ()),
                "suspend" => crate::lock::power(app, "Suspend").map(|_| ()),
                _ => Ok(()),
            };
            if let Err(e) = r {
                eprintln!("luneod: lid: {e}");
            }
        }
        Recover::Enable(name) => {
            eprintln!("luneod: no screen on: enabling {name}");
            enable(app, &name);
        }
    }
}

fn enable(app: &mut App, name: &str) {
    let rule = monitor_rule(app, name);
    if let Some(h) = &app.core.hypr
        && let Err(e) = h.request(&format!("eval hl.monitor({})", crate::hyprconf::lua_inline(&rule)))
    {
        eprintln!("luneod: enable {name}: {e}");
    }
}

/// After a Hyprland reload (runtime monitor state is gone).
pub fn reloaded(app: &mut App) {
    if let Some(name) = app.core.desktop.lid_off.clone()
        && let Some(h) = &app.core.hypr
        && let Err(e) = h.request(&format!("eval hl.monitor({{ output = {}, disabled = true }})", lua_str(&name)))
    {
        eprintln!("luneod: lid: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovery() {
        // Docked with the lid closed: nothing to do.
        assert_eq!(recover(Some("eDP-1"), &["DP-2"], &["eDP-1"]), Recover::Nothing);
        // The external left: the panel comes back.
        assert_eq!(recover(Some("eDP-1"), &[], &["eDP-1"]), Recover::LidAlone("eDP-1".into()));
        // Disabled by a rule and nothing else on: enable it anyway.
        assert_eq!(recover(None, &[], &["eDP-1"]), Recover::Enable("eDP-1".into()));
        // An external disabled on purpose while the panel is on: leave it.
        assert_eq!(recover(None, &["eDP-1"], &["DP-2"]), Recover::Nothing);
        // Only an external is disabled and nothing is on: no internal to rescue.
        assert_eq!(recover(None, &[], &["DP-2"]), Recover::Nothing);
    }
}
