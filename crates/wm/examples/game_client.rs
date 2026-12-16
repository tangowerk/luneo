//! A game-like test client for luneo-wm (A-06): a plain window that asks for a pointer lock or
//! confinement, relative motion and (optionally) a keyboard shortcuts inhibitor, and prints what it
//! gets, one event per line on stdout.
//!
//!   cargo build --release -p luneo-wm --example game_client
//!   game_client lock|confine|none [inhibit] [sub] [on-sub] [oneshot] [size=WxH] [game] [warp=X,Y]
//!
//! `game`: wp-content-type "game" on the window (W10b). `warp=X,Y`: at the pointer's first enter,
//! wp-pointer-warp to (X, Y) in the window (prints "warp X Y"; the motion that follows shows
//! whether it moved).
//! `sub`: a green 200x200 subsurface at (220, 100) over the window (games, video players);
//! `on-sub`: the constraint goes on that subsurface; `oneshot`: a oneshot constraint (else
//! persistent).

use std::os::fd::AsFd;

use wayland_client::protocol::{
    wl_buffer, wl_compositor, wl_keyboard, wl_pointer, wl_registry, wl_seat, wl_shm, wl_shm_pool, wl_subcompositor,
    wl_subsurface, wl_surface,
};
use wayland_client::{Connection, Dispatch, QueueHandle, WEnum, delegate_noop};
use wayland_protocols::wp::keyboard_shortcuts_inhibit::zv1::client::{
    zwp_keyboard_shortcuts_inhibit_manager_v1::ZwpKeyboardShortcutsInhibitManagerV1,
    zwp_keyboard_shortcuts_inhibitor_v1::{self, ZwpKeyboardShortcutsInhibitorV1},
};
use wayland_protocols::wp::pointer_constraints::zv1::client::{
    zwp_confined_pointer_v1::{self, ZwpConfinedPointerV1},
    zwp_locked_pointer_v1::{self, ZwpLockedPointerV1},
    zwp_pointer_constraints_v1::{Lifetime, ZwpPointerConstraintsV1},
};
use wayland_protocols::wp::relative_pointer::zv1::client::{
    zwp_relative_pointer_manager_v1::ZwpRelativePointerManagerV1,
    zwp_relative_pointer_v1::{self, ZwpRelativePointerV1},
};
use wayland_protocols::wp::content_type::v1::client::{
    wp_content_type_manager_v1::WpContentTypeManagerV1,
    wp_content_type_v1::{self, WpContentTypeV1},
};
use wayland_protocols::wp::pointer_warp::v1::client::wp_pointer_warp_v1::WpPointerWarpV1;
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

/// The window size: `size=WxH` on the command line, else 640x400.
fn dims() -> (i32, i32) {
    std::env::args()
        .find_map(|a| {
            let (w, h) = a.strip_prefix("size=")?.split_once('x')?;
            Some((w.parse().ok()?, h.parse().ok()?))
        })
        .unwrap_or((640, 400))
}

#[derive(Default)]
struct S {
    compositor: Option<wl_compositor::WlCompositor>,
    subcompositor: Option<wl_subcompositor::WlSubcompositor>,
    sub: Option<wl_surface::WlSurface>,
    shm: Option<wl_shm::WlShm>,
    seat: Option<wl_seat::WlSeat>,
    wm_base: Option<xdg_wm_base::XdgWmBase>,
    constraints: Option<ZwpPointerConstraintsV1>,
    relative: Option<ZwpRelativePointerManagerV1>,
    inhibit: Option<ZwpKeyboardShortcutsInhibitManagerV1>,
    pointer: Option<wl_pointer::WlPointer>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    content: Option<WpContentTypeManagerV1>,
    warp: Option<WpPointerWarpV1>,
    /// warp=X,Y and the window's surface, until the first enter used it.
    warp_to: Option<((f64, f64), wl_surface::WlSurface)>,
    rel_sum: (f64, f64),
    closed: bool,
}

fn say(s: String) {
    use std::io::Write;
    let mut o = std::io::stdout().lock();
    let _ = writeln!(o, "{s}");
    let _ = o.flush();
}

