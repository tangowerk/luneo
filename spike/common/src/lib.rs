//! Shared Wayland plumbing for the M2 rendering spike.
//!
//! Both variants (own renderer, Slint) use exactly this code for surfaces, buffers, scaling,
//! timers and metrics, so the comparison only measures the painting part.

mod layout;
mod model;

pub use layout::*;
pub use model::*;

use std::time::{Duration, Instant};

use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState, Region},
    delegate_dispatch2, delegate_registry,
    dispatch2::Dispatch2,
    output::{OutputHandler, OutputState},
    reexports::{
        calloop::{
            EventLoop,
            signals::{Signal, Signals},
            timer::{TimeoutAction, Timer},
        },
        calloop_wayland_source::WaylandSource,
    },
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    shell::{
        WaylandSurface,
        wlr_layer::{
            Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface,
            LayerSurfaceConfigure,
        },
    },
    shm::{
        Shm, ShmHandler,
        slot::{Buffer, SlotPool},
    },
};
use wayland_client::{
    Connection, Proxy, QueueHandle,
    globals::registry_queue_init,
    protocol::{wl_output, wl_shm, wl_surface},
};
use wayland_protocols::wp::{
    fractional_scale::v1::client::{wp_fractional_scale_manager_v1, wp_fractional_scale_v1},
    linux_dmabuf::zv1::client::{zwp_linux_buffer_params_v1, zwp_linux_dmabuf_feedback_v1},
    linux_drm_syncobj::v1::client::{
        wp_linux_drm_syncobj_manager_v1, wp_linux_drm_syncobj_surface_v1, wp_linux_drm_syncobj_timeline_v1,
    },
    viewporter::client::{wp_viewport, wp_viewporter},
};
use smithay_client_toolkit::dmabuf::{DmabufFeedback, DmabufHandler, DmabufState};
use std::collections::HashMap;
use std::os::fd::{AsFd, OwnedFd};
use wayland_client::protocol::wl_buffer;

/// Which of the two info panel surfaces is painted.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Surf {
    Strip,
    Column,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Theme {
    Ember,
    Glass,
}

/// A rendering backend. `rgba` is premultiplied RGBA8, `w`×`h` physical pixels,
/// logical size is `w / scale` × `h / scale`.
pub trait Painter: 'static {
    #[allow(clippy::too_many_arguments)]
    fn paint(&mut self, _which: Surf, _model: &Model, _theme: Theme, _w: u32, _h: u32, _scale: f64, _rgba: &mut [u8]) {
        unimplemented!("CPU painting")
    }
    /// GPU painters return themselves here; the shm path is then not used.
    fn gpu(&mut self) -> Option<&mut dyn GpuPainter> {
        None
    }
}

/// GPU backend: renders into its own dmabufs, synchronised with explicit sync
/// (`wp_linux_drm_syncobj_v1`). The common code owns the Wayland side (wl_buffers, timelines).
pub trait GpuPainter {
    /// Called once with the compositor's main device and the ARGB8888 modifiers it accepts.
    fn init(&mut self, main_device: u64, modifiers: &[u64]) -> Result<(), String>;
    /// Renders one frame for `which` at `w`×`h` physical pixels; GPU work is submitted, not waited for.
    #[allow(clippy::too_many_arguments)]
    fn render(&mut self, which: Surf, model: &Model, theme: Theme, w: u32, h: u32, scale: f64) -> GpuFrame;
    /// Images that are no longer used (their wl_buffer and timeline can be destroyed).
    fn take_freed(&mut self) -> Vec<u64>;
    /// All surfaces are gone: free the images, keep the context.
    fn hide(&mut self);
}

/// One rendered image. `new` is set the first time an image is presented.
pub struct GpuFrame {
    pub id: u64,
    pub new: Option<NewImage>,
    pub acquire: u64,
    pub release: u64,
}

