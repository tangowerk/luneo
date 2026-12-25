//! The renderers luneo-wm draws with (B-141): GLES (Smithay's GlesRenderer, the normal case) and
//! Pixman (CPU, for machines without a usable GPU: VMs on bochs/simpledrm, broken drivers). Every
//! element builder is generic over [`Gfx`]; what only a GPU can do (the corner/tone shader,
//! fades, shadows and blur) is behind it, and Pixman leaves it out or does a cheap version:
//! corners as a pixel staircase (no antialiasing), dimming as a black veil, no grey/flash.
//!
//! `[render] backend` in luneo.toml picks one ("auto": GLES unless the device has no render
//! node, EGL fails or Mesa only offers llvmpipe/softpipe).

use smithay::backend::egl::context::ContextPriority;
use smithay::backend::egl::{EGLContext, EGLDisplay};
use smithay::backend::allocator::Fourcc;
use smithay::backend::allocator::dmabuf::Dmabuf;
use smithay::backend::renderer::element::texture::TextureRenderElement;
use smithay::backend::renderer::element::RenderElement;
use smithay::backend::renderer::gles::element::PixelShaderElement;
use smithay::backend::renderer::gles::{GlesRenderer, GlesTexProgram, GlesTexture, Uniform, ffi};
use smithay::backend::renderer::pixman::PixmanRenderer;
use smithay::reexports::pixman;
use smithay::backend::renderer::{
    Bind, Color32F, ExportMem, Frame, ImportAll, ImportDma, ImportMem, ImportMemWl, Offscreen, Renderer, RendererSuper, Texture,
};
use smithay::desktop::Window;
use smithay::utils::{Buffer, Logical, Physical, Point, Rectangle, Size};

use crate::look::Clip;
use crate::state::Wm;

/// `[render] backend` (LUNEO_WM_RENDER overrides it for tests).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choice {
    Auto,
    Gles,
    Pixman,
}

impl Choice {
    pub fn pick(conf: &str) -> Choice {
        let v = std::env::var("LUNEO_WM_RENDER").ok().filter(|v| !v.is_empty()).unwrap_or_else(|| conf.to_string());
        match v.as_str() {
            "gles" => Choice::Gles,
            "pixman" => Choice::Pixman,
            _ => Choice::Auto,
        }
    }
}

/// A context whose work the GPU does before the programs' own: a game that overloads it would hold back every frame and
/// the pointer (The Sims 4, 2026-12-25: 10 frames a second everywhere). The kernel allows it to who drives the screens;
/// for others Mesa quietly makes an ordinary one, and EGL still calls it high.
pub fn egl_context(display: &EGLDisplay) -> Result<EGLContext, smithay::backend::egl::Error> {
    EGLContext::new_with_priority(display, ContextPriority::High).or_else(|e| {
        eprintln!("luneo-wm: no precedence on the GPU: {e}");
        EGLContext::new(display)
    })
}

/// GL_RENDERER of a GLES context ("AMD Radeon 860M (radeonsi, …)", "llvmpipe (LLVM 20.1, 256 bits)").
pub fn gl_renderer_name(r: &mut GlesRenderer) -> String {
    r.with_context(|gl| unsafe {
        let p = gl.GetString(ffi::RENDERER);
        if p.is_null() { String::new() } else { std::ffi::CStr::from_ptr(p as *const _).to_string_lossy().into_owned() }
    })
    .unwrap_or_default()
}

/// Mesa's software rasterisers: drawing with them costs more CPU than Pixman.
pub fn is_software(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    ["llvmpipe", "softpipe", "swrast", "lavapipe"].iter().any(|s| n.contains(s))
}

/// Writes what luneo-wm draws with to `$XDG_RUNTIME_DIR/luneo-wm-render` ("gles\t<GL renderer>"
/// or "pixman\t<why>") for `luneo doctor`.
pub fn report(kind: &str, detail: &str) {
    let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR") else { return };
    let line = format!("{kind}\t{}\n", detail.replace(['\t', '\n'], " "));
    let _ = std::fs::write(std::path::Path::new(&dir).join("luneo-wm-render"), line);
}

/// The renderer of the running backend, for code outside the render paths (capture, imports).
pub enum AnyRenderer<'a> {
    Gles(&'a mut GlesRenderer),
    Pixman(&'a mut PixmanRenderer),
}

impl AnyRenderer<'_> {
    pub fn import_dmabuf_ok(&mut self, dmabuf: &Dmabuf) -> bool {
        use smithay::backend::renderer::ImportDma;
        match self {
            AnyRenderer::Gles(r) => r.import_dmabuf(dmabuf, None).is_ok(),
            AnyRenderer::Pixman(r) => r.import_dmabuf(dmabuf, None).is_ok(),
        }
    }
}

