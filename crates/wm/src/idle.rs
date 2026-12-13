//! Idle (W6): ext-idle-notify-v1 (v2 with input-idle notifications) and
//! zwp_idle_inhibit_manager_v1.
//!
//! Activity is every input that takes luneo-wm's input path: keyboards, pointers, the virtual
//! pointer (luneod's agent clicks: luneod tells its own echo from the user's input by time, SPEC
//! M8f, as on Hyprland) and `test_key`. The virtual keyboard (luneod only) goes straight to the
//! focused client in Smithay and does not count.
//!
//! An inhibitor holds the idle timeouts (not the input-idle ones) while its surface is alive and
//! on screen: a window some output shows, or a layer surface. A video player on another island
//! lets the screen go off.

use smithay::desktop::layer_map_for_output;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::Resource;
use smithay::wayland::idle_inhibit::{IdleInhibitHandler, IdleInhibitManagerState};
use smithay::wayland::idle_notify::{IdleNotifierHandler, IdleNotifierState};
use smithay::{delegate_idle_inhibit, delegate_idle_notify};

use crate::state::Wm;

pub struct Idle {
    pub notifier: IdleNotifierState<Wm>,
    #[allow(dead_code)] // owns the global
    inhibit_state: IdleInhibitManagerState,
    /// Surfaces with an inhibitor.
    inhibitors: Vec<WlSurface>,
}

impl Idle {
    pub fn new(dh: &smithay::reexports::wayland_server::DisplayHandle, handle: smithay::reexports::calloop::LoopHandle<'static, Wm>) -> Idle {
        Idle {
            notifier: IdleNotifierState::new(dh, handle),
            inhibit_state: IdleInhibitManagerState::new::<Wm>(dh),
            inhibitors: Vec::new(),
        }
    }
}

/// Input happened: idle timers start over (and idled notifications hear `resumed`).
pub fn activity(wm: &mut Wm) {
    let seat = wm.seat.clone();
    wm.idle.notifier.notify_activity(&seat);
    crate::power::input(wm);
}

/// Whether an inhibitor holds idle now (called after every dispatch; cheap without inhibitors).
pub fn refresh(wm: &mut Wm) {
    if wm.idle.inhibitors.is_empty() && !wm.idle.notifier.is_inhibited() {
        return;
    }
    wm.idle.inhibitors.retain(|s| s.is_alive());
    let on = wm.idle.inhibitors.iter().any(|s| shown(wm, s));
    if on != wm.idle.notifier.is_inhibited() {
        if crate::backend::debug() {
            eprintln!("luneo-wm: idle inhibited {on}");
        }
        wm.idle.notifier.set_is_inhibited(on);
    }
}

/// The surface is on some output: a window a camera shows, or a layer surface.
fn shown(wm: &Wm, surface: &WlSurface) -> bool {
    if let Some(w) = wm.window_for_surface(surface) {
        return !wm.space.outputs_for_element(&w).is_empty();
    }
    let mut root = surface.clone();
    while let Some(p) = smithay::wayland::compositor::get_parent(&root) {
        root = p;
    }
    wm.screens.iter().any(|s| {
        layer_map_for_output(&s.output).layer_for_surface(&root, smithay::desktop::WindowSurfaceType::TOPLEVEL).is_some()
    })
}

impl IdleNotifierHandler for Wm {
    fn idle_notifier_state(&mut self) -> &mut IdleNotifierState<Self> {
        &mut self.idle.notifier
    }
}

impl IdleInhibitHandler for Wm {
    fn inhibit(&mut self, surface: WlSurface) {
        if !self.idle.inhibitors.contains(&surface) {
            self.idle.inhibitors.push(surface);
        }
        refresh(self);
    }

    fn uninhibit(&mut self, surface: WlSurface) {
        self.idle.inhibitors.retain(|s| *s != surface);
        refresh(self);
    }
}

delegate_idle_notify!(Wm);
delegate_idle_inhibit!(Wm);
