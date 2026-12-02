//! Wayland side of luneod: globals, the shared renderer, and the OSD surface lifecycle.
//!
//! Surfaces are layer-shell surfaces presenting the renderer's dmabufs with explicit sync.
//! A hidden surface keeps its layer surface and images (null buffer attached: unmapped, no
//! commits while idle) and is torn down only after [`FREE_AFTER`] without use.

use std::collections::HashMap;
use std::os::fd::AsFd;
use std::time::{Duration, Instant};

use calloop::{LoopHandle, RegistrationToken};
use luneo_render::{DRM_FORMAT_ARGB8888, ImagePool, Renderer};
use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState, Region},
    delegate_dispatch2, delegate_registry,
    dispatch2::Dispatch2,
    dmabuf::{DmabufFeedback, DmabufHandler, DmabufState},
    output::{OutputHandler, OutputState},
    reexports::calloop::{
        EventLoop,
        timer::{TimeoutAction, Timer},
    },
    reexports::calloop_wayland_source::WaylandSource,
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    shell::{
        WaylandSurface,
        wlr_layer::{Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface, LayerSurfaceConfigure},
    },
};
use wayland_client::{
    Connection, Proxy, QueueHandle,
    globals::registry_queue_init,
    protocol::{wl_buffer, wl_output, wl_surface},
};
use wayland_protocols::wp::{
    fractional_scale::v1::client::{wp_fractional_scale_manager_v1, wp_fractional_scale_v1},
    linux_dmabuf::zv1::client::{zwp_linux_buffer_params_v1, zwp_linux_dmabuf_feedback_v1},
    linux_drm_syncobj::v1::client::{
        wp_linux_drm_syncobj_manager_v1, wp_linux_drm_syncobj_surface_v1, wp_linux_drm_syncobj_timeline_v1,
    },
    viewporter::client::{wp_viewport, wp_viewporter},
};

use crate::daemon::Core;
use crate::osd::{self, OsdState, Phase};
use crate::theme::{FONT_FILES, Theme};

/// A hidden surface gives its images and layer surface back after this long.
pub const FREE_AFTER: Duration = Duration::from_secs(60);
/// Longest wait for the preferred scale before drawing at the last known one.
const SCALE_WAIT: Duration = Duration::from_millis(50);

type Timeline = wp_linux_drm_syncobj_timeline_v1::WpLinuxDrmSyncobjTimelineV1;

/// One layer surface with its images.
struct Surf {
    layer: LayerSurface,
    viewport: Option<wp_viewport::WpViewport>,
    frac: Option<wp_fractional_scale_v1::WpFractionalScaleV1>,
    sync: wp_linux_drm_syncobj_surface_v1::WpLinuxDrmSyncobjSurfaceV1,
    /// Preferred scale ×120 once the compositor told us.
    scale120: Option<u32>,
    logical: (u32, u32),
    configured: bool,
    mapped: bool,
    pool: ImagePool,
    buffers: HashMap<u64, (wl_buffer::WlBuffer, Timeline)>,
    /// Output the surface was created on (None: compositor's choice).
    output: Option<String>,
}

impl Surf {
    fn drop_buffers(&mut self, ids: Vec<u64>) {
        for id in ids {
            if let Some((b, t)) = self.buffers.remove(&id) {
                b.destroy();
                t.destroy();
            }
        }
    }
}

impl Drop for Surf {
    fn drop(&mut self) {
        // Extension objects first, then the layer surface (and its wl_surface) with the fields.
        self.sync.destroy();
        if let Some(v) = self.viewport.take() {
            v.destroy();
        }
        if let Some(f) = self.frac.take() {
            f.destroy();
        }
    }
}

#[derive(Default, Debug)]
pub struct Metrics {
    pub commits: u64,
    pub paints: u64,
    pub paint_us_total: u64,
    pub paint_us_max: u64,
    pub first_frame_ms: Option<f64>,
    pub last_show_ms: Option<f64>,
    pub shows: u64,
    pub frees: u64,
}

