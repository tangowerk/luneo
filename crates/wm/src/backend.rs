//! The nested backend (W1): luneo-wm draws into a window of the host compositor (winit, GLES).
//! DRM/KMS comes with W5.

use std::time::Duration;

use smithay::backend::egl::EGLDevice;
use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::backend::renderer::ImportDma;
use smithay::backend::winit::{self, WinitEvent, WinitGraphicsBackend};
use smithay::reexports::winit::platform::wayland::WindowAttributesExtWayland;
use smithay::desktop::layer_map_for_output;
use smithay::desktop::space::render_output;
use smithay::backend::renderer::element::surface::WaylandSurfaceRenderElement;
use smithay::backend::renderer::element::solid::SolidColorRenderElement;
use smithay::backend::renderer::element::utils::RescaleRenderElement;
use smithay::backend::renderer::element::{AsRenderElements, Id, Kind};
use smithay::backend::renderer::utils::CommitCounter;
use smithay::utils::{Logical, Physical, Point, Rectangle, Scale as UScale};
use smithay::wayland::shell::wlr_layer::Layer;
use smithay::input::pointer::CursorImageStatus;
use smithay::output::{Mode, Output, PhysicalProperties, Scale, Subpixel};
use smithay::reexports::calloop::EventLoop;
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::utils::Transform;
use smithay::wayland::dmabuf::DmabufFeedbackBuilder;

use crate::state::Wm;

/// Name of luneo-wm's output in the nested backend.
pub const OUTPUT_NAME: &str = "LUNEO-1";
/// Frame pacing of the nested output (60 Hz).
const REFRESH: Duration = Duration::from_micros(16_667);
const CLEAR: [f32; 4] = [0.02, 0.02, 0.03, 1.0];

pub struct Backend {
    gfx: WinitGraphicsBackend<GlesRenderer>,
    damage: OutputDamageTracker,
    /// The last frame failed: the next one repaints everything (buffer age 0).
    full_redraw: bool,
    /// Frame callbacks wait for this timer (they go out at most once per refresh).
    frames_timer: bool,
    last_frames: Option<std::time::Instant>,
    /// Render id of the black behind a fullscreen window (kept for damage tracking).
    fs_bg: Id,
    /// Two outputs in the window (LUNEO_WM_SPLIT=2, split.rs).
    pub split: Option<crate::split::Split>,
}

impl Backend {
    pub fn renderer(&mut self) -> &mut GlesRenderer {
        self.gfx.renderer()
    }
}

/// The renderer of whichever backend runs (nested or DRM).
pub fn renderer(wm: &mut Wm) -> Option<&mut GlesRenderer> {
    if let Some(u) = wm.udev.as_mut() {
        return u.renderer();
    }
    wm.backend.as_mut().map(|b| b.renderer())
}

