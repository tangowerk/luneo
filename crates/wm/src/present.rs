//! Frame timing for clients (A-10): wp_presentation (when a frame reached the screen),
//! wp_tearing_control_v1 (the hint decides async page flips for fullscreen games, tear.rs) and wp_cursor_shape_v1 (named cursors without a client theme).
//!
//! Presentation feedback: after an output's frame is rendered, the feedback of every surface that
//! frame drew is taken (`take`) and answered when the frame is on screen: on DRM at its vblank
//! (hardware clock and sequence), nested when the host buffer was submitted. A surface the frame
//! didn't draw keeps its feedback; its next commit discards it (as the protocol says).

use std::sync::Mutex;

use smithay::backend::renderer::element::{Id, RenderElementPresentationState, RenderElementState, RenderElementStates};
use smithay::desktop::layer_map_for_output;
use smithay::desktop::utils::{OutputPresentationFeedback, take_presentation_feedback_surface_tree};
use smithay::output::Output;
use smithay::reexports::wayland_protocols::wp::presentation_time::server::wp_presentation_feedback;
use smithay::reexports::wayland_protocols::wp::tearing_control::v1::server::{
    wp_tearing_control_manager_v1::{self, WpTearingControlManagerV1},
    wp_tearing_control_v1::{self, WpTearingControlV1},
};
use smithay::reexports::wayland_server::backend::GlobalId;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource};
use smithay::utils::{ClockSource, Monotonic};
use smithay::wayland::compositor::with_states;
use smithay::wayland::cursor_shape::CursorShapeManagerState;
use smithay::wayland::presentation::PresentationState;

use crate::state::Wm;

pub struct Present {
    #[allow(dead_code)] // owns the global
    presentation: PresentationState,
    #[allow(dead_code)] // owns the global
    tearing: GlobalId,
    #[allow(dead_code)] // owns the global
    cursor_shape: CursorShapeManagerState,
}

impl Present {
    pub fn new(dh: &DisplayHandle) -> Present {
        Present {
            presentation: PresentationState::new::<Wm>(dh, Monotonic::ID as u32),
            tearing: dh.create_global::<Wm, WpTearingControlManagerV1, ()>(1, ()),
            cursor_shape: CursorShapeManagerState::new::<Wm>(dh),
        }
    }
}

/// How a surface's frame was drawn on this output, if at all: Smithay's state for its surface,
/// or for the element look.rs drew in its place (rounded corners, dimming).
fn drawn(wm: &Wm, states: &RenderElementStates, surface: &WlSurface) -> Option<RenderElementState> {
    let sid = Id::from_wayland_resource(surface);
    states.element_render_state(sid.clone()).or_else(|| crate::look::drawn_as(wm, &sid).and_then(|id| states.element_render_state(id)))
}

/// The feedback of every window, popup and layer surface the output's frame drew.
pub fn take(wm: &Wm, output: &Output, states: &RenderElementStates) -> OutputPresentationFeedback {
    let mut fb = OutputPresentationFeedback::new(output);
    let on = |s: &WlSurface, _: &_| drawn(wm, states, s).filter(|st| st.presentation_state != RenderElementPresentationState::Skipped).map(|_| output.clone());
    let flags = |s: &WlSurface, _: &_| match drawn(wm, states, s) {
        Some(st) if st.presentation_state == RenderElementPresentationState::ZeroCopy => wp_presentation_feedback::Kind::ZeroCopy,
        _ => wp_presentation_feedback::Kind::empty(),
    };
    for w in wm.space.elements() {
        w.take_presentation_feedback(&mut fb, on, flags);
    }
    for layer in layer_map_for_output(output).layers() {
        layer.take_presentation_feedback(&mut fb, on, flags);
    }
    // Surfaces outside the space: the lock surface, luneod's world surfaces, a client's cursor.
    let mut others: Vec<WlSurface> = crate::worldsurf::surfaces(wm);
    others.extend(wm.lock.surface_for(output).cloned());
    if let smithay::input::pointer::CursorImageStatus::Surface(c) = &wm.cursor {
        others.push(c.clone());
    }
    for s in &others {
        take_presentation_feedback_surface_tree(s, &mut fb, on, flags);
    }
    fb
}