/// What luneo-wm needs of a renderer.
pub trait Gfx:
    RendererSuper<TextureId: Texture + Clone + Send + 'static, Error: Send + Sync + 'static>
    + Renderer
    + ImportAll
    + ImportMem
    + ImportMemWl
    + ImportDma
    + Bind<Dmabuf>
    + ExportMem
    + Sized
    + 'static
{
    /// Shaders and effects that need a GPU (fades, corner shader, shadows, blur).
    const EFFECTS: bool;
    /// "gles" or "pixman" (doctor, logs).
    const NAME: &'static str;

    /// The corner/tone shader (None: corners and dimming the cheap way, see [`Gfx::draw_clip`]).
    fn shade_program(_wm: &mut Wm, _r: &mut Self) -> Option<GlesTexProgram> {
        None
    }

    /// Draws a window surface cut to its window geometry with rounded corners, dimmed and toned.
    fn draw_clip<E: RenderElement<Self>>(
        clip: &Clip<E>,
        frame: &mut Self::Frame<'_, '_>,
        src: Rectangle<f64, Buffer>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque: &[Rectangle<i32, Physical>],
    ) -> Result<(), Self::Error>;

    /// Keeps a window's main texture as it is drawn now (its fade-out).
    fn remember(_wm: &mut Wm, _r: &Self, _id: u32, _window: &Window) {}

    /// The fading closed windows an output shows (its place in the world: `out`), front to back,
    /// each with its middle and size (shrinking as it goes).
    #[allow(clippy::type_complexity)]
    fn ghost_elements(_wm: &mut Wm, _r: &mut Self, _out: Point<i32, Logical>, _os: f64) -> Vec<(Clip<TextureRenderElement<Self::TextureId>>, Point<i32, Physical>, f64)> {
        Vec::new()
    }

    /// A window's shadow (`frame`: logical, relative to the output; `alpha`: its fade).
    fn shadow(_wm: &mut Wm, _r: &mut Self, _id: u32, _frame: Rectangle<i32, Logical>, _alpha: f32) -> Option<PixelShaderElement> {
        None
    }
    /// The focused window's frame and top line (drawn like a shadow, in front of the window).
    fn focus_frame(_wm: &mut Wm, _r: &mut Self, _id: u32, _frame: Rectangle<i32, Logical>, _alpha: f32) -> Option<PixelShaderElement> {
        None
    }
    /// Draws a shadow (only the GPU makes them).
    fn draw_shadow(
        _el: &PixelShaderElement,
        _frame: &mut Self::Frame<'_, '_>,
        _src: Rectangle<f64, Buffer>,
        _dst: Rectangle<i32, Physical>,
        _damage: &[Rectangle<i32, Physical>],
        _opaque: &[Rectangle<i32, Physical>],
    ) -> Result<(), Self::Error> {
        Ok(())
    }

    /// The blurred background of an output (`size`: physical) from its background layer `bg`
    /// (blur.rs, only the GPU blurs).
    fn blur_background(
        _wm: &mut Wm,
        _r: &mut Self,
        _output: &str,
        _size: Size<i32, Physical>,
        _os: f64,
        _bg: &[crate::backend::MapElement<Self>],
    ) -> Option<crate::blur::Bg> {
        None
    }
    /// Draws a blurred background behind a surface.
    fn draw_backdrop(
        _b: &crate::blur::Backdrop<Self>,
        _frame: &mut Self::Frame<'_, '_>,
        _src: Rectangle<f64, Buffer>,
        _dst: Rectangle<i32, Physical>,
        _damage: &[Rectangle<i32, Physical>],
        _opaque: &[Rectangle<i32, Physical>],
    ) -> Result<(), Self::Error> {
        Ok(())
    }

    /// An offscreen image of `size` to draw a capture into (read back with ExportMem).
    type Off: 'static;
    fn offscreen(&mut self, size: Size<i32, Buffer>) -> Result<Self::Off, Self::Error>;
    fn bind_off<'a>(&mut self, off: &'a mut Self::Off) -> Result<Self::Framebuffer<'a>, Self::Error>;
}

impl Gfx for GlesRenderer {
    const EFFECTS: bool = true;
    const NAME: &'static str = "gles";

    fn shade_program(wm: &mut Wm, r: &mut Self) -> Option<GlesTexProgram> {
        crate::look::program(wm, r)
    }

