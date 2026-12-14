//! A frame-timing test client for luneo-wm (A-10): an xdg toplevel that draws N frames paced by
//! frame callbacks, asks wp_presentation for feedback on each and prints one JSON line per
//! answer; it also takes a wp_tearing_control_v1 (async hint) and sets a wp_cursor_shape_v1
//! cursor when the pointer enters it.
//!
//!   cargo build --release -p luneo-wm --example timing_client
//!   timing_client [FRAMES] [--minimize-at K] [--shape NAME] [--hold S]
//!
//! FRAMES (default 120) frames, colours alternating. --minimize-at K: xdg_toplevel.set_minimized
//! after frame K (the compositor's answer shows in the feedback: frames it doesn't draw are
//! discarded or never answered). --shape: crosshair (default), pointer, text, wait, move.
//! --hold S: stay S seconds after the last frame (pointer tests). --tearing-twice: a second
//! tearing control for the surface (a protocol error for this client), then exit. Ends with a
//! summary line.

use std::os::fd::AsFd;
use std::os::unix::fs::FileExt;
use std::time::{Duration, Instant};

use wayland_client::protocol::{wl_buffer, wl_callback, wl_compositor, wl_pointer, wl_registry, wl_seat, wl_shm, wl_shm_pool, wl_surface};
use wayland_client::{Connection, Dispatch, QueueHandle, WEnum, delegate_noop};
use wayland_protocols::wp::cursor_shape::v1::client::{
    wp_cursor_shape_device_v1::{self, WpCursorShapeDeviceV1},
    wp_cursor_shape_manager_v1::WpCursorShapeManagerV1,
};
use wayland_protocols::wp::presentation_time::client::{
    wp_presentation::{self, WpPresentation},
    wp_presentation_feedback::{self, WpPresentationFeedback},
};
use wayland_protocols::wp::tearing_control::v1::client::{
    wp_tearing_control_manager_v1::WpTearingControlManagerV1,
    wp_tearing_control_v1::{PresentationHint, WpTearingControlV1},
};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

const W: i32 = 400;
const H: i32 = 300;

#[derive(Default)]
struct App {
    compositor: Option<wl_compositor::WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    wm_base: Option<xdg_wm_base::XdgWmBase>,
    presentation: Option<WpPresentation>,
    clock: Option<u32>,
    tearing: Option<WpTearingControlManagerV1>,
    shapes: Option<WpCursorShapeManagerV1>,
    seat: Option<wl_seat::WlSeat>,
    shape_device: Option<WpCursorShapeDeviceV1>,
    shape: Option<wp_cursor_shape_device_v1::Shape>,
    surface: Option<wl_surface::WlSurface>,
    toplevel: Option<xdg_toplevel::XdgToplevel>,
    configured: bool,
    /// A frame callback is pending.
    waiting: bool,
    frame: u32,
    presented: u32,
    discarded: u32,
    zero_copy: u32,
    last_ns: Option<u128>,
    max_gap_ns: u128,
}

fn memfd(len: usize) -> std::os::fd::OwnedFd {
    use std::os::fd::FromRawFd;
    let fd = unsafe { libc::memfd_create(c"timing-client".as_ptr(), libc::MFD_CLOEXEC) };
    assert!(fd >= 0, "memfd_create");
    let fd = unsafe { std::os::fd::OwnedFd::from_raw_fd(fd) };
    std::fs::File::from(fd.try_clone().unwrap()).set_len(len as u64).unwrap();
    fd
}