/// Opens the host window, creates the output and the dmabuf global, and feeds winit's events
/// into the loop.
pub fn init(wm: &mut Wm, event_loop: &mut EventLoop<'static, Wm>) -> Result<(), String> {
    // app_id luneo-wm (LUNEO_WM_APP_ID overrides it): test scripts place the window by it.
    let app_id = std::env::var("LUNEO_WM_APP_ID").unwrap_or_else(|_| "luneo-wm".into());
    let attrs = smithay::reexports::winit::window::Window::default_attributes()
        .with_inner_size(smithay::reexports::winit::dpi::LogicalSize::new(1280.0, 800.0))
        .with_title("luneo-wm")
        .with_name(app_id, "");
    let (mut gfx, events) = winit::init_from_attributes::<GlesRenderer>(attrs).map_err(|e| format!("winit: {e}"))?;
    let size = gfx.window_size();
    let scale = gfx.scale_factor();

    let output = Output::new(
        OUTPUT_NAME.into(),
        PhysicalProperties { size: (0, 0).into(), subpixel: Subpixel::Unknown, make: "luneo".into(), model: "nested".into() },
    );
    let _global = output.create_global::<Wm>(&wm.dh);
    let mode = Mode { size, refresh: 60_000 };
    output.change_current_state(Some(mode), Some(Transform::Flipped180), Some(Scale::Fractional(scale)), Some((0, 0).into()));
    output.set_preferred(mode);
    crate::screens::add(wm, output.clone());

    // linux-dmabuf v4 with feedback naming the render node: luneod's Vulkan renderer picks its
    // device from it (it refuses to start without).
    let formats = gfx.renderer().dmabuf_formats();
    let node = EGLDevice::device_for_display(gfx.renderer().egl_context().display())
        .and_then(|d| d.render_device_path())
        .ok()
        .and_then(|p| std::os::unix::fs::MetadataExt::rdev(&std::fs::metadata(p).ok()?).into());
    match node.map(|dev| DmabufFeedbackBuilder::new(dev, formats.clone()).build()) {
        Some(Ok(feedback)) => {
            wm.dmabuf_global = Some(wm.dmabuf_state.create_global_with_default_feedback::<Wm>(&wm.dh, &feedback));
        }
        _ => {
            eprintln!("luneo-wm: no render node for dmabuf feedback; linux-dmabuf v3 only");
            wm.dmabuf_global = Some(wm.dmabuf_state.create_global::<Wm>(&wm.dh, formats));
        }
    }

    let split = crate::split::wanted().then(|| crate::split::init(wm, &output, size, scale));
    wm.backend = Some(Backend {
        damage: OutputDamageTracker::from_output(&output),
        full_redraw: false,
        gfx,
        frames_timer: false,
        last_frames: None,
        fs_bg: Id::new(),
        split,
    });
    crate::split::apply(wm);

    event_loop
        .handle()
        .insert_source(events, |event, _, wm| match event {
            WinitEvent::Resized { size, scale_factor } => {
                if wm.backend.as_ref().is_some_and(|b| b.split.is_some()) {
                    crate::split::resized(wm, size, scale_factor);
                    wm.send_scale_all();
                    for o in wm.screens.iter().map(|s| s.output.clone()).collect::<Vec<_>>() {
                        crate::lock::output_changed(wm, &o);
                    }
                    wm.arrange();
                    wm.camera_dirty = true;
                    return;
                }
                let Some(output) = wm.output.clone() else { return };
                let mode = Mode { size, refresh: 60_000 };
                nested_mode(&output, mode, scale_factor);
                layer_map_for_output(&output).arrange();
                crate::screens::advertise(wm);
                if let Some(b) = wm.backend.as_mut() {
                    b.damage = OutputDamageTracker::from_output(&output);
                }
                wm.send_scale_all();
                crate::lock::output_changed(wm, &output);
                wm.arrange();
                wm.camera_dirty = true;
                crate::split::publish(wm);
            }
            WinitEvent::Input(event) => {
                if debug() {
                    eprintln!("luneo-wm: host input");
                }
                crate::input::handle(wm, event)
            }
            WinitEvent::Redraw | WinitEvent::Focus(_) => {
                if debug() {
                    eprintln!("luneo-wm: host redraw/focus");
                }
                wm.schedule_redraw()
            }
            WinitEvent::CloseRequested => wm.signal.stop(),
        })
        .map_err(|e| format!("winit source: {e}"))?;
    Ok(())
}

smithay::backend::renderer::element::render_elements! {
    pub MapElement<=GlesRenderer>;
    Surface=WaylandSurfaceRenderElement<GlesRenderer>,
    Scaled=RescaleRenderElement<WaylandSurfaceRenderElement<GlesRenderer>>,
    Solid=SolidColorRenderElement,
    Tiled=crate::worldsurf::Tile,
    Win=crate::look::Clip,
    ScaledWin=RescaleRenderElement<crate::look::Clip>,
    Ghost=crate::look::Clip<smithay::backend::renderer::element::texture::TextureRenderElement<smithay::backend::renderer::gles::GlesTexture>>,
}

