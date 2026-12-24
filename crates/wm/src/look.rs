//! luneo.toml `[look]` (W8): gaps between tiles (wspaces.rs), rounded window corners, a window
//! darkened behind its modal dialog, windows fading in and out; `[focus]` (B-152): windows without
//! the focus grey and/or darker (fullscreen ones keep their colours), the window that gets the
//! focus lights up for `flash_ms`. The change is instant (2026-12-16).
//!
//! Corners, dimming, grey and the flash are one texture shader over a window's surfaces (`Clip`):
//! it cuts the surfaces to the window geometry with rounded corners and recolours them. A window
//! that needs none of it keeps Smithay's own shader (and direct scanout). Fading is the elements' alpha; a
//! closing window's last texture (kept while it is drawn, `Last`: a client that quits takes its
//! buffers along first) fades out where it was (`Ghost`). Nothing here animates
//! at rest: fades ask for frames only while they run.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use smithay::backend::renderer::element::surface::{WaylandSurfaceRenderElement, render_elements_from_surface_tree};
use smithay::backend::renderer::element::texture::TextureRenderElement;
use smithay::backend::renderer::element::{Element, Id, Kind, RenderElement, UnderlyingStorage};
use smithay::backend::renderer::gles::{GlesRenderer, GlesTexProgram, GlesTexture, UniformName, UniformType};
use smithay::backend::renderer::utils::{CommitCounter, DamageSet, OpaqueRegions, with_renderer_surface_state};
use smithay::backend::renderer::{ContextId, Renderer};
use smithay::desktop::{PopupManager, Window};
use smithay::utils::{Buffer, Logical, Physical, Point, Rectangle, Scale, Size, Transform};

use crate::gfx::Gfx;
use crate::state::Wm;

/// The fragment shader: Smithay's texture shader plus the rounded clip and the dimming.
const SHADER: &str = r#"
#version 100
//_DEFINES_
#if defined(EXTERNAL)
#extension GL_OES_EGL_image_external : require
#endif
precision mediump float;
#if defined(EXTERNAL)
uniform samplerExternalOES tex;
#else
uniform sampler2D tex;
#endif
uniform float alpha;
varying vec2 v_coords;
#if defined(DEBUG_FLAGS)
uniform float tint;
#endif
// The window geometry in framebuffer pixels (gl_FragCoord): x0, y0, x1, y1.
uniform vec4 clip;
uniform float radius;
uniform float dim;
uniform float gray;
uniform float light;

void main() {
    vec4 color = texture2D(tex, v_coords);
#if defined(NO_ALPHA)
    color = vec4(color.rgb, 1.0);
#endif
    // Premultiplied: grey keeps the luma, the flash goes towards white as far as alpha reaches.
    float luma = dot(color.rgb, vec3(0.2126, 0.7152, 0.0722));
    color.rgb = mix(color.rgb, vec3(luma), gray);
    color.rgb *= 1.0 - dim;
    color.rgb = mix(color.rgb, vec3(color.a), light);
    // Distance outside the rounded rectangle (negative inside), half a pixel of antialiasing.
    vec2 p = gl_FragCoord.xy;
    vec2 c = clamp(p, clip.xy + radius, clip.zw - radius);
    float d = length(p - c) - radius;
    color *= alpha * clamp(0.5 - d, 0.0, 1.0);
#if defined(DEBUG_FLAGS)
    if (tint == 1.0)
        color = vec4(0.0, 0.2, 0.0, 0.2) + color * 0.8;
#endif
    gl_FragColor = color;
}
"#;

#[derive(Default)]
pub struct Look {
    program: Option<(ContextId<GlesTexture>, GlesTexProgram)>,
    /// Render ids of clipped surfaces, per window and surface, with the look they were drawn
    /// with: a new look (dimmed, another radius) is a new id, so damage tracking redraws them.
    /// Per window: (Smithay's surface id, our id, look key); rebuilt at each draw, so ids of
    /// surfaces no longer drawn (a destroyed subsurface) go away.
    ids: HashMap<u32, Vec<(Id, Id, (u32, u32, u32, u32))>>,
    /// Windows fading in: since when.
    fades: HashMap<u32, Instant>,
    /// Each window's last drawn picture (its main surface): what fades out when it closes. A
    /// client that quits takes its buffers along before luneo-wm hears the window is gone.
    last: HashMap<u32, Last>,
    ghosts: Vec<Ghost>,
    /// The window lit by the focus flash, and since when.
    flash: Option<(u32, Instant)>,
    /// Drawing on the CPU (Pixman, B-141): no fades, grey or flash.
    pub cpu: bool,
    /// Window shadows (GLES only).
    pub shadows: crate::shadow::Shadows,
    /// The focused window's frame, top line and the soft focus change (GLES only).
    pub focus: crate::focusfx::FocusFx,
    /// Blur behind luneo's surfaces and windows with a blur rule (GLES only).
    pub blur: crate::blur::Blur,
    /// Windows sliding to the place the layout gave them: where from (relative to it), since when.
    slides: HashMap<u32, (Point<f64, Logical>, Instant)>,
}

