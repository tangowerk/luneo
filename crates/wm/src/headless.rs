//! Headless backend (B-197): luneo-wm draws into an offscreen texture nobody sees, with no input
//! devices. For CI and scripted tests (frame audit): everything else runs as nested, driven by
//! `luneo-wm msg` and clients. GLES on the first EGL device (a GPU's render node, or Mesa's
//! software device in a container without one; LUNEO_WM_HEADLESS_SOFTWARE=1 forces software).
//! LUNEO_WM_HEADLESS_SIZE=WxH sets the output's size (default 1920x1080), LUNEO_WM_HEADLESS_SCALE its scale (default 1).

use smithay::backend::allocator::Fourcc;
use smithay::backend::egl::native::EGLSurfacelessDisplay;
use smithay::backend::egl::{EGLContext, EGLDevice, EGLDisplay};
use smithay::backend::renderer::gles::{GlesRenderer, GlesTarget, GlesTexture};
use smithay::backend::renderer::{Bind, Offscreen};
use smithay::utils::{Physical, Size};

pub struct Target {
    renderer: GlesRenderer,
    texture: GlesTexture,
    /// A frame is in the texture: the next one may draw only the damage (age 1).
    drawn: bool,
}

/// The output size LUNEO_WM_HEADLESS_SIZE asks for (default 1920x1080).
pub fn size() -> Size<i32, Physical> {
    parse_size(std::env::var("LUNEO_WM_HEADLESS_SIZE").ok().as_deref()).unwrap_or((1920, 1080).into())
}

/// The output scale LUNEO_WM_HEADLESS_SCALE asks for (default 1).
pub fn scale() -> f64 {
    std::env::var("LUNEO_WM_HEADLESS_SCALE").ok().and_then(|s| s.trim().parse().ok()).filter(|s| (0.25..=10.0).contains(s)).unwrap_or(1.0)
}

fn parse_size(s: Option<&str>) -> Option<Size<i32, Physical>> {
    let (w, h) = s?.split_once('x')?;
    let (w, h) = (w.trim().parse::<i32>().ok()?, h.trim().parse::<i32>().ok()?);
    ((16..=16384).contains(&w) && (16..=16384).contains(&h)).then(|| (w, h).into())
}

fn display() -> Result<EGLDisplay, String> {
    let software = std::env::var_os("LUNEO_WM_HEADLESS_SOFTWARE").is_some_and(|v| v != "0");
    let devices: Vec<EGLDevice> = EGLDevice::enumerate().map(|d| d.collect()).unwrap_or_default();
    let pick = devices
        .iter()
        .find(|d| !software && !d.is_software() && d.render_device_path().is_ok())
        .or_else(|| devices.iter().find(|d| d.is_software()));
    if let Some(dev) = pick {
        // SAFETY: the device outlives nothing that borrows it; EGLDisplay keeps what it needs.
        match unsafe { EGLDisplay::new(dev.clone()) } {
            Ok(d) => return Ok(d),
            Err(e) => eprintln!("luneo-wm: headless: EGL device: {e}; trying surfaceless"),
        }
    }
    // SAFETY: as above.
    unsafe { EGLDisplay::new(EGLSurfacelessDisplay) }.map_err(|e| format!("headless EGL: {e}"))
}

impl Target {
    pub fn new(size: Size<i32, Physical>) -> Result<Target, String> {
        let display = display()?;
        let context = EGLContext::new(&display).map_err(|e| format!("headless EGL context: {e}"))?;
        // SAFETY: the context is new and only this renderer uses it.
        let mut renderer = unsafe { GlesRenderer::new(context) }.map_err(|e| format!("headless GLES: {e}"))?;
        let texture: GlesTexture = renderer
            .create_buffer(Fourcc::Abgr8888, (size.w, size.h).into())
            .map_err(|e| format!("headless target: {e}"))?;
        let device = EGLDevice::device_for_display(renderer.egl_context().display()).ok();
        let what = device.as_ref().and_then(|d| d.render_device_path().ok()).map_or_else(
            || if device.as_ref().is_some_and(|d| d.is_software()) { "software".into() } else { "surfaceless".into() },
            |p| p.display().to_string(),
        );
        eprintln!("luneo-wm: headless output {}x{} ({what})", size.w, size.h);
        Ok(Target { renderer, texture, drawn: false })
    }

    pub fn renderer(&mut self) -> &mut GlesRenderer {
        &mut self.renderer
    }

    pub fn buffer_age(&self) -> usize {
        usize::from(self.drawn)
    }

    pub fn bind(&mut self) -> Result<(&mut GlesRenderer, GlesTarget<'_>), String> {
        let fb = self.renderer.bind(&mut self.texture).map_err(|e| e.to_string())?;
        Ok((&mut self.renderer, fb))
    }

    pub fn submit(&mut self) {
        self.drawn = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes() {
        assert_eq!(parse_size(Some("1280x720")), Some((1280, 720).into()));
        assert_eq!(parse_size(Some(" 800 x 600 ")), Some((800, 600).into()));
        assert_eq!(parse_size(Some("8x8")), None);
        assert_eq!(parse_size(Some("wide")), None);
        assert_eq!(parse_size(None), None);
    }
}