pub struct NewImage {
    pub w: u32,
    pub h: u32,
    pub modifier: u64,
    /// (fd, offset, stride) per memory plane.
    pub planes: Vec<(OwnedFd, u32, u32)>,
    /// DRM syncobj fd of the image's timeline semaphore.
    pub timeline: OwnedFd,
}

pub const DRM_FORMAT_ARGB8888: u32 = u32::from_le_bytes(*b"AR24");

/// Logical geometry of the info panel per theme (from docs/design-tokens.md).
pub struct Geometry {
    pub inset: u32,
    pub strip_h: u32,
    pub col_w: u32,
    pub col_h: u32,
    pub col_top: u32,
}

pub fn geometry(theme: Theme) -> Geometry {
    match theme {
        Theme::Ember => Geometry { inset: 0, strip_h: 36, col_w: 380, col_h: 480, col_top: 46 },
        Theme::Glass => Geometry { inset: 8, strip_h: 40, col_w: 380, col_h: 480, col_top: 58 },
    }
}

#[derive(Default, Debug)]
struct Metrics {
    commits: u64,
    paints: u64,
    paint_us_total: u64,
    paint_us_max: u64,
    first_frame_ms: Option<f64>,
    last_show_ms: Option<f64>,
}

struct Slot {
    which: Surf,
    layer: LayerSurface,
    viewport: Option<wp_viewport::WpViewport>,
    frac: Option<wp_fractional_scale_v1::WpFractionalScaleV1>,
    scale120: u32,
    logical: (u32, u32),
    configured: bool,
    drawn: bool,
    buffer: Option<Buffer>,
    sync: Option<wp_linux_drm_syncobj_surface_v1::WpLinuxDrmSyncobjSurfaceV1>,
}

impl Drop for Slot {
    fn drop(&mut self) {
        if let Some(s) = self.sync.take() {
            s.destroy();
        }
        if let Some(v) = self.viewport.take() {
            v.destroy();
        }
        if let Some(f) = self.frac.take() {
            f.destroy();
        }
    }
}

pub struct App<P: Painter> {
    variant: &'static str,
    qh: QueueHandle<App<P>>,
    registry_state: RegistryState,
    output_state: OutputState,
    compositor: CompositorState,
    layer_shell: LayerShell,
    shm: Shm,
    frac_mgr: Option<wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1>,
    viewporter: Option<wp_viewporter::WpViewporter>,
    format: wl_shm::Format,
    pool: Option<SlotPool>,
    slots: Vec<Slot>,
    dmabuf: DmabufState,
    syncobj: Option<wp_linux_drm_syncobj_manager_v1::WpLinuxDrmSyncobjManagerV1>,
    feedback: Option<DmabufFeedback>,
    /// Presented GPU images by id: their wl_buffer and imported timeline.
    gpu_buffers: HashMap<u64, (wl_buffer::WlBuffer, wp_linux_drm_syncobj_timeline_v1::WpLinuxDrmSyncobjTimelineV1)>,
    painter: P,
    model: Model,
    theme: Theme,
    metrics: Metrics,
    start: Instant,
    show_requested: Option<Instant>,
    exit: bool,
}

struct Args {
    theme: Theme,
    hidden: bool,
    tick: Option<Duration>,
    bench: Option<u32>,
}

fn parse_args() -> Args {
    let mut a = Args { theme: Theme::Ember, hidden: false, tick: None, bench: None };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--theme" => {
                a.theme = match it.next().as_deref() {
                    Some("glass") => Theme::Glass,
                    _ => Theme::Ember,
                }
            }
            "--hidden" => a.hidden = true,
            "--tick-ms" => a.tick = it.next().and_then(|v| v.parse().ok()).map(Duration::from_millis),
            "--bench" => a.bench = it.next().and_then(|v| v.parse().ok()),
            "--floor" => {} // read by the vk variant
            other => eprintln!("unknown argument {other}"),
        }
    }
    a
}

