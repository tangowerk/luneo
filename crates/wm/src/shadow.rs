//! Window shadows (B-141, `[look] shadow`, `shadow_strength`): a soft dark rounded box behind each window that isn't
//! fullscreen, drawn by one GLES pixel shader per window (Pixman draws none). The shadow leaves
//! the window's own area empty, so a translucent window shows what lies behind it, not its
//! shadow. Each window keeps its element (and id) while it lives: it only changes (and damages)
//! when the window moves, resizes, fades or the settings change.

use std::marker::PhantomData;

use smithay::backend::renderer::element::{Element, Id, Kind, RenderElement};
use smithay::backend::renderer::utils::{CommitCounter, DamageSet, OpaqueRegions};
use smithay::backend::renderer::gles::element::PixelShaderElement;
use smithay::backend::renderer::gles::{GlesPixelProgram, GlesRenderer, GlesTexture, Uniform, UniformName, UniformType};
use smithay::backend::renderer::{ContextId, Renderer};
use smithay::utils::{Buffer, Logical, Physical, Point, Rectangle, Scale, Transform};

use crate::gfx::Gfx;

use crate::state::Wm;

const SHADER: &str = r#"
precision mediump float;
uniform float alpha;
uniform vec2 size;
varying vec2 v_coords;
// The window's rectangle inside the area (logical px): x, y, w, h.
uniform vec4 win;
uniform float corner;
uniform float spread;
uniform float strength;
uniform float fade;

float rbox(vec2 p, vec2 c, vec2 h, float r) {
    vec2 q = abs(p - c) - (h - r);
    return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - r;
}

void main() {
    vec2 p = v_coords * size;
    vec2 h = win.zw * 0.5;
    vec2 c = win.xy + h;
    float r = min(corner, min(h.x, h.y));
    // The window itself stays clear (half a pixel of overlap hides the seam at its rounded edge).
    if (rbox(p, c, h, r) < -0.5) {
        gl_FragColor = vec4(0.0);
        return;
    }
    // The same box a little lower, its edge fading out over `spread`.
    float d = rbox(p, c + vec2(0.0, spread * 0.15), h, r);
    float a = 1.0 - smoothstep(-spread * 0.3, spread, d);
    gl_FragColor = vec4(0.0, 0.0, 0.0, a * a * strength * fade * alpha);
}
"#;

/// Per window: its element and the values it was made with.
pub struct Shadows {
    program: Option<(ContextId<GlesTexture>, GlesPixelProgram)>,
    by_window: std::collections::HashMap<u32, (PixelShaderElement, Key)>,
}

impl Default for Shadows {
    fn default() -> Self {
        Shadows { program: None, by_window: Default::default() }
    }
}

#[derive(Clone, Copy, PartialEq)]
struct Key {
    w: i32,
    h: i32,
    corner: u32,
    spread: u32,
    strength: u32,
    fade: u32,
}

fn program(wm: &mut Wm, r: &mut GlesRenderer) -> Option<GlesPixelProgram> {
    let ctx = r.context_id();
    if let Some((c, p)) = &wm.look.shadows.program {
        if *c == ctx {
            return Some(p.clone());
        }
    }
    let uniforms = [
        UniformName::new("win", UniformType::_4f),
        UniformName::new("corner", UniformType::_1f),
        UniformName::new("spread", UniformType::_1f),
        UniformName::new("strength", UniformType::_1f),
        UniformName::new("fade", UniformType::_1f),
    ];
    match r.compile_custom_pixel_shader(SHADER, &uniforms) {
        Ok(p) => {
            wm.look.shadows.program = Some((ctx, p.clone()));
            Some(p)
        }
        Err(e) => {
            eprintln!("luneo-wm: shadow shader: {e}");
            None
        }
    }
}

/// The shadow of window `id` whose frame (geometry, with a header above it) is `frame`
/// (logical, output-relative); `fade`: its fade-in alpha.
pub fn element(wm: &mut Wm, r: &mut GlesRenderer, id: u32, frame: Rectangle<i32, Logical>, fade: f32) -> Option<PixelShaderElement> {
    let look = &wm.conf.cur.look;
    if look.shadow == 0 || look.shadow_strength <= 0.0 || id == 0 {
        return None;
    }
    // The focused window lies higher (focusfx.rs): a deeper, wider shadow.
    let (lift, reach) = crate::focusfx::shadow_lift(wm, id);
    let look = &wm.conf.cur.look;
    let spread = (look.shadow as f32 * reach).round() as u32;
    let corner = look.rounding;
    let strength = (look.shadow_strength.clamp(0.0, 1.0) as f32 * lift).min(1.0);
    let program = program(wm, r)?;
    let s = spread as i32;
    let area = Rectangle::<i32, Logical>::new((frame.loc.x - s, frame.loc.y - s).into(), (frame.size.w + 2 * s, frame.size.h + 2 * s).into());
    let key = Key {
        w: frame.size.w,
        h: frame.size.h,
        corner,
        spread,
        strength: (strength * 1000.0) as u32,
        fade: (fade * 1000.0) as u32,
    };
    let uniforms = || {
        vec![
            Uniform::new("win", [s as f32, s as f32, frame.size.w as f32, frame.size.h as f32]),
            Uniform::new("corner", corner as f32),
            Uniform::new("spread", spread as f32),
            Uniform::new("strength", strength),
            Uniform::new("fade", fade),
        ]
    };
    let entry = wm
        .look
        .shadows
        .by_window
        .entry(id)
        .or_insert_with(|| (PixelShaderElement::new(program.clone(), area, None, 1.0, uniforms(), Kind::Unspecified), key));
    entry.0.resize(area, None);
    if entry.1 != key {
        entry.0.update_uniforms(uniforms());
        entry.1 = key;
    }
    Some(entry.0.clone())
}

/// A window is gone, or shadows were switched off.
pub fn forget(wm: &mut Wm, id: Option<u32>) {
    match id {
        Some(id) => {
            wm.look.shadows.by_window.remove(&id);
        }
        None => wm.look.shadows.by_window.clear(),
    }
}

/// A shadow in an element list of any renderer: it draws through [`Gfx::draw_shadow`].
pub struct Shadow<R> {
    inner: PixelShaderElement,
    _r: PhantomData<fn() -> R>,
}

impl<R> Shadow<R> {
    pub fn new(inner: PixelShaderElement) -> Self {
        Shadow { inner, _r: PhantomData }
    }
}

impl<R> Element for Shadow<R> {
    fn id(&self) -> &Id {
        self.inner.id()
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
        self.inner.opaque_regions(scale)
    }
    fn alpha(&self) -> f32 {
        self.inner.alpha()
    }
    fn kind(&self) -> Kind {
        self.inner.kind()
    }
}

impl<R: Gfx> RenderElement<R> for Shadow<R> {
    fn draw(
        &self,
        frame: &mut R::Frame<'_, '_>,
        src: Rectangle<f64, Buffer>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque: &[Rectangle<i32, Physical>],
    ) -> Result<(), R::Error> {
        R::draw_shadow(&self.inner, frame, src, dst, damage, opaque)
    }
}