    fn draw_clip<E: RenderElement<Self>>(
        clip: &Clip<E>,
        frame: &mut Self::Frame<'_, '_>,
        src: Rectangle<f64, Buffer>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque: &[Rectangle<i32, Physical>],
    ) -> Result<(), Self::Error> {
        let Some(s) = &clip.look else { return clip.inner.draw(frame, src, dst, damage, opaque) };
        let Some(program) = s.program.clone() else { return Pixmanlike::draw(clip, frame, src, dst, damage) };
        let (c0, c1, k) = crate::look::clip_in_dst(s.own.to_f64(), s.clip.to_f64(), clip.inner.src(), clip.inner.transform(), src, dst);
        let frag = crate::blur::frag_map(frame)?;
        let (a, b) = (frag(c0), frag(c1));
        let rect = [a.0.min(b.0), a.1.min(b.1), a.0.max(b.0), a.1.max(b.1)];
        let radius = (s.radius as f64 * k) as f32;
        let radius = radius.min((rect[2] - rect[0]) / 2.0).min((rect[3] - rect[1]) / 2.0).max(0.0);
        frame.override_default_tex_program(
            program,
            vec![
                Uniform::new("clip", rect),
                Uniform::new("radius", radius),
                Uniform::new("dim", s.dim),
                Uniform::new("gray", s.gray),
                Uniform::new("light", s.light),
            ],
        );
        let res = clip.inner.draw(frame, src, dst, damage, &[]);
        frame.clear_tex_program_override();
        res
    }

    fn remember(wm: &mut Wm, r: &Self, id: u32, window: &Window) {
        crate::look::remember(wm, r, id, window);
    }

    fn ghost_elements(wm: &mut Wm, r: &mut Self, out: Point<i32, Logical>, os: f64) -> Vec<(Clip<TextureRenderElement<GlesTexture>>, Point<i32, Physical>, f64)> {
        crate::look::ghost_elements(wm, r, out, os)
    }

    fn shadow(wm: &mut Wm, r: &mut Self, id: u32, frame: Rectangle<i32, Logical>, alpha: f32) -> Option<PixelShaderElement> {
        crate::shadow::element(wm, r, id, frame, alpha)
    }
    fn focus_frame(wm: &mut Wm, r: &mut Self, id: u32, frame: Rectangle<i32, Logical>, alpha: f32) -> Option<PixelShaderElement> {
        crate::focusfx::element(wm, r, id, frame, alpha)
    }
    fn draw_shadow(
        el: &PixelShaderElement,
        frame: &mut Self::Frame<'_, '_>,
        src: Rectangle<f64, Buffer>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque: &[Rectangle<i32, Physical>],
    ) -> Result<(), Self::Error> {
        el.draw(frame, src, dst, damage, opaque)
    }

    fn blur_background(
        wm: &mut Wm,
        r: &mut Self,
        output: &str,
        size: Size<i32, Physical>,
        os: f64,
        bg: &[crate::backend::MapElement<Self>],
    ) -> Option<crate::blur::Bg> {
        crate::blur::background(wm, r, output, size, os, bg)
    }
    fn draw_backdrop(
        b: &crate::blur::Backdrop<Self>,
        frame: &mut Self::Frame<'_, '_>,
        src: Rectangle<f64, Buffer>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        _opaque: &[Rectangle<i32, Physical>],
    ) -> Result<(), Self::Error> {
        crate::blur::draw(b, frame, src, dst, damage)
    }

    type Off = GlesTexture;
    fn offscreen(&mut self, size: Size<i32, Buffer>) -> Result<GlesTexture, Self::Error> {
        Offscreen::<GlesTexture>::create_buffer(self, Fourcc::Abgr8888, size)
    }
    fn bind_off<'a>(&mut self, off: &'a mut GlesTexture) -> Result<Self::Framebuffer<'a>, Self::Error> {
        self.bind(off)
    }
}

impl Gfx for PixmanRenderer {
    const EFFECTS: bool = false;
    const NAME: &'static str = "pixman";

    fn draw_clip<E: RenderElement<Self>>(
        clip: &Clip<E>,
        frame: &mut Self::Frame<'_, '_>,
        src: Rectangle<f64, Buffer>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque: &[Rectangle<i32, Physical>],
    ) -> Result<(), Self::Error> {
        if clip.look.is_none() {
            return clip.inner.draw(frame, src, dst, damage, opaque);
        }
        Pixmanlike::draw(clip, frame, src, dst, damage)
    }

