//! Blur (B-141, `[look] blur`, GLES only): luneo's translucent surfaces (panel, OSD, toasts …) and
//! windows with a `blur = true` rule show the desktop background behind them blurred.
//!
//! "xray": only the background layer is blurred, not the windows in between, so the blurred
//! picture is made once per output and kept (`Cache`) until the background changes (its elements'
//! commits) or the output's size or the strength does: at rest blur costs nothing, and a panel that
//! redraws only draws the kept texture again.
//!
//! Making it: the background layer drawn offscreen at full size, then `[look] blur` dual-Kawase
//! passes, each halving the size, and back up to a quarter (hp for one pass). Drawing it: a
//! [`Backdrop`] right behind each surface, the surface's own texture drawn once more with the
//! `MASK` shader, which puts the blurred background where the surface is opaque enough (luneod's
//! surfaces carry their own soft shadow: a threshold keeps the blur off it, as Hyprland's
//! `ignore_alpha` did) and inside the window's rounded corners.

use std::collections::HashMap;
use std::marker::PhantomData;
use std::time::{Duration, Instant};

use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::element::surface::{WaylandSurfaceRenderElement, render_elements_from_surface_tree};
use smithay::desktop::Window;
use smithay::backend::renderer::element::{Element, Id, Kind, RenderElement};
use smithay::backend::renderer::gles::{GlesError, GlesFrame, GlesRenderer, GlesTexProgram, GlesTexture, Uniform, UniformName, UniformType, ffi};
use smithay::backend::renderer::utils::{CommitCounter, DamageSet, OpaqueRegions};
use smithay::backend::renderer::{Bind, ContextId, Frame, Offscreen, Renderer};
use smithay::utils::{Buffer, Physical, Point, Rectangle, Scale, Size, Transform};

use crate::backend::MapElement;
use crate::gfx::Gfx;
use crate::state::Wm;

/// Layer namespaces that get the blur (luneod's translucent surfaces).
pub const LAYERS: [&str; 6] = ["luneo-panel", "luneo-toast", "luneo-osd", "luneo-bluetooth", "luneo-keep", "luneo-filechooser"];

/// Where a layer surface counts as opaque enough for the blur (alpha from … to): its own shadow
/// stays below (Glass: shadow ≤ 0.35, the card 0.58).
const CUT_LAYER: [f32; 2] = [0.30, 0.45];
/// Windows: wherever they aren't fully clear (the rounded clip cuts their CSD shadow).
const CUT_WINDOW: [f32; 2] = [0.0, 0.02];

const HEAD: &str = r#"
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
"#;

/// Dual-Kawase down step: five taps of the source, drawn at hp its size.
const DOWN: &str = r#"
uniform vec2 hp;
void main() {
    vec4 s = texture2D(tex, v_coords) * 4.0;
    s += texture2D(tex, v_coords - hp);
    s += texture2D(tex, v_coords + hp);
    s += texture2D(tex, v_coords + vec2(hp.x, -hp.y));
    s += texture2D(tex, v_coords - vec2(hp.x, -hp.y));
    gl_FragColor = s / 8.0;
}
"#;

/// Dual-Kawase up step: eight taps around the point, drawn at twice the source's size.
const UP: &str = r#"
uniform vec2 hp;
void main() {
    vec2 u = v_coords;
    vec4 s = texture2D(tex, u + vec2(-hp.x * 2.0, 0.0));
    s += texture2D(tex, u + vec2(-hp.x, hp.y)) * 2.0;
    s += texture2D(tex, u + vec2(0.0, hp.y * 2.0));
    s += texture2D(tex, u + vec2(hp.x, hp.y)) * 2.0;
    s += texture2D(tex, u + vec2(hp.x * 2.0, 0.0));
    s += texture2D(tex, u + vec2(hp.x, -hp.y)) * 2.0;
    s += texture2D(tex, u + vec2(0.0, -hp.y * 2.0));
    s += texture2D(tex, u + vec2(-hp.x, -hp.y)) * 2.0;
    gl_FragColor = s / 12.0;
}
"#;

