//! System menu backends: power (logind), nightlight (a hyprsunset child), monitor scale and
//! mirroring (Hyprland `hl.monitor` at runtime).
//!
//! Scales picked in luneo live in `$XDG_STATE_HOME/luneo/display.json` and are applied again
//! whenever Hyprland re-reads its config or a monitor appears (the config's own rule would win
//! otherwise). Mirroring is runtime only.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::app::App;
use crate::hypr::{self, Monitor};
use crate::spawn;

/// Scales offered for a monitor.
pub const SCALES: [f64; 4] = [1.0, 1.25, 1.5, 2.0];

#[derive(Default)]
pub struct State {
    /// Running hyprsunset child: pid, temperature, start number.
    nightlight: Option<(u32, u32, u64)>,
    nightlight_seq: u64,
    /// Monitor rule before mirroring started (mode, position, scale), per mirroring output.
    mirror_from: BTreeMap<String, (String, String, f64)>,
    /// Last scale applied per monitor and when (a rounding Hyprland must not cause a loop).
    applied: BTreeMap<String, (f64, Instant)>,
}

#[derive(Serialize, Deserialize, Default)]
struct Saved {
    #[serde(default)]
    scale: BTreeMap<String, f64>,
}

fn state_path() -> PathBuf {
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    base.join("luneo/display.json")
}

fn load() -> Saved {
    std::fs::read_to_string(state_path()).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

fn save(s: &Saved) -> Result<(), String> {
    let path = state_path();
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(s).unwrap_or_default()).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, &path).map_err(|e| e.to_string())
}

/// Introspection: nightlight and luneo's monitor scales.
pub fn state(app: &App) -> serde_json::Value {
    serde_json::json!({
        "nightlight": app.core.system.nightlight.map(|(pid, k, _)| serde_json::json!({ "pid": pid, "kelvin": k })),
        "scales": load().scale,
        "mirror_from": app.core.system.mirror_from.keys().collect::<Vec<_>>(),
    })
}

pub fn start(app: &mut App) {
    nightlight_sync(app);
}

// ---------------------------------------------------------------------------------------------
// Nightlight

pub fn nightlight_available() -> bool {
    spawn::has("hyprsunset")
}

pub fn nightlight_on(app: &App) -> bool {
    app.core.system.nightlight.is_some()
}

/// Starts, restarts or stops hyprsunset to match the config.
pub fn nightlight_sync(app: &mut App) {
    let want = app.core.config.display.nightlight.then_some(app.core.config.display.nightlight_k.clamp(1000, 20000));
    let have = app.core.system.nightlight.map(|(_, k, _)| k);
    if want == have {
        return;
    }
    if let Some((pid, _, _)) = app.core.system.nightlight.take() {
        // SAFETY: plain syscall on our own child (reaped by its pidfd watch).
        unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) };
    }
    let Some(k) = want else { return };
    if !nightlight_available() {
        eprintln!("luneod: nightlight needs hyprsunset");
        return;
    }
    // No hyprsunset.conf: its profiles would switch the temperature at their times.
    let empty = std::env::var("XDG_RUNTIME_DIR").map_or_else(|_| "/nonexistent".into(), |d| format!("{d}/luneo-no-config"));
    let argv = ["hyprsunset".to_string(), "-t".into(), k.to_string()];
    app.core.system.nightlight_seq += 1;
    let seq = app.core.system.nightlight_seq;
    let on_exit: spawn::OnExit = Box::new(move |app: &mut App, code| {
        // Only the current child counts (a replaced one exits after its successor started).
        if app.core.system.nightlight.is_some_and(|(_, _, s)| s == seq) {
            app.core.system.nightlight = None;
            eprintln!("luneod: hyprsunset exited ({code:?})");
        }
    });
    match spawn::spawn_env(app, &argv, &[("XDG_CONFIG_HOME", &empty)], Some(on_exit)) {
        Ok(pid) => app.core.system.nightlight = Some((pid, k, seq)),
        Err(e) => eprintln!("luneod: nightlight: {e}"),
    }
}

// ---------------------------------------------------------------------------------------------
// Monitors

/// Rounds `scale` up to one Hyprland accepts for this mode (whole logical pixels in 1/120
/// steps: divisors of gcd(w·120, h·120)).
pub fn clean_scale(scale: f64, w: i64, h: i64) -> f64 {
    fn gcd(mut a: i64, mut b: i64) -> i64 {
        while b != 0 {
            (a, b) = (b, a % b);
        }
        a
    }
    let g = gcd(w * 120, h * 120);
    if g <= 0 {
        return scale;
    }
    let mut k = ((scale * 120.0).round() as i64).clamp(1, g);
    while g % k != 0 {
        k += 1;
    }
    k as f64 / 120.0
}

fn plain_name(name: &str) -> Result<(), String> {
    if !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c)) {
        Ok(())
    } else {
        Err(format!("unsupported monitor name {name:?}"))
    }
}

pub fn monitors(app: &App) -> Vec<Monitor> {
    app.core.hypr.as_ref().map(|h| h.model.monitors.clone()).unwrap_or_default()
}