/// Renders the output if anything changed, then lets the clients draw their next frame. During a
/// flight every frame moves the camera and asks for the next one.
/// LUNEO_WM_DEBUG=1: log every frame and host event (idle hunting).
pub fn debug() -> bool {
    static D: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *D.get_or_init(|| std::env::var_os("LUNEO_WM_DEBUG").is_some())
}

pub fn render(wm: &mut Wm) {
    crate::look::tick(wm);
    crate::look::update_dimmed(wm);
    if wm.udev.is_some() {
        crate::udev::render(wm);
        return;
    }
    let Some(output) = wm.output.clone() else { return };
    if wm.lock.locked && !crate::lock::may_try(wm, None) {
        // A failed locked frame waits out its backoff (lock::retry renders it then).
        return;
    }
    if debug() {
        eprintln!("luneo-wm: render +{} ms", wm.start.elapsed().as_millis());
    }
    if wm.camera.flying() {
        if !wm.anim_timer && wm.frame_start.is_none_or(|t| t.elapsed() > REFRESH * 2) {
            // A flight starts: its beat starts now.
            wm.frame_start = Some(std::time::Instant::now());
        }
        wm.camera_frame();
    } else {
        wm.frame_start = None;
    }
    let split_elems = if wm.backend.as_ref().is_some_and(|b| b.split.is_some()) {
        let Some(b) = wm.backend.as_mut() else { return };
        let renderer: *mut GlesRenderer = b.gfx.renderer();
        // SAFETY: as below.
        let renderer = unsafe { &mut *renderer };
        Some(crate::split::elements(wm, renderer))
    } else {
        None
    };
    let map_elems = if split_elems.is_none() && wm.lock.locked {
        let Some(b) = wm.backend.as_mut() else { return };
        let renderer: *mut GlesRenderer = b.gfx.renderer();
        // SAFETY: as below.
        let renderer = unsafe { &mut *renderer };
        Some(crate::lock::elements(wm, renderer, &output).into_iter().map(crate::udev::DrmElement::from).collect())
    } else if split_elems.is_none() {
        let Some(b) = wm.backend.as_mut() else { return };
        let renderer: *mut GlesRenderer = b.gfx.renderer();
        let bg = b.fs_bg.clone();
        // SAFETY: the renderer lives in wm.backend, which the element builders don't touch.
        let renderer = unsafe { &mut *renderer };
        // The map, a fullscreen window or the world, zoomed (set_zoom) when it is: as on DRM.
        Some(crate::udev::elements(wm, renderer, &output, true, bg, false))
    } else {
        None
    };
    let Some(b) = wm.backend.as_mut() else { return };
    let age = if b.full_redraw { 0 } else { b.gfx.buffer_age().unwrap_or(0) };
    let mut render_failed = false;
    let mut states = Default::default();
    let damage = {
        let Ok((renderer, mut fb)) = b.gfx.bind() else {
            b.full_redraw = true;
            if wm.lock.locked {
                crate::lock::frame(wm, None, crate::lock::Frame::Failed);
            }
            return;
        };
        let res = match (&split_elems, &map_elems, b.split.as_mut()) {
            (Some(elems), _, Some(split)) => {
                split.damage.render_output(renderer, &mut fb, age, elems, CLEAR).map(|r| (r.damage.cloned(), r.states))
            }
            (_, Some(elems), _) => {
                b.damage.render_output(renderer, &mut fb, age, elems, CLEAR).map(|r| (r.damage.cloned(), r.states))
            }
            _ => render_output::<_, WaylandSurfaceRenderElement<GlesRenderer>, _, _>(
                &output,
                renderer,
                &mut fb,
                1.0,
                age,
                [&wm.space],
                &[],
                &mut b.damage,
                CLEAR,
            )
            .map(|r| (r.damage.cloned(), r.states)),
        };
        match res {
            Ok((d, s)) => {
                states = s;
                d
            }
            Err(e) => {
                eprintln!("luneo-wm: render failed: {e:?}");
                render_failed = true;
                None
            }
        }
    };
    let outcome = match &damage {
        Some(damage) => match b.gfx.submit(Some(damage)) {
            Ok(()) => crate::lock::Frame::Queued,
            Err(e) => {
                eprintln!("luneo-wm: submit failed: {e}");
                crate::lock::Frame::Failed
            }
        },
        None if render_failed => crate::lock::Frame::Failed,
        None => crate::lock::Frame::Unchanged,
    };
    if outcome == crate::lock::Frame::Queued {
        presented(wm, &states);
    }
    let Some(b) = wm.backend.as_mut() else { return };
    // After a failure the damage trackers think the failed frame is on screen: repaint all.
    b.full_redraw = outcome == crate::lock::Frame::Failed;
    if wm.lock.locked {
        // One picture holds every output here.
        crate::lock::frame(wm, None, outcome);
    }
    if (wm.camera.flying() || crate::look::animating(wm)) && !wm.anim_timer {
        // The next flight frame one refresh after this one started (a fixed beat: render time
        // doesn't add up into late frames).
        wm.anim_timer = true;
        let now = std::time::Instant::now();
        let next = wm.frame_start.map_or(now + REFRESH, |t| t + REFRESH);
        let wait = next.saturating_duration_since(now);
        wm.frame_start = Some(next.max(now));
        let _ = wm.handle.insert_source(Timer::from_duration(wait), |_, _, wm| {
            wm.anim_timer = false;
            wm.schedule_redraw();
            TimeoutAction::Drop
        });
    }
    let Some(b) = wm.backend.as_mut() else { return };
    // The host swaps without vsync: clients are paced at the refresh rate here, so one that
    // commits all the time cannot spin the loop.
    if b.frames_timer {
        return;
    }
    let wait = b.last_frames.map_or(Duration::ZERO, |t| REFRESH.saturating_sub(t.elapsed()));
    if wait.is_zero() {
        b.last_frames = Some(std::time::Instant::now());
        send_frames(wm);
        return;
    }
    b.frames_timer = true;
    let _ = wm.handle.insert_source(Timer::from_duration(wait), |_, _, wm| {
        if let Some(b) = wm.backend.as_mut() {
            b.frames_timer = false;
            b.last_frames = Some(std::time::Instant::now());
        }
        send_frames(wm);
        TimeoutAction::Drop
    });
}