/// The backdrop: the blurred background (`bg`, texture unit 1) where the surface drawn (`tex`)
/// is opaque enough and inside the clip.
const MASK: &str = r#"
// Framebuffer positions need more than mediump (fp16 on some drivers: 3440 px, and the noise).
#ifdef GL_FRAGMENT_PRECISION_HIGH
#define HP highp
#else
#define HP mediump
#endif
uniform sampler2D bg;
// gl_FragCoord to bg's texture coordinates: uv = m * (frag - o).
uniform HP vec2 o;
uniform HP vec4 m;
// The window geometry in framebuffer pixels: x0, y0, x1, y1 (radius < 0: none).
uniform HP vec4 clip;
uniform HP float radius;
uniform vec2 cut;

void main() {
    float a = texture2D(tex, v_coords).a;
#if defined(NO_ALPHA)
    a = 1.0;
#endif
    HP vec2 p = gl_FragCoord.xy;
    float k = smoothstep(cut.x, cut.y, a) * alpha;
    // radius < 0: no clip (layer surfaces).
    if (radius >= 0.0) {
        HP vec2 c = clamp(p, clip.xy + radius, clip.zw - radius);
        k *= clamp(0.5 - (length(p - c) - radius), 0.0, 1.0);
    }
    HP vec2 d = p - o;
    HP vec2 uv = vec2(m.x * d.x + m.y * d.y, m.z * d.x + m.w * d.y);
    vec3 col = texture2D(bg, uv).rgb;
    // A little noise against banding in the smooth gradients (small arguments: the sum must stay
    // far below fp16's 65504, or sin() gives NaN and the pixel turns black).
    HP vec2 q = mod(p, 64.0);
    col += (fract(sin(dot(q, vec2(12.9898, 78.233))) * 437.585) - 0.5) / 255.0;
    gl_FragColor = vec4(col * k, k);
}
"#;

#[derive(Default)]
pub struct Blur {
    programs: Option<(ContextId<GlesTexture>, Programs)>,
    /// The blurred background per output (by name).
    outputs: HashMap<String, Cache>,
    /// Our element id per surface element id and picture: a new picture is a new id, so damage
    /// tracking draws the backdrop anew; ids not drawn for a while go.
    ids: HashMap<(Id, u64), (Id, Instant)>,
    seq: u64,
}

#[derive(Clone)]
struct Programs {
    down: GlesTexProgram,
    up: GlesTexProgram,
    mask: GlesTexProgram,
}

struct Cache {
    key: Key,
    ctx: ContextId<GlesTexture>,
    bg: Bg,
}

#[derive(PartialEq)]
struct Key {
    elems: Vec<(Id, CommitCounter)>,
    size: Size<i32, Physical>,
    passes: u32,
}

/// An output's blurred background: the texture covers the output (physical `size`).
#[derive(Clone)]
pub struct Bg {
    tex: GlesTexture,
    size: Size<i32, Physical>,
    mask: GlesTexProgram,
    seq: u64,
}

fn programs(wm: &mut Wm, r: &mut GlesRenderer) -> Option<Programs> {
    let ctx = r.context_id();
    if let Some((c, p)) = &wm.look.blur.programs {
        if *c == ctx {
            return Some(p.clone());
        }
    }
    let hp = [UniformName::new("hp", UniformType::_2f)];
    let mask = [
        UniformName::new("bg", UniformType::_1i),
        UniformName::new("o", UniformType::_2f),
        UniformName::new("m", UniformType::_4f),
        UniformName::new("clip", UniformType::_4f),
        UniformName::new("radius", UniformType::_1f),
        UniformName::new("cut", UniformType::_2f),
    ];
    let compile = |r: &mut GlesRenderer, body: &str, u: &[UniformName<'static>]| {
        r.compile_custom_texture_shader(format!("{HEAD}{body}"), u).map_err(|e| eprintln!("luneo-wm: blur shader: {e}")).ok()
    };
    let p = Programs { down: compile(r, DOWN, &hp)?, up: compile(r, UP, &hp)?, mask: compile(r, MASK, &mask)? };
    wm.look.blur.programs = Some((ctx, p.clone()));
    Some(p)
}