/// A window's main surface as last drawn: the texture (shared with Smithay's surface state, no
/// copy) and how it was placed.
#[derive(Clone)]
struct Last {
    texture: GlesTexture,
    context: ContextId<GlesTexture>,
    src: Rectangle<f64, Logical>,
    dst: Size<i32, Logical>,
    scale: i32,
    transform: Transform,
    /// The surface's top-left relative to the window geometry's.
    offset: Point<i32, Logical>,
    geo: Size<i32, Logical>,
}

/// A closed window fading out where it was.
struct Ghost {
    id: Id,
    last: Last,
    /// Top-left of its geometry in the world.
    at: Point<i32, Logical>,
    radius: f64,
    start: Instant,
}

/// `[look]` changed (reload).
pub fn config_changed(wm: &mut Wm, old: &luneo_wmconf::Look) {
    let new = wm.conf.cur.look.clone();
    let shape = |l: &luneo_wmconf::Look| {
        (l.gap, l.gap_out, l.layout.clone(), l.single.clone(), l.single_min_aspect.to_bits(), l.single_margin, l.header.clone())
    };
    if shape(old) != shape(&new) {
        wm.relayout();
    }
    if old.header != new.header {
        crate::headers::mode_changed(wm);
    }
    if fade_time(wm).is_none() {
        // No fade-out any more: let go of the kept textures.
        forget_fades(wm);
    }
    wm.schedule_redraw();
}

fn fade_time(wm: &Wm) -> Option<Duration> {
    let l = &wm.conf.cur.look;
    (!wm.look.cpu && l.fade && l.fade_ms > 0).then(|| Duration::from_millis(l.fade_ms as u64))
}

/// A window was placed: it fades in (not a fullscreen one: games and videos come at once).
pub fn mapped(wm: &mut Wm, id: u32) {
    if fade_time(wm).is_some() && wm.win(id).is_some_and(|w| !w.fullscreen) {
        wm.look.fades.insert(id, Instant::now());
    }
}

/// Windows slide to new places (`[look] slide_ms`).
pub fn slides(wm: &Wm) -> bool {
    slide_time(wm).is_some()
}

fn slide_time(wm: &Wm) -> Option<Duration> {
    let l = &wm.conf.cur.look;
    (!wm.look.cpu && l.slide_ms > 0).then(|| Duration::from_millis(l.slide_ms as u64))
}

fn zoom(wm: &Wm) -> f64 {
    if wm.look.cpu { 1.0 } else { wm.conf.cur.look.fade_zoom.clamp(0.5, 1.0) }
}

/// Where a sliding window is drawn now, relative to its place.
fn slide_off(s: &(Point<f64, Logical>, Instant), d: Duration) -> Point<f64, Logical> {
    let t = (s.1.elapsed().as_secs_f64() / d.as_secs_f64()).clamp(0.0, 1.0);
    s.0.upscale(1.0 - crate::camera::ease_out(t))
}

/// The layout moved window `id` from `old` to `new` (world): it slides there, from where it is
/// drawn now. Not while the pointer carries or resizes a window (it follows the pointer), not for
/// fullscreen windows, not across outputs (another workspace, another monitor).
pub fn moved(wm: &mut Wm, id: u32, old: Point<i32, Logical>, new: Point<i32, Logical>) {
    let Some(d) = slide_time(wm) else { return };
    if wm.drag.is_some() || wm.win(id).is_none_or(|w| w.fullscreen || w.pseudo_fs) {
        wm.look.slides.remove(&id);
        return;
    }
    let same = wm.screens.iter().filter_map(|s| wm.space.output_geometry(&s.output)).any(|g| g.contains(old) && g.contains(new));
    if !same {
        wm.look.slides.remove(&id);
        return;
    }
    let now = wm.look.slides.get(&id).map_or_else(Point::default, |s| slide_off(s, d));
    wm.look.slides.insert(id, ((old - new).to_f64() + now, Instant::now()));
    wm.schedule_redraw();
}

