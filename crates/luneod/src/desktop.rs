//! Desktop behaviour from KC's old Hyprland Lua (M12f, SPEC 2026-12-05), configured in
//! `[desktop]` (Setup → Desktop): the lid, zoom, universal copy/paste, re-centring popped windows
//! and the Quake console's size. Workspaces per monitor live in `wsmap`.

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
    /// Last Quake console gaps sent: (side, bottom); None after a reload.
    quake: Option<(i64, i64)>,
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
// Quake console

const CONSOLE: &str = "special:qconsole";

#[derive(Deserialize)]
struct MonFull {
    name: String,
    width: i64,
    height: i64,
    scale: f64,
    #[serde(default)]
    transform: i64,
    #[serde(default)]
    reserved: Vec<i64>,
    #[serde(rename = "specialWorkspace", default)]
    special: Option<SpecialRef>,
    #[serde(default)]
    focused: bool,
}

#[derive(Deserialize)]
struct SpecialRef {
    #[serde(default)]
    name: String,
}

#[derive(Deserialize)]
struct ClientWs {
    #[serde(default)]
    floating: bool,
    workspace: crate::hypr::WsRef,
}

/// Gaps that size the console on `m`: (side, bottom).
pub fn quake_gaps(w: f64, h: f64, share: f64, aspect: f64, alone: bool) -> (i64, i64) {
    let tall = (h * share.clamp(0.1, 1.0)).floor();
    let wide = if alone && aspect > 0.0 { w.min(tall * aspect) } else { w };
    (((w - wide) / 2.0).floor() as i64, (h - tall).floor() as i64)
}

/// Re-sizes the console for the monitor it is on (or the focused one while hidden). `force`
/// after a reload, when Hyprland dropped the runtime rule.
pub fn quake_refit(app: &mut App, force: bool) {
    if force {
        app.core.desktop.quake = None;
    }
    let Some(h) = &app.core.hypr else { return };
    let Ok(mons) = h.query::<Vec<MonFull>>("monitors") else { return };
    let m = mons
        .iter()
        .find(|m| m.special.as_ref().is_some_and(|s| s.name == CONSOLE))
        .or_else(|| mons.iter().find(|m| m.focused));
    let Some(m) = m else { return };
    if m.scale <= 0.0 {
        return;
    }
    let (mut w, mut hgt) = (m.width as f64, m.height as f64);
    if m.transform % 2 == 1 {
        std::mem::swap(&mut w, &mut hgt);
    }
    let r = |i: usize| m.reserved.get(i).copied().unwrap_or(0) as f64;
    let w = w / m.scale - r(0) - r(2);
    let hgt = hgt / m.scale - r(1) - r(3);
    let tiled = h
        .query::<Vec<ClientWs>>("clients")
        .map(|c| c.iter().filter(|c| c.workspace.name == CONSOLE && !c.floating).count())
        .unwrap_or(0);
    let d = &app.core.config.desktop;
    let gaps = quake_gaps(w, hgt, d.quake_height, d.quake_aspect, tiled <= 1);
    if app.core.desktop.quake == Some(gaps) {
        return;
    }
    let lua = format!(
        "hl.workspace_rule({{ workspace = \"{CONSOLE}\", gaps_in = 0, gaps_out = {{ top = 0, right = {s}, bottom = {b}, left = {s} }}, no_border = true }})\nhl.exec_scheduled_prop_refresh_immediately()",
        s = gaps.0,
        b = gaps.1
    );
    match h.request(&format!("eval {lua}")) {
        Ok(r) if r.trim() == "ok" => app.core.desktop.quake = Some(gaps),
        Ok(r) | Err(r) => eprintln!("luneod: quake console: {} ({})", r.trim(), m.name),
    }
}

/// After a Hyprland reload (runtime rules and monitor state are gone).
pub fn reloaded(app: &mut App) {
    quake_refit(app, true);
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
    fn quake_sizes() {
        // 3440×1440 logical, half height, one window: centred 2:1 box 1440×720.
        assert_eq!(quake_gaps(3440.0, 1440.0, 0.5, 2.0, true), (1000, 720));
        // Two windows: full width.
        assert_eq!(quake_gaps(3440.0, 1440.0, 0.5, 2.0, false), (0, 720));
        // Laptop: a 800×400 box.
        assert_eq!(quake_gaps(1280.0, 800.0, 0.5, 2.0, true), (240, 400));
        // Tall console on a narrow screen: the box can't be wider than the screen.
        assert_eq!(quake_gaps(1280.0, 800.0, 0.9, 2.0, true), (0, 80));
    }
}