pub fn monitor(app: &App, name: &str) -> Result<Monitor, String> {
    monitors(app).into_iter().find(|m| m.name == name).ok_or_else(|| format!("no monitor {name:?}"))
}

pub fn is_mirroring(m: &Monitor) -> bool {
    !m.mirror_of.is_empty() && m.mirror_of != "none"
}

/// Built-in panels (scale offered in the menu).
pub fn is_internal(name: &str) -> bool {
    ["eDP-", "LVDS-", "DSI-"].iter().any(|p| name.starts_with(p))
}

fn eval(app: &App, lua: &str) -> Result<(), String> {
    let h = app.core.hypr.as_ref().filter(|h| h.connected).ok_or("Hyprland is not connected")?;
    let r = h.request(&format!("eval {lua}"))?;
    if r.trim() == "ok" { Ok(()) } else { Err(format!("hyprland: {}", r.trim())) }
}

fn mode_of(m: &Monitor) -> String {
    format!("{}x{}@{:.3}", m.width, m.height, m.refresh)
}

fn set_rule(app: &App, name: &str, mode: &str, pos: &str, scale: f64, mirror: Option<&str>) -> Result<(), String> {
    plain_name(name)?;
    let mut lua = format!(
        "hl.monitor({{ output = {}, mode = {}, position = {}, scale = {scale}",
        hypr::lua_str(name),
        hypr::lua_str(mode),
        hypr::lua_str(pos)
    );
    if let Some(of) = mirror {
        plain_name(of)?;
        lua.push_str(&format!(", mirror = {}", hypr::lua_str(of)));
    }
    lua.push_str(" })");
    eval(app, &lua)
}

/// The scale luneo keeps for a monitor (None: the Hyprland config decides).
pub fn saved_scale(name: &str) -> Option<f64> {
    load().scale.get(name).copied()
}

/// Sets and remembers a monitor's scale. Returns the scale before and the one applied.
pub fn set_scale(app: &mut App, name: &str, scale: f64, dry: bool) -> Result<(f64, f64), String> {
    let m = monitor(app, name)?;
    if !(0.5..=4.0).contains(&scale) {
        return Err("scale must be between 0.5 and 4".into());
    }
    let new = clean_scale(scale, m.width, m.height);
    if dry {
        return Ok((m.scale, new));
    }
    set_rule(app, name, &mode_of(&m), &format!("{}x{}", m.x, m.y), new, None)?;
    app.core.system.applied.insert(name.to_string(), (new, Instant::now()));
    let mut s = load();
    s.scale.insert(name.to_string(), new);
    save(&s)?;
    Ok((m.scale, new))
}

/// Monitors re-read (config reload, hotplug): put luneo's scales back where the config's rule
/// replaced them.
pub fn monitors_changed(app: &mut App) {
    let saved = load().scale;
    if saved.is_empty() {
        return;
    }
    for m in monitors(app) {
        let Some(&want) = saved.get(&m.name) else { continue };
        if (m.scale - want).abs() < 0.005 || is_mirroring(&m) {
            continue;
        }
        // Applied moments ago and still different: Hyprland changed it, don't fight.
        if app.core.system.applied.get(&m.name).is_some_and(|(s, at)| (*s - want).abs() < 0.005 && at.elapsed() < Duration::from_secs(2)) {
            continue;
        }
        match set_rule(app, &m.name, &mode_of(&m), &format!("{}x{}", m.x, m.y), want, None) {
            Ok(()) => {
                app.core.system.applied.insert(m.name.clone(), (want, Instant::now()));
            }
            Err(e) => eprintln!("luneod: scale {}: {e}", m.name),
        }
    }
}

/// Starts (`of`: Some) or ends mirroring on `name`.
pub fn set_mirror(app: &mut App, name: &str, of: Option<&str>, dry: bool) -> Result<(), String> {
    let m = monitor(app, name)?;
    match of {
        Some(of) => {
            if of == name {
                return Err("a monitor can't mirror itself".into());
            }
            monitor(app, of)?;
            if dry {
                return Ok(());
            }
            set_rule(app, name, "preferred", "auto", m.scale, Some(of))?;
            if !is_mirroring(&m) {
                app.core.system.mirror_from.insert(name.to_string(), (mode_of(&m), format!("{}x{}", m.x, m.y), m.scale));
            }
        }
        None => {
            if dry {
                return Ok(());
            }
            let (mode, pos, scale) = app.core.system.mirror_from.remove(name).unwrap_or_else(|| {
                ("preferred".into(), "auto".into(), saved_scale(name).unwrap_or(m.scale))
            });
            set_rule(app, name, &mode, &pos, scale, None)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scales_are_rounded_to_clean_values() {
        assert_eq!(clean_scale(1.25, 1920, 1200), 1.25);
        assert_eq!(clean_scale(1.5, 1920, 1200), 1.5);
        assert_eq!(clean_scale(2.0, 1920, 1200), 2.0);
        assert_eq!(clean_scale(1.5, 3440, 1440), 1.6);
        assert_eq!(clean_scale(1.0, 3440, 1440), 1.0);
    }

    #[test]
    fn monitor_names_are_checked() {
        assert!(plain_name("eDP-1").is_ok());
        assert!(plain_name("x\" }) os.execute(\"").is_err());
    }
}