/// Time until the next full minute (clock refresh when no `--tick-ms` is given).
fn until_next_minute() -> Duration {
    let now = chrono::Local::now();
    let secs = 60 - (now.timestamp() % 60) as u64;
    Duration::from_secs(secs) - Duration::from_nanos(now.timestamp_subsec_nanos() as u64)
        + Duration::from_millis(5)
}

/// Offscreen render benchmark: paints both surfaces `n` times at scale 1.25 without Wayland.
fn bench<P: Painter>(painter: &mut P, theme: Theme, n: u32) {
    if painter.gpu().is_some() {
        eprintln!("--bench is CPU only");
        return;
    }
    let g = geometry(theme);
    let scale = 1.25;
    let model = Model::sample();
    for (which, lw, lh) in [(Surf::Strip, 1536 - 2 * g.inset, g.strip_h), (Surf::Column, g.col_w, g.col_h)] {
        let (w, h) = ((lw as f64 * scale).round() as u32, (lh as f64 * scale).round() as u32);
        let mut buf = vec![0u8; (w * h * 4) as usize];
        let t0 = Instant::now();
        painter.paint(which, &model, theme, w, h, scale, &mut buf);
        let first = t0.elapsed();
        let t1 = Instant::now();
        for _ in 0..n {
            painter.paint(which, &model, theme, w, h, scale, &mut buf);
        }
        let avg = t1.elapsed() / n.max(1);
        println!(
            "{{\"bench\":\"{which:?}\",\"w\":{w},\"h\":{h},\"first_us\":{},\"avg_us\":{}}}",
            first.as_micros(),
            avg.as_micros()
        );
        if std::env::var_os("SPIKE_DUMP").is_some() {
            dump_ppm(&format!("/tmp/spike-{which:?}.ppm"), w, h, &buf);
        }
    }
}

/// Writes the buffer composited over the wallpaper-ish grey as PPM (visual check without Wayland).
fn dump_ppm(path: &str, w: u32, h: u32, rgba: &[u8]) {
    let mut out = format!("P6\n{w} {h}\n255\n").into_bytes();
    for px in rgba.chunks_exact(4) {
        let a = px[3] as u32;
        for c in &px[..3] {
            out.push((*c as u32 + 40 * (255 - a) / 255) as u8);
        }
    }
    std::fs::write(path, out).ok();
}

