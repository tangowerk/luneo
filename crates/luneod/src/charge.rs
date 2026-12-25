//! Battery charge limit (B-025): where charging stops and starts again, from the kernel's
//! `charge_control_{start,end}_threshold` (ThinkPads and others). Reading is free; setting runs
//! the root helper `battery-threshold` through pkexec, which asks for the password in luneo's
//! polkit dialog. ThinkPads keep the values in the embedded controller across reboots.

use serde::Serialize;
use serde_json::{Value as Json, json};

use crate::app::App;
use crate::items::{self, Urgency};

const SYS: &str = "/sys/class/power_supply";
const ITEM: &str = "luneo:charge";

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Limits {
    /// BAT0 …
    pub battery: String,
    /// Charging starts again below this (None: the battery has no start threshold).
    pub start: Option<u8>,
    /// Charging stops here.
    pub stop: u8,
}

#[derive(Default)]
pub struct State {
    /// A change is being applied (the password dialog may be open).
    pub busy: bool,
}

fn read_u8(p: &std::path::Path) -> Option<u8> {
    std::fs::read_to_string(p).ok()?.trim().parse().ok()
}

/// The first battery with charge thresholds.
pub fn read() -> Option<Limits> {
    let mut bats: Vec<_> = std::fs::read_dir(SYS).ok()?.flatten().map(|e| e.path()).filter(|p| p.join("charge_control_end_threshold").is_file()).collect();
    bats.sort();
    let p = bats.first()?;
    Some(Limits {
        battery: p.file_name()?.to_string_lossy().into_owned(),
        start: read_u8(&p.join("charge_control_start_threshold")),
        stop: read_u8(&p.join("charge_control_end_threshold"))?,
    })
}

pub fn helper() -> std::path::PathBuf {
    luneo_proto::helper("battery-threshold")
}

/// Whether `start`/`stop` make a valid pair.
pub fn valid(start: u8, stop: u8) -> bool {
    start < stop && stop <= 100
}

/// Sets the thresholds through the root helper (asks for the password). The result arrives as
/// a notice; the Setup page reads the new values when it repaints.
pub fn set(app: &mut App, start: Option<u8>, stop: u8, dry: bool) -> Result<String, String> {
    let cur = read().ok_or("this battery has no charge limit")?;
    // Without a start threshold the helper only writes the stop; keep start below it anyway.
    let start = start.or(cur.start).unwrap_or(0).min(stop.saturating_sub(1));
    if !valid(start, stop) {
        return Err(format!("need start < stop ≤ 100, not {start}–{stop}"));
    }
    let effect = match cur.start {
        Some(_) => format!("battery charges {start}–{stop} %"),
        None => format!("battery charges up to {stop} %"),
    };
    if dry {
        return Ok(effect);
    }
    if crate::guest() {
        return Err("not on a guest desktop: the charge limit is the real battery's".into());
    }
    if !helper().is_file() {
        return Err("the charge limit helper isn't installed: sudo scripts/install-battery-helper.sh".into());
    }
    if app.core.charge.busy {
        return Err("a change is already running".into());
    }
    app.core.charge.busy = true;
    let argv = vec!["pkexec".to_string(), helper().to_string_lossy().into_owned(), cur.battery.clone(), start.to_string(), stop.to_string()];
    let done = effect.clone();
    let r = crate::spawn::spawn(
        app,
        &argv,
        Some(Box::new(move |app: &mut App, code| {
            app.core.charge.busy = false;
            let title = match code {
                Some(0) => format!("Battery: {}", done.trim_start_matches("battery ")),
                // pkexec: 126 = not authorized / dialog dismissed.
                Some(126) => "Charge limit unchanged".to_string(),
                _ => "Could not change the charge limit".to_string(),
            };
            let mut it = items::needs(ITEM, "battery", title, String::new(), Urgency::Normal);
            it.kind = items::Kind::Notice;
            it.dismissable = true;
            // Replace the last result so this one toasts again.
            app.core.items.remove(ITEM);
            crate::status::add_item(app, it);
            if crate::panel::is_open(app) {
                crate::panel::refresh(app);
            }
        })),
    );
    if let Err(e) = r {
        app.core.charge.busy = false;
        return Err(e);
    }
    Ok(effect)
}

pub fn state(app: &App) -> Json {
    json!({
        "limits": read(),
        "helper": helper().is_file(),
        "busy": app.core.charge.busy,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pairs() {
        assert!(valid(75, 80) && valid(0, 100));
        assert!(!valid(80, 80) && !valid(90, 80) && !valid(50, 101));
    }
}
