//! A layer-shell and output test client for luneo-wm (A-09): solid overlay surfaces that can be
//! hidden (null buffer, as luneod hides its panel) and shown again, and a line on stdout for every
//! wl_output / xdg_output event.
//!
//!   cargo build --release -p luneo-wm --example layer_client
//!   layer_client [COLOR…] [-- STEP…]
//!
//! Every COLOR (red, green, blue, white, yellow) is a 300x200 overlay surface in the middle of
//! the output, each 60 px further right and down than the one before (they overlap). STEPs run in
//! order: `wait S` (seconds; events keep arriving), `hide N`, `show N` (N counts from 0), `new
//! COLOR` (one more surface, created now). Without steps it waits until killed.

use std::os::fd::AsFd;
use std::time::{Duration, Instant};

use wayland_client::protocol::{wl_buffer, wl_compositor, wl_output, wl_registry, wl_shm, wl_shm_pool, wl_surface};
use wayland_client::{Connection, Dispatch, QueueHandle, delegate_noop};
use wayland_protocols::xdg::xdg_output::zv1::client::{zxdg_output_manager_v1::ZxdgOutputManagerV1, zxdg_output_v1};
use wayland_protocols_wlr::layer_shell::v1::client::{
    zwlr_layer_shell_v1::{Layer, ZwlrLayerShellV1},
    zwlr_layer_surface_v1::{self, ZwlrLayerSurfaceV1},
};

const W: i32 = 300;
const H: i32 = 200;

struct Surf {
    color: u32,
    surface: wl_surface::WlSurface,
    _layer: ZwlrLayerSurfaceV1,
    shown: bool,
    configured: bool,
}

#[derive(Default)]
struct App {
    compositor: Option<wl_compositor::WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    shell: Option<ZwlrLayerShellV1>,
    xdg: Option<ZxdgOutputManagerV1>,
    /// wl_output objects and their names (registry name until the `name` event).
    outputs: Vec<(wl_output::WlOutput, String)>,
    surfs: Vec<Surf>,
    /// The first globals are in: a later wl_output gets its xdg_output at once.
    ready: bool,
}

fn color(name: &str) -> u32 {
    match name {
        "red" => 0xffd02020,
        "green" => 0xff20b040,
        "blue" => 0xff2050e0,
        "yellow" => 0xffe0c020,
        _ => 0xffffffff,
    }
}

impl App {
    fn add(&mut self, qh: &QueueHandle<App>, c: u32) {
        let (Some(comp), Some(shell)) = (&self.compositor, &self.shell) else { panic!("no compositor or layer shell") };
        let i = self.surfs.len();
        let surface = comp.create_surface(qh, ());
        let layer = shell.get_layer_surface(&surface, None, Layer::Overlay, format!("layer-client-{i}"), qh, i);
        layer.set_size(W as u32, H as u32);
        // Centred, each one a step right and down.
        let off = 60 * i as i32;
        layer.set_margin(off, 0, 0, off);
        surface.commit();
        self.surfs.push(Surf { color: c, surface, _layer: layer, shown: true, configured: false });
    }

    fn draw(&self, qh: &QueueHandle<App>, i: usize) {
        let s = &self.surfs[i];
        let shm = self.shm.as_ref().expect("wl_shm");
        let stride = W * 4;
        let len = (stride * H) as usize;
        let fd = memfd(len);
        let px: Vec<u8> = s.color.to_le_bytes().repeat((W * H) as usize);
        std::fs::File::from(fd.try_clone().unwrap()).write_all_at(&px, 0).unwrap();
        let pool = shm.create_pool(fd.as_fd(), len as i32, qh, ());
        let buffer = pool.create_buffer(0, W, H, stride, wl_shm::Format::Argb8888, qh, ());
        pool.destroy();
        s.surface.attach(Some(&buffer), 0, 0);
        s.surface.damage_buffer(0, 0, W, H);
        s.surface.commit();
    }

    fn hide(&mut self, i: usize) {
        let s = &mut self.surfs[i];
        s.shown = false;
        s.configured = false;
        s.surface.attach(None, 0, 0);
        s.surface.commit();
    }

    fn show(&mut self, qh: &QueueHandle<App>, i: usize) {
        self.surfs[i].shown = true;
        if self.surfs[i].configured {
            self.draw(qh, i);
        } else {
            // Mapped again on the configure the null buffer asked for.
            self.surfs[i].surface.commit();
        }
    }

    fn name_of(&self, o: &wl_output::WlOutput) -> String {
        self.outputs.iter().find(|(x, _)| x == o).map(|(_, n)| n.clone()).unwrap_or_default()
    }
}

use std::os::unix::fs::FileExt;

fn memfd(len: usize) -> std::os::fd::OwnedFd {
    use std::os::fd::FromRawFd;
    let fd = unsafe { libc::memfd_create(c"layer-client".as_ptr(), libc::MFD_CLOEXEC) };
    assert!(fd >= 0, "memfd_create");
    let fd = unsafe { std::os::fd::OwnedFd::from_raw_fd(fd) };
    std::fs::File::from(fd.try_clone().unwrap()).set_len(len as u64).unwrap();
    fd
}