pub fn run<P: Painter>(variant: &'static str, mut painter: P) {
    let start = Instant::now();
    let args = parse_args();
    if let Some(n) = args.bench {
        bench(&mut painter, args.theme, n);
        return;
    }

    let conn = Connection::connect_to_env().expect("no wayland display");
    let (globals, event_queue) = registry_queue_init::<App<P>>(&conn).expect("registry");
    let qh = event_queue.handle();

    let compositor = CompositorState::bind(&globals, &qh).expect("wl_compositor");
    let layer_shell = LayerShell::bind(&globals, &qh).expect("layer shell");
    let shm = Shm::bind(&globals, &qh).expect("wl_shm");
    let frac_mgr = globals.bind(&qh, 1..=1, GlobalData).ok();
    let viewporter = globals.bind(&qh, 1..=1, GlobalData).ok();

    let mut app = App {
        variant,
        qh: qh.clone(),
        registry_state: RegistryState::new(&globals),
        output_state: OutputState::new(&globals, &qh),
        compositor,
        layer_shell,
        shm,
        frac_mgr,
        viewporter,
        format: wl_shm::Format::Argb8888,
        pool: None,
        slots: Vec::new(),
        dmabuf: DmabufState::new(&globals, &qh),
        syncobj: globals.bind(&qh, 1..=1, GlobalData).ok(),
        feedback: None,
        gpu_buffers: HashMap::new(),
        painter,
        model: Model::sample(),
        theme: args.theme,
        metrics: Metrics::default(),
        start,
        show_requested: None,
        exit: false,
    };

    let mut event_loop: EventLoop<App<P>> = EventLoop::try_new().expect("event loop");
    let handle = event_loop.handle();
    WaylandSource::new(conn.clone(), event_queue).insert(handle.clone()).expect("wayland source");

    // Learn the shm formats before the first buffer is created.
    conn.roundtrip().ok();
    event_loop.dispatch(Some(Duration::ZERO), &mut app).ok();
    if app.shm.formats().contains(&wl_shm::Format::Abgr8888) {
        app.format = wl_shm::Format::Abgr8888; // byte order R,G,B,A: no swizzle needed
    }
    if app.painter.gpu().is_some() {
        app.init_gpu(&mut event_loop);
    }

    let signals = Signals::new(&[Signal::SIGUSR1, Signal::SIGUSR2, Signal::SIGTERM, Signal::SIGINT])
        .expect("signals");
    handle
        .insert_source(signals, |ev, _, app: &mut App<P>| match ev.signal() {
            Signal::SIGUSR1 => app.print_metrics(),
            Signal::SIGUSR2 => app.toggle(),
            _ => app.exit = true,
        })
        .expect("signal source");

    let tick = args.tick;
    let first = tick.unwrap_or_else(until_next_minute);
    handle
        .insert_source(Timer::from_duration(first), move |_, _, app: &mut App<P>| {
            app.model.refresh_clock();
            if !app.slots.is_empty() {
                app.redraw(Surf::Strip);
            }
            TimeoutAction::ToDuration(tick.unwrap_or_else(until_next_minute))
        })
        .expect("timer");

    if !args.hidden {
        app.show();
    }

    while !app.exit {
        event_loop.dispatch(None, &mut app).expect("dispatch");
    }
    app.print_metrics();
}

impl<P: Painter> App<P> {
    /// Waits for the default dmabuf feedback and hands device + modifiers to the GPU painter.
    fn init_gpu(&mut self, event_loop: &mut EventLoop<App<P>>) {
        assert!(self.syncobj.is_some(), "compositor lacks wp_linux_drm_syncobj_manager_v1");
        self.dmabuf.get_default_feedback(&self.qh).expect("linux-dmabuf v4+");
        let t = Instant::now();
        while self.feedback.is_none() && t.elapsed() < Duration::from_secs(2) {
            event_loop.dispatch(Some(Duration::from_millis(50)), self).ok();
        }
        let fb = self.feedback.take().expect("no dmabuf feedback");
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
        mods.dedup();
        self.painter.gpu().unwrap().init(dev, &mods).expect("gpu init");
    }

    fn print_metrics(&self) {
        use std::io::Write;
        let m = &self.metrics;
        let avg = if m.paints > 0 { m.paint_us_total / m.paints } else { 0 };
        let opt = |v: Option<f64>| v.map_or("null".into(), |v| format!("{v:.2}"));
        println!(
            "{{\"variant\":\"{}\",\"format\":\"{:?}\",\"visible\":{},\"commits\":{},\"paints\":{},\"paint_avg_us\":{avg},\"paint_max_us\":{},\"first_frame_ms\":{},\"last_show_ms\":{}}}",
            self.variant,
            self.format,
            !self.slots.is_empty(),
            m.commits,
            m.paints,
            m.paint_us_max,
            opt(m.first_frame_ms),
            opt(m.last_show_ms),
        );
        std::io::stdout().flush().ok();
    }

    fn toggle(&mut self) {
        if self.slots.is_empty() {
            self.show_requested = Some(Instant::now());
            self.show();
        } else {
            self.slots.clear();
            self.pool = None; // give the shm memory back while hidden
            if let Some(g) = self.painter.gpu() {
                g.hide();
                self.drop_gpu_buffers(None);
            }
        }
    }