/// How window `id` is drawn now: its offset from its place (sliding) and its size (1: as it is;
/// less while it opens).
pub fn motion(wm: &Wm, id: u32) -> (Point<f64, Logical>, f64) {
    let off = match (wm.look.slides.get(&id), slide_time(wm)) {
        (Some(s), Some(d)) => slide_off(s, d),
        _ => Point::default(),
    };
    let z = zoom(wm);
    let k = if z < 1.0 && wm.look.fades.contains_key(&id) { z + (1.0 - z) * crate::camera::ease_out(alpha_in(wm, id) as f64) } else { 1.0 };
    (off, k)
}

/// Fades or slides are running: every output that shows one renders each frame until they end.
pub fn animating(wm: &Wm) -> bool {
    !wm.look.fades.is_empty() || !wm.look.ghosts.is_empty() || !wm.look.slides.is_empty() || crate::focusfx::animating(wm)
}

/// Drops finished fades (once per frame, before the elements are built).
pub fn tick(wm: &mut Wm) {
    tick_slides(wm);
    crate::focusfx::tick(wm);
    let Some(d) = fade_time(wm) else {
        forget_fades(wm);
        return;
    };
    // A finished fade is dropped before the frame: without one the window draws at its end value
    // (alpha 1, a ghost gone), so that frame is the last one (a longer tail drew frames that
    // changed nothing: frame audit B-195).
    wm.look.fades.retain(|_, t| t.elapsed() < d);
    wm.look.ghosts.retain(|g| g.start.elapsed() < d);
}

/// Drops finished slides (with the fades, once per frame).
fn tick_slides(wm: &mut Wm) {
    match slide_time(wm) {
        Some(d) if wm.drag.is_none() => wm.look.slides.retain(|_, s| s.1.elapsed() < d),
        _ => wm.look.slides.clear(),
    }
}

fn forget_fades(wm: &mut Wm) {
    wm.look.fades.clear();
    wm.look.ghosts.clear();
    wm.look.last.clear();
}

pub(crate) fn alpha_in(wm: &Wm, id: u32) -> f32 {
    match (wm.look.fades.get(&id), fade_time(wm)) {
        (Some(t), Some(d)) => (t.elapsed().as_secs_f32() / d.as_secs_f32()).clamp(0.0, 1.0),
        _ => 1.0,
    }
}

/// The windows darkened behind a modal dialog of theirs (`[look]` dim_modal).
pub fn update_dimmed(wm: &mut Wm) {
    let on = wm.conf.cur.look.dim_modal;
    let parents: Vec<u32> = if on {
        wm.wins
            .iter()
            .filter(|w| w.modal && w.placed)
            .filter_map(|w| crate::xwm::parent_id(wm, &w.window))
            .collect()
    } else {
        Vec::new()
    };
    let mut changed = false;
    for w in &mut wm.wins {
        let d = parents.contains(&w.id);
        changed |= w.dimmed != d;
        w.dimmed = d;
    }
    if changed {
        wm.schedule_redraw();
    }
}

/// The shader, compiled once per GL context.
pub(crate) fn program(wm: &mut Wm, renderer: &mut GlesRenderer) -> Option<GlesTexProgram> {
    let ctx = renderer.context_id();
    if let Some((c, p)) = &wm.look.program {
        if *c == ctx {
            return Some(p.clone());
        }
    }
    let uniforms = [
        UniformName::new("clip", UniformType::_4f),
        UniformName::new("radius", UniformType::_1f),
        UniformName::new("dim", UniformType::_1f),
        UniformName::new("gray", UniformType::_1f),
        UniformName::new("light", UniformType::_1f),
    ];
    match renderer.compile_custom_texture_shader(SHADER, &uniforms) {
        Ok(p) => {
            wm.look.program = Some((ctx, p.clone()));
            Some(p)
        }
        Err(e) => {
            eprintln!("luneo-wm: corner shader: {e}");
            None
        }
    }
}

