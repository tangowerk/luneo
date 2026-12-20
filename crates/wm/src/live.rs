//! Live views (luneo_live_view_v1; SPEC 2026-12-20 "Picture-in-picture"): luneod asks for the
//! live picture of a test monitor (v31) or of a window (v32) in a rectangle of one of its layer
//! surfaces or (v33) of its own windows, and luneo-wm draws the source's own surfaces there,
//! scaled to fit whole and centred: right below a layer surface's content (the client leaves that
//! part clear and may draw over it), in front of a window's. No copy: the source's buffers are
//! sampled as they are, each time they change, at the GPU's cost of one scaled quad per surface.
//!
//! A window's picture, and a test monitor's under a layer surface (its PiP, B-211), has the window
//! look (rounded corners as `[look] rounding`, a shadow); a window's picture also keeps a window the stage hides awake: no `suspended`, frame callbacks from the output showing
//! the picture (the PiP of an app in the background plays on).

use std::time::Duration;

use smithay::backend::renderer::element::surface::WaylandSurfaceRenderElement;
use smithay::backend::renderer::element::utils::{CropRenderElement, Relocate, RelocateRenderElement, RescaleRenderElement};
use smithay::backend::renderer::element::{AsRenderElements, Element, Id};
use smithay::desktop::layer_map_for_output;
use smithay::output::Output;
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{Client, DataInit, Dispatch, DisplayHandle, New, Resource};
use smithay::utils::{Logical, Physical, Point, Rectangle, Scale};

use crate::backend::MapElement;
use crate::gfx::Gfx;
use crate::look::Clip;
use crate::proto::server::luneo_live_view_v1::{self, LuneoLiveViewV1};
use crate::state::Wm;

/// A live picture in front of nothing but its layer surface's own content.
pub type LiveElement<R> = RelocateRenderElement<RescaleRenderElement<CropRenderElement<Clip<WaylandSurfaceRenderElement<R>>>>>;

/// Shadows are kept per window id; a live view's shadow takes an id no window has.
const SHADOW_ID: u32 = 0xfff0_0000;

#[derive(Clone, Debug, PartialEq)]
enum Source {
    /// A virtual output by name (vout.rs): a test monitor.
    Output(String),
    /// A window by id.
    Window(u32),
}

pub struct View {
    res: LuneoLiveViewV1,
    surface: WlSurface,
    source: Source,
    /// Surface-local logical px; empty: hidden.
    rect: (i32, i32, u32, u32),
    /// Only luneod's views are drawn.
    allowed: bool,
    /// Its own number (shadow id).
    n: u32,
    /// The rounded surfaces' render ids (Smithay's surface id, ours) and the radius they were
    /// made for: a new radius is a new id, so damage tracking redraws them.
    ids: Vec<(Id, Id)>,
    radius: u32,
}

#[derive(Default)]
pub struct Live {
    views: Vec<View>,
    next: u32,
}

impl Live {
    pub fn is_empty(&self) -> bool {
        self.views.is_empty()
    }
}

fn push(wm: &mut Wm, res: LuneoLiveViewV1, surface: WlSurface, source: Source, allowed: bool) {
    if !allowed {
        eprintln!("luneo-wm: live view from a client other than luneod: stays empty");
    }
    wm.live.next = wm.live.next.wrapping_add(1) & 0xffff;
    let n = wm.live.next;
    wm.live.views.push(View { res, surface, source, rect: (0, 0, 0, 0), allowed, n, ids: Vec::new(), radius: 0 });
}

/// get_live_view: a test monitor's picture, empty until set_rect.
pub fn create(wm: &mut Wm, id: New<LuneoLiveViewV1>, surface: WlSurface, source: String, allowed: bool, init: &mut DataInit<'_, Wm>) {
    let res = init.init(id, ());
    push(wm, res, surface, Source::Output(source), allowed);
}

/// get_window_live_view (v32): a window's picture, empty until set_rect.
pub fn create_window(wm: &mut Wm, id: New<LuneoLiveViewV1>, surface: WlSurface, window: u32, allowed: bool, init: &mut DataInit<'_, Wm>) {
    let res = init.init(id, ());
    push(wm, res, surface, Source::Window(window), allowed);
}

fn shown(v: &View) -> bool {
    v.allowed && v.rect.2 > 0 && v.rect.3 > 0
}

/// Whether some view shows virtual output `output` (its commits repaint the real outputs).
pub fn shows(wm: &Wm, output: &Output) -> bool {
    let name = output.name();
    wm.live.views.iter().any(|v| shown(v) && v.source == Source::Output(name.clone()))
}

/// Whether some view shows the virtual output whose window or layer has root surface `root`.
pub fn shows_root(wm: &Wm, root: &WlSurface) -> bool {
    if wm.live.views.is_empty() {
        return false;
    }
    crate::vout::output_of_surface(wm, root).is_some_and(|o| shows(wm, &o))
}