    fn show(&mut self) {
        let qh = self.qh.clone();
        let g = geometry(self.theme);
        for which in [Surf::Strip, Surf::Column] {
            let surface = self.compositor.create_surface(&qh);
            // Pass clicks through: the spike only measures drawing.
            if let Ok(region) = Region::new(&self.compositor) {
                surface.set_input_region(Some(region.wl_region()));
            }
            let frac = self.frac_mgr.as_ref().map(|m| m.get_fractional_scale(&surface, &qh, GlobalData));
            let viewport = self.viewporter.as_ref().map(|v| v.get_viewport(&surface, &qh, GlobalData));
            let layer = self.layer_shell.create_layer_surface(&qh, surface, Layer::Overlay, Some("luneo-spike"), None);
            layer.set_keyboard_interactivity(KeyboardInteractivity::None);
            match which {
                Surf::Strip => {
                    layer.set_anchor(Anchor::TOP | Anchor::LEFT | Anchor::RIGHT);
                    layer.set_size(0, g.strip_h);
                    layer.set_margin(g.inset as i32, g.inset as i32, 0, g.inset as i32);
                }
                Surf::Column => {
                    layer.set_anchor(Anchor::TOP | Anchor::RIGHT);
                    layer.set_size(g.col_w, g.col_h);
                    layer.set_margin(g.col_top as i32, g.inset as i32, 0, 0);
                }
            }
            layer.set_exclusive_zone(-1);
            let sync = if self.painter.gpu().is_some() {
                self.syncobj.as_ref().map(|m| m.get_surface(layer.wl_surface(), &qh, GlobalData))
            } else {
                None
            };
            layer.commit();
            self.slots.push(Slot {
                which,
                layer,
                viewport,
                frac,
                scale120: 120,
                logical: (0, 0),
                configured: false,
                drawn: false,
                buffer: None,
                sync,
            });
        }
    }

    fn slot_index(&self, surface: &wl_surface::WlSurface) -> Option<usize> {
        self.slots.iter().position(|s| s.layer.wl_surface() == surface)
    }

    fn redraw(&mut self, which: Surf) {
        if let Some(i) = self.slots.iter().position(|s| s.which == which) {
            self.draw(i);
        }
    }

    fn drop_gpu_buffers(&mut self, ids: Option<Vec<u64>>) {
        let ids = ids.unwrap_or_else(|| self.gpu_buffers.keys().copied().collect());
        for id in ids {
            if let Some((b, t)) = self.gpu_buffers.remove(&id) {
                b.destroy();
                t.destroy();
            }
        }
    }

    fn draw(&mut self, i: usize) {
        if self.painter.gpu().is_some() {
            return self.draw_gpu(i);
        }
        let format = self.format;
        let slot = &mut self.slots[i];
        if !slot.configured || slot.logical.0 == 0 {
            return;
        }
        let scale = slot.scale120 as f64 / 120.0;
        let (lw, lh) = slot.logical;
        let (w, h) = ((lw as f64 * scale).round() as u32, (lh as f64 * scale).round() as u32);
        let pool = self
            .pool
            .get_or_insert_with(|| SlotPool::new((w * h * 4) as usize, &self.shm).expect("pool"));
        let (buffer, canvas) = pool.create_buffer(w as i32, h as i32, (w * 4) as i32, format).expect("buffer");

        let t = Instant::now();
        canvas.fill(0);
        self.painter.paint(slot.which, &self.model, self.theme, w, h, scale, canvas);
        if format == wl_shm::Format::Argb8888 {
            for px in canvas.chunks_exact_mut(4) {
                px.swap(0, 2);
            }
        }
        let us = t.elapsed().as_micros() as u64;
        self.metrics.paints += 1;
        self.metrics.paint_us_total += us;
        self.metrics.paint_us_max = self.metrics.paint_us_max.max(us);

        let surface = slot.layer.wl_surface();
        if let Some(v) = &slot.viewport {
            v.set_destination(lw as i32, lh as i32);
        } else {
            surface.set_buffer_scale(scale.ceil() as i32);
        }
        surface.damage_buffer(0, 0, w as i32, h as i32);
        buffer.attach_to(surface).expect("attach");
        surface.commit();
        slot.buffer = Some(buffer);
        slot.drawn = true;
        self.metrics.commits += 1;
        self.frame_done();
    }

