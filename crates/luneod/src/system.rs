//! System menu backends: power (logind), nightlight (Hyprland's CTM control, else a hyprsunset
//! child), monitor scale and
//! mirroring.
//!
//! Scale and mirroring change the monitor's rule in luneo.toml (crate::monitors, M12c). Scales
//! kept in `$XDG_STATE_HOME/luneo/display.json` before M12c move into luneo.toml once.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::app::App;
use crate::wintypes::Monitor;
use crate::spawn;

/// Scales offered for a monitor.
pub const SCALES: [f64; 4] = [1.0, 1.25, 1.5, 2.0];

#[derive(Default)]
pub struct State {
    /// Running hyprsunset child: pid, temperature, start number.
    nightlight: Option<(u32, u32, u64)>,
    nightlight_seq: u64,
    /// Bound CTM control while the nightlight runs through it (B-083).
    pub(crate) ctm: Option<crate::ctm::Manager>,
    ctm_kelvin: Option<u32>,
    /// Another client holds the CTM: use hyprsunset.
    ctm_blocked: bool,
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
        "nightlight": app.core.system.ctm_kelvin.map(|k| serde_json::json!({ "backend": "ctm", "kelvin": k }))
            .or_else(|| app.core.system.nightlight.map(|(pid, k, _)| serde_json::json!({ "backend": "hyprsunset", "pid": pid, "kelvin": k }))),
        "ctm": { "offered": crate::ctm::available(app), "blocked": app.core.system.ctm_blocked },
        "scales_to_move": load().scale,
    })
}

pub fn start(app: &mut App) {
    nightlight_sync(app);
}

// ---------------------------------------------------------------------------------------------
// Nightlight

pub fn nightlight_available(app: &App) -> bool {
    crate::ctm::available(app) || spawn::has("hyprsunset")
}

pub fn nightlight_on(app: &App) -> bool {
    app.core.system.ctm_kelvin.is_some() || app.core.system.nightlight.is_some()
}

/// Another client holds the CTM: switch to hyprsunset.
pub fn ctm_blocked(app: &mut App) {
    app.core.system.ctm_blocked = true;
    app.core.system.ctm_kelvin = None;
    nightlight_sync(app);
}

/// A monitor came or went: new outputs get the matrix too.
pub fn outputs_changed(app: &mut App) {
    if let Some(k) = app.core.system.ctm_kelvin
        && let Err(e) = crate::ctm::apply(app, k)
    {
        eprintln!("luneod: nightlight: {e}");
    }
}

/// Starts, restarts or stops hyprsunset to match the config.
pub fn nightlight_sync(app: &mut App) {
    let want = app.core.config.display.nightlight.then_some(app.core.config.display.nightlight_k.clamp(1000, 20000));
    let have = app.core.system.ctm_kelvin.or(app.core.system.nightlight.map(|(_, k, _)| k));
    if want == have {
        return;
    }
    // Through the CTM control: one matrix per output, no process.
    if let Some(k) = want
        && !app.core.system.ctm_blocked
        && crate::ctm::available(app)
    {
        match crate::ctm::apply(app, k) {
            Ok(()) => {
                app.core.system.ctm_kelvin = Some(k);
                stop_hyprsunset(app);
                return;
            }
            Err(e) => eprintln!("luneod: nightlight: CTM control: {e}"),
        }
    }
    if app.core.system.ctm_kelvin.take().is_some() || app.core.system.ctm.is_some() {
        crate::ctm::release(app);
    }
    stop_hyprsunset(app);
    hyprsunset(app, want);
}

fn stop_hyprsunset(app: &mut App) {
    if let Some((pid, _, _)) = app.core.system.nightlight.take() {
        // SAFETY: plain syscall on our own child (reaped by its pidfd watch).
        unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) };
    }
}

fn hyprsunset(app: &mut App, want: Option<u32>) {
    let Some(k) = want else { return };
    if !spawn::has("hyprsunset") {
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

pub fn monitors(app: &App) -> Vec<Monitor> {
    if crate::wmc::on(app) {
        return wm_monitors(app);
    }
    app.core.hypr.as_ref().map(|h| h.model.monitors.clone()).unwrap_or_default()
}

/// luneo-wm's outputs that are on, in Hyprland's shape (the palette's scale menu, set_scale).
fn wm_monitors(app: &App) -> Vec<Monitor> {
    let active = crate::wmc::active_output(app);
    crate::wmout::outputs(app)
        .into_iter()
        .filter(|o| o.enabled)
        .enumerate()
        .map(|(i, o)| Monitor {
            id: i as i64,
            focused: active.as_deref() == Some(o.name.as_str()),
            description: o.desc,
            x: o.x,
            y: o.y,
            width: o.w,
            height: o.h,
            scale: o.scale,
            refresh: o.hz,
            mirror_of: String::new(),
            active_workspace: crate::wintypes::WsRef { id: 0, name: String::new() },
            special_workspace: Default::default(),
            name: o.name,
        })
        .collect()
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
    // One source since M12c: the monitor's rule in luneo.toml (journalled there, asks "Keep?").
    let mon = crate::monitors::list(app).into_iter().find(|x| x.name.as_deref() == Some(name)).ok_or_else(|| format!("no monitor {name:?}"))?;
    crate::monitors::update(app, &mon, "scale", Some(serde_json::json!(new)))?;
    Ok((m.scale, new))
}

/// Monitors re-read: scales kept by luneo before M12c (state file) move once into the monitor
/// rules in luneo.toml; the state file then holds none.
pub fn monitors_changed(app: &mut App) {
    let mut saved = load();
    if saved.scale.is_empty() {
        return;
    }
    let mons = crate::monitors::list(app);
    let mut moves = Vec::new();
    for (name, scale) in std::mem::take(&mut saved.scale) {
        match mons.iter().find(|m| m.name.as_deref() == Some(name.as_str())) {
            Some(m) if m.ruled("scale").is_none() => moves.push((m.clone(), scale)),
            Some(_) => {}
            // Not connected now: keep it for later.
            None => {
                saved.scale.insert(name, scale);
            }
        }
    }
    for (m, scale) in moves {
        if let Err(e) = crate::monitors::adopt(app, &m, "scale", serde_json::json!(scale)) {
            eprintln!("luneod: scale {}: {e}", m.key);
        }
    }
    if let Err(e) = save(&saved) {
        eprintln!("luneod: {e}");
    }
}

/// Starts (`of`: Some) or ends mirroring on `name`.
pub fn set_mirror(app: &mut App, name: &str, of: Option<&str>, dry: bool) -> Result<(), String> {
    if crate::wmc::on(app) {
        return Err("mirroring isn't available on luneo-wm yet".into());
    }
    monitor(app, name)?;
    if let Some(of) = of {
        if of == name {
            return Err("a monitor can't mirror itself".into());
        }
        monitor(app, of)?;
    }
    if dry {
        return Ok(());
    }
    // The rule keeps mode, position and scale; mirror is one more field (M12c).
    let mon = crate::monitors::list(app).into_iter().find(|x| x.name.as_deref() == Some(name)).ok_or_else(|| format!("no monitor {name:?}"))?;
    crate::monitors::update(app, &mon, "mirror", of.map(|o| serde_json::json!(o)))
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
}