pub struct App {
    qh: QueueHandle<App>,
    handle: LoopHandle<'static, App>,
    registry_state: RegistryState,
    output_state: OutputState,
    compositor: CompositorState,
    layer_shell: LayerShell,
    frac_mgr: Option<wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1>,
    viewporter: Option<wp_viewporter::WpViewporter>,
    dmabuf: DmabufState,
    syncobj: wp_linux_drm_syncobj_manager_v1::WpLinuxDrmSyncobjManagerV1,
    feedback: Option<DmabufFeedback>,
    renderer: Option<Renderer>,
    pub theme: Theme,
    /// How long the OSD stays after the last change.
    pub linger: Duration,
    /// Output for the OSD by name (None: compositor's choice).
    pub output: Option<String>,
    /// Remembered scale per output name, so a new surface draws at the right scale at once.
    scales: HashMap<String, u32>,
    /// When set, the OSD stays until hidden explicitly (measurements).
    pub hold: bool,

    osd_surf: Option<Surf>,
    pub osd_state: Option<OsdState>,
    osd_phase: Phase,
    osd_requested: Option<Instant>,
    linger_timer: Option<RegistrationToken>,
    anim: Option<RegistrationToken>,
    free: Option<RegistrationToken>,
    scale_wait: Option<RegistrationToken>,

    pub metrics: Metrics,
    start: Instant,
    pub exit: bool,
    /// Daemon state (config, journal, IPC, sources); empty in the demo.
    pub core: Core,
}

/// Connects to Wayland, binds the globals, creates the renderer. Errors are fatal for luneod.
pub fn connect(theme: Theme) -> Result<(App, EventLoop<'static, App>), String> {
    let start = Instant::now();
    let conn = Connection::connect_to_env().map_err(|e| format!("no Wayland display: {e}"))?;
    let (globals, event_queue) = registry_queue_init::<App>(&conn).map_err(|e| e.to_string())?;
    let qh = event_queue.handle();
    let event_loop: EventLoop<App> = EventLoop::try_new().map_err(|e| e.to_string())?;
    let handle = event_loop.handle();
    WaylandSource::new(conn.clone(), event_queue)
        .insert(handle.clone())
        .map_err(|e| e.to_string())?;

    let mut app = App {
        qh: qh.clone(),
        handle,
        registry_state: RegistryState::new(&globals),
        output_state: OutputState::new(&globals, &qh),
        compositor: CompositorState::bind(&globals, &qh).map_err(|_| "compositor lacks wl_compositor")?,
        layer_shell: LayerShell::bind(&globals, &qh).map_err(|_| "compositor lacks wlr-layer-shell")?,
        frac_mgr: globals.bind(&qh, 1..=1, GlobalData).ok(),
        viewporter: globals.bind(&qh, 1..=1, GlobalData).ok(),
        dmabuf: DmabufState::new(&globals, &qh),
        syncobj: globals
            .bind(&qh, 1..=1, GlobalData)
            .map_err(|_| "compositor lacks wp_linux_drm_syncobj_manager_v1")?,
        feedback: None,
        renderer: None,
        theme,
        linger: osd::LINGER,
        output: None,
        scales: HashMap::new(),
        hold: false,
        osd_surf: None,
        osd_state: None,
        osd_phase: Phase::Hidden,
        osd_requested: None,
        linger_timer: None,
        anim: None,
        free: None,
        scale_wait: None,
        metrics: Metrics::default(),
        start,
        exit: false,
        core: Core::default(),
    };
    let mut event_loop = event_loop;
    app.init_renderer(&mut event_loop)?;
    Ok((app, event_loop))
}

impl App {
    /// Waits for the default dmabuf feedback, then creates the renderer on the compositor's device.
    fn init_renderer(&mut self, event_loop: &mut EventLoop<'static, App>) -> Result<(), String> {
        self.dmabuf.get_default_feedback(&self.qh).map_err(|_| "compositor lacks linux-dmabuf v4")?;
        let t = Instant::now();
        while self.feedback.is_none() && t.elapsed() < Duration::from_secs(2) {
            event_loop.dispatch(Some(Duration::from_millis(50)), self).map_err(|e| e.to_string())?;
        }
        let fb = self.feedback.take().ok_or("no dmabuf feedback")?;
        let dev = fb.main_device();
        let table = fb.format_table();
        let mut mods: Vec<u64> = fb
            .tranches()
            .iter()
            .filter(|t| t.device == dev)
            .flat_map(|t| t.formats.iter())
            .filter_map(|&i| table.get(i as usize))
            .filter(|f| f.format == DRM_FORMAT_ARGB8888)
            .map(|f| f.modifier)
            .collect();
        mods.sort_unstable();
        mods.dedup();
        self.renderer = Some(Renderer::new(dev, &mods, FONT_FILES)?);
        Ok(())
    }