/// Whether some view shows window `id` (a hidden one stays awake).
pub fn shows_window(wm: &Wm, id: u32) -> bool {
    wm.live.views.iter().any(|v| shown(v) && v.source == Source::Window(id))
}

/// Hidden windows hear `suspended` unless a live view shows them (after the views changed).
pub fn wake(wm: &mut Wm) {
    let want: Vec<(smithay::wayland::shell::xdg::ToplevelSurface, bool)> = wm
        .wins
        .iter()
        .filter(|w| w.placed && w.hidden)
        .filter_map(|w| w.window.toplevel().map(|t| (t.clone(), !shows_window(wm, w.id))))
        .collect();
    for (t, suspend) in want {
        let has = t.with_pending_state(|s| s.states.contains(xdg_toplevel::State::Suspended));
        if has == suspend {
            continue;
        }
        t.with_pending_state(|s| {
            if suspend {
                s.states.set(xdg_toplevel::State::Suspended);
            } else {
                s.states.unset(xdg_toplevel::State::Suspended);
            }
        });
        if t.is_initial_configure_sent() {
            t.send_pending_configure();
        }
    }
}

/// Frame callbacks for the hidden windows whose picture `output` shows (paced by it).
pub fn send_frames(wm: &Wm, output: &Output, now: Duration) {
    if wm.live.views.is_empty() {
        return;
    }
    let ids: Vec<u32> = {
        let map = layer_map_for_output(output);
        wm.live
            .views
            .iter()
            .filter(|v| shown(v) && map.layer_for_surface(&v.surface, smithay::desktop::WindowSurfaceType::TOPLEVEL).is_some())
            .filter_map(|v| match v.source {
                Source::Window(id) => Some(id),
                Source::Output(_) => None,
            })
            .collect()
    };
    for id in ids {
        // A shown window gets its frames from the output showing it.
        let Some(w) = wm.win(id).filter(|w| w.hidden) else { continue };
        w.window.send_frame(output, now, None, |_, _| Some(output.clone()));
    }
}

/// The factor and offset that fit `src` whole and centred into `dst` (both physical px).
fn fit(src: (f64, f64), dst: (f64, f64)) -> (f64, (i32, i32)) {
    crate::mirror::fit(src, dst)
}

/// The live pictures (and shadows) under layer surface `surface` drawn at `loc` (physical,
/// output-relative) at output scale `os`, front to back.
pub fn elements<R: Gfx>(wm: &mut Wm, renderer: &mut R, surface: &WlSurface, loc: Point<i32, Physical>, os: f64) -> Vec<MapElement<R>> {
    views(wm, renderer, surface, loc, os, true)
}

/// [`elements`]; `look`: a test monitor's picture rounded with a shadow (a window's always is).
fn views<R: Gfx>(wm: &mut Wm, renderer: &mut R, surface: &WlSurface, loc: Point<i32, Physical>, os: f64, look: bool) -> Vec<MapElement<R>> {
    let mut out = Vec::new();
    let idx: Vec<usize> = (0..wm.live.views.len()).rev().filter(|i| shown(&wm.live.views[*i]) && wm.live.views[*i].surface == *surface).collect();
    for i in idx {
        let v = &wm.live.views[i];
        let x0 = loc.x as f64 + v.rect.0 as f64 * os;
        let y0 = loc.y as f64 + v.rect.1 as f64 * os;
        let (dw, dh) = (v.rect.2 as f64 * os, v.rect.3 as f64 * os);
        match v.source.clone() {
            Source::Output(name) => {
                let Some(src) = crate::vout::by_name(wm, &name) else { continue };
                let ss = src.current_scale().fractional_scale();
                let Some(mode) = src.current_mode() else { continue };
                // The test monitor's picture in its own physical px (transform: never rotated).
                let (sw, sh) = (mode.size.w, mode.size.h);
                let elems = crate::vout::surface_elements(wm, renderer, &src);
                out.extend(picture(wm, renderer, i, elems, ss, (sw, sh), (x0, y0, dw, dh), os, look));
            }
            Source::Window(id) => out.extend(window(wm, renderer, i, id, (x0, y0, dw, dh), os)),
        }
    }
    out
}

/// Window `id`'s picture for view `i` in `dst` (physical, output-relative), rounded, with its shadow.
fn window<R: Gfx>(wm: &mut Wm, renderer: &mut R, i: usize, id: u32, dst: (f64, f64, f64, f64), os: f64) -> Vec<MapElement<R>> {
    let Some(window) = wm.win(id).map(|w| w.window.clone()) else { return Vec::new() };
    let geo = window.geometry();
    if geo.size.w <= 0 || geo.size.h <= 0 {
        return Vec::new();
    }
    // The window geometry's top-left at 0,0 (client-side shadows lie outside and are cut away).
    let at: Point<i32, Physical> = (Point::<f64, Logical>::default() - geo.loc.to_f64()).to_physical(os).to_i32_round();
    let (cw, ch) = ((geo.size.w as f64 * os).round() as i32, (geo.size.h as f64 * os).round() as i32);
    let elems = window.render_elements::<WaylandSurfaceRenderElement<R>>(renderer, at, os.into(), 1.0);
    picture(wm, renderer, i, elems, os, (cw, ch), dst, os, true)
}