/// A window's elements, front to back (popups, then its surfaces), with its surface tree's top-left
/// at `at` (physical, output-relative): rounded and dimmed as `[look]` says, faded in.
pub fn window_elements<R: Gfx>(
    wm: &mut Wm,
    renderer: &mut R,
    window: &Window,
    at: Point<i32, Physical>,
    os: f64,
) -> Vec<Clip<WaylandSurfaceRenderElement<R>>> {
    use smithay::wayland::seat::WaylandFocus;
    // X windows as Wayland ones (W10a); one without its surface yet draws nothing.
    let Some(surface) = window.wl_surface().map(|s| s.into_owned()) else {
        return window.render_elements_plain(renderer, at, os);
    };
    let win = wm.win_by_window(window).map(|w| (w.id, w.fullscreen, w.dimmed));
    let (id, fullscreen, dimmed) = win.unwrap_or((0, false, false));
    let alpha = alpha_in(wm, id);
    let tone = if R::EFFECTS { tone(wm, id, fullscreen) } else { Tone { dark: tone(wm, id, fullscreen).dark, ..Tone::default() } };
    let look = &wm.conf.cur.look;
    let radius = if fullscreen { 0.0 } else { look.rounding as f64 * os };
    let modal = if dimmed { look.dim_strength as f32 } else { 0.0 };
    let dim = 1.0 - (1.0 - modal) * (1.0 - tone.dark);
    let surface = &surface;
    let geo = window.geometry();
    let mut out: Vec<Clip<WaylandSurfaceRenderElement<R>>> = PopupManager::popups_for_surface(surface)
        .flat_map(|(popup, offset)| {
            let offset = (geo.loc + offset - popup.geometry().loc).to_physical_precise_round(os);
            render_elements_from_surface_tree(renderer, popup.wl_surface(), at + offset, os, alpha, Kind::Unspecified)
        })
        .map(Clip::plain)
        .collect::<Vec<_>>();
    let mut elems: Vec<WaylandSurfaceRenderElement<R>> =
        render_elements_from_surface_tree(renderer, surface, at, os, alpha, Kind::Unspecified);
    // Its header (R3) right above the window geometry, in the same frame: one clip for both, so
    // the header's top corners are rounded and the content's top ones square.
    let header = (id != 0).then(|| wm.header_of(id)).flatten();
    let hh = header.as_ref().map_or(0, |(_, r)| r.size.h.max(0)).min(wm.win(id).map_or(0, |w| wm.header_h(w)));
    if let Some((hs, _)) = header.as_ref().filter(|_| hh > 0) {
        let hat = at + Point::<i32, Logical>::from((geo.loc.x, geo.loc.y + wm.header_dy(hh))).to_physical_precise_round(os);
        let bar = render_elements_from_surface_tree(renderer, hs, hat, os, alpha, Kind::Unspecified);
        // Over the window's top (hidden mode) it must lie in front of the content.
        if wm.header_over() {
            elems.splice(0..0, bar);
        } else {
            elems.extend(bar);
        }
    }
    // The frame (clip, rounding) takes in the header only when it sits above the window.
    let hh = if wm.header_over() { 0 } else { hh };
    if id != 0 {
        R::remember(wm, renderer, id, window);
    }
    // Without a window of ours (id 0) there is nothing to key ids by: drawn plain.
    if (radius <= 0.0 && dim <= 0.0 && tone.gray <= 0.0 && tone.light <= 0.0) || id == 0 {
        wm.look.ids.remove(&id);
        out.extend(elems.into_iter().map(Clip::plain));
        return out;
    }
    // Without the shader (Pixman, or it failed to compile): corners as a staircase, dimming as a veil.
    let program = R::shade_program(wm, renderer);
    let frame_loc = Point::<i32, Logical>::from((geo.loc.x, geo.loc.y - hh));
    let frame_size = Size::<i32, Logical>::from((geo.size.w, geo.size.h + hh));
    let geo_phys = Rectangle::new(at + frame_loc.to_physical_precise_round(os), frame_size.to_physical_precise_round(os));
    // Logical radius: a window drawn on outputs of different scales keeps its ids.
    let key = ((radius / os * 16.0).round() as u32, (dim * 1000.0) as u32, (tone.gray * 1000.0) as u32, (tone.light * 1000.0) as u32);
    let before = wm.look.ids.remove(&id).unwrap_or_default();
    let mut now = Vec::with_capacity(elems.len());
    for e in elems {
        // Smithay's id names the surface.
        let sid = e.id().clone();
        let cid = match before.iter().find(|(s, _, k)| *s == sid && *k == key) {
            Some((_, i, _)) => i.clone(),
            None => Id::new(),
        };
        now.push((sid, cid.clone(), key));
        let own = e.geometry(Scale::from(os));
        out.push(Clip {
            inner: e,
            look: Some(Shade {
                id: cid,
                own,
                clip: geo_phys,
                radius: radius as f32,
                dim,
                gray: tone.gray,
                light: tone.light,
                program: program.clone(),
            }),
        });
    }
    wm.look.ids.insert(id, now);
    out
}

/// How `[focus]` recolours a window: grey and darker without the focus, light while it flashes.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Tone {
    gray: f32,
    dark: f32,
    light: f32,
}