impl App {
    fn draw(&mut self, qh: &QueueHandle<App>) {
        let surface = self.surface.clone().expect("surface");
        let shm = self.shm.as_ref().expect("wl_shm");
        let stride = W * 4;
        let len = (stride * H) as usize;
        let fd = memfd(len);
        let c: u32 = if self.frame % 2 == 0 { 0xff2050e0 } else { 0xff20b040 };
        std::fs::File::from(fd.try_clone().unwrap()).write_all_at(&c.to_le_bytes().repeat((W * H) as usize), 0).unwrap();
        let pool = shm.create_pool(fd.as_fd(), len as i32, qh, ());
        let buffer = pool.create_buffer(0, W, H, stride, wl_shm::Format::Argb8888, qh, ());
        pool.destroy();
        surface.attach(Some(&buffer), 0, 0);
        surface.damage_buffer(0, 0, W, H);
        surface.frame(qh, ());
        if let Some(p) = &self.presentation {
            p.feedback(&surface, qh, self.frame);
        }
        surface.commit();
        self.waiting = true;
        self.frame += 1;
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for App {
    fn event(app: &mut Self, reg: &wl_registry::WlRegistry, ev: wl_registry::Event, _: &(), _: &Connection, qh: &QueueHandle<Self>) {
        if let wl_registry::Event::Global { name, interface, version } = ev {
            match interface.as_str() {
                "wl_compositor" => app.compositor = Some(reg.bind(name, 4, qh, ())),
                "wl_shm" => app.shm = Some(reg.bind(name, 1, qh, ())),
                "xdg_wm_base" => app.wm_base = Some(reg.bind(name, 1, qh, ())),
                "wp_presentation" => app.presentation = Some(reg.bind(name, version.min(2), qh, ())),
                "wp_tearing_control_manager_v1" => app.tearing = Some(reg.bind(name, 1, qh, ())),
                "wp_cursor_shape_manager_v1" => app.shapes = Some(reg.bind(name, 1, qh, ())),
                "wl_seat" if app.seat.is_none() => app.seat = Some(reg.bind(name, 1, qh, ())),
                _ => {}
            }
        }
    }
}

impl Dispatch<xdg_wm_base::XdgWmBase, ()> for App {
    fn event(_: &mut Self, b: &xdg_wm_base::XdgWmBase, ev: xdg_wm_base::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let xdg_wm_base::Event::Ping { serial } = ev {
            b.pong(serial);
        }
    }
}

impl Dispatch<xdg_surface::XdgSurface, ()> for App {
    fn event(app: &mut Self, s: &xdg_surface::XdgSurface, ev: xdg_surface::Event, _: &(), _: &Connection, qh: &QueueHandle<Self>) {
        if let xdg_surface::Event::Configure { serial } = ev {
            s.ack_configure(serial);
            if !app.configured {
                app.configured = true;
                app.draw(qh);
            }
        }
    }
}

impl Dispatch<wl_callback::WlCallback, ()> for App {
    fn event(app: &mut Self, _: &wl_callback::WlCallback, ev: wl_callback::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let wl_callback::Event::Done { .. } = ev {
            app.waiting = false;
        }
    }
}

impl Dispatch<WpPresentation, ()> for App {
    fn event(app: &mut Self, _: &WpPresentation, ev: wp_presentation::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let wp_presentation::Event::ClockId { clk_id } = ev {
            app.clock = Some(clk_id);
        }
    }
}

impl Dispatch<WpPresentationFeedback, u32> for App {
    fn event(app: &mut Self, _: &WpPresentationFeedback, ev: wp_presentation_feedback::Event, frame: &u32, _: &Connection, _: &QueueHandle<Self>) {
        match ev {
            wp_presentation_feedback::Event::Presented { tv_sec_hi, tv_sec_lo, tv_nsec, refresh, seq_hi, seq_lo, flags } => {
                let ns = (((tv_sec_hi as u128) << 32) | tv_sec_lo as u128) * 1_000_000_000 + tv_nsec as u128;
                if let Some(l) = app.last_ns {
                    app.max_gap_ns = app.max_gap_ns.max(ns.saturating_sub(l));
                }
                app.last_ns = Some(ns);
                app.presented += 1;
                let flags = match flags {
                    WEnum::Value(f) => f.bits(),
                    WEnum::Unknown(u) => u,
                };
                if flags & wp_presentation_feedback::Kind::ZeroCopy.bits() != 0 {
                    app.zero_copy += 1;
                }
                // Against CLOCK_MONOTONIC now: how long ago the compositor says it was shown.
                let mut now = libc::timespec { tv_sec: 0, tv_nsec: 0 };
                unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut now) };
                let now_ns = now.tv_sec as u128 * 1_000_000_000 + now.tv_nsec as u128;
                let ago_us = now_ns as i128 - ns as i128;
                println!(
                    "{{\"frame\":{frame},\"presented\":true,\"refresh_ns\":{refresh},\"seq\":{},\"flags\":{flags},\"ago_us\":{}}}",
                    ((seq_hi as u64) << 32) | seq_lo as u64,
                    ago_us / 1000
                );
            }
            wp_presentation_feedback::Event::Discarded => {
                app.discarded += 1;
                println!("{{\"frame\":{frame},\"presented\":false}}");
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for App {
    fn event(app: &mut Self, seat: &wl_seat::WlSeat, ev: wl_seat::Event, _: &(), _: &Connection, qh: &QueueHandle<Self>) {
        if let wl_seat::Event::Capabilities { capabilities: WEnum::Value(c) } = ev {
            if c.contains(wl_seat::Capability::Pointer) && app.shape_device.is_none() {
                let p = seat.get_pointer(qh, ());
                if let Some(m) = &app.shapes {
                    app.shape_device = Some(m.get_pointer(&p, qh, ()));
                }
            }
        }
    }
}

impl Dispatch<wl_pointer::WlPointer, ()> for App {
    fn event(app: &mut Self, _: &wl_pointer::WlPointer, ev: wl_pointer::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let wl_pointer::Event::Enter { serial, .. } = ev {
            if let (Some(d), Some(s)) = (&app.shape_device, app.shape) {
                d.set_shape(serial, s);
                println!("{{\"cursor_shape\":\"{s:?}\",\"serial\":{serial}}}");
            }
        }
    }
}

impl Dispatch<xdg_toplevel::XdgToplevel, ()> for App {
    fn event(_: &mut Self, _: &xdg_toplevel::XdgToplevel, ev: xdg_toplevel::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        match ev {
            xdg_toplevel::Event::Close => std::process::exit(0),
            // States as numbers (4 activated): minimize tests watch the activation go.
            xdg_toplevel::Event::Configure { states, .. } => {
                let st: Vec<u32> = states.chunks_exact(4).map(|c| u32::from_ne_bytes([c[0], c[1], c[2], c[3]])).collect();
                println!("{{\"configure_states\":{st:?}}}");
            }
            _ => {}
        }
    }
}

delegate_noop!(App: ignore wl_compositor::WlCompositor);
delegate_noop!(App: ignore wl_shm::WlShm);
delegate_noop!(App: ignore wl_shm_pool::WlShmPool);
delegate_noop!(App: ignore wl_buffer::WlBuffer);
delegate_noop!(App: ignore wl_surface::WlSurface);
delegate_noop!(App: ignore WpTearingControlManagerV1);
delegate_noop!(App: ignore WpTearingControlV1);
delegate_noop!(App: ignore WpCursorShapeManagerV1);
delegate_noop!(App: ignore WpCursorShapeDeviceV1);

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let opt = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
    let frames: u32 = args.first().and_then(|a| a.parse().ok()).unwrap_or(120);
    let minimize_at: Option<u32> = opt("--minimize-at").and_then(|v| v.parse().ok());
    let hold = Duration::from_secs_f64(opt("--hold").and_then(|v| v.parse().ok()).unwrap_or(0.0));
    use wp_cursor_shape_device_v1::Shape;
    let shape = match opt("--shape").as_deref() {
        Some("pointer") => Shape::Pointer,
        Some("text") => Shape::Text,
        Some("wait") => Shape::Wait,
        Some("move") => Shape::Move,
        _ => Shape::Crosshair,
    };

    let conn = Connection::connect_to_env().expect("no Wayland display");
    let mut queue = conn.new_event_queue();
    let qh = queue.handle();
    conn.display().get_registry(&qh, ());
    let mut app = App { shape: Some(shape), ..Default::default() };
    queue.roundtrip(&mut app).unwrap();
    queue.roundtrip(&mut app).unwrap();
    println!(
        "{{\"wp_presentation\":{},\"clock_id\":{},\"tearing_control\":{},\"cursor_shape\":{}}}",
        app.presentation.is_some(),
        app.clock.map_or("null".into(), |c| c.to_string()),
        app.tearing.is_some(),
        app.shapes.is_some()
    );
    let comp = app.compositor.clone().expect("wl_compositor");
    let base = app.wm_base.clone().expect("xdg_wm_base");
    let surface = comp.create_surface(&qh, ());
    let xs = base.get_xdg_surface(&surface, &qh, ());
    let top = xs.get_toplevel(&qh, ());
    top.set_title("timing-client".into());
    top.set_app_id("timing-client".into());
    top.set_min_size(W, H);
    top.set_max_size(W, H);
    if let Some(t) = &app.tearing {
        let c = t.get_tearing_control(&surface, &qh, ());
        c.set_presentation_hint(PresentationHint::Async);
        if args.iter().any(|a| a == "--tearing-twice") {
            // A protocol error must end this client, never the compositor (A-10 review 2).
            let c2 = t.get_tearing_control(&surface, &qh, ());
            c2.set_presentation_hint(PresentationHint::Vsync);
            let r = queue.roundtrip(&mut app);
            println!("{{\"tearing_twice\":{:?}}}", r.err().map(|e| e.to_string()).unwrap_or_default());
            return;
        }
    }
    surface.commit();
    app.surface = Some(surface);
    app.toplevel = Some(top.clone());

    let t0 = Instant::now();
    let mut minimized = false;
    // Frames paced by callbacks; a minimized window may never get one: give up after 2 s.
    let mut last_progress = Instant::now();
    while app.frame < frames {
        queue.flush().unwrap();
        if let Some(guard) = queue.prepare_read() {
            let fd = guard.connection_fd();
            let mut pfd = libc::pollfd { fd: std::os::fd::AsRawFd::as_raw_fd(&fd), events: libc::POLLIN, revents: 0 };
            unsafe { libc::poll(&mut pfd, 1, 50) };
            let _ = guard.read();
        }
        queue.dispatch_pending(&mut app).unwrap();
        if app.configured && !app.waiting {
            if minimize_at == Some(app.frame) && !minimized {
                top.set_minimized();
                minimized = true;
                println!("{{\"minimize\":{}}}", app.frame);
            }
            app.draw(&qh);
            last_progress = Instant::now();
        }
        if last_progress.elapsed() > Duration::from_secs(2) {
            println!("{{\"stalled_at\":{}}}", app.frame);
            break;
        }
    }
    // The last feedback, then the hold.
    let end = Instant::now() + hold.max(Duration::from_millis(300));
    while Instant::now() < end {
        queue.roundtrip(&mut app).unwrap();
        std::thread::sleep(Duration::from_millis(20));
    }
    println!(
        "{{\"summary\":true,\"frames\":{},\"presented\":{},\"discarded\":{},\"zero_copy\":{},\"max_gap_ms\":{:.2},\"secs\":{:.2}}}",
        app.frame,
        app.presented,
        app.discarded,
        app.zero_copy,
        app.max_gap_ns as f64 / 1e6,
        t0.elapsed().as_secs_f64()
    );
}
