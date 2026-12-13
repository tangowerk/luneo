//! Displays off/on on luneo-wm (W6): wlr-output-power-management-v1, one power object per
//! output while they are off (Hyprland: `hl.dsp.dpms`, idle.rs). luneo-wm switches the
//! displays on by itself at any input, as Hyprland does.

use smithay_client_toolkit::dispatch2::Dispatch2;
use wayland_client::{Connection, QueueHandle};
use wayland_protocols_wlr::output_power_management::v1::client::{
    zwlr_output_power_manager_v1::ZwlrOutputPowerManagerV1 as Manager,
    zwlr_output_power_v1::{self, Mode, ZwlrOutputPowerV1 as Power},
};

use crate::app::{App, GlobalData};

pub const INTERFACE: &str = "zwlr_output_power_manager_v1";

/// Power objects of the outputs switched off.
#[derive(Default)]
pub struct State {
    manager: Option<Manager>,
    off: Vec<Power>,
}

/// Every output off (`on == false`) or on again. Err: the compositor offers no output power.
pub fn set(app: &mut App, on: bool) -> Result<(), String> {
    if app.core.outpower.manager.is_none() {
        if !app.has_global(INTERFACE) {
            return Err("no wlr-output-power-management".into());
        }
        app.core.outpower.manager = Some(app.bind_global(1..=1)?);
    }
    for p in app.core.outpower.off.drain(..) {
        if on {
            p.set_mode(Mode::On);
        }
        p.destroy();
    }
    if on {
        return Ok(());
    }
    let outputs = app.all_outputs();
    let qh = app.qh();
    let Some(m) = app.core.outpower.manager.as_ref() else { return Ok(()) };
    let objs: Vec<Power> = outputs.iter().map(|o| m.get_output_power(o, &qh, GlobalData)).collect();
    for p in &objs {
        p.set_mode(Mode::Off);
    }
    app.core.outpower.off = objs;
    Ok(())
}

impl Dispatch2<Manager, App> for GlobalData {
    fn event(&self, _: &mut App, _: &Manager, _: <Manager as wayland_client::Proxy>::Event, _: &Connection, _: &QueueHandle<App>) {}
}

impl Dispatch2<Power, App> for GlobalData {
    fn event(&self, app: &mut App, p: &Power, ev: zwlr_output_power_v1::Event, _: &Connection, _: &QueueHandle<App>) {
        if let zwlr_output_power_v1::Event::Failed = ev {
            eprintln!("luneod: output power: failed (output gone?)");
            app.core.outpower.off.retain(|o| o != p);
            p.destroy();
        }
    }
}