/// The window that shows its colours: the focused one, else the last focused (the keyboard on
/// the panel or a layer keeps it in colour).
pub(crate) fn coloured(wm: &Wm) -> Option<u32> {
    wm.focused.or_else(|| wm.history.last().copied())
}

fn tone(wm: &Wm, id: u32, fullscreen: bool) -> Tone {
    let f = &wm.conf.cur.focus;
    if id == 0 || fullscreen {
        return Tone::default();
    }
    let coloured = coloured(wm) == Some(id);
    // Softly in and out of colour while the focus moves (focusfx.rs).
    let off = 1.0 - crate::focusfx::weight(wm, id, coloured);
    let lit = coloured && wm.look.flash.is_some_and(|(w, t)| w == id && t.elapsed() < flash_time(wm));
    Tone {
        gray: f.gray.min(100) as f32 / 100.0 * off,
        dark: f.dark.min(100) as f32 / 100.0 * off,
        light: if lit { f.flash_pct.min(100) as f32 / 100.0 } else { 0.0 },
    }
}

fn flash_time(wm: &Wm) -> Duration {
    Duration::from_millis(wm.conf.cur.focus.flash_ms.max(30) as u64)
}

/// The keyboard went to window `id` (`prev`: the window in colour before): colours change at the
/// next frame, a window new in colour flashes (not after the panel gave the keyboard back).
pub fn focus_changed(wm: &mut Wm, id: u32, prev: Option<u32>) {
    crate::focusfx::focus_changed(wm, id, prev);
    let f = &wm.conf.cur.focus;
    if prev == Some(id) || !f.flash || f.flash_pct == 0 || wm.win(id).is_none_or(|w| w.fullscreen) {
        return;
    }
    let start = Instant::now();
    wm.look.flash = Some((id, start));
    // The frame after the flash shows the window plain again (nothing else asks for one).
    let _ = wm.handle.insert_source(smithay::reexports::calloop::timer::Timer::from_duration(flash_time(wm)), move |_, _, wm| {
        if wm.look.flash.is_some_and(|(w, t)| w == id && t == start) {
            wm.look.flash = None;
            wm.schedule_redraw();
        }
        smithay::reexports::calloop::timer::TimeoutAction::Drop
    });
}

/// Where a window's shadow goes: its id, its frame (window geometry, with the header when that
/// sits above it) relative to the geometry's top left, and its fade-in alpha. None: fullscreen
/// or not one of luneo-wm's windows.
pub fn shadow_frame(wm: &Wm, window: &Window) -> Option<(u32, Rectangle<i32, Logical>, f32)> {
    // Held (world.rs `Held`): the frame as before the fullscreen change.
    let w = wm.win_by_window(window).filter(|w| w.held().map_or(!w.fullscreen, |h| h.framed))?;
    let geo = window.geometry();
    let hh = if wm.header_over() { 0 } else { wm.header_of(w.id).map_or(0, |(_, r)| r.size.h.max(0)).min(wm.header_h(w)) };
    Some((w.id, Rectangle::new((0, -hh).into(), (geo.size.w, geo.size.h + hh).into()), alpha_in(wm, w.id)))
}

/// Forgets a closed window's ids and fade.
pub fn closed(wm: &mut Wm, id: u32) {
    wm.look.ids.remove(&id);
    wm.look.fades.remove(&id);
    wm.look.last.remove(&id);
    wm.look.slides.remove(&id);
    crate::shadow::forget(wm, Some(id));
    crate::focusfx::forget(wm, id);
}

trait Plain {
    fn render_elements_plain<R: Gfx>(&self, renderer: &mut R, at: Point<i32, Physical>, os: f64) -> Vec<Clip<WaylandSurfaceRenderElement<R>>>;
}

impl Plain for Window {
    fn render_elements_plain<R: Gfx>(&self, renderer: &mut R, at: Point<i32, Physical>, os: f64) -> Vec<Clip<WaylandSurfaceRenderElement<R>>> {
        use smithay::backend::renderer::element::AsRenderElements;
        AsRenderElements::<R>::render_elements::<WaylandSurfaceRenderElement<R>>(
            self,
            renderer,
            at,
            Scale::from(os),
            1.0,
        )
        .into_iter()
        .map(Clip::plain)
        .collect()
    }
}