    fn draw_gpu(&mut self, i: usize) {
        let slot = &self.slots[i];
        if !slot.configured || slot.logical.0 == 0 {
            return;
        }
        let scale = slot.scale120 as f64 / 120.0;
        let (lw, lh) = slot.logical;
        let (w, h) = ((lw as f64 * scale).round() as u32, (lh as f64 * scale).round() as u32);
        let which = slot.which;

        let t = Instant::now();
        let gpu = self.painter.gpu().unwrap();
        let frame = gpu.render(which, &self.model, self.theme, w, h, scale);
        let freed = gpu.take_freed();
        let us = t.elapsed().as_micros() as u64;
        self.metrics.paints += 1;
        self.metrics.paint_us_total += us;
        self.metrics.paint_us_max = self.metrics.paint_us_max.max(us);
        self.drop_gpu_buffers(Some(freed));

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
            let timeline = self.syncobj.as_ref().unwrap().import_timeline(new.timeline.as_fd(), &self.qh, GlobalData);
            self.gpu_buffers.insert(frame.id, (buffer, timeline));
        }
        let (buffer, timeline) = &self.gpu_buffers[&frame.id];
        let slot = &mut self.slots[i];
        let surface = slot.layer.wl_surface();
        if let Some(v) = &slot.viewport {
            v.set_destination(lw as i32, lh as i32);
        } else {
            surface.set_buffer_scale(scale.ceil() as i32);
        }
        let sync = slot.sync.as_ref().unwrap();
        sync.set_acquire_point(timeline, (frame.acquire >> 32) as u32, frame.acquire as u32);
        sync.set_release_point(timeline, (frame.release >> 32) as u32, frame.release as u32);
        surface.attach(Some(buffer), 0, 0);
        surface.damage_buffer(0, 0, w as i32, h as i32);
        surface.commit();
        slot.drawn = true;
        self.metrics.commits += 1;
        self.frame_done();
    }

    fn frame_done(&mut self) {
        if self.slots.iter().all(|s| s.drawn) {
            let ms = |d: Duration| d.as_secs_f64() * 1000.0;
            if self.metrics.first_frame_ms.is_none() {
                self.metrics.first_frame_ms = Some(ms(self.start.elapsed()));
            }
            if let Some(t) = self.show_requested.take() {
                self.metrics.last_show_ms = Some(ms(t.elapsed()));
            }
        }
    }
}

/// User data for the extra protocol objects; dispatching happens in `Dispatch2` below.
pub struct GlobalData;

impl<P: Painter> Dispatch2<wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1, App<P>> for GlobalData {
    fn event(
        &self,
        _: &mut App<P>,
        _: &wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1,
        _: wp_fractional_scale_manager_v1::Event,
        _: &Connection,
        _: &QueueHandle<App<P>>,
    ) {
    }
}

impl<P: Painter> Dispatch2<wp_viewporter::WpViewporter, App<P>> for GlobalData {
    fn event(&self, _: &mut App<P>, _: &wp_viewporter::WpViewporter, _: wp_viewporter::Event, _: &Connection, _: &QueueHandle<App<P>>) {}
}

impl<P: Painter> Dispatch2<wp_viewport::WpViewport, App<P>> for GlobalData {
    fn event(&self, _: &mut App<P>, _: &wp_viewport::WpViewport, _: wp_viewport::Event, _: &Connection, _: &QueueHandle<App<P>>) {}
}