/// Nested: the frame went to the host, which swaps without telling when it is shown: the
/// surfaces it drew hear "presented" now (no vsync, no hardware clock; A-10, present.rs).
fn presented(wm: &mut Wm, states: &smithay::backend::renderer::element::RenderElementStates) {
    use smithay::reexports::wayland_protocols::wp::presentation_time::server::wp_presentation_feedback::Kind;
    let outputs: Vec<Output> = wm.screens.iter().map(|s| s.output.clone()).collect();
    wm.present_seq += 1;
    let now = smithay::utils::Clock::<smithay::utils::Monotonic>::new().now();
    for o in &outputs {
        let mut fb = crate::present::take(wm, o, states);
        fb.presented(now, smithay::wayland::presentation::Refresh::fixed(REFRESH), wm.present_seq, Kind::empty());
    }
}

/// A nested output's one mode becomes `mode` (the host window's size, A-09): the former size
/// leaves the mode list, so a client binding wl_output later sees only the current one. Clients
/// bound before keep the old modes (the protocol can't take a mode back); `current` marks the
/// right one.
pub fn nested_mode(output: &Output, mode: Mode, scale: f64) {
    if let Some(old) = output.current_mode().filter(|m| *m != mode) {
        output.delete_mode(old);
    }
    output.change_current_state(Some(mode), None, Some(Scale::Fractional(scale)), None);
    output.set_preferred(mode);
}

/// A window's surfaces drawn at `zoom` around its top-left `at`.
fn scaled(
    elems: Vec<WaylandSurfaceRenderElement<GlesRenderer>>,
    at: Point<i32, Physical>,
    zoom: f64,
) -> impl Iterator<Item = MapElement> {
    elems.into_iter().map(move |e| MapElement::from(RescaleRenderElement::from_element(e, at, zoom)))
}

