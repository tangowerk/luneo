//! Live views (luneo_live_view_v1, luneo_wm_v1 v31; SPEC 2026-12-20 "Picture-in-picture"): luneod
//! asks for the live picture of a test monitor in a rectangle of one of its layer surfaces, and
//! luneo-wm draws the test monitor's own surfaces there, scaled to fit whole and centred, right
//! below the layer surface's content (the client leaves that part clear and may draw over it).
//! No copy: the source's buffers are sampled as they are, each time they change (a commit on the
//! test monitor repaints the outputs showing it), at the GPU's cost of one scaled quad per surface.

use smithay::backend::renderer::element::surface::WaylandSurfaceRenderElement;
use smithay::backend::renderer::element::utils::{CropRenderElement, Relocate, RelocateRenderElement, RescaleRenderElement};
use smithay::output::Output;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{Client, DataInit, Dispatch, DisplayHandle, New, Resource};
use smithay::utils::{Physical, Point, Rectangle, Scale};

use crate::gfx::Gfx;
use crate::proto::server::luneo_live_view_v1::{self, LuneoLiveViewV1};
use crate::state::Wm;

/// A live picture in front of nothing but its layer surface's own content.
pub type LiveElement<R> = RelocateRenderElement<RescaleRenderElement<CropRenderElement<WaylandSurfaceRenderElement<R>>>>;

pub struct View {
    res: LuneoLiveViewV1,
    surface: WlSurface,
    /// The source's output name (a virtual output, vout.rs).
    source: String,
    /// Surface-local logical px; empty: hidden.
    rect: (i32, i32, u32, u32),
    /// Only luneod's views are drawn.
    allowed: bool,
}

#[derive(Default)]
pub struct Live {
    views: Vec<View>,
}

impl Live {
    pub fn is_empty(&self) -> bool {
        self.views.is_empty()
    }
}

/// get_live_view: a view, empty until set_rect.
pub fn create(wm: &mut Wm, id: New<LuneoLiveViewV1>, surface: WlSurface, source: String, allowed: bool, init: &mut DataInit<'_, Wm>) {
    let res = init.init(id, ());
    if !allowed {
        eprintln!("luneo-wm: get_live_view from a client other than luneod: stays empty");
    }
    wm.live.views.push(View { res, surface, source, rect: (0, 0, 0, 0), allowed });
}

/// Whether some view shows virtual output `output` (its commits repaint the real outputs).
pub fn shows(wm: &Wm, output: &Output) -> bool {
    let name = output.name();
    wm.live.views.iter().any(|v| v.allowed && v.rect.2 > 0 && v.rect.3 > 0 && v.source == name)
}

/// Whether some view shows the virtual output whose window or layer has root surface `root`.
pub fn shows_root(wm: &Wm, root: &WlSurface) -> bool {
    if wm.live.views.is_empty() {
        return false;
    }
    crate::vout::output_of_surface(wm, root).is_some_and(|o| shows(wm, &o))
}

/// The factor and offset that fit `src` whole and centred into `dst` (both physical px).
fn fit(src: (f64, f64), dst: (f64, f64)) -> (f64, (i32, i32)) {
    crate::mirror::fit(src, dst)
}

/// The live pictures under layer surface `surface` drawn at `loc` (physical, output-relative) at
/// output scale `os`, front to back.
pub fn elements<R: Gfx>(wm: &Wm, renderer: &mut R, surface: &WlSurface, loc: Point<i32, Physical>, os: f64) -> Vec<LiveElement<R>> {
    let mut out = Vec::new();
    for v in wm.live.views.iter().rev() {
        if !v.allowed || v.rect.2 == 0 || v.rect.3 == 0 || v.surface != *surface {
            continue;
        }
        let Some(src) = crate::vout::by_name(wm, &v.source) else { continue };
        let ss = src.current_scale().fractional_scale();
        let Some(mode) = src.current_mode() else { continue };
        // The test monitor's picture in its own physical px (transform: never rotated).
        let (sw, sh) = (mode.size.w, mode.size.h);
        let crop: Rectangle<i32, Physical> = Rectangle::new((0, 0).into(), (sw, sh).into());
        let x0 = loc.x as f64 + v.rect.0 as f64 * os;
        let y0 = loc.y as f64 + v.rect.1 as f64 * os;
        let (dw, dh) = (v.rect.2 as f64 * os, v.rect.3 as f64 * os);
        let (f, (dx, dy)) = fit((sw as f64, sh as f64), (dw, dh));
        let at: Point<i32, Physical> = ((x0.round() as i32) + dx, (y0.round() as i32) + dy).into();
        for e in crate::vout::surface_elements(wm, renderer, &src) {
            let Some(c) = CropRenderElement::from_element(e, ss, crop) else { continue };
            let scaled = RescaleRenderElement::from_element(c, Point::default(), Scale::from(f));
            out.push(RelocateRenderElement::from_element(scaled, at, Relocate::Relative));
        }
    }
    out
}

impl Dispatch<LuneoLiveViewV1, ()> for Wm {
    fn request(
        wm: &mut Wm,
        _client: &Client,
        resource: &LuneoLiveViewV1,
        request: luneo_live_view_v1::Request,
        _: &(),
        _dh: &DisplayHandle,
        _init: &mut DataInit<'_, Wm>,
    ) {
        use luneo_live_view_v1::Request as R;
        let Some(i) = wm.live.views.iter().position(|v| v.res == *resource) else { return };
        match request {
            R::Destroy => {
                wm.live.views.remove(i);
            }
            R::SetRect { x, y, width, height } => wm.live.views[i].rect = (x, y, width, height),
        }
        wm.schedule_redraw();
    }

    fn destroyed(wm: &mut Wm, _client: smithay::reexports::wayland_server::backend::ClientId, resource: &LuneoLiveViewV1, _: &()) {
        let before = wm.live.views.len();
        wm.live.views.retain(|v| v.res.id() != resource.id());
        if wm.live.views.len() != before {
            wm.schedule_redraw();
        }
    }
}
