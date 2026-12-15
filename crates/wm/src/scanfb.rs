//! Per-surface dmabuf feedback (W10): a surface the DRM compositor put straight on a plane, or
//! tried to, hears the formats that output's planes scan out (a scanout tranche), so the client
//! allocates buffers the display shows without luneo-wm composing them: direct scanout of
//! fullscreen games (Xwayland and Proton's Wayland driver read it). Every other surface keeps the
//! render feedback. Smithay's anvil does the same (`get_surface_dmabuf_feedback`).

use smithay::backend::allocator::format::FormatSet;
use smithay::backend::drm::{DrmNode, Planes};
use smithay::backend::renderer::element::utils::select_dmabuf_feedback;
use smithay::backend::renderer::element::{RenderElementStates, default_primary_scanout_output_compare};
use smithay::desktop::utils::{surface_primary_scanout_output, update_surface_primary_scanout_output};
use smithay::output::Output;
use smithay::reexports::wayland_protocols::wp::linux_dmabuf::zv1::server::zwp_linux_dmabuf_feedback_v1::TrancheFlags;
use smithay::wayland::dmabuf::{DmabufFeedback, DmabufFeedbackBuilder};

use crate::state::Wm;

/// One output's two feedbacks.
pub struct Feedback {
    render: DmabufFeedback,
    scanout: DmabufFeedback,
}

/// The feedbacks for an output whose planes are `planes`, on the device `scanout_dev`; clients
/// render on `render_node` with `render_formats`.
pub fn build(render_node: DrmNode, scanout_dev: libc::dev_t, render_formats: &FormatSet, planes: &Planes) -> Option<Feedback> {
    let plane_formats: FormatSet = planes.primary.iter().chain(planes.overlay.iter()).flat_map(|p| p.formats.iter().copied()).collect();
    let scanout_formats: FormatSet = plane_formats.intersection(render_formats).copied().collect();
    let builder = DmabufFeedbackBuilder::new(render_node.dev_id(), render_formats.clone());
    let render = builder.clone().build().ok()?;
    let scanout = builder.add_preference_tranche(scanout_dev, Some(TrancheFlags::Scanout), scanout_formats).build().ok()?;
    Some(Feedback { render, scanout })
}

/// After a frame on `output`: each window surface the frame drew learns its primary scanout
/// output, and the surfaces whose primary output this is get the feedback their drawing asks for
/// (sent only when it changes).
pub fn send(wm: &Wm, output: &Output, states: &RenderElementStates, fb: &Feedback) {
    for w in wm.space.elements() {
        w.with_surfaces(|surface, data| {
            update_surface_primary_scanout_output(surface, output, data, states, default_primary_scanout_output_compare);
        });
        w.send_dmabuf_feedback(output, surface_primary_scanout_output, |surface, _| {
            select_dmabuf_feedback(surface, states, &fb.render, &fb.scanout)
        });
    }
}