/// The render id of a workspace's card on the map (kept, so damage tracking sees the same card).
fn card_id(map: &Option<crate::map::MapState>, ws: u32) -> Id {
    map.as_ref().and_then(|m| m.card_ids.lock().unwrap().entry(ws).or_insert_with(Id::new).clone().into()).unwrap_or_else(Id::new)
}

/// A fullscreen window on screen, front to back: overlay layers, the window (its popups), black
/// behind it. Nothing else is drawn: W5's direct scanout hooks in here (one opaque surface of
/// output size and no overlay surface: put its buffer on the primary plane instead of composing).
pub fn fullscreen_elements(wm: &mut Wm, renderer: &mut GlesRenderer, bg: Id) -> Vec<MapElement> {
    let Some(output) = wm.output.clone() else { return Vec::new() };
    let os = output.current_scale().fractional_scale();
    let mut out: Vec<MapElement> = Vec::new();
    {
        let layers = layer_map_for_output(&output);
        for layer in crate::layers::stack(&layers, Layer::Overlay, &wm.mapped_layers).iter().rev() {
            let Some(geo) = layers.layer_geometry(layer) else { continue };
            let loc = geo.loc.to_physical_precise_round(os);
            out.extend(
                layer
                    .render_elements::<WaylandSurfaceRenderElement<GlesRenderer>>(renderer, loc, UScale::from(os), 1.0)
                    .into_iter()
                    .map(MapElement::from),
            );
        }
    }
    let Some(out_geo) = wm.space.output_geometry(&output) else { return out };
    let Some(w) = wm.fullscreen_shown() else { return out };
    let window = w.window.clone();
    let loc = wm.space.element_location(&window).unwrap_or_default() - window.geometry().loc - out_geo.loc;
    let at = loc.to_physical_precise_round(os);
    out.extend(
        window
            .render_elements::<WaylandSurfaceRenderElement<GlesRenderer>>(renderer, at, UScale::from(os), 1.0)
            .into_iter()
            .map(MapElement::from),
    );
    let size = out_geo.size.to_physical_precise_round(os);
    let rect = Rectangle::new((0, 0).into(), size);
    out.push(MapElement::from(SolidColorRenderElement::new(bg, rect, CommitCounter::default(), [0.0, 0.0, 0.0, 1.0], Kind::Unspecified)));
    out
}

/// Layer surfaces' elements, front to back: (overlay and top, bottom and background).
fn layer_elements(wm: &Wm, output: &Output, renderer: &mut GlesRenderer, os: f64) -> (Vec<MapElement>, Vec<MapElement>) {
    // The layer map is a lock: take the layer elements, then let go of it (zone() and
    // to_screen() take it again).
    let layers = layer_map_for_output(output);
    let mut collect = |which: &[Layer]| {
        let mut v: Vec<MapElement> = Vec::new();
        for &l in which {
            for layer in crate::layers::stack(&layers, l, &wm.mapped_layers).iter().rev() {
                let Some(geo) = layers.layer_geometry(layer) else { continue };
                let loc = geo.loc.to_physical_precise_round(os);
                v.extend(
                    layer
                        .render_elements::<WaylandSurfaceRenderElement<GlesRenderer>>(renderer, loc, UScale::from(os), 1.0)
                        .into_iter()
                        .map(MapElement::from),
                );
            }
        }
        v
    };
    (collect(&[Layer::Overlay, Layer::Top]), collect(&[Layer::Bottom, Layer::Background]))
}