    type Off = pixman::Image<'static, 'static>;
    fn offscreen(&mut self, size: Size<i32, Buffer>) -> Result<Self::Off, Self::Error> {
        Offscreen::<pixman::Image<'static, 'static>>::create_buffer(self, Fourcc::Argb8888, size)
    }
    fn bind_off<'a>(&mut self, off: &'a mut Self::Off) -> Result<Self::Framebuffer<'a>, Self::Error> {
        self.bind(off)
    }
}

/// The shader-free clip: the surface drawn only inside the window geometry with its corners
/// cut as a staircase (whole pixels), dimming as a black veil over the same area.
struct Pixmanlike;

impl Pixmanlike {
    fn draw<R: Renderer, E: RenderElement<R>>(
        clip: &Clip<E>,
        frame: &mut R::Frame<'_, '_>,
        src: Rectangle<f64, Buffer>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
    ) -> Result<(), R::Error> {
        let Some(s) = &clip.look else { return clip.inner.draw(frame, src, dst, damage, &[]) };
        let (c0, c1, k) = crate::look::clip_in_dst(s.own.to_f64(), s.clip.to_f64(), clip.inner.src(), clip.inner.transform(), src, dst);
        // Element-local (damage is relative to dst).
        let (x0, y0) = (c0.0 - dst.loc.x as f64, c0.1 - dst.loc.y as f64);
        let (x1, y1) = (c1.0 - dst.loc.x as f64, c1.1 - dst.loc.y as f64);
        let shape = staircase(x0, y0, x1, y1, s.radius as f64 * k);
        let parts: Vec<Rectangle<i32, Physical>> =
            damage.iter().flat_map(|d| shape.iter().filter_map(move |r| d.intersection(*r))).collect();
        if parts.is_empty() {
            return Ok(());
        }
        clip.inner.draw(frame, src, dst, &parts, &[])?;
        if s.dim > 0.0 {
            frame.draw_solid(dst, &parts, Color32F::new(0.0, 0.0, 0.0, s.dim * clip.inner.alpha()))?;
        }
        Ok(())
    }
}

/// The rounded rectangle (x0, y0)–(x1, y1) with corner radius `r` as whole-pixel rectangles: one
/// row per pixel line inside the corners, one block between them. A pixel is in when its centre is.
pub fn staircase(x0: f64, y0: f64, x1: f64, y1: f64, r: f64) -> Vec<Rectangle<i32, Physical>> {
    let (ix0, iy0, ix1, iy1) = (x0.round() as i32, y0.round() as i32, x1.round() as i32, y1.round() as i32);
    if ix1 <= ix0 || iy1 <= iy0 {
        return Vec::new();
    }
    let r = r.min((x1 - x0) / 2.0).min((y1 - y0) / 2.0).max(0.0);
    let rows = r.ceil() as i32;
    if rows == 0 {
        return vec![Rectangle::new((ix0, iy0).into(), (ix1 - ix0, iy1 - iy0).into())];
    }
    let mut v = Vec::with_capacity(2 * rows as usize + 1);
    for i in 0..rows {
        // Distance of this pixel row's centre from the corner circle's centre line.
        let dy = r - (i as f64 + 0.5);
        let inset = if dy <= 0.0 { 0.0 } else { r - (r * r - dy * dy).max(0.0).sqrt() };
        let a = (x0 + inset).round() as i32;
        let b = (x1 - inset).round() as i32;
        if b <= a {
            continue;
        }
        for y in [iy0 + i, iy1 - 1 - i] {
            v.push(Rectangle::new((a, y).into(), (b - a, 1).into()));
        }
    }
    if iy1 - rows > iy0 + rows {
        v.push(Rectangle::new((ix0, iy0 + rows).into(), (ix1 - ix0, iy1 - iy0 - 2 * rows).into()));
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn staircase_cuts_corners() {
        let s = staircase(0.0, 0.0, 100.0, 50.0, 0.0);
        assert_eq!(s, vec![Rectangle::new((0, 0).into(), (100, 50).into())]);
        let s = staircase(0.0, 0.0, 100.0, 50.0, 10.0);
        // 10 rows top, 10 bottom, one block.
        assert_eq!(s.len(), 21);
        let area: i32 = s.iter().map(|r| r.size.w * r.size.h).sum();
        // A rounded rectangle loses (4 − π)·r² ≈ 86 px.
        assert!((5000 - area - 86).abs() <= 12, "{area}");
        // The first row is the narrowest and centred.
        assert!(s[0].loc.x > 3 && s[0].loc.x + s[0].size.w < 97);
        assert_eq!(s[0].loc.x, 100 - (s[0].loc.x + s[0].size.w));
        assert!(staircase(0.0, 0.0, 0.0, 10.0, 4.0).is_empty());
    }
}