/// Remembers a window's main surface texture as it is drawn now (for its fade-out).
pub(crate) fn remember(wm: &mut Wm, renderer: &GlesRenderer, id: u32, window: &Window) {
    if fade_time(wm).is_none() {
        return;
    }
    use smithay::wayland::seat::WaylandFocus;
    let Some(surface) = window.wl_surface() else { return };
    let ctx = renderer.context_id();
    let geo = window.geometry();
    let last = with_renderer_surface_state(&surface, |st| {
        let view = st.view()?;
        Some(Last {
            texture: st.texture::<GlesTexture>(ctx.clone())?.clone(),
            context: ctx.clone(),
            src: view.src,
            dst: view.dst,
            scale: st.buffer_scale(),
            transform: st.buffer_transform(),
            offset: view.offset - geo.loc,
            geo: geo.size,
        })
    })
    .flatten();
    match last {
        Some(l) => {
            wm.look.last.insert(id, l);
        }
        None => {
            wm.look.last.remove(&id);
        }
    }
}

/// A closing window: its last picture fades out where it was (before it goes from the space).
pub fn closing(wm: &mut Wm, window: &Window) {
    let Some(w) = wm.win_by_window(window) else { return };
    let id = w.id;
    let fullscreen = w.fullscreen;
    let Some(last) = wm.look.last.remove(&id) else { return };
    if fade_time(wm).is_none() || fullscreen {
        return;
    }
    let Some(loc) = wm.space.element_location(window) else { return };
    // Only one someone sees: on an output now.
    let bbox = Rectangle::new(loc, last.geo);
    if !wm.screens.iter().any(|s| wm.space.output_geometry(&s.output).is_some_and(|g| g.overlaps(bbox))) {
        return;
    }
    let radius = wm.conf.cur.look.rounding as f64;
    wm.look.ghosts.push(Ghost { id: Id::new(), last, at: loc, radius, start: Instant::now() });
    wm.schedule_redraw();
}

/// The fading windows an output shows (its place in the world: `out`), front to back.
#[allow(clippy::type_complexity)]
pub fn ghost_elements(
    wm: &mut Wm,
    renderer: &mut GlesRenderer,
    out: Point<i32, Logical>,
    os: f64,
) -> Vec<(Clip<TextureRenderElement<GlesTexture>>, Point<i32, Physical>, f64)> {
    let Some(d) = fade_time(wm) else { return Vec::new() };
    if wm.look.ghosts.is_empty() {
        return Vec::new();
    }
    let ctx = renderer.context_id();
    let program = program(wm, renderer);
    let z = zoom(wm);
    wm.look
        .ghosts
        .iter()
        .rev()
        .filter(|g| g.last.context == ctx)
        .map(|g| {
            let t = (g.start.elapsed().as_secs_f32() / d.as_secs_f32()).clamp(0.0, 1.0);
            let a = 1.0 - t;
            let k = 1.0 - (1.0 - z) * crate::camera::ease_out(t as f64);
            let l = &g.last;
            let geo_at = (g.at - out).to_physical_precise_round(os);
            let loc = (g.at - out + l.offset).to_f64().to_physical(os);
            let e = TextureRenderElement::from_static_texture(
                g.id.clone(),
                ctx.clone(),
                loc,
                l.texture.clone(),
                l.scale,
                l.transform,
                Some(a),
                Some(l.src),
                Some(l.dst),
                None,
                Kind::Unspecified,
            );
            let shade = program.clone().filter(|_| g.radius > 0.0).map(|program| {
                let own = e.geometry(Scale::from(os));
                let clip = Rectangle::new(geo_at, l.geo.to_physical_precise_round(os));
                Shade { id: g.id.clone(), own, clip, radius: (g.radius * os) as f32, dim: 0.0, gray: 0.0, light: 0.0, program: Some(program) }
            });
            let mid = (g.at - out + Point::from((l.geo.w / 2, l.geo.h / 2))).to_physical_precise_round(os);
            (Clip { inner: e, look: shade }, mid, k)
        })
        .collect()
}

/// The id of the element drawn in place of a window surface's own (corners, dimming), for
/// presentation feedback (present.rs).
pub fn drawn_as(wm: &Wm, surface: &Id) -> Option<Id> {
    wm.look.ids.values().flatten().find(|(s, _, _)| s == surface).map(|(_, c, _)| c.clone())
}

/// A window's surface: Smithay's element, or with corners and dimming (`look`).
pub struct Clip<E> {
    pub(crate) inner: E,
    pub(crate) look: Option<Shade>,
}

pub(crate) struct Shade {
    id: Id,
    /// The surface's own rectangle and the window geometry, in the physical space it was made in.
    pub(crate) own: Rectangle<i32, Physical>,
    pub(crate) clip: Rectangle<i32, Physical>,
    pub(crate) radius: f32,
    pub(crate) dim: f32,
    pub(crate) gray: f32,
    pub(crate) light: f32,
    /// The GLES shader; None: the shader-free clip (gfx::Pixmanlike).
    pub(crate) program: Option<GlesTexProgram>,
}