/// The desktop with world surfaces (W3), front to back: top layers, world surfaces above the
/// windows, the windows, those below, the sky, bottom layers. Windows and world surfaces share
/// the output's integer place in the world, so they move together pixel-exact. Every output at
/// rest (udev, the split test bed) draws this way while world surfaces exist.
pub fn world_elements(wm: &mut Wm, renderer: &mut GlesRenderer, output: &Output) -> Vec<MapElement> {
    let os = output.current_scale().fractional_scale();
    let Some(out_geo) = wm.space.output_geometry(output) else { return Vec::new() };
    let (top, bottom) = layer_elements(wm, output, renderer, os);
    let (above, below, sky) = crate::worldsurf::elements(wm, renderer, output, crate::worldsurf::Proj::Rest(out_geo.loc));
    let mut out = top;
    out.extend(above);
    out.extend(crate::look::ghost_elements(wm, renderer, out_geo.loc, os).into_iter().map(MapElement::from));
    let windows: Vec<smithay::desktop::Window> = wm.space.elements().rev().cloned().collect();
    for window in &windows {
        let Some(loc) = wm.space.element_location(window) else { continue };
        let at = (loc - window.geometry().loc - out_geo.loc).to_physical_precise_round(os);
        // Out of view: nothing to draw (as Smithay's space leaves them out). With popups: a menu
        // reaching onto the next output is drawn there too.
        let mut bbox = window.bbox_with_popups();
        // Its header (R3) lies above it.
        let hh = wm.win_by_window(window).map_or(0, |w| wm.header_h(w));
        bbox.loc.y -= hh;
        bbox.size.h += hh;
        if !Rectangle::new(loc - window.geometry().loc + bbox.loc, bbox.size).overlaps(out_geo) {
            continue;
        }
        out.extend(crate::look::window_elements(wm, renderer, window, at, os).into_iter().map(MapElement::from));
    }
    out.extend(below);
    out.extend(sky);
    out.extend(bottom);
    out
}

/// What the map shows, front to back: top layers, a window being carried, world surfaces above
/// the windows, the windows small and live, those below, a card under each workspace with
/// windows (and the shown one), the sky,
/// bottom layers.
pub fn map_elements(wm: &mut Wm, renderer: &mut GlesRenderer) -> Vec<MapElement> {
    let Some(output) = wm.output.clone() else { return Vec::new() };
    let os = output.current_scale().fractional_scale();
    let zoom = wm.camera.view.zoom;
    let mut out: Vec<MapElement> = Vec::new();
    let (top, bottom) = layer_elements(wm, &output, renderer, os);
    let origin = crate::map::to_world(wm, Point::from((0.0, 0.0)));
    let (above, below, sky) = crate::worldsurf::elements(wm, renderer, &output, crate::worldsurf::Proj::Map { zoom, origin });
    out.extend(top);
    let phys = |p: Point<f64, Logical>| Point::<i32, Physical>::from(((p.x * os).round() as i32, (p.y * os).round() as i32));
    let drag = wm.map.as_ref().and_then(|m| m.drag.as_ref()).filter(|d| d.moved).and_then(|d| d.win.map(|w| (w, d.grab)));
    if let Some((id, grab)) = drag {
        if let Some(w) = wm.win(id) {
            let world = crate::map::to_world(wm, wm.pointer_screen) + grab - w.window.geometry().loc.to_f64();
            let at = phys(crate::map::to_screen(wm, world));
            out.extend(scaled(w.window.render_elements(renderer, at, UScale::from(os), 0.9), at, zoom));
        }
    }
    let windows: Vec<smithay::desktop::Window> = wm.space.elements().rev().cloned().collect();
    {
    }
    out.extend(above);
    for window in &windows {
        if drag.is_some_and(|(id, _)| wm.win(id).is_some_and(|w| &w.window == window)) {
            continue;
        }
        let Some(loc) = wm.space.element_location(window) else { continue };
        let world = (loc - window.geometry().loc).to_f64();
        let at = phys(crate::map::to_screen(wm, world));
        let elems = crate::look::window_elements(wm, renderer, window, at, os);
        out.extend(elems.into_iter().map(move |e| MapElement::from(RescaleRenderElement::from_element(e, at, zoom))));
    }
    out.extend(below);
    if wm.map.is_some() {
        let pad = crate::map::CARD_PAD;
        let selected = wm.map.as_ref().map_or(0, |m| m.selected);
        let occupied = wm.ws.occupied();
        let cards = occupied.iter().copied().chain(wm.ws_now.filter(|n| !occupied.contains(n)));
        for id in cards {
            let Some(w) = wm.ws.get(id) else { continue };
            let b = w.bounds();
            let i = occupied.iter().position(|o| *o == id).unwrap_or(usize::MAX);
            let tl = crate::map::to_screen(wm, Point::from((b.x - pad, b.y - pad)));
            let br = crate::map::to_screen(wm, Point::from((b.x + b.w + pad, b.y + b.h + pad)));
            let (p0, p1) = (phys(tl), phys(br));
            let rect = Rectangle::new(p0, (p1.x - p0.x, p1.y - p0.y).into());
            let id = card_id(&wm.map, w.id);
            let color = if i == selected { [0.13, 0.14, 0.18, 1.0] } else { [0.075, 0.08, 0.10, 1.0] };
            out.push(MapElement::from(SolidColorRenderElement::new(id, rect, CommitCounter::default(), color, Kind::Unspecified)));
        }
    }
    out.extend(sky);
    out.extend(bottom);
    out
}

