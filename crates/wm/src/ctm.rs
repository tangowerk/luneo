//! hyprland-ctm-control-v1 (W6): luneod's nightlight sets a colour matrix per output
//! (crates/luneod/src/ctm.rs). On DRM the matrix goes to the CRTC
//! (udev::set_ctm: CTM property, else a gamma ramp); nested it is recorded and reported as set.
//!
//! One manager at a time (later ones get `blocked`); destroying the manager that set matrices
//! (or its client dying) resets every output to identity. Only luneod sees the global.

use std::collections::HashMap;

use smithay::output::Output;
use smithay::reexports::wayland_server::{Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource};
use smithay::reexports::wayland_server::backend::ClientId;

use crate::state::Wm;

#[allow(non_upper_case_globals, non_camel_case_types, unused_imports, missing_docs, dead_code, clippy::all)]
pub mod server {
    use smithay::reexports::wayland_server;
    use smithay::reexports::wayland_server::protocol::*;
    pub mod __interfaces {
        use smithay::reexports::wayland_server::backend as wayland_backend;
        use smithay::reexports::wayland_server::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!("../luneod/protocols/hyprland-ctm-control-v1.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_server_code!("../luneod/protocols/hyprland-ctm-control-v1.xml");
}

use server::hyprland_ctm_control_manager_v1::{self as mgr, HyprlandCtmControlManagerV1 as Manager};

pub type Matrix = [f64; 9];

#[derive(Default)]
pub struct Ctm {
    /// The manager that holds the CTM control.
    holder: Option<Manager>,
    /// Matrices set but not committed, by output name.
    pending: HashMap<String, Matrix>,
    /// Matrices in effect, by output name (identity is not stored).
    pub current: HashMap<String, Matrix>,
}

impl Ctm {
    pub fn new(dh: &DisplayHandle) -> Ctm {
        dh.create_global::<Wm, Manager, _>(2, crate::privileged::Filter::luneod(dh));
        Ctm::default()
    }
}

fn identity(m: &Matrix) -> bool {
    *m == [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]
}

/// Puts an output's matrix (or identity) on screen. Nested or a network display: nothing to do.
fn apply(wm: &mut Wm, output: &Output, m: Option<Matrix>) {
    // A network display has no CRTC: the device shows the colours it is sent (B-183).
    if wm.udev.is_none() || wm.netouts.outs.iter().any(|n| &n.output == output) {
        if crate::backend::debug() {
            eprintln!("luneo-wm: ctm {} {m:?} (nested or network: not applied)", output.name());
        }
        return;
    }
    match crate::udev::set_ctm(wm, output, m) {
        Ok(()) => eprintln!("luneo-wm: ctm {} {}", output.name(), if m.is_some() { "set" } else { "identity" }),
        Err(e) => eprintln!("luneo-wm: ctm {}: {e}", output.name()),
    }
}

/// An output (back) on screen: its matrix again (hotplug, VT switch).
pub fn reapply(wm: &mut Wm, output: &Output) {
    if let Some(m) = wm.ctm.current.get(&output.name()).copied() {
        apply(wm, output, Some(m));
    }
}

fn reset_all(wm: &mut Wm) {
    let names: Vec<String> = wm.ctm.current.drain().map(|(n, _)| n).collect();
    let outputs: Vec<Output> = wm.screens.iter().map(|s| s.output.clone()).filter(|o| names.contains(&o.name())).collect();
    for o in &outputs {
        apply(wm, o, None);
    }
}

impl GlobalDispatch<Manager, crate::privileged::Filter> for Wm {
    fn bind(
        wm: &mut Wm,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<Manager>,
        _: &crate::privileged::Filter,
        init: &mut DataInit<'_, Wm>,
    ) {
        let m = init.init(resource, ());
        if wm.ctm.holder.as_ref().is_some_and(|h| h.is_alive()) {
            m.blocked();
            return;
        }
        wm.ctm.holder = Some(m);
        wm.ctm.pending.clear();
    }

    fn can_view(client: Client, filter: &crate::privileged::Filter) -> bool {
        filter.allows(&client)
    }
}

impl Dispatch<Manager, ()> for Wm {
    fn request(
        wm: &mut Wm,
        _client: &Client,
        resource: &Manager,
        request: mgr::Request,
        _: &(),
        _dh: &DisplayHandle,
        _init: &mut DataInit<'_, Wm>,
    ) {
        if wm.ctm.holder.as_ref() != Some(resource) {
            // Blocked: ignored (destroy included, it resets nothing).
            return;
        }
        match request {
            mgr::Request::SetCtmForOutput { output, mat0, mat1, mat2, mat3, mat4, mat5, mat6, mat7, mat8 } => {
                let m = [mat0, mat1, mat2, mat3, mat4, mat5, mat6, mat7, mat8];
                if m.iter().any(|v| !v.is_finite() || *v < 0.0) {
                    resource.post_error(mgr::Error::InvalidMatrix, "matrix values must be in [0, ∞)");
                    return;
                }
                if let Some(o) = Output::from_resource(&output) {
                    wm.ctm.pending.insert(o.name(), m);
                }
            }
            mgr::Request::Commit => {
                let pending = std::mem::take(&mut wm.ctm.pending);
                let outputs: Vec<Output> = wm.screens.iter().map(|s| s.output.clone()).collect();
                for o in &outputs {
                    let name = o.name();
                    let new = pending.get(&name).copied().filter(|m| !identity(m));
                    if wm.ctm.current.get(&name).copied() == new {
                        continue;
                    }
                    match new {
                        Some(m) => wm.ctm.current.insert(name, m),
                        None => wm.ctm.current.remove(&name),
                    };
                    apply(wm, o, new);
                }
            }
            mgr::Request::Destroy => {}
        }
    }

    fn destroyed(wm: &mut Wm, _client: ClientId, resource: &Manager, _: &()) {
        if wm.ctm.holder.as_ref() == Some(resource) {
            wm.ctm.holder = None;
            wm.ctm.pending.clear();
            reset_all(wm);
        }
    }
}