impl Shade {
    /// `opaque` (relative to the surface) without what the clip cuts away: the corners and everything outside.
    fn uncut(&self, opaque: OpaqueRegions<i32, Physical>) -> OpaqueRegions<i32, Physical> {
        let clip = Rectangle::new(self.clip.loc - self.own.loc, self.clip.size);
        // A pixel more than the rounding: its soft edge, and what rounding a scaled picture shifts.
        let r = self.radius.ceil() as i32 + 1;
        let (w, h) = (clip.size.w, clip.size.h);
        if w <= 2 * r || h <= 2 * r {
            return OpaqueRegions::default();
        }
        // The middle over the whole width, and the strips between the corners.
        let parts = [((0, r), (w, h - 2 * r)), ((r, 0), (w - 2 * r, r)), ((r, h - r), (w - 2 * r, r))];
        let parts = parts.map(|(at, size)| Rectangle::new(clip.loc + Point::from(at), size.into()));
        opaque.iter().flat_map(|o| parts.iter().filter_map(|p| p.intersection(*o))).collect()
    }
}

impl<E> Clip<E> {
    pub(crate) fn plain(inner: E) -> Clip<E> {
        Clip { inner, look: None }
    }

    /// Rounded to `clip` (both in the physical space `own` was made in) under render id `id`
    /// (live.rs: a window's picture).
    pub(crate) fn rounded(
        inner: E,
        id: Id,
        own: Rectangle<i32, Physical>,
        clip: Rectangle<i32, Physical>,
        radius: f32,
        program: Option<GlesTexProgram>,
    ) -> Clip<E> {
        Clip { inner, look: Some(Shade { id, own, clip, radius, dim: 0.0, gray: 0.0, light: 0.0, program }) }
    }
}

impl<E: Element> Element for Clip<E> {
    fn id(&self) -> &Id {
        self.look.as_ref().map_or(self.inner.id(), |s| &s.id)
    }
    fn current_commit(&self) -> CommitCounter {
        self.inner.current_commit()
    }
    fn location(&self, scale: Scale<f64>) -> Point<i32, Physical> {
        self.inner.location(scale)
    }
    fn src(&self) -> Rectangle<f64, Buffer> {
        self.inner.src()
    }
    fn transform(&self) -> Transform {
        self.inner.transform()
    }
    fn geometry(&self, scale: Scale<f64>) -> Rectangle<i32, Physical> {
        self.inner.geometry(scale)
    }
    fn damage_since(&self, scale: Scale<f64>, commit: Option<CommitCounter>) -> DamageSet<i32, Physical> {
        self.inner.damage_since(scale, commit)
    }
    fn opaque_regions(&self, scale: Scale<f64>) -> OpaqueRegions<i32, Physical> {
        match &self.look {
            // All but the corners: what lies below a window isn't drawn with each of its frames.
            Some(s) if s.radius > 0.0 => s.uncut(self.inner.opaque_regions(scale)),
            _ => self.inner.opaque_regions(scale),
        }
    }
    fn alpha(&self) -> f32 {
        self.inner.alpha()
    }
    fn kind(&self) -> Kind {
        self.inner.kind()
    }
}

impl<R: Gfx, E: RenderElement<R>> RenderElement<R> for Clip<E> {
    fn draw(
        &self,
        frame: &mut R::Frame<'_, '_>,
        src: Rectangle<f64, Buffer>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque_regions: &[Rectangle<i32, Physical>],
    ) -> Result<(), R::Error> {
        R::draw_clip(self, frame, src, dst, damage, opaque_regions)
    }

    fn underlying_storage(&self, renderer: &mut R) -> Option<UnderlyingStorage<'_>> {
        // A shaded surface must be drawn (no plane would round or dim it).
        match self.look {
            Some(_) => None,
            None => self.inner.underlying_storage(renderer),
        }
    }
}

