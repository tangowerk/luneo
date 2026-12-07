//! Power profile on AC and on battery (B-052, replaces Omarchy's power-profile init): at start
//! and whenever the laptop goes on AC or on battery, luneod sets `[power] profile_ac` /
//! `profile_battery` through power-profiles-daemon. A profile the user picks in between stays
//! until the next change of power source. No battery (a desktop): nothing is touched.

use serde_json::{Value as Json, json};

use crate::app::App;

#[derive(Default)]
pub struct State {
    /// On AC at the last sync (None: not synced yet).
    on_ac: Option<bool>,
    /// What luneod last set, and any error.
    last: Option<String>,
    error: Option<String>,
}

/// The profile for a power source (None: leave it alone).
fn wanted(cfg: &crate::config::PowerCfg, on_ac: bool) -> Option<&str> {
    let p = if on_ac { cfg.profile_ac.as_str() } else { cfg.profile_battery.as_str() };
    (!p.trim().is_empty()).then_some(p.trim())
}

/// On battery right now (a laptop off AC; never on a desktop or in a guest).
pub fn on_battery(app: &App) -> bool {
    !crate::guest() && app.core.sysbus.as_ref().and_then(|sb| sb.state.battery.as_ref()).is_some_and(|b| !b.plugged)
}

/// Called at start and whenever the system bus state changed.
pub fn sync(app: &mut App) {
    if crate::guest() {
        return;
    }
    let Some(sb) = &app.core.sysbus else { return };
    let Some(bat) = &sb.state.battery else { return };
    let on_ac = bat.plugged;
    if app.core.power.on_ac == Some(on_ac) {
        return;
    }
    app.core.power.on_ac = Some(on_ac);
    // The idle chain has its own times per power source.
    let _ = app.handle().insert_idle(crate::idle::config_changed);
    let Some(want) = wanted(&app.core.config.power, on_ac).map(str::to_string) else { return };
    let r = match sb.power_profile() {
        None => Err("power-profiles-daemon is not running".to_string()),
        Some(cur) if cur == want => Ok(()),
        Some(_) => sb.set_power_profile(&want),
    };
    match r {
        Ok(()) => {
            eprintln!("luneod: power profile {want} ({})", if on_ac { "AC" } else { "battery" });
            app.core.power.last = Some(want);
            app.core.power.error = None;
        }
        Err(e) => {
            eprintln!("luneod: power profile {want}: {e}");
            app.core.power.error = Some(e);
        }
    }
}

/// The config changed: apply the profile for the current source again.
pub fn config_changed(app: &mut App) {
    app.core.power.on_ac = None;
    sync(app);
}

pub fn state(app: &App) -> Json {
    let p = &app.core.power;
    json!({
        "on_ac": p.on_ac,
        "active": app.core.sysbus.as_ref().and_then(|s| s.power_profile()),
        "set": p.last,
        "error": p.error,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_per_source() {
        let c = crate::config::PowerCfg::default();
        assert_eq!(wanted(&c, true), Some("balanced"));
        assert_eq!(wanted(&c, false), Some("power-saver"));
        let off = crate::config::PowerCfg { profile_ac: String::new(), profile_battery: " ".into() };
        assert_eq!(wanted(&off, true), None);
        assert_eq!(wanted(&off, false), None);
    }
}