/// A window that won't be drawn for now (minimized): its pending feedback is discarded at once,
/// so a client waiting for it learns that frame was never shown.
pub fn discard(wm: &Wm, window: &smithay::desktop::Window) {
    let Some(output) = wm.output.clone() else { return };
    let mut fb = OutputPresentationFeedback::new(&output);
    window.take_presentation_feedback(&mut fb, |_, _| Some(output.clone()), |_, _| wp_presentation_feedback::Kind::empty());
    fb.discarded();
}

/// Whether a surface asked for async presentation (wp_tearing_control_v1).
pub fn wants_tearing(surface: &WlSurface) -> bool {
    with_states(surface, |s| s.data_map.get::<Mutex<TearingHint>>().is_some_and(|h| h.lock().unwrap().tearing))
}

/// What a surface asked for with wp_tearing_control_v1 (tear.rs reads it).
#[derive(Default)]
pub struct TearingHint {
    /// A tearing control object exists for the surface.
    pub bound: bool,
    pub tearing: bool,
}

impl GlobalDispatch<WpTearingControlManagerV1, ()> for Wm {
    fn bind(_: &mut Wm, _: &DisplayHandle, _: &Client, resource: New<WpTearingControlManagerV1>, _: &(), init: &mut DataInit<'_, Wm>) {
        init.init(resource, ());
    }
}

impl Dispatch<WpTearingControlManagerV1, ()> for Wm {
    fn request(
        _: &mut Wm,
        _: &Client,
        manager: &WpTearingControlManagerV1,
        request: wp_tearing_control_manager_v1::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Wm>,
    ) {
        use wp_tearing_control_manager_v1::Request as R;
        match request {
            R::Destroy => {}
            R::GetTearingControl { id, surface } => {
                let exists = with_states(&surface, |s| {
                    s.data_map.insert_if_missing_threadsafe(|| Mutex::new(TearingHint::default()));
                    let mut h = s.data_map.get::<Mutex<TearingHint>>().expect("hint").lock().unwrap();
                    std::mem::replace(&mut h.bound, true)
                });
                // The new object is always initialised (an uninitialised one makes wayland-server
                // panic on its next message); a second one is a protocol error that ends the client.
                // It holds no surface, so its requests change nothing on the first one's hint.
                if exists {
                    init.init(id, None);
                    manager.post_error(
                        wp_tearing_control_manager_v1::Error::TearingControlExists,
                        "the surface has a tearing control already",
                    );
                    return;
                }
                init.init(id, Some(surface.downgrade()));
            }
            _ => {}
        }
    }
}

/// The surface a tearing control belongs to (None: a refused duplicate).
type WeakSurface = Option<smithay::reexports::wayland_server::Weak<WlSurface>>;

/// The hint applies with the surface's next commit; luneo-wm keeps only the latest, stored at once
/// (a game sets it once, before its first fullscreen frame).
fn with_hint(surface: &WeakSurface, f: impl FnOnce(&mut TearingHint)) {
    let Some(Ok(surface)) = surface.as_ref().map(|s| s.upgrade()) else { return };
    with_states(&surface, |s| {
        if let Some(h) = s.data_map.get::<Mutex<TearingHint>>() {
            f(&mut h.lock().unwrap());
        }
    });
}

impl Dispatch<WpTearingControlV1, WeakSurface> for Wm {
    fn request(
        _: &mut Wm,
        _: &Client,
        _: &WpTearingControlV1,
        request: wp_tearing_control_v1::Request,
        surface: &WeakSurface,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Wm>,
    ) {
        use wp_tearing_control_v1::Request as R;
        match request {
            R::SetPresentationHint { hint } => {
                let tearing = matches!(hint.into_result(), Ok(wp_tearing_control_v1::PresentationHint::Async));
                with_hint(surface, |h| h.tearing = tearing);
            }
            R::Destroy => with_hint(surface, |h| *h = TearingHint::default()),
            _ => {}
        }
    }
}

smithay::delegate_presentation!(Wm);
smithay::delegate_cursor_shape!(Wm);

impl smithay::wayland::tablet_manager::TabletSeatHandler for Wm {}

#[cfg(test)]
mod tests {
    #[test]
    fn monotonic_is_clock_monotonic() {
        // wp_presentation.clock_id: clients compare against clock_gettime(CLOCK_MONOTONIC).
        assert_eq!(<smithay::utils::Monotonic as smithay::utils::ClockSource>::ID as u32, libc::CLOCK_MONOTONIC as u32);
    }
}