/// The blurred background of `output` (`size`: physical) from its background layer `bg`: kept
/// while nothing in it changed.
pub fn background(wm: &mut Wm, r: &mut GlesRenderer, output: &str, size: Size<i32, Physical>, os: f64, bg: &[MapElement<GlesRenderer>]) -> Option<Bg> {
    let passes = wm.conf.cur.look.blur.min(luneo_wmconf::MAX_BLUR);
    if passes == 0 || size.w <= 0 || size.h <= 0 {
        wm.look.blur.outputs.clear();
        return None;
    }
    let key = Key { elems: bg.iter().map(|e| (e.id().clone(), e.current_commit())).collect(), size, passes };
    if let Some(c) = wm.look.blur.outputs.get(output) {
        if c.key == key && c.ctx == r.context_id() {
            return Some(c.bg.clone());
        }
    }
    let p = programs(wm, r)?;
    let t0 = Instant::now();
    let tex = match make(r, &p, size, os, bg, passes) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("luneo-wm: blur: {e}");
            return None;
        }
    };
    if crate::backend::debug() {
        eprintln!("luneo-wm: blur {output} {}x{} {passes} passes: {:?}", size.w, size.h, t0.elapsed());
    }
    wm.look.blur.seq += 1;
    let bg = Bg { tex, size, mask: p.mask, seq: wm.look.blur.seq };
    wm.look.blur.outputs.insert(output.to_string(), Cache { key, ctx: r.context_id(), bg: bg.clone() });
    Some(bg)
}

/// A texture of `size` for blur steps: linear filtering, edges clamped (not wrapped around).
fn texture(r: &mut GlesRenderer, size: Size<i32, Buffer>) -> Result<GlesTexture, GlesError> {
    let t: GlesTexture = r.create_buffer(Fourcc::Abgr8888, size)?;
    let id = t.tex_id();
    r.with_context(|gl| unsafe {
        gl.BindTexture(ffi::TEXTURE_2D, id);
        gl.TexParameteri(ffi::TEXTURE_2D, ffi::TEXTURE_WRAP_S, ffi::CLAMP_TO_EDGE as i32);
        gl.TexParameteri(ffi::TEXTURE_2D, ffi::TEXTURE_WRAP_T, ffi::CLAMP_TO_EDGE as i32);
        gl.BindTexture(ffi::TEXTURE_2D, 0);
    })?;
    Ok(t)
}

fn make(r: &mut GlesRenderer, p: &Programs, size: Size<i32, Physical>, os: f64, bg: &[MapElement<GlesRenderer>], passes: u32) -> Result<GlesTexture, GlesError> {
    let full = Size::<i32, Buffer>::from((size.w, size.h));
    let mut cur = texture(r, full)?;
    {
        let mut fb = r.bind(&mut cur)?;
        let mut damage = OutputDamageTracker::new(size, os, Transform::Normal);
        damage.render_output(r, &mut fb, 0, bg, [0.0, 0.0, 0.0, 1.0]).map_err(|e| match e {
            smithay::backend::renderer::damage::Error::Rendering(e) => e,
            _ => GlesError::FramebufferBindingError,
        })?;
    }
    let mut sizes = vec![full];
    for _ in 0..passes {
        let s = *sizes.last().unwrap();
        let next = Size::from(((s.w / 2).max(1), (s.h / 2).max(1)));
        let mut t = texture(r, next)?;
        step(r, &p.down, &cur, s, &mut t, next)?;
        cur = t;
        sizes.push(next);
    }
    // Back up to a quarter of the size (a half after one pass): smooth enough to stretch.
    let last = (passes as usize).min(2);
    for i in (last..passes as usize).rev() {
        let (s, next) = (sizes[i + 1], sizes[i]);
        let mut t = texture(r, next)?;
        step(r, &p.up, &cur, s, &mut t, next)?;
        cur = t;
    }
    Ok(cur)
}

/// Draws `src` (of `ss`) into `dst` (of `ds`) with a blur step's shader.
fn step(r: &mut GlesRenderer, program: &GlesTexProgram, src: &GlesTexture, ss: Size<i32, Buffer>, dst: &mut GlesTexture, ds: Size<i32, Buffer>) -> Result<(), GlesError> {
    let mut fb = r.bind(dst)?;
    let size = Size::<i32, Physical>::from((ds.w, ds.h));
    let mut frame = r.render(&mut fb, size, Transform::Normal)?;
    let rect = Rectangle::from_size(size);
    let hp = [Uniform::new("hp", [0.5 / ss.w as f32, 0.5 / ss.h as f32])];
    let full = Rectangle::from_size(ss.to_f64());
    frame.render_texture_from_to(src, full, rect, &[rect], &[], Transform::Normal, 1.0, Some(program), &hp)?;
    let _ = frame.finish()?;
    Ok(())
}

