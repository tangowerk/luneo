//! Display brightness: udev `backlight` events for changes (the kernel sends one for every
//! sysfs write, so brightnessctl, logind and idle dimming all show up), set through logind's
//! `Session.SetBrightness` (the sysfs file is root-only).

use std::path::{Path, PathBuf};
use std::time::Duration;

use calloop::generic::Generic;
use calloop::{Interest, Mode, PostAction};
use serde_json::json;

use crate::app::App;
use crate::osd::{OsdKind, OsdState};

pub struct Backlight {
    pub name: String,
    dir: PathBuf,
    max: u32,
    /// Last percent seen, to tell external changes from echoes of our own.
    last: Option<u8>,
}

fn read_u32(p: &Path) -> Option<u32> {
    std::fs::read_to_string(p).ok()?.trim().parse().ok()
}

/// Preferred device: firmware, then platform, then raw interfaces (like systemd-backlight).
fn find() -> Option<(String, PathBuf)> {
    let mut found: Vec<(u8, String, PathBuf)> = std::fs::read_dir("/sys/class/backlight")
        .ok()?
        .filter_map(Result::ok)
        .map(|e| {
            let dir = e.path();
            let rank = match std::fs::read_to_string(dir.join("type")).unwrap_or_default().trim() {
                "firmware" => 0,
                "platform" => 1,
                _ => 2,
            };
            (rank, e.file_name().to_string_lossy().into_owned(), dir)
        })
        .collect();
    found.sort();
    found.into_iter().next().map(|(_, n, d)| (n, d))
}

impl Backlight {
    /// Brightness in percent of max.
    pub fn percent(&self) -> Option<u8> {
        let cur = read_u32(&self.dir.join("brightness"))?;
        Some(((cur as u64 * 100 + self.max as u64 / 2) / self.max.max(1) as u64).min(100) as u8)
    }

    /// Sets the brightness via logind; never fully dark (at least 1 % or one step).
    pub fn set(&mut self, percent: u8) -> Result<(), String> {
        crate::guest_gate("display.backlight")?;
        let raw = ((percent.min(100) as u64 * self.max as u64 + 50) / 100).max(1) as u32;
        let c = dbus::blocking::Connection::new_system().map_err(|e| format!("system bus: {e}"))?;
        let p = c.with_proxy("org.freedesktop.login1", "/org/freedesktop/login1/session/auto", Duration::from_secs(2));
        p.method_call::<(), _, _, _>("org.freedesktop.login1.Session", "SetBrightness", ("backlight", self.name.as_str(), raw))
            .map_err(|e| format!("logind SetBrightness: {e}"))?;
        self.last = Some(percent);
        Ok(())
    }

    pub fn state(&self) -> serde_json::Value {
        json!({ "device": self.name, "percent": self.percent() })
    }
}

/// Finds the backlight and listens to udev (none: brightness actions answer `unavailable`).
pub fn start(app: &mut App) {
    let Some((name, dir)) = find() else {
        eprintln!("luneod: no backlight device, brightness off");
        return;
    };
    let Some(max) = read_u32(&dir.join("max_brightness")).filter(|&m| m > 0) else { return };
    let mut b = Backlight { name, dir, max, last: None };
    b.last = b.percent();
    let socket = udev::MonitorBuilder::new()
        .and_then(|m| m.match_subsystem("backlight"))
        .and_then(|m| m.listen());
    match socket {
        Ok(socket) => {
            let res = app.handle().insert_source(Generic::new(socket, Interest::READ, Mode::Level), |_, s, app: &mut App| {
                for _ in s.iter() {}
                changed(app);
                Ok(PostAction::Continue)
            });
            if let Err(e) = res {
                eprintln!("luneod: udev source: {e}");
            }
        }
        Err(e) => eprintln!("luneod: udev monitor: {e}; external brightness changes show no OSD"),
    }
    app.core.backlight = Some(b);
}

fn changed(app: &mut App) {
    let Some(b) = &mut app.core.backlight else { return };
    let now = b.percent();
    if now == b.last {
        return;
    }
    b.last = now;
    if app.core.config.osd.external
        && let Some(v) = now
    {
        app.show_osd(OsdState { kind: OsdKind::Brightness, value: v, muted: false });
    }
}