    /// Handle of the event loop (cloned, so callers keep no borrow of the app).
    pub fn handle(&self) -> LoopHandle<'static, App> {
        self.handle.clone()
    }

    pub fn osd_visible(&self) -> bool {
        !matches!(self.osd_phase, Phase::Hidden | Phase::Leaving(_))
    }

    /// Shows (or updates) the OSD and restarts its linger time.
    pub fn show_osd(&mut self, st: OsdState) {
        crate::ipc::broadcast(
            self,
            "osd",
            serde_json::json!({ "kind": format!("{:?}", st.kind).to_lowercase(), "value": st.value, "muted": st.muted }),
        );
        let was_visible = self.osd_visible();
        self.osd_state = Some(st);
        self.cancel(Which::Free);
        if !self.hold {
            self.cancel(Which::Linger);
            self.linger_timer = self
                .handle
                .insert_source(Timer::from_duration(self.linger), |_, _, app: &mut App| {
                    app.linger_timer = None;
                    app.hide_osd();
                    TimeoutAction::Drop
                })
                .ok();
        }
        if was_visible {
            if matches!(self.osd_phase, Phase::Shown | Phase::Entering(_)) {
                self.draw_osd();
            }
            return;
        }
        // A hidden surface on another output than the wanted one is recreated there.
        if self.osd_surf.as_ref().is_some_and(|s| !s.mapped && s.output != self.output) {
            self.free_osd();
        }
        self.metrics.shows += 1;
        self.osd_requested = Some(Instant::now());
        self.osd_phase = Phase::Pending;
        self.cancel(Which::Anim);
        let g = osd::geometry(&self.theme);
        match &mut self.osd_surf {
            Some(s) if s.mapped => {
                // Was leaving: enter again from the current frame.
                self.osd_phase = Phase::Entering(self.anim_start());
                self.draw_osd();
            }
            Some(s) => {
                // Unmapped: a commit without buffer asks for a new configure.
                s.layer.set_size(g.w, g.h);
                s.layer.set_margin(0, 0, g.margin_bottom, 0);
                s.configured = false;
                s.layer.commit();
            }
            None => self.create_osd_surface(),
        }
    }

    /// Animations start one frame in, so their first repaint already shows a change.
    fn anim_start(&self) -> Instant {
        Instant::now() - osd::frame_interval(&self.theme)
    }

    pub fn hide_osd(&mut self) {
        self.cancel(Which::Linger);
        if !self.osd_visible() {
            return;
        }
        if matches!(self.osd_phase, Phase::Pending) || !self.osd_surf.as_ref().is_some_and(|s| s.mapped) {
            self.osd_phase = Phase::Hidden;
            self.unmap_osd();
            return;
        }
        self.osd_phase = Phase::Leaving(self.anim_start());
        self.draw_osd();
    }

    /// Switches the theme; a visible OSD is resized and redrawn.
    pub fn set_theme(&mut self, theme: Theme) {
        let same = osd::geometry(&self.theme) == osd::geometry(&theme);
        self.theme = theme;
        let g = osd::geometry(&self.theme);
        let Some(s) = &mut self.osd_surf else { return };
        if same {
            if s.mapped {
                self.draw_osd();
            }
        } else {
            s.layer.set_size(g.w, g.h);
            s.layer.set_margin(0, 0, g.margin_bottom, 0);
            if s.mapped {
                s.layer.commit(); // the configure with the new size redraws
            }
        }
    }

    /// Output the OSD surface lives on (None: none or compositor's choice).
    pub fn osd_output(&self) -> Option<&str> {
        self.osd_surf.as_ref().and_then(|s| s.output.as_deref())
    }

    fn create_osd_surface(&mut self) {
        let qh = &self.qh;
        let g = osd::geometry(&self.theme);
        let output = self.output.as_ref().and_then(|name| {
            self.output_state
                .outputs()
                .find(|o| self.output_state.info(o).and_then(|i| i.name).as_deref() == Some(name.as_str()))
        });
        let surface = self.compositor.create_surface(qh);
        // The OSD never takes input: clicks pass through.
        if let Ok(region) = Region::new(&self.compositor) {
            surface.set_input_region(Some(region.wl_region()));
        }
        let frac = self.frac_mgr.as_ref().map(|m| m.get_fractional_scale(&surface, qh, GlobalData));
        let viewport = self.viewporter.as_ref().map(|v| v.get_viewport(&surface, qh, GlobalData));
        let sync = self.syncobj.get_surface(&surface, qh, GlobalData);
        let layer = self.layer_shell.create_layer_surface(qh, surface, Layer::Overlay, Some("luneo-osd"), output.as_ref());
        layer.set_keyboard_interactivity(KeyboardInteractivity::None);
        layer.set_anchor(Anchor::BOTTOM);
        layer.set_size(g.w, g.h);
        layer.set_margin(0, 0, g.margin_bottom, 0);
        layer.set_exclusive_zone(-1);
        layer.commit();
        let scale120 = self.output.as_ref().and_then(|n| self.scales.get(n).copied());
        self.osd_surf = Some(Surf {
            layer,
            viewport,
            frac,
            sync,
            scale120,
            logical: (0, 0),
            configured: false,
            mapped: false,
            pool: ImagePool::default(),
            buffers: HashMap::new(),
            output: output.is_some().then(|| self.output.clone()).flatten(),
        });
    }

    /// Paints and commits the OSD for the current phase; keeps the animation timer running.
    fn draw_osd(&mut self) {
        let Some(st) = self.osd_state else { return };
        let Some(s) = &mut self.osd_surf else { return };
        if !s.configured || s.logical.0 == 0 {
            return;
        }
        let Some(scale120) = s.scale120.or(self.frac_mgr.is_none().then_some(120)) else {
            // Wait briefly for the preferred scale instead of drawing twice.
            if self.scale_wait.is_none() {
                self.scale_wait = self
                    .handle
                    .insert_source(Timer::from_duration(SCALE_WAIT), |_, _, app: &mut App| {
                        app.scale_wait = None;
                        if let Some(s) = &mut app.osd_surf
                            && s.scale120.is_none()
                        {
                            s.scale120 = Some(120);
                            app.draw_osd();
                        }
                        TimeoutAction::Drop
                    })
                    .ok();
            }
            return;
        };
        let now = Instant::now();
        if matches!(self.osd_phase, Phase::Pending) {
            self.osd_phase = Phase::Entering(now - osd::frame_interval(&self.theme));
        }
        let t = self.theme;
        let vis = osd::progress(&t, self.osd_phase, now);
        let scale = scale120 as f64 / 120.0;
        let (lw, lh) = s.logical;
        let (w, h) = ((lw as f64 * scale).round() as u32, (lh as f64 * scale).round() as u32);

        let t0 = Instant::now();
        let r = self.renderer.as_mut().expect("renderer");
        let mut c = r.canvas(scale as f32);
        osd::paint(&mut c, &t, &st, vis, h as f32 / scale as f32);
        let frame = r.render(&mut s.pool, w, h);
        let us = t0.elapsed().as_micros() as u64;
        let freed = s.pool.take_freed();
        s.drop_buffers(freed);
        self.metrics.paints += 1;
        self.metrics.paint_us_total += us;
        self.metrics.paint_us_max = self.metrics.paint_us_max.max(us);

        if let Some(new) = frame.new {
            let params = self.dmabuf.create_params(&self.qh).expect("dmabuf params");
            for (plane, (fd, offset, stride)) in new.planes.iter().enumerate() {
                params.add(fd.as_fd(), plane as u32, *offset, *stride, new.modifier);
            }
            let (buffer, _) = params.create_immed(
                new.w as i32,
                new.h as i32,
                DRM_FORMAT_ARGB8888,
                zwp_linux_buffer_params_v1::Flags::empty(),
                &self.qh,
            );
            let timeline = self.syncobj.import_timeline(new.timeline.as_fd(), &self.qh, GlobalData);
            s.buffers.insert(frame.id, (buffer, timeline));
        }
        let (buffer, timeline) = &s.buffers[&frame.id];
        let surface = s.layer.wl_surface();
        match &s.viewport {
            Some(v) => v.set_destination(lw as i32, lh as i32),
            None => surface.set_buffer_scale(scale.ceil() as i32),
        }
        s.sync.set_acquire_point(timeline, (frame.acquire >> 32) as u32, frame.acquire as u32);
        s.sync.set_release_point(timeline, (frame.release >> 32) as u32, frame.release as u32);
        surface.attach(Some(buffer), 0, 0);
        surface.damage_buffer(0, 0, w as i32, h as i32);
        surface.commit();
        s.mapped = true;
        self.metrics.commits += 1;
        let ms = |d: Duration| d.as_secs_f64() * 1000.0;
        if self.metrics.first_frame_ms.is_none() {
            self.metrics.first_frame_ms = Some(ms(self.start.elapsed()));
        }
        if let Some(t) = self.osd_requested.take() {
            self.metrics.last_show_ms = Some(ms(t.elapsed()));
        }

        // Animation: next repaint, or settle.
        if osd::settled(&t, self.osd_phase, now) {
            self.cancel(Which::Anim);
            match self.osd_phase {
                Phase::Entering(_) => self.osd_phase = Phase::Shown,
                Phase::Leaving(_) => {
                    self.osd_phase = Phase::Hidden;
                    self.unmap_osd();
                }
                _ => {}
            }
        } else if self.anim.is_none() {
            self.anim = self
                .handle
                .insert_source(Timer::from_duration(osd::frame_interval(&t)), |_, _, app: &mut App| {
                    app.anim = None;
                    app.draw_osd();
                    TimeoutAction::Drop
                })
                .ok();
        }
    }

    /// Renders the fully visible OSD offscreen: (w, h, premultiplied RGBA).
    pub fn snapshot_osd(&mut self, st: OsdState, scale: f32) -> Result<(u32, u32, Vec<u8>), String> {
        let g = osd::geometry(&self.theme);
        let (w, h) = ((g.w as f32 * scale).round() as u32, (g.h as f32 * scale).round() as u32);
        let r = self.renderer.as_mut().expect("renderer");
        let mut c = r.canvas(scale);
        osd::paint(&mut c, &self.theme, &st, 1.0, h as f32 / scale);
        Ok((w, h, r.snapshot(w, h)?))
    }

    /// Hides the surface with a null buffer and schedules freeing its resources.
    fn unmap_osd(&mut self) {
        if let Some(s) = &mut self.osd_surf {
            if s.mapped {
                let surface = s.layer.wl_surface();
                surface.attach(None, 0, 0);
                surface.commit();
                self.metrics.commits += 1;
                s.mapped = false;
            }
            s.configured = false;
        }
        self.cancel(Which::Free);
        self.free = self
            .handle
            .insert_source(Timer::from_duration(FREE_AFTER), |_, _, app: &mut App| {
                app.free = None;
                app.free_osd();
                TimeoutAction::Drop
            })
            .ok();
    }

    /// Destroys the hidden OSD surface and its images; the Vulkan context stays.
    pub fn free_osd(&mut self) {
        if self.osd_visible() {
            return;
        }
        if let Some(mut s) = self.osd_surf.take() {
            let r = self.renderer.as_mut().expect("renderer");
            r.release(&mut s.pool, Duration::from_millis(50));
            let freed = s.pool.take_freed();
            s.drop_buffers(freed);
            self.metrics.frees += 1;
        }
    }

    fn cancel(&mut self, which: Which) {
        let slot = match which {
            Which::Linger => &mut self.linger_timer,
            Which::Anim => &mut self.anim,
            Which::Free => &mut self.free,
        };
        if let Some(t) = slot.take() {
            self.handle.remove(t);
        }
    }

    pub fn metrics_json(&self) -> String {
        let m = &self.metrics;
        let avg = m.paint_us_total.checked_div(m.paints).unwrap_or(0);
        let opt = |v: Option<f64>| v.map_or("null".into(), |v| format!("{v:.2}"));
        let st = self.renderer.as_ref().map(|r| r.stats());
        format!(
            "{{\"variant\":\"luneod-osd\",\"theme\":\"{:?}\",\"visible\":{},\"commits\":{},\"paints\":{},\"paint_avg_us\":{avg},\"paint_max_us\":{},\"first_frame_ms\":{},\"last_show_ms\":{},\"shows\":{},\"frees\":{},\"atlas_glyphs\":{},\"atlas_bytes\":{},\"vector_bytes\":{},\"gpu_text_bytes\":{}}}",
            self.theme.name,
            self.osd_visible(),
            m.commits,
            m.paints,
            m.paint_us_max,
            opt(m.first_frame_ms),
            opt(m.last_show_ms),
            m.shows,
            m.frees,
            st.map_or(0, |s| s.atlas_glyphs),
            st.map_or(0, |s| s.atlas_bytes),
            st.map_or(0, |s| s.vector_bytes),
            st.map_or(0, |s| s.gpu_text_bytes),
        )
    }

    fn on_scale(&mut self, scale120: u32) {
        if let Some(name) = self.osd_surf.as_ref().and_then(|s| s.output.clone()) {
            self.scales.insert(name, scale120);
        }
        let Some(s) = &mut self.osd_surf else { return };
        if s.scale120 == Some(scale120) {
            return;
        }
        s.scale120 = Some(scale120);
        if let Some(t) = self.scale_wait.take() {
            self.handle.remove(t);
        }
        if s.configured && self.osd_visible() {
            self.draw_osd();
        }
    }
}

