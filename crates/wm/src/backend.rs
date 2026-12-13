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
    /// Frame callbacks wait for this timer (they go out at most once per refresh).
    frames_timer: bool,
    last_frames: Option<std::time::Instant>,
}

impl Backend {
    pub fn renderer(&mut self) -> &mut GlesRenderer {
        self.gfx.renderer()
    }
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
    wm.space.map_output(&output, (0, 0));
    wm.output = Some(output.clone());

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

    wm.backend = Some(Backend { damage: OutputDamageTracker::from_output(&output), gfx, frames_timer: false, last_frames: None });

    event_loop
        .handle()
        .insert_source(events, |event, _, wm| match event {
            WinitEvent::Resized { size, scale_factor } => {
                let Some(output) = wm.output.clone() else { return };
                let mode = Mode { size, refresh: 60_000 };
                output.change_current_state(Some(mode), None, Some(Scale::Fractional(scale_factor)), None);
                output.set_preferred(mode);
                layer_map_for_output(&output).arrange();
                if let Some(b) = wm.backend.as_mut() {
                    b.damage = OutputDamageTracker::from_output(&output);
                }
                wm.send_scale_all();
                wm.arrange();
            }
            WinitEvent::Input(event) => crate::input::handle(wm, event),
            WinitEvent::Redraw | WinitEvent::Focus(_) => wm.schedule_redraw(),
            WinitEvent::CloseRequested => wm.signal.stop(),
        })
        .map_err(|e| format!("winit source: {e}"))?;
    Ok(())
}

/// Renders the output if anything changed, then lets the clients draw their next frame.
pub fn render(wm: &mut Wm) {
    let Some(output) = wm.output.clone() else { return };
    let Some(b) = wm.backend.as_mut() else { return };
    let age = b.gfx.buffer_age().unwrap_or(0);
    let damage = {
        let Ok((renderer, mut fb)) = b.gfx.bind() else { return };
        match render_output::<_, smithay::backend::renderer::element::surface::WaylandSurfaceRenderElement<GlesRenderer>, _, _>(
            &output,
            renderer,
            &mut fb,
            1.0,
            age,
            [&wm.space],
            &[],
            &mut b.damage,
            CLEAR,
        ) {
            Ok(r) => r.damage.cloned(),
            Err(e) => {
                eprintln!("luneo-wm: render failed: {e:?}");
                None
            }
        }
    };
    if let Some(damage) = damage {
        if let Err(e) = b.gfx.submit(Some(&damage)) {
            eprintln!("luneo-wm: submit failed: {e}");
        }
    }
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

fn send_frames(wm: &mut Wm) {
    let Some(output) = wm.output.clone() else { return };
    let now = wm.start.elapsed();
    let throttle = Some(Duration::from_millis(995));
    for window in wm.space.elements() {
        window.send_frame(&output, now, throttle, |_, _| Some(output.clone()));
    }
    let map = layer_map_for_output(&output);
    for layer in map.layers() {
        layer.send_frame(&output, now, throttle, |_, _| Some(output.clone()));
    }
}

/// Shows the cursor a client asked for on the host window (W1: named cursors only).
pub fn apply_cursor(wm: &mut Wm) {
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