/// The window geometry's corners in the coordinates of `dst` (where the frame draws the surface
/// now: moved, scaled on the map or cut by the split test bed), and the scale from the space the
/// element was made in to `dst`.
pub(crate) fn clip_in_dst(
    own: Rectangle<f64, Physical>,
    c: Rectangle<f64, Physical>,
    full_src: Rectangle<f64, Buffer>,
    transform: Transform,
    src: Rectangle<f64, Buffer>,
    dst: Rectangle<i32, Physical>,
) -> ((f64, f64), (f64, f64), f64) {
    // The part of the surface `dst` shows (a crop keeps a part of src; only for untransformed buffers).
    let vis = if transform == Transform::Normal && full_src.size.w > 0.0 && full_src.size.h > 0.0 {
        let fx = (src.loc.x - full_src.loc.x) / full_src.size.w;
        let fy = (src.loc.y - full_src.loc.y) / full_src.size.h;
        let fw = src.size.w / full_src.size.w;
        let fh = src.size.h / full_src.size.h;
        Rectangle::<f64, Physical>::new(
            (own.loc.x + fx * own.size.w, own.loc.y + fy * own.size.h).into(),
            (fw * own.size.w, fh * own.size.h).into(),
        )
    } else {
        own
    };
    let d = dst.to_f64();
    let kx = if vis.size.w > 0.0 { d.size.w / vis.size.w } else { 1.0 };
    let ky = if vis.size.h > 0.0 { d.size.h / vis.size.h } else { 1.0 };
    let map = |x: f64, y: f64| (d.loc.x + (x - vis.loc.x) * kx, d.loc.y + (y - vis.loc.y) * ky);
    (map(c.loc.x, c.loc.y), map(c.loc.x + c.size.w, c.loc.y + c.size.h), kx.min(ky))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_rounded_window_is_opaque_but_for_its_corners() {
        // A surface with a shadow margin of 20, its window 400x300 with corners of 9 (10 with the soft edge).
        let rect = |x, y, w, h| Rectangle::<i32, Physical>::new((x, y).into(), (w, h).into());
        let shade = |clip| Shade { id: Id::new(), own: rect(100, 50, 440, 340), clip, radius: 9.0, dim: 0.0, gray: 0.0, light: 0.0, program: None };
        let all: OpaqueRegions<i32, Physical> = [rect(0, 0, 440, 340)].into_iter().collect();
        let got = shade(rect(120, 70, 400, 300)).uncut(all.iter().copied().collect());
        let covers = |x: i32, y: i32| got.iter().any(|r| r.contains(Point::from((x, y))));
        assert!(covers(220, 170) && covers(20, 170) && covers(419, 170) && covers(220, 20) && covers(220, 319));
        // The corners and the margin.
        assert!(!covers(20, 20) && !covers(29, 29) && !covers(419, 20) && !covers(20, 319) && !covers(419, 319) && !covers(10, 170) && !covers(220, 5));
        assert_eq!(got.iter().map(|r| r.size.w * r.size.h).sum::<i32>(), 400 * 300 - 4 * 100);
        // Nothing opaque stays nothing; too small for its corners.
        assert!(shade(rect(120, 70, 400, 300)).uncut(OpaqueRegions::default()).is_empty());
        assert!(shade(rect(120, 70, 20, 300)).uncut(all).is_empty());
    }

    #[test]
    fn clip_follows_move_zoom_and_crop() {
        let own = Rectangle::<f64, Physical>::new((100.0, 50.0).into(), (400.0, 300.0).into());
        let clip = Rectangle::<f64, Physical>::new((110.0, 60.0).into(), (380.0, 280.0).into());
        let src = Rectangle::<f64, Buffer>::new((0.0, 0.0).into(), (400.0, 300.0).into());
        let at = |src_part: Rectangle<f64, Buffer>, dst: Rectangle<i32, Physical>| {
            clip_in_dst(own, clip, src, Transform::Normal, src_part, dst)
        };
        // Moved only.
        let (a, b, k) = at(src, Rectangle::new((0, 0).into(), (400, 300).into()));
        assert_eq!((a, b, k), ((10.0, 10.0), (390.0, 290.0), 1.0));
        // Half size (the map).
        let (a, b, k) = at(src, Rectangle::new((0, 0).into(), (200, 150).into()));
        assert_eq!((a, b, k), ((5.0, 5.0), (195.0, 145.0), 0.5));
        // Right half cut away (a split edge): the clip keeps its place.
        let half = Rectangle::<f64, Buffer>::new((0.0, 0.0).into(), (200.0, 300.0).into());
        let (a, b, _) = at(half, Rectangle::new((0, 0).into(), (200, 300).into()));
        assert_eq!((a, b), ((10.0, 10.0), (390.0, 290.0)));
        // Left half cut away, drawn from x 0.
        let right = Rectangle::<f64, Buffer>::new((200.0, 0.0).into(), (200.0, 300.0).into());
        let (a, _, _) = at(right, Rectangle::new((0, 0).into(), (200, 300).into()));
        assert_eq!(a, (-190.0, 10.0));
    }
}