#[derive(Clone, Copy)]
enum Which {
    Linger,
    Anim,
    Free,
}

/// User data for the extra protocol objects.
pub struct GlobalData;

macro_rules! ignore_events {
    ($($t:ty),* $(,)?) => {$(
        impl Dispatch2<$t, App> for GlobalData {
            fn event(&self, _: &mut App, _: &$t, _: <$t as Proxy>::Event, _: &Connection, _: &QueueHandle<App>) {}
        }
    )*};
}

ignore_events!(
    wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1,
    wp_viewporter::WpViewporter,
    wp_viewport::WpViewport,
    wp_linux_drm_syncobj_manager_v1::WpLinuxDrmSyncobjManagerV1,
    wp_linux_drm_syncobj_surface_v1::WpLinuxDrmSyncobjSurfaceV1,
    wp_linux_drm_syncobj_timeline_v1::WpLinuxDrmSyncobjTimelineV1,
);

impl Dispatch2<wp_fractional_scale_v1::WpFractionalScaleV1, App> for GlobalData {
    fn event(
        &self,
        app: &mut App,
        frac: &wp_fractional_scale_v1::WpFractionalScaleV1,
        event: wp_fractional_scale_v1::Event,
        _: &Connection,
        _: &QueueHandle<App>,
    ) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event
            && app.osd_surf.as_ref().and_then(|s| s.frac.as_ref()).map(|f| f.id()) == Some(frac.id())
        {
            app.on_scale(scale);
        }
    }
}