/// Rendering is possible now (an output, an active session).
pub fn can_render(wm: &Wm) -> bool {
    if wm.udev.is_some() {
        return crate::udev::can_render(wm);
    }
    wm.output.is_some()
}

fn send_frames(wm: &mut Wm) {
    let outputs: Vec<Output> = wm.screens.iter().map(|s| s.output.clone()).collect();
    for o in &outputs {
        crate::lock::send_frames(wm, o);
    }
    if wm.screens.len() > 1 {
        // Several outputs (split test bed): each one's windows, as on DRM.
        let outputs: Vec<Output> = wm.screens.iter().map(|s| s.output.clone()).collect();
        for o in &outputs {
            crate::screens::send_frames(wm, o);
        }
        return;
    }
    let Some(output) = wm.output.clone() else { return };
    let now = wm.start.elapsed();
    let throttle = Some(Duration::from_millis(995));
    // Windows out of view (other workspaces) draw about once a second; in the map all are in view.
    let view = wm.space.output_geometry(&output).unwrap_or_default();
    let all = wm.map.is_some() || wm.camera.view.zoom < 1.0;
    // Under a fullscreen window nothing else is seen.
    let fs = wm.fullscreen_shown().map(|w| w.window.clone());
    let mut released = crate::games::Released::for_output(&output);
    for window in wm.space.elements() {
        let seen = match &fs {
            Some(f) => f == window,
            None => all || wm.space.element_bbox(window).is_some_and(|b| b.overlaps(view)),
        };
        window.send_frame(&output, now, throttle, |_, _| seen.then(|| output.clone()));
        if let Some(s) = smithay::wayland::seat::WaylandFocus::wl_surface(window) {
            released.tree(&s, now, seen);
        }
    }
    crate::worldsurf::send_frames(wm, &output, now, view, all, &mut released);
    let map = layer_map_for_output(&output);
    for layer in map.layers() {
        layer.send_frame(&output, now, throttle, |_, _| Some(output.clone()));
        released.tree(layer.wl_surface(), now, true);
    }
    drop(map);
    released.flush(wm);
}

/// Shows the cursor a client asked for on the host window (W1: named cursors only).
pub fn apply_cursor(wm: &mut Wm) {
    if wm.udev.is_some() {
        // luneo-wm draws the cursor itself on DRM outputs.
        wm.schedule_redraw();
        return;
    }
    let Some(b) = wm.backend.as_ref() else { return };
    let window = b.gfx.window();
    match &wm.cursor {
        CursorImageStatus::Hidden => window.set_cursor_visible(false),
        CursorImageStatus::Named(icon) => {
            window.set_cursor_visible(true);
            window.set_cursor(*icon);
        }
        CursorImageStatus::Surface(_) => {
            window.set_cursor_visible(true);
            window.set_cursor(smithay::input::pointer::CursorIcon::Default);
        }
    }
}
