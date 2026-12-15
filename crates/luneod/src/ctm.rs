//! Nightlight (B-083): luneod binds the CTM control (hyprland-ctm-control-v1, which luneo-wm
//! offers, W6) while the nightlight is on and sets a colour matrix for the wanted temperature on
//! every output. Destroying the manager resets all outputs to identity (protocol guarantee), so
//! "off" and a crash of luneod both give the normal colours back. If another client holds the
//! CTM, the compositor sends `blocked` and luneo's nightlight stays off.

use smithay_client_toolkit::dispatch2::Dispatch2;
use wayland_client::{Connection, QueueHandle};

use crate::app::{App, GlobalData};

#[allow(non_upper_case_globals, non_camel_case_types, unused_imports, missing_docs, clippy::all)]
pub mod proto {
    use wayland_client;
    use wayland_client::protocol::*;
    pub mod __interfaces {
        use wayland_client::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!("protocols/hyprland-ctm-control-v1.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_client_code!("protocols/hyprland-ctm-control-v1.xml");
}

pub use proto::hyprland_ctm_control_manager_v1::{self as mgr, HyprlandCtmControlManagerV1 as Manager};

pub const INTERFACE: &str = "hyprland_ctm_control_manager_v1";

/// The compositor (luneo-wm) offers the CTM control.
pub fn available(app: &App) -> bool {
    app.has_global(INTERFACE)
}

/// Diagonal RGB gains for a colour temperature (Tanner Helland's fit, as hyprsunset uses).
pub fn gains(kelvin: u32) -> [f64; 3] {
    let t = (kelvin.clamp(1000, 20000) / 100) as f64;
    let (r, g, b) = if t <= 66.0 {
        let g = 99.470_802_586_1 * t.ln() - 161.119_568_166_1;
        let b = if t <= 19.0 { 0.0 } else { (t - 10.0).ln() * 138.517_731_223_1 - 305.044_792_730_7 };
        (255.0, g, b)
    } else {
        (329.698_727_446 * (t - 60.0).powf(-0.133_204_759_2), 288.122_169_528_3 * (t - 60.0).powf(-0.075_514_849_2), 255.0)
    };
    [r, g, b].map(|v: f64| v.clamp(0.0, 255.0) / 255.0)
}

/// Binds (if needed) and sets `kelvin` on every output. Err: not offered.
pub fn apply(app: &mut App, kelvin: u32) -> Result<(), String> {
    if app.core.system.ctm.is_none() {
        let m = app.bind_ctm()?;
        app.core.system.ctm = Some(m);
    }
    let [r, g, b] = gains(kelvin);
    let outputs = app.all_outputs();
    let Some(m) = app.core.system.ctm.as_ref() else { return Ok(()) };
    for o in &outputs {
        m.set_ctm_for_output(o, r, 0.0, 0.0, 0.0, g, 0.0, 0.0, 0.0, b);
    }
    m.commit();
    Ok(())
}

/// Gives every output its normal colours back.
pub fn release(app: &mut App) {
    if let Some(m) = app.core.system.ctm.take() {
        m.destroy();
    }
}

impl Dispatch2<Manager, App> for GlobalData {
    fn event(&self, app: &mut App, m: &Manager, ev: mgr::Event, _: &Connection, _: &QueueHandle<App>) {
        match ev {
            mgr::Event::Blocked => {
            eprintln!("luneod: nightlight: another program holds the colour matrix: nightlight off");
            m.destroy();
            if app.core.system.ctm.as_ref() == Some(m) {
                app.core.system.ctm = None;
            }
            crate::system::ctm_blocked(app);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn warm_temperatures_cut_blue() {
        let [r, g, b] = gains(6600);
        assert!(r == 1.0 && g > 0.99 && b > 0.98, "6600 K is about neutral: {r} {g} {b}");
        let [r, g, b] = gains(4000);
        assert!(r == 1.0 && g < 0.85 && b < 0.7 && b > 0.5, "4000 K: {r} {g} {b}");
        assert_eq!(gains(1500)[2], 0.0);
    }
}
