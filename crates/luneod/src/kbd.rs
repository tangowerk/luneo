//! Keyboard backlight (M10), generic: the first LED whose name contains `kbd_backlight`,
//! set through logind's `Session.SetBrightness("leds", …)` (the sysfs file is root-only).
//! Steps are the device's own levels (often 0..2 or 0..3). `LUNEO_LEDS_DIR` points to another
//! leds directory for tests; there the brightness file is written directly.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::json;

pub struct Kbd {
    pub name: String,
    dir: PathBuf,
    pub max: u32,
    /// Test directory: write the file instead of asking logind.
    direct: bool,
}

fn read_u32(p: &Path) -> Option<u32> {
    std::fs::read_to_string(p).ok()?.trim().parse().ok()
}

impl Kbd {
    /// Finds the keyboard backlight (None: the machine has none).
    pub fn find() -> Option<Kbd> {
        let over = std::env::var_os("LUNEO_LEDS_DIR").map(PathBuf::from);
        let root = over.clone().unwrap_or_else(|| PathBuf::from("/sys/class/leds"));
        let mut names: Vec<(String, PathBuf)> = std::fs::read_dir(&root)
            .ok()?
            .filter_map(Result::ok)
            .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path()))
            .filter(|(n, _)| n.contains("kbd_backlight"))
            .collect();
        names.sort();
        let (name, dir) = names.into_iter().next()?;
        let max = read_u32(&dir.join("max_brightness")).filter(|&m| m > 0)?;
        Some(Kbd { name, dir, max, direct: over.is_some() })
    }

    /// Current level (0..=max).
    pub fn level(&self) -> Option<u32> {
        read_u32(&self.dir.join("brightness")).map(|v| v.min(self.max))
    }

    pub fn percent_of(&self, level: u32) -> u8 {
        ((level as u64 * 100 + self.max as u64 / 2) / self.max as u64).min(100) as u8
    }

    /// Level nearest to a percentage.
    pub fn level_of(&self, percent: u8) -> u32 {
        ((percent.min(100) as u64 * self.max as u64 + 50) / 100) as u32
    }

    pub fn set(&self, level: u32) -> Result<(), String> {
        crate::guest_gate("display.kbd_backlight")?;
        let level = level.min(self.max);
        if self.direct {
            return std::fs::write(self.dir.join("brightness"), format!("{level}\n")).map_err(|e| e.to_string());
        }
        let c = dbus::blocking::Connection::new_system().map_err(|e| format!("system bus: {e}"))?;
        let p = c.with_proxy("org.freedesktop.login1", "/org/freedesktop/login1/session/auto", Duration::from_secs(2));
        p.method_call::<(), _, _, _>("org.freedesktop.login1.Session", "SetBrightness", ("leds", self.name.as_str(), level))
            .map_err(|e| format!("logind SetBrightness: {e}"))
    }

    pub fn state(&self) -> serde_json::Value {
        json!({ "device": self.name, "level": self.level(), "max": self.max })
    }
}