/// The id of the backdrop of surface element `of` with picture `seq`.
fn id_for(wm: &mut Wm, of: &Id, seq: u64) -> Id {
    let now = Instant::now();
    let ids = &mut wm.look.blur.ids;
    if ids.len() > 64 {
        ids.retain(|_, (_, t)| now.duration_since(*t) < Duration::from_secs(10));
    }
    let e = ids.entry((of.clone(), seq)).or_insert_with(|| (Id::new(), now));
    e.1 = now;
    e.0.clone()
}

/// A window's rounded clip for its backdrop: the surface's own rectangle and the window geometry
/// (physical, where the element was made) and the corner radius.
#[derive(Clone, Copy)]
pub struct Round {
    pub own: Rectangle<i32, Physical>,
    pub clip: Rectangle<i32, Physical>,
    pub radius: f32,
}

/// The backdrop behind surface element `inner` (a second element of the same surface).
pub fn backdrop<R: Gfx>(wm: &mut Wm, inner: WaylandSurfaceRenderElement<R>, bg: &Bg, round: Option<Round>) -> Backdrop<R> {
    let id = id_for(wm, inner.id(), bg.seq);
    let cut = if round.is_some() { CUT_WINDOW } else { CUT_LAYER };
    Backdrop { id, inner, bg: bg.clone(), round, cut, _r: PhantomData }
}

/// The backdrops of a window with a `blur` rule (its surfaces, not its popups or header), its
/// surface tree's top-left at `at` (physical, output-relative).
pub fn window_backdrops<R: Gfx>(wm: &mut Wm, r: &mut R, window: &Window, at: Point<i32, Physical>, os: f64, bg: &Bg) -> Vec<Backdrop<R>> {
    use smithay::wayland::seat::WaylandFocus;
    let Some(w) = wm.win_by_window(window) else { return Vec::new() };
    if crate::rules::effects(&wm.conf.cur, &w.app_id, &w.title).blur != Some(true) {
        return Vec::new();
    }
    let (id, fullscreen) = (w.id, w.fullscreen);
    let Some(surface) = window.wl_surface().map(|s| s.into_owned()) else { return Vec::new() };
    let alpha = crate::look::alpha_in(wm, id);
    let geo = window.geometry();
    let clip = Rectangle::new(at + geo.loc.to_physical_precise_round(os), geo.size.to_physical_precise_round(os));
    let radius = if fullscreen { 0.0 } else { wm.conf.cur.look.rounding as f32 * os as f32 };
    render_elements_from_surface_tree(r, &surface, at, os, alpha, Kind::Unspecified)
        .into_iter()
        .map(|e: WaylandSurfaceRenderElement<R>| {
            let own = e.geometry(Scale::from(os));
            backdrop(wm, e, bg, Some(Round { own, clip, radius }))
        })
        .collect()
}

/// Whether any window rule asks for blur (else windows aren't looked at).
pub fn any_window_rule(wm: &Wm) -> bool {
    wm.conf.cur.look.blur > 0 && wm.conf.cur.window_rules.iter().any(|r| r.enabled && r.blur == Some(true))
}

/// The blurred background behind a surface (see the module).
pub struct Backdrop<R: Renderer> {
    id: Id,
    inner: WaylandSurfaceRenderElement<R>,
    bg: Bg,
    round: Option<Round>,
    cut: [f32; 2],
    _r: PhantomData<fn() -> R>,
}