impl Dispatch<wl_registry::WlRegistry, ()> for App {
    fn event(app: &mut Self, reg: &wl_registry::WlRegistry, ev: wl_registry::Event, _: &(), _: &Connection, qh: &QueueHandle<Self>) {
        if let wl_registry::Event::Global { name, interface, version } = ev {
            match interface.as_str() {
                "wl_compositor" => app.compositor = Some(reg.bind(name, 4, qh, ())),
                "wl_shm" => app.shm = Some(reg.bind(name, 1, qh, ())),
                "zwlr_layer_shell_v1" => app.shell = Some(reg.bind(name, 1, qh, ())),
                "zxdg_output_manager_v1" => app.xdg = Some(reg.bind(name, version.min(3), qh, ())),
                "wl_output" => {
                    let o: wl_output::WlOutput = reg.bind(name, version.min(4), qh, ());
                    if let Some(x) = app.xdg.as_ref().filter(|_| app.ready) {
                        x.get_xdg_output(&o, qh, o.clone());
                    }
                    app.outputs.push((o, format!("#{name}")));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<wl_output::WlOutput, ()> for App {
    fn event(app: &mut Self, o: &wl_output::WlOutput, ev: wl_output::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        match ev {
            wl_output::Event::Name { name } => {
                if let Some(e) = app.outputs.iter_mut().find(|(x, _)| x == o) {
                    e.1 = name;
                }
            }
            wl_output::Event::Geometry { x, y, .. } => println!("wl_output {} geometry {x},{y}", app.name_of(o)),
            wl_output::Event::Mode { flags, width, height, refresh } => {
                let cur = flags.into_result().is_ok_and(|f| f.contains(wl_output::Mode::Current));
                println!("wl_output {} mode {width}x{height}@{refresh}{}", app.name_of(o), if cur { " current" } else { "" });
            }
            wl_output::Event::Scale { factor } => println!("wl_output {} scale {factor}", app.name_of(o)),
            wl_output::Event::Done => println!("wl_output {} done", app.name_of(o)),
            _ => {}
        }
    }
}

impl Dispatch<zxdg_output_v1::ZxdgOutputV1, wl_output::WlOutput> for App {
    fn event(
        app: &mut Self,
        _: &zxdg_output_v1::ZxdgOutputV1,
        ev: zxdg_output_v1::Event,
        o: &wl_output::WlOutput,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let n = app.name_of(o);
        match ev {
            zxdg_output_v1::Event::LogicalPosition { x, y } => println!("xdg_output {n} position {x},{y}"),
            zxdg_output_v1::Event::LogicalSize { width, height } => println!("xdg_output {n} size {width}x{height}"),
            zxdg_output_v1::Event::Done => println!("xdg_output {n} done"),
            _ => {}
        }
    }
}

impl Dispatch<ZwlrLayerSurfaceV1, usize> for App {
    fn event(app: &mut Self, l: &ZwlrLayerSurfaceV1, ev: zwlr_layer_surface_v1::Event, i: &usize, _: &Connection, qh: &QueueHandle<Self>) {
        match ev {
            zwlr_layer_surface_v1::Event::Configure { serial, .. } => {
                l.ack_configure(serial);
                app.surfs[*i].configured = true;
                if app.surfs[*i].shown {
                    app.draw(qh, *i);
                }
            }
            zwlr_layer_surface_v1::Event::Closed => println!("layer {i} closed"),
            _ => {}
        }
    }
}

delegate_noop!(App: ignore wl_compositor::WlCompositor);
delegate_noop!(App: ignore wl_surface::WlSurface);
delegate_noop!(App: ignore wl_shm::WlShm);
delegate_noop!(App: ignore wl_shm_pool::WlShmPool);
delegate_noop!(App: ignore wl_buffer::WlBuffer);
delegate_noop!(App: ignore ZwlrLayerShellV1);
delegate_noop!(App: ignore ZxdgOutputManagerV1);

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let split = args.iter().position(|a| a == "--").unwrap_or(args.len());
    let (colors, steps) = (&args[..split], args.get(split + 1..).unwrap_or(&[]));
    let conn = Connection::connect_to_env().expect("wayland");
    let mut queue = conn.new_event_queue();
    let qh = queue.handle();
    let mut app = App::default();
    conn.display().get_registry(&qh, ());
    // Globals (the xdg_output manager may come after the outputs: two rounds).
    queue.roundtrip(&mut app).unwrap();
    if let Some(x) = app.xdg.clone() {
        for (o, _) in app.outputs.clone() {
            x.get_xdg_output(&o, &qh, o.clone());
        }
    }
    app.ready = true;
    queue.roundtrip(&mut app).unwrap();
    for c in colors {
        app.add(&qh, color(c));
    }
    queue.roundtrip(&mut app).unwrap();
    let wait = |app: &mut App, queue: &mut wayland_client::EventQueue<App>, s: f64| {
        let end = Instant::now() + Duration::from_secs_f64(s);
        while Instant::now() < end {
            queue.roundtrip(app).unwrap();
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    let mut it = steps.iter();
    while let Some(step) = it.next() {
        let arg = it.next().map(String::as_str).unwrap_or("");
        println!("step {step} {arg}");
        match step.as_str() {
            "wait" => wait(&mut app, &mut queue, arg.parse().unwrap_or(1.0)),
            "hide" => app.hide(arg.parse().unwrap()),
            "show" => app.show(&qh, arg.parse().unwrap()),
            "new" => app.add(&qh, color(arg)),
            _ => panic!("unknown step {step}"),
        }
        queue.roundtrip(&mut app).unwrap();
    }
    if steps.is_empty() {
        loop {
            queue.blocking_dispatch(&mut app).unwrap();
        }
    }
}