impl DmabufHandler for App {
    fn dmabuf_state(&mut self) -> &mut DmabufState {
        &mut self.dmabuf
    }
    fn dmabuf_feedback(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        proxy: &zwp_linux_dmabuf_feedback_v1::ZwpLinuxDmabufFeedbackV1,
        feedback: DmabufFeedback,
    ) {
        self.feedback = Some(feedback);
        proxy.destroy();
    }
    fn created(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &zwp_linux_buffer_params_v1::ZwpLinuxBufferParamsV1, _: wl_buffer::WlBuffer) {}
    fn failed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &zwp_linux_buffer_params_v1::ZwpLinuxBufferParamsV1) {
        eprintln!("luneod: dmabuf import failed");
    }
    // Image reuse is driven by the release timeline point, not wl_buffer.release.
    fn released(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_buffer::WlBuffer) {}
}

impl CompositorHandler for App {
    fn scale_factor_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, factor: i32) {
        // Integer fallback only when fractional-scale-v1 is missing.
        if self.frac_mgr.is_none() {
            self.on_scale(factor as u32 * 120);
        }
    }
    fn transform_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: wl_output::Transform) {}
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {}
    fn surface_enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
    fn surface_leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
}

impl OutputHandler for App {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl LayerShellHandler for App {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, layer: &LayerSurface) {
        // The compositor removed it (e.g. its output is gone): forget it, recreate on next show.
        if self.osd_surf.as_ref().is_some_and(|s| &s.layer == layer) {
            self.osd_phase = Phase::Hidden;
            self.cancel(Which::Anim);
            self.free_osd();
        }
    }

    fn configure(&mut self, _: &Connection, _: &QueueHandle<Self>, layer: &LayerSurface, cfg: LayerSurfaceConfigure, _: u32) {
        let Some(s) = &mut self.osd_surf else { return };
        if &s.layer != layer {
            return;
        }
        let size = (cfg.new_size.0, cfg.new_size.1);
        if s.configured && s.logical == size && s.mapped {
            return; // nothing changed: no repaint, no commit
        }
        s.logical = size;
        s.configured = true;
        if self.osd_visible() {
            self.draw_osd();
        }
    }
}

impl ProvidesRegistryState for App {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    registry_handlers![OutputState];
}

delegate_registry!(App);
delegate_dispatch2!(App);