impl<P: Painter> Dispatch2<wp_fractional_scale_v1::WpFractionalScaleV1, App<P>> for GlobalData {
    fn event(
        &self,
        app: &mut App<P>,
        frac: &wp_fractional_scale_v1::WpFractionalScaleV1,
        event: wp_fractional_scale_v1::Event,
        _: &Connection,
        _: &QueueHandle<App<P>>,
    ) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event
            && let Some(i) = app.slots.iter().position(|s| s.frac.as_ref().map(|f| f.id()) == Some(frac.id()))
            && app.slots[i].scale120 != scale
        {
            app.slots[i].scale120 = scale;
            app.draw(i);
        }
    }
}

impl<P: Painter> Dispatch2<wp_linux_drm_syncobj_manager_v1::WpLinuxDrmSyncobjManagerV1, App<P>> for GlobalData {
    fn event(
        &self,
        _: &mut App<P>,
        _: &wp_linux_drm_syncobj_manager_v1::WpLinuxDrmSyncobjManagerV1,
        _: wp_linux_drm_syncobj_manager_v1::Event,
        _: &Connection,
        _: &QueueHandle<App<P>>,
    ) {
    }
}

impl<P: Painter> Dispatch2<wp_linux_drm_syncobj_surface_v1::WpLinuxDrmSyncobjSurfaceV1, App<P>> for GlobalData {
    fn event(
        &self,
        _: &mut App<P>,
        _: &wp_linux_drm_syncobj_surface_v1::WpLinuxDrmSyncobjSurfaceV1,
        _: wp_linux_drm_syncobj_surface_v1::Event,
        _: &Connection,
        _: &QueueHandle<App<P>>,
    ) {
    }
}

impl<P: Painter> Dispatch2<wp_linux_drm_syncobj_timeline_v1::WpLinuxDrmSyncobjTimelineV1, App<P>> for GlobalData {
    fn event(
        &self,
        _: &mut App<P>,
        _: &wp_linux_drm_syncobj_timeline_v1::WpLinuxDrmSyncobjTimelineV1,
        _: wp_linux_drm_syncobj_timeline_v1::Event,
        _: &Connection,
        _: &QueueHandle<App<P>>,
    ) {
    }
}

impl<P: Painter> DmabufHandler for App<P> {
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
        eprintln!("dmabuf import failed");
    }
    // Buffer reuse is driven by the release timeline point, not wl_buffer.release.
    fn released(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_buffer::WlBuffer) {}
}

impl<P: Painter> CompositorHandler for App<P> {
    fn scale_factor_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, surface: &wl_surface::WlSurface, factor: i32) {
        // Integer fallback only when fractional-scale-v1 is missing.
        if self.frac_mgr.is_none()
            && let Some(i) = self.slot_index(surface)
        {
            self.slots[i].scale120 = factor as u32 * 120;
            self.draw(i);
        }
    }
    fn transform_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: wl_output::Transform) {}
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {}
    fn surface_enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
    fn surface_leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
}

impl<P: Painter> OutputHandler for App<P> {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl<P: Painter> LayerShellHandler for App<P> {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, layer: &LayerSurface) {
        self.slots.retain(|s| &s.layer != layer);
    }

    fn configure(&mut self, _: &Connection, _: &QueueHandle<Self>, layer: &LayerSurface, cfg: LayerSurfaceConfigure, _: u32) {
        if let Some(i) = self.slots.iter().position(|s| &s.layer == layer) {
            let s = &mut self.slots[i];
            let size = (cfg.new_size.0, cfg.new_size.1);
            if s.configured && s.logical == size {
                return; // nothing changed: no repaint, no commit
            }
            s.logical = size;
            s.configured = true;
            self.draw(i);
        }
    }
}

impl<P: Painter> ShmHandler for App<P> {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl<P: Painter> ProvidesRegistryState for App<P> {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    registry_handlers![OutputState];
}

delegate_registry!(@<P: Painter> App<P>);
delegate_dispatch2!(@<P: Painter> App<P>);