impl<R: Gfx> Element for Backdrop<R> {
    fn id(&self) -> &Id {
        &self.id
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
    fn opaque_regions(&self, _scale: Scale<f64>) -> OpaqueRegions<i32, Physical> {
        OpaqueRegions::default()
    }
    fn alpha(&self) -> f32 {
        self.inner.alpha()
    }
    fn kind(&self) -> Kind {
        Kind::Unspecified
    }
}

impl<R: Gfx> RenderElement<R> for Backdrop<R> {
    fn draw(
        &self,
        frame: &mut R::Frame<'_, '_>,
        src: Rectangle<f64, Buffer>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque: &[Rectangle<i32, Physical>],
    ) -> Result<(), R::Error> {
        R::draw_backdrop(self, frame, src, dst, damage, opaque)
    }
}

/// Physical output coordinates to gl_FragCoord: the frame's projection and viewport.
pub(crate) fn frag_map(frame: &mut GlesFrame<'_, '_>) -> Result<impl Fn((f64, f64)) -> (f32, f32) + use<>, GlesError> {
    let m = *frame.projection();
    let mut vp = [0i32; 4];
    frame.with_context(|gl| unsafe { gl.GetIntegerv(ffi::VIEWPORT, vp.as_mut_ptr()) })?;
    Ok(move |p: (f64, f64)| {
        let (x, y) = (p.0 as f32, p.1 as f32);
        let nx = m[0] * x + m[3] * y + m[6];
        let ny = m[1] * x + m[4] * y + m[7];
        (vp[0] as f32 + (nx + 1.0) / 2.0 * vp[2] as f32, vp[1] as f32 + (ny + 1.0) / 2.0 * vp[3] as f32)
    })
}

thread_local! {
    /// Where the source output's picture lies in the frame being drawn: offset (physical) and
    /// factor; (0, 0, 1) but while a mirroring output draws its source fitted (mirror.rs).
    static PLACE: std::cell::Cell<(f64, f64, f64)> = const { std::cell::Cell::new((0.0, 0.0, 1.0)) };
}

/// Runs `f` (a frame's drawing) with the source's picture placed at `at`, scaled by `k`.
pub fn placed<T>(at: (f64, f64), k: f64, f: impl FnOnce() -> T) -> T {
    let before = PLACE.with(|p| p.replace((at.0, at.1, k)));
    let out = f();
    PLACE.with(|p| p.set(before));
    out
}

/// Draws a backdrop (GLES).
pub fn draw(
    b: &Backdrop<GlesRenderer>,
    frame: &mut GlesFrame<'_, '_>,
    src: Rectangle<f64, Buffer>,
    dst: Rectangle<i32, Physical>,
    damage: &[Rectangle<i32, Physical>],
) -> Result<(), GlesError> {
    let f = frag_map(frame)?;
    let (w, h) = (b.bg.size.w as f64, b.bg.size.h as f64);
    // The background's corners in the frame (moved and scaled when drawn as a mirror).
    let (ax, ay, k) = PLACE.with(|p| p.get());
    let g = |p: (f64, f64)| f((ax + p.0 * k, ay + p.1 * k));
    let o = g((0.0, 0.0));
    let (px, py) = (g((w, 0.0)), g((0.0, h)));
    let (ex, ey) = ((px.0 - o.0, px.1 - o.1), (py.0 - o.0, py.1 - o.1));
    let det = ex.0 * ey.1 - ey.0 * ex.1;
    if det.abs() < 1e-6 {
        return Ok(());
    }
    // uv = inverse([ex ey]) · (frag − o)
    let m = [ey.1 / det, -ey.0 / det, -ex.1 / det, ex.0 / det];
    let (rect, radius) = match &b.round {
        Some(rd) => {
            let (c0, c1, k) = crate::look::clip_in_dst(rd.own.to_f64(), rd.clip.to_f64(), b.inner.src(), b.inner.transform(), src, dst);
            let (a, z) = (f(c0), f(c1));
            let rect = [a.0.min(z.0), a.1.min(z.1), a.0.max(z.0), a.1.max(z.1)];
            let r = ((rd.radius as f64 * k) as f32).min((rect[2] - rect[0]) / 2.0).min((rect[3] - rect[1]) / 2.0).max(0.0);
            (rect, r)
        }
        None => ([0.0; 4], -1.0),
    };
    let tex = b.bg.tex.tex_id();
    frame.with_context(|gl| unsafe {
        gl.ActiveTexture(ffi::TEXTURE1);
        gl.BindTexture(ffi::TEXTURE_2D, tex);
        gl.TexParameteri(ffi::TEXTURE_2D, ffi::TEXTURE_MIN_FILTER, ffi::LINEAR as i32);
        gl.TexParameteri(ffi::TEXTURE_2D, ffi::TEXTURE_MAG_FILTER, ffi::LINEAR as i32);
        gl.ActiveTexture(ffi::TEXTURE0);
    })?;
    frame.override_default_tex_program(
        b.bg.mask.clone(),
        vec![
            Uniform::new("bg", 1i32),
            Uniform::new("o", [o.0, o.1]),
            Uniform::new("m", m),
            Uniform::new("clip", rect),
            Uniform::new("radius", radius),
            Uniform::new("cut", b.cut),
        ],
    );
    let res = b.inner.draw(frame, src, dst, damage, &[]);
    frame.clear_tex_program_override();
    frame.with_context(|gl| unsafe {
        gl.ActiveTexture(ffi::TEXTURE1);
        gl.BindTexture(ffi::TEXTURE_2D, 0);
        gl.ActiveTexture(ffi::TEXTURE0);
    })?;
    res
}
