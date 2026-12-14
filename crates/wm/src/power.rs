//! wlr-output-power-management-v1 (W6): displays off and on (luneod's idle chain, "displays
//! off"). On DRM the CRTC goes inactive (udev::set_power); nested it is only recorded (the
//! window keeps drawing) and reported back as asked.
//!
//! Any input switches every display on again (as Hyprland's `misc:*_enables_dpms`): a dead
//! luneod never leaves the screens dark.

use smithay::output::Output;
use smithay::reexports::wayland_protocols_wlr::output_power_management::v1::server::{
    zwlr_output_power_manager_v1::{self, ZwlrOutputPowerManagerV1},
    zwlr_output_power_v1::{self, Mode, ZwlrOutputPowerV1},
};
use smithay::reexports::wayland_server::{Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, WEnum};

use crate::state::Wm;

#[derive(Default)]
pub struct Power {
    /// Power objects with their output.
    objs: Vec<(ZwlrOutputPowerV1, Output)>,
    /// Outputs switched off (by name; nested: only recorded).
    off: Vec<String>,
}

impl Power {
    pub fn new(dh: &DisplayHandle) -> Power {
        dh.create_global::<Wm, ZwlrOutputPowerManagerV1, ()>(1, ());
        Power::default()
    }

    /// Whether the output with this name is switched off.
    pub fn is_off(&self, name: &str) -> bool {
        self.off.iter().any(|n| n == name)
    }
}

/// Input: every display that is off comes on.
pub fn input(wm: &mut Wm) {
    if wm.power.off.is_empty() {
        return;
    }
    let outputs: Vec<Output> = wm.screens.iter().map(|s| s.output.clone()).collect();
    for o in &outputs {
        set(wm, o, true);
    }
}

/// Switches an output on or off and tells every power object of it.
fn set(wm: &mut Wm, output: &Output, on: bool) -> bool {
    let ok = if wm.udev.is_some() { crate::udev::set_power(wm, output, on) } else { true };
    if !ok {
        return false;
    }
    let name = output.name();
    let was_off = wm.power.off.contains(&name);
    if was_off == on {
        if on {
            wm.power.off.retain(|n| *n != name);
        } else {
            wm.power.off.push(name);
        }
        let mode = if on { Mode::On } else { Mode::Off };
        for (obj, o) in &wm.power.objs {
            if o == output && obj.is_alive() {
                obj.mode(mode);
            }
        }
        if on {
            wm.schedule_redraw();
        }
    }
    true
}

/// An output went away: its power objects fail (the protocol's answer to a gone output).
pub fn output_removed(wm: &mut Wm, output: &Output) {
    wm.power.off.retain(|n| *n != output.name());
    for (obj, o) in &wm.power.objs {
        if o == output && obj.is_alive() {
            obj.failed();
        }
    }
    wm.power.objs.retain(|(_, o)| o != output);
}

impl GlobalDispatch<ZwlrOutputPowerManagerV1, ()> for Wm {
    fn bind(
        _wm: &mut Wm,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<ZwlrOutputPowerManagerV1>,
        _: &(),
        init: &mut DataInit<'_, Wm>,
    ) {
        init.init(resource, ());
    }
}

impl Dispatch<ZwlrOutputPowerManagerV1, ()> for Wm {
    fn request(
        wm: &mut Wm,
        _client: &Client,
        _resource: &ZwlrOutputPowerManagerV1,
        request: zwlr_output_power_manager_v1::Request,
        _: &(),
        _dh: &DisplayHandle,
        init: &mut DataInit<'_, Wm>,
    ) {
        if let zwlr_output_power_manager_v1::Request::GetOutputPower { id, output } = request {
            let obj = init.init(id, ());
            let Some(output) = Output::from_resource(&output).filter(|o| wm.screens.iter().any(|s| &s.output == o)) else {
                obj.failed();
                return;
            };
            obj.mode(if wm.power.off.contains(&output.name()) { Mode::Off } else { Mode::On });
            wm.power.objs.retain(|(o, _)| o.is_alive());
            wm.power.objs.push((obj, output));
        }
    }
}

impl Dispatch<ZwlrOutputPowerV1, ()> for Wm {
    fn request(
        wm: &mut Wm,
        _client: &Client,
        resource: &ZwlrOutputPowerV1,
        request: zwlr_output_power_v1::Request,
        _: &(),
        _dh: &DisplayHandle,
        _init: &mut DataInit<'_, Wm>,
    ) {
        match request {
            zwlr_output_power_v1::Request::SetMode { mode } => {
                let Some(output) = wm.power.objs.iter().find(|(o, _)| o == resource).map(|(_, o)| o.clone()) else { return };
                let on = match mode {
                    WEnum::Value(Mode::On) => true,
                    WEnum::Value(Mode::Off) => false,
                    _ => {
                        resource.post_error(zwlr_output_power_v1::Error::InvalidMode, "unknown mode");
                        return;
                    }
                };
                if !set(wm, &output, on) {
                    resource.failed();
                    wm.power.objs.retain(|(o, _)| o != resource);
                }
            }
            zwlr_output_power_v1::Request::Destroy => {
                wm.power.objs.retain(|(o, _)| o != resource);
            }
            _ => {}
        }
    }
}
