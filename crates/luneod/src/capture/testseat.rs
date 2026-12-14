//! The wl_seats of luneo-wm's virtual test outputs (luneo_wm_v1 v12 show_test_seats, B-12).
//!
//! luneod opts in once when it binds luneo_wm_v1: every virtual output it creates then comes with
//! a `test_seat` event naming that output's wl_seat. Its global existed before luneod connected,
//! so luneod's registry never announces it: a new wl_registry is made per output and the seat
//! whose wl_seat.name matches is bound there (other seats it lists, the person's, are released
//! again). Its pointer and keyboard feed the same handlers as the person's seat; luneo-wm sends
//! them input only for luneod's own layer surfaces on that output. The person's seat stays
//! `App::seat`: nothing of a test seat (a capability going away included) touches it.

use smithay_client_toolkit::dispatch2::Dispatch2;
use smithay_client_toolkit::seat::keyboard::KeyboardData;
use smithay_client_toolkit::seat::pointer::PointerData;
use wayland_client::protocol::{wl_keyboard, wl_pointer, wl_registry, wl_seat};
use wayland_client::{Connection, Proxy, QueueHandle};

use crate::app::App;

#[derive(Default)]
pub struct State {
    seats: Vec<Seat>,
}

/// A test seat being looked for or bound, for one virtual output.
struct Seat {
    /// The virtual output (LUNEO-TEST-…).
    out: String,
    /// The wl_seat.name luneo-wm gave for it.
    want: String,
    /// Kept while the seat is in use (a registry has no destroy request).
    _registry: wl_registry::WlRegistry,
    /// Seats bound from that registry: (seat, its name once known).
    bound: Vec<(wl_seat::WlSeat, Option<String>)>,
    /// The matching seat's capabilities (wl_seat::Capability bits) and devices.
    caps: u32,
    pointer: Option<wl_pointer::WlPointer>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
}

/// Registry user data: the virtual output whose seat it looks for.
pub struct Reg(String);
/// wl_seat user data (a test seat, never the person's).
pub struct SeatData(String);

/// Asks luneo-wm to show the seats of luneod's virtual outputs to luneod (v12; before the first
/// create_virtual_output).
pub fn opt_in(app: &mut App) {
    let Some(wm) = app.core.wm.wm.clone().filter(|w| w.version() >= 12) else { return };
    wm.show_test_seats(1);
    app.flush_wayland();
}

/// `test_seat`: virtual output `out` has the wl_seat named `seat`: bind it from a new registry.
pub fn announced(app: &mut App, out: &str, seat: &str) {
    forget(app, out);
    let registry = app.display().get_registry(&app.qh(), Reg(out.to_string()));
    app.cap.testmon.seats.seats.push(Seat {
        out: out.to_string(),
        want: seat.to_string(),
        _registry: registry,
        bound: Vec::new(),
        caps: 0,
        pointer: None,
        keyboard: None,
    });
    app.flush_wayland();
}

/// The virtual output `out` is gone (or gets a new seat): its devices and seat are released.
pub fn forget(app: &mut App, out: &str) {
    let st = &mut app.cap.testmon.seats;
    let Some(i) = st.seats.iter().position(|s| s.out == out) else { return };
    let s = st.seats.remove(i);
    release(s);
    app.flush_wayland();
}

fn release(s: Seat) {
    if let Some(p) = s.pointer {
        p.release();
    }
    if let Some(k) = s.keyboard {
        k.release();
    }
    for (seat, _) in s.bound {
        if seat.version() >= 5 {
            seat.release();
        }
    }
}

/// Whether `seat` is one of the test seats (never the person's).
pub fn is_test_seat(seat: &wl_seat::WlSeat) -> bool {
    seat.data::<SeatData>().is_some()
}

/// Whether `kb` is a test seat's keyboard.
pub fn is_test_keyboard(app: &App, kb: &wl_keyboard::WlKeyboard) -> bool {
    app.cap.testmon.seats.seats.iter().any(|s| s.keyboard.as_ref() == Some(kb))
}

/// For introspection: output → seat name and devices.
pub fn state(app: &App) -> serde_json::Value {
    serde_json::Value::Array(
        app.cap
            .testmon
            .seats
            .seats
            .iter()
            .map(|s| {
                serde_json::json!({
                    "output": s.out,
                    "seat": s.want,
                    "bound": s.bound.iter().any(|(_, n)| n.as_deref() == Some(s.want.as_str())),
                    "pointer": s.pointer.is_some(),
                    "keyboard": s.keyboard.is_some(),
                })
            })
            .collect(),
    )
}

impl Dispatch2<wl_registry::WlRegistry, App> for Reg {
    fn event(&self, app: &mut App, registry: &wl_registry::WlRegistry, event: wl_registry::Event, _: &Connection, qh: &QueueHandle<App>) {
        let wl_registry::Event::Global { name, interface, version } = event else { return };
        if interface != wl_seat::WlSeat::interface().name {
            return;
        }
        let Some(s) = app.cap.testmon.seats.seats.iter_mut().find(|s| s.out == self.0 && &s._registry == registry) else { return };
        let seat = registry.bind::<wl_seat::WlSeat, _, App>(name, version.min(7), qh, SeatData(self.0.clone()));
        s.bound.push((seat, None));
    }
}

impl Dispatch2<wl_seat::WlSeat, App> for SeatData {
    fn event(&self, app: &mut App, seat: &wl_seat::WlSeat, event: wl_seat::Event, _: &Connection, qh: &QueueHandle<App>) {
        let Some(s) = app.cap.testmon.seats.seats.iter_mut().find(|s| s.out == self.0) else { return };
        let Some(i) = s.bound.iter().position(|(b, _)| b == seat) else { return };
        match event {
            wl_seat::Event::Name { name } => {
                if name != s.want {
                    // Another seat the registry lists (the person's): not ours to use here.
                    let (b, _) = s.bound.remove(i);
                    if b.version() >= 5 {
                        b.release();
                    }
                    return;
                }
                s.bound[i].1 = Some(name);
            }
            // Capabilities usually come before the name: kept, applied once the name matches.
            wl_seat::Event::Capabilities { capabilities } => s.caps = u32::from(capabilities),
            _ => return,
        }
        if s.bound[i].1.as_deref() == Some(s.want.as_str()) {
            devices(s, seat, qh);
        }
    }
}

/// Takes or releases the matching seat's pointer and keyboard to match its capabilities.
fn devices(s: &mut Seat, seat: &wl_seat::WlSeat, qh: &QueueHandle<App>) {
    let caps = wl_seat::Capability::from_bits_truncate(s.caps);
    match (caps.contains(wl_seat::Capability::Pointer), s.pointer.take()) {
        (true, None) => s.pointer = Some(seat.get_pointer(qh, PointerData::new(seat.clone(), ()))),
        (true, p) => s.pointer = p,
        (false, Some(p)) => p.release(),
        (false, None) => {}
    }
    match (caps.contains(wl_seat::Capability::Keyboard), s.keyboard.take()) {
        (true, None) => s.keyboard = Some(seat.get_keyboard(qh, KeyboardData::<App, ()>::new(seat.clone(), ()))),
        (true, k) => s.keyboard = k,
        (false, Some(k)) => k.release(),
        (false, None) => {}
    }
}