impl Dispatch<wl_registry::WlRegistry, ()> for S {
    fn event(s: &mut S, r: &wl_registry::WlRegistry, e: wl_registry::Event, _: &(), _: &Connection, qh: &QueueHandle<S>) {
        if let wl_registry::Event::Global { name, interface, version } = e {
            match interface.as_str() {
                "wl_compositor" => s.compositor = Some(r.bind(name, version.min(4), qh, ())),
                "wl_subcompositor" => s.subcompositor = Some(r.bind(name, 1, qh, ())),
                "wl_shm" => s.shm = Some(r.bind(name, 1, qh, ())),
                "wl_seat" => s.seat = Some(r.bind(name, version.min(5), qh, ())),
                "xdg_wm_base" => s.wm_base = Some(r.bind(name, 1, qh, ())),
                "zwp_pointer_constraints_v1" => s.constraints = Some(r.bind(name, 1, qh, ())),
                "zwp_relative_pointer_manager_v1" => s.relative = Some(r.bind(name, 1, qh, ())),
                "zwp_keyboard_shortcuts_inhibit_manager_v1" => s.inhibit = Some(r.bind(name, 1, qh, ())),
                "wp_content_type_manager_v1" => s.content = Some(r.bind(name, 1, qh, ())),
                "wp_pointer_warp_v1" => s.warp = Some(r.bind(name, 1, qh, ())),
                _ => {}
            }
        }
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for S {
    fn event(s: &mut S, seat: &wl_seat::WlSeat, e: wl_seat::Event, _: &(), _: &Connection, qh: &QueueHandle<S>) {
        if let wl_seat::Event::Capabilities { capabilities: WEnum::Value(c) } = e {
            if c.contains(wl_seat::Capability::Pointer) && s.pointer.is_none() {
                s.pointer = Some(seat.get_pointer(qh, ()));
            }
            if c.contains(wl_seat::Capability::Keyboard) && s.keyboard.is_none() {
                s.keyboard = Some(seat.get_keyboard(qh, ()));
            }
        }
    }
}

impl Dispatch<wl_pointer::WlPointer, ()> for S {
    fn event(s: &mut S, p: &wl_pointer::WlPointer, e: wl_pointer::Event, _: &(), _: &Connection, _: &QueueHandle<S>) {
        match e {
            wl_pointer::Event::Enter { serial, surface_x, surface_y, surface, .. } => {
                let which = if s.sub.as_ref() == Some(&surface) { " sub" } else { "" };
                say(format!("enter{which} {surface_x:.0} {surface_y:.0}"));
                if let (Some(((x, y), target)), Some(w)) = (s.warp_to.take(), &s.warp) {
                    w.warp_pointer(&target, p, x, y, serial);
                    say(format!("warp {x:.0} {y:.0}"));
                }
            }
            wl_pointer::Event::Leave { .. } => say("leave".into()),
            wl_pointer::Event::Motion { surface_x, surface_y, .. } => say(format!("motion {surface_x:.0} {surface_y:.0}")),
            wl_pointer::Event::Button { button, state, .. } => say(format!("button {button} {state:?}")),
            _ => {}
        }
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for S {
    fn event(_: &mut S, _: &wl_keyboard::WlKeyboard, e: wl_keyboard::Event, _: &(), _: &Connection, _: &QueueHandle<S>) {
        match e {
            wl_keyboard::Event::Enter { .. } => say("keyboard enter".into()),
            wl_keyboard::Event::Leave { .. } => say("keyboard leave".into()),
            wl_keyboard::Event::Key { key, state: WEnum::Value(st), .. } => say(format!("key {key} {st:?}")),
            _ => {}
        }
    }
}

impl Dispatch<ZwpRelativePointerV1, ()> for S {
    fn event(s: &mut S, _: &ZwpRelativePointerV1, e: zwp_relative_pointer_v1::Event, _: &(), _: &Connection, _: &QueueHandle<S>) {
        if let zwp_relative_pointer_v1::Event::RelativeMotion { dx, dy, dx_unaccel, dy_unaccel, .. } = e {
            s.rel_sum.0 += dx;
            s.rel_sum.1 += dy;
            say(format!(
                "rel {dx:.1} {dy:.1} unaccel {dx_unaccel:.1} {dy_unaccel:.1} sum {:.1} {:.1}",
                s.rel_sum.0, s.rel_sum.1
            ));
        }
    }
}

impl Dispatch<ZwpLockedPointerV1, ()> for S {
    fn event(_: &mut S, _: &ZwpLockedPointerV1, e: zwp_locked_pointer_v1::Event, _: &(), _: &Connection, _: &QueueHandle<S>) {
        match e {
            zwp_locked_pointer_v1::Event::Locked => say("locked".into()),
            zwp_locked_pointer_v1::Event::Unlocked => say("unlocked".into()),
            _ => {}
        }
    }
}

impl Dispatch<ZwpConfinedPointerV1, ()> for S {
    fn event(_: &mut S, _: &ZwpConfinedPointerV1, e: zwp_confined_pointer_v1::Event, _: &(), _: &Connection, _: &QueueHandle<S>) {
        match e {
            zwp_confined_pointer_v1::Event::Confined => say("confined".into()),
            zwp_confined_pointer_v1::Event::Unconfined => say("unconfined".into()),
            _ => {}
        }
    }
}

impl Dispatch<ZwpKeyboardShortcutsInhibitorV1, ()> for S {
    fn event(
        _: &mut S,
        _: &ZwpKeyboardShortcutsInhibitorV1,
        e: zwp_keyboard_shortcuts_inhibitor_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<S>,
    ) {
        match e {
            zwp_keyboard_shortcuts_inhibitor_v1::Event::Active => say("inhibit active".into()),
            zwp_keyboard_shortcuts_inhibitor_v1::Event::Inactive => say("inhibit inactive".into()),
            _ => {}
        }
    }
}

impl Dispatch<xdg_wm_base::XdgWmBase, ()> for S {
    fn event(_: &mut S, b: &xdg_wm_base::XdgWmBase, e: xdg_wm_base::Event, _: &(), _: &Connection, _: &QueueHandle<S>) {
        if let xdg_wm_base::Event::Ping { serial } = e {
            b.pong(serial);
        }
    }
}

impl Dispatch<xdg_surface::XdgSurface, wl_surface::WlSurface> for S {
    fn event(
        s: &mut S,
        x: &xdg_surface::XdgSurface,
        e: xdg_surface::Event,
        surface: &wl_surface::WlSurface,
        _: &Connection,
        qh: &QueueHandle<S>,
    ) {
        if let xdg_surface::Event::Configure { serial } = e {
            x.ack_configure(serial);
            let (w, h) = dims();
            let buffer = buffer(s, qh, w, h, [0x20, 0x20, 0x90, 0xff]);
            if let Some(sub) = &s.sub {
                let b = buffer_of(s, qh, 200, 200, [0x20, 0x90, 0x20, 0xff]);
                sub.attach(Some(&b), 0, 0);
                sub.damage(0, 0, 200, 200);
                sub.commit();
            }
            surface.attach(Some(&buffer), 0, 0);
            surface.damage(0, 0, w, h);
            surface.commit();
        }
    }
}

impl Dispatch<xdg_toplevel::XdgToplevel, ()> for S {
    fn event(s: &mut S, _: &xdg_toplevel::XdgToplevel, e: xdg_toplevel::Event, _: &(), _: &Connection, _: &QueueHandle<S>) {
        if let xdg_toplevel::Event::Close = e {
            s.closed = true;
        }
    }
}

delegate_noop!(S: ignore wl_compositor::WlCompositor);
delegate_noop!(S: ignore wl_subcompositor::WlSubcompositor);
delegate_noop!(S: ignore wl_subsurface::WlSubsurface);
delegate_noop!(S: ignore wl_surface::WlSurface);
delegate_noop!(S: ignore wl_shm::WlShm);
delegate_noop!(S: ignore wl_shm_pool::WlShmPool);
delegate_noop!(S: ignore wl_buffer::WlBuffer);
delegate_noop!(S: ZwpPointerConstraintsV1);
delegate_noop!(S: ZwpRelativePointerManagerV1);
delegate_noop!(S: ZwpKeyboardShortcutsInhibitManagerV1);
delegate_noop!(S: WpContentTypeManagerV1);
delegate_noop!(S: WpContentTypeV1);
delegate_noop!(S: WpPointerWarpV1);

/// A solid frame in one colour (BGRA bytes; easy to spot in a screenshot).
fn buffer(s: &S, qh: &QueueHandle<S>, w: i32, h: i32, bgra: [u8; 4]) -> wl_buffer::WlBuffer {
    buffer_of(s, qh, w, h, bgra)
}

fn buffer_of(s: &S, qh: &QueueHandle<S>, w: i32, h: i32, bgra: [u8; 4]) -> wl_buffer::WlBuffer {
    let size = (w * h * 4) as usize;
    let name = c"game-client";
    // SAFETY: a fresh anonymous file; the fd is owned by the File right away.
    let fd = unsafe { libc::memfd_create(name.as_ptr(), libc::MFD_CLOEXEC) };
    assert!(fd >= 0, "memfd_create");
    let file = unsafe { <std::fs::File as std::os::fd::FromRawFd>::from_raw_fd(fd) };
    let px: Vec<u8> = (0..w * h).flat_map(|_| bgra).collect();
    std::io::Write::write_all(&mut &file, &px).expect("write buffer");
    let pool = s.shm.as_ref().expect("wl_shm").create_pool(file.as_fd(), size as i32, qh, ());
    let b = pool.create_buffer(0, w, h, w * 4, wl_shm::Format::Argb8888, qh, ());
    pool.destroy();
    b
}

fn main() {
    let mode = std::env::args().nth(1).unwrap_or_else(|| "lock".into());
    let inhibit = std::env::args().any(|a| a == "inhibit");
    let conn = Connection::connect_to_env().expect("WAYLAND_DISPLAY");
    let mut queue = conn.new_event_queue();
    let qh = queue.handle();
    conn.display().get_registry(&qh, ());
    let mut s = S::default();
    queue.roundtrip(&mut s).expect("roundtrip");
    queue.roundtrip(&mut s).expect("roundtrip");
    say(format!(
        "globals constraints={} relative={} inhibit={} content_type={} warp={}",
        s.constraints.is_some(),
        s.relative.is_some(),
        s.inhibit.is_some(),
        s.content.is_some(),
        s.warp.is_some()
    ));
    let surface = s.compositor.as_ref().expect("wl_compositor").create_surface(&qh, ());
    let xdg = s.wm_base.as_ref().expect("xdg_wm_base").get_xdg_surface(&surface, &qh, surface.clone());
    let top = xdg.get_toplevel(&qh, ());
    top.set_title("game-client".into());
    top.set_app_id("game-client".into());
    if std::env::args().any(|a| a == "sub") {
        let sub = s.compositor.as_ref().expect("wl_compositor").create_surface(&qh, ());
        let ss = s.subcompositor.as_ref().expect("wl_subcompositor").get_subsurface(&sub, &surface, &qh, ());
        ss.set_position(220, 100);
        ss.set_desync();
        s.sub = Some(sub);
    }
    if std::env::args().any(|a| a == "game") {
        let c = s.content.as_ref().expect("wp_content_type_manager_v1").get_surface_content_type(&surface, &qh, ());
        c.set_content_type(wp_content_type_v1::Type::Game);
    }
    s.warp_to = std::env::args()
        .find_map(|a| {
            let (x, y) = a.strip_prefix("warp=")?.split_once(',')?;
            Some((x.parse().ok()?, y.parse().ok()?))
        })
        .map(|p| (p, surface.clone()));
    surface.commit();
    let pointer = s.pointer.clone().expect("a pointer");
    if let Some(r) = &s.relative {
        r.get_relative_pointer(&pointer, &qh, ());
    }
    let has = |a: &str| std::env::args().any(|x| x == a);
    let life = if has("oneshot") { Lifetime::Oneshot } else { Lifetime::Persistent };
    let target = if has("on-sub") { s.sub.clone().expect("on-sub needs sub") } else { surface.clone() };
    if let Some(c) = &s.constraints {
        match mode.as_str() {
            "lock" => {
                c.lock_pointer(&target, &pointer, None, life, &qh, ());
            }
            "confine" => {
                c.confine_pointer(&target, &pointer, None, life, &qh, ());
            }
            _ => {}
        }
    }
    if inhibit {
        let seat = s.seat.clone().expect("a seat");
        s.inhibit.as_ref().expect("keyboard shortcuts inhibit").inhibit_shortcuts(&surface, &seat, &qh, ());
    }
    while !s.closed {
        if queue.blocking_dispatch(&mut s).is_err() {
            break;
        }
    }
}