/// Surface elements `elems` (made at scale `es`, the picture `size` physical px from 0,0) fitted
/// into `dst` (physical, output-relative) for view `i`; `look`: rounded as the windows, with a
/// shadow.
#[allow(clippy::too_many_arguments)]
fn picture<R: Gfx>(
    wm: &mut Wm,
    renderer: &mut R,
    i: usize,
    elems: Vec<WaylandSurfaceRenderElement<R>>,
    es: f64,
    size: (i32, i32),
    dst: (f64, f64, f64, f64),
    os: f64,
    look: bool,
) -> Vec<MapElement<R>> {
    let (cw, ch) = size;
    let crop: Rectangle<i32, Physical> = Rectangle::new((0, 0).into(), (cw, ch).into());
    let (f, (dx, dy)) = fit((cw as f64, ch as f64), (dst.2, dst.3));
    let pos: Point<i32, Physical> = ((dst.0.round() as i32) + dx, (dst.1.round() as i32) + dy).into();
    // Corners as the windows' (logical px on the screen), in the picture's own px.
    let rounding = if look { wm.conf.cur.look.rounding } else { 0 };
    let program = R::shade_program(wm, renderer);
    let radius = if f > 0.0 { (rounding as f64 * os / f) as f32 } else { 0.0 };
    let v = &mut wm.live.views[i];
    if v.radius != rounding {
        v.ids.clear();
        v.radius = rounding;
    }
    let before = std::mem::take(&mut v.ids);
    let mut out = Vec::new();
    for e in elems {
        let sid = e.id().clone();
        let cid = before.iter().find(|(s, _)| *s == sid).map_or_else(Id::new, |(_, c)| c.clone());
        v.ids.push((sid, cid.clone()));
        let own = e.geometry(Scale::from(es));
        let clipped = if rounding > 0 { Clip::rounded(e, cid, own, crop, radius, program.clone()) } else { Clip::plain(e) };
        let Some(c) = CropRenderElement::from_element(clipped, es, crop) else { continue };
        let scaled = RescaleRenderElement::from_element(c, Point::default(), Scale::from(f));
        out.push(MapElement::Live(RelocateRenderElement::from_element(scaled, pos, Relocate::Relative)));
    }
    // Its shadow right behind it (logical, output-relative).
    if look && R::EFFECTS {
        let n = v.n;
        let frame = Rectangle::<f64, Logical>::new(
            (pos.x as f64 / os, pos.y as f64 / os).into(),
            (cw as f64 * f / os, ch as f64 * f / os).into(),
        );
        out.extend(R::shadow(wm, renderer, SHADOW_ID | n, frame.to_i32_round(), 1.0).map(|s| MapElement::Shadow(crate::shadow::Shadow::new(s))));
    }
    out
}

/// The live pictures in a window of luneod's (an xdg toplevel: the Agents app, a test monitor's
/// mirror) whose surface tree starts at `at` (physical, output-relative), front to back. Unlike a
/// layer surface's they lie in front of the window's content (the client paints a placeholder
/// there; it need not leave a hole): rounding and focus tones don't reach them.
pub fn window_front<R: Gfx>(wm: &mut Wm, renderer: &mut R, window: &smithay::desktop::Window, at: Point<i32, Physical>, os: f64) -> Vec<MapElement<R>> {
    use smithay::wayland::seat::WaylandFocus;
    let Some(surface) = window.wl_surface().map(|s| s.into_owned()) else { return Vec::new() };
    if !wm.live.views.iter().any(|v| v.surface == surface) {
        return Vec::new();
    }
    views(wm, renderer, &surface, at, os, false)
}

fn removed(wm: &mut Wm, n: u32) {
    crate::shadow::forget(wm, Some(SHADOW_ID | n));
    wake(wm);
    wm.schedule_redraw();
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
                let v = wm.live.views.remove(i);
                return removed(wm, v.n);
            }
            R::SetRect { x, y, width, height } => wm.live.views[i].rect = (x, y, width, height),
        }
        wake(wm);
        // A test monitor shown now draws at full rate again at once (vout throttling).
        crate::vout::kick(wm);
        wm.schedule_redraw();
    }

    fn destroyed(wm: &mut Wm, _client: smithay::reexports::wayland_server::backend::ClientId, resource: &LuneoLiveViewV1, _: &()) {
        if let Some(i) = wm.live.views.iter().position(|v| v.res.id() == resource.id()) {
            let v = wm.live.views.remove(i);
            removed(wm, v.n);
        }
    }
}
