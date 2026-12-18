//! Network displays (B-183): luneo-wm screens whose picture luneo-stream sends to a Moonlight
//! device (luneo_wm_v1 v24, create_network_output). luneod owns them: they go away with its
//! connection to luneo-wm.

use wayland_client::Proxy;

use crate::app::App;

/// The connector name of network display `n` (1-based).
pub fn name_of(n: u32) -> String {
    format!("NET-{n}")
}

/// luneo-wm's interface when it offers network displays.
fn wm(app: &App) -> Result<crate::wmc::Wm, String> {
    let wm = app.core.wm.wm.clone().ok_or("not on luneo-wm")?;
    if wm.version() < 24 {
        return Err(format!("luneo-wm offers luneo_wm_v1 v{} (network displays need v24)", wm.version()));
    }
    Ok(wm)
}

/// Adds network display `name` for device `serial` (its id: position and scale stay per device).
pub fn add(app: &mut App, name: &str, (w, h, refresh_mhz): (i32, i32, i32), scale: f64, serial: &str) -> Result<(), String> {
    let wm = wm(app)?;
    wm.create_network_output(name.to_string(), w, h, refresh_mhz, scale, serial.to_string());
    app.flush_wayland();
    Ok(())
}

/// A finger on network display `name` (v25): kind 0 down, 1 motion, 2 up, 3 cancel; x, y in
/// logical px of the display.
pub fn touch(app: &mut App, name: &str, kind: u32, id: u32, x: f64, y: f64) -> Result<(), String> {
    let wm = wm(app)?;
    if wm.version() < 25 {
        return Err("touch needs luneo_wm_v1 v25".into());
    }
    wm.network_touch(name.to_string(), kind, id, x, y);
    Ok(())
}

/// Removes network display `name` (like unplugging a monitor).
pub fn remove(app: &mut App, name: &str) -> Result<(), String> {
    let wm = wm(app)?;
    wm.remove_network_output(name.to_string());
    app.flush_wayland();
    Ok(())
}
