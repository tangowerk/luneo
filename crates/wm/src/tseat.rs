//! Test seats (A-14): input for the windows of a virtual output without touching the person's seat.
//!
//! - Every virtual output has a wl_seat of its own, named `luneo-test-seat-<id>`: from a pool
//!   made at start (`vout::VOuts::with_seats`: a seat global made later would be announced to
//!   every client), given to an output only when no client of an earlier output with it is left;
//!   on removal the output's seat loses keyboard and pointer and goes back to the pool. Its keyboard focus and pointer only ever
//!   reach that output's windows and their popups; the person's seat ("seat0") never reaches
//!   them (they are not in the space, `Wm::wins` or any focus list).
//! - Who sees which seat (`can_view`): a client whose process a virtual output claimed at
//!   connect time (`ClientState::vout`, set in `state::insert_client`) sees only that output's
//!   seat; every other client (luneod included) sees only the person's seat. So the person's
//!   apps never pick a test seat, and a test app can't grab, paste from or activate on the
//!   person's seat (clipboard and primary selection are per seat).
//! - Input: a zwlr_virtual_pointer_v1 created with a virtual output's wl_output moves that
//!   output's seat (vptr.rs: absolute positions within the output, relative motion clamped to
//!   it, buttons, axes); a zwp_virtual_keyboard_v1 routed with luneo_wm_v1 route_virtual_keyboard
//!   types into it (vkbd.rs). A press focuses the window under the test pointer for the test
//!   keyboard; a new window of the output gets the test keyboard when nothing has it. None of it
//!   counts as the person's activity (no idle reset, no wake); while the session is locked it is
//!   dropped like all virtual input (A-14 review).
//! - Popups of these windows work: their grabs must name the test seat (a grab on the person's
//!   seat, from a client that connected before its claim, is dismissed), they are constrained to
//!   the output and drawn in its captures.
//! - A virtual pointer bound to an output that is neither a screen nor a virtual output with a
//!   test seat (a removed one) drops everything (vptr.rs): it never moves the person's pointer.
//! - Xwayland is never tagged (it serves every X window, all on the real outputs).
//! - Smithay's seat global carries no data luneo-wm can read except through its Debug text
//!   (the seat's name): `seat_name` reads only up to that field. `names_readable` checks this at
//!   the first virtual output; if Smithay's Debug output changes, virtual outputs get no seat
//!   (no input, as before A-14) instead of a seat visible to the wrong clients.

use std::fmt::{self, Write as _};

use smithay::backend::input::ButtonState;
use smithay::desktop::WindowSurfaceType;
use smithay::input::Seat;
use smithay::input::keyboard::KeyboardHandle;
use smithay::input::pointer::{AxisFrame, ButtonEvent, MotionEvent};
use smithay::output::Output;
use smithay::reexports::wayland_server::Client;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point, SERIAL_COUNTER};
use smithay::wayland::seat::SeatGlobalData;
use smithay::wayland::shell::wlr_layer::Layer;

use crate::state::{ClientState, Wm};

/// The person's seat's name.
pub const MAIN: &str = "seat0";

/// The name in a Debug text of a Smithay seat (`… name: "NAME", …`).
fn name_in(debug: &str) -> Option<&str> {
    let i = debug.find("name: \"")? + 7;
    let rest = &debug[i..];
    Some(&rest[..rest.find('"')?])
}

/// Collects Debug text until the name is complete, then stops the formatting (the seat's other
/// fields, its locked state among them, are never formatted).
struct NameOnly(String);

impl fmt::Write for NameOnly {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        self.0.push_str(s);
        if name_in(&self.0).is_some() || self.0.len() > 256 { Err(fmt::Error) } else { Ok(()) }
    }
}

/// A seat's name from its Debug text (Seat, SeatGlobalData).
fn seat_name(x: &dyn fmt::Debug) -> Option<String> {
    let mut w = NameOnly(String::new());
    let _ = write!(w, "{x:?}");
    name_in(&w.0).map(str::to_string)
}

/// Whether seat names can be read (checked on the person's seat): test seats only then.
pub fn names_readable(seat: &Seat<Wm>) -> bool {
    let ok = seat_name(seat).as_deref() == Some(MAIN);
    if !ok {
        eprintln!("luneo-wm: seat names unreadable (Smithay changed?): virtual outputs get no test seat, no input");
    }
    ok
}

/// Test seats are named this plus their id (pool ids, `vout::VOuts::with_seats`).
const PREFIX: &str = "luneo-test-seat-";

/// The name of test seat `id`.
pub fn seat_name_for(id: u64) -> String {
    format!("{PREFIX}{id}")
}

/// A virtual output's Xwayland (xwayland.rs): it sees only that output's test seat.
pub struct XSeat(pub u64);

/// Whether `client` sees the seat global `data` (state.rs's GlobalDispatch for wl_seat).
pub fn can_view(client: &Client, data: &SeatGlobalData<Wm>) -> bool {
    if let Some(x) = client.get_data::<smithay::xwayland::XWaylandClientData>() {
        let id = x.user_data().get::<XSeat>().map(|s| s.0);
        return visible(id, &[], seat_name(data).as_deref());
    }
    let Some(state) = client.get_data::<ClientState>() else { return visible(None, &[], seat_name(data).as_deref()) };
    let shown = state.shown_seats.lock().unwrap().clone();
    visible(state.vout.get().copied(), &shown, seat_name(data).as_deref())
}

/// The rule: a test client sees its output's seat only, everyone else the person's, plus the
/// seats of virtual outputs it created with show_test_seats (`shown`, A-15). A seat whose name
/// can't be read counts as the person's; another name that isn't a test seat's is shown to nobody.
fn visible(client_seat: Option<u64>, shown: &[u64], seat: Option<&str>) -> bool {
    match seat {
        None => client_seat.is_none(),
        Some(MAIN) => client_seat.is_none(),
        Some(name) => {
            let id = name.strip_prefix(PREFIX).and_then(|n| n.parse::<u64>().ok());
            id.is_some() && (id == client_seat || client_seat.is_none() && id.is_some_and(|id| shown.contains(&id)))
        }
    }
}

/// Whether `seat` is a test seat (not the person's).
pub fn is_test(wm: &Wm, seat: &Seat<Wm>) -> bool {
    *seat != wm.seat
}

fn index(wm: &Wm, output: &Output) -> Option<usize> {
    wm.vouts.outs.iter().position(|v| &v.output == output && v.seat.is_some())
}

/// Whether `output` is a virtual output with a test seat.
pub fn is_vout(wm: &Wm, output: &Output) -> bool {
    index(wm, output).is_some()
}

/// The test keyboard of virtual output `name`.
pub fn keyboard(wm: &Wm, name: &str) -> Option<KeyboardHandle<Wm>> {
    wm.vouts.outs.iter().find(|v| v.output.name() == name)?.seat.as_ref()?.get_keyboard()
}

/// The surface under `p` (output-local logical px) and its origin there, front to back: overlay
/// and top layer surfaces, windows, bottom and background layer surfaces (A-15), popups
/// included. A window's geometry starts at the output's top-left (vout::elements).
fn under(wm: &Wm, i: usize, p: Point<f64, Logical>) -> Option<(WlSurface, Point<f64, Logical>)> {
    if let Some((s, at, _)) = crate::vout::layer_surface_under(wm, i, &[Layer::Overlay, Layer::Top], p) {
        return Some((s, at));
    }
    // Menus and tooltips of its X windows (xtest.rs).
    let o = &wm.vouts.outs[i].output;
    if let Some(hit) = crate::xtest::or_under(wm, &o.name(), o.current_location(), p) {
        return Some(hit);
    }
    if let Some((s, at)) = window_under(wm, i, p) {
        return Some((s, at));
    }
    crate::vout::layer_surface_under(wm, i, &[Layer::Bottom, Layer::Background], p).map(|(s, at, _)| (s, at))
}

fn window_under(wm: &Wm, i: usize, p: Point<f64, Logical>) -> Option<(WlSurface, Point<f64, Logical>)> {
    for w in wm.vouts.outs[i].windows.iter().rev() {
        let loc = Point::<i32, Logical>::default() - w.geometry().loc;
        if let Some((s, at)) = w.surface_under(p - loc.to_f64(), WindowSurfaceType::ALL) {
            return Some((s, (at + loc).to_f64()));
        }
    }
    None
}

/// What a press at `p` gives the test keyboard to: a top/overlay layer surface under it that
/// wants the keyboard, else the window under it. None while an exclusive layer surface holds it,
/// or when nothing there takes the keyboard.
fn press_target(wm: &Wm, i: usize, p: Point<f64, Logical>) -> Option<WlSurface> {
    let wanting = crate::vout::layers_wanting_keyboard(wm, i);
    if wanting.iter().any(|(_, exclusive)| *exclusive) {
        return None;
    }
    if let Some((_, _, root)) = crate::vout::layer_surface_under(wm, i, &[Layer::Overlay, Layer::Top], p) {
        return wanting.iter().any(|(s, _)| *s == root).then_some(root);
    }
    let hit = wm.vouts.outs[i].windows.iter().rev().find(|w| {
        let loc = Point::<i32, Logical>::default() - w.geometry().loc;
        w.surface_under(p - loc.to_f64(), WindowSurfaceType::ALL).is_some()
    });
    hit.and_then(crate::vout::root_of)
}

/// Moves the test pointer of `output` to a fraction of its size (absolute motion).
pub fn motion_to(wm: &mut Wm, output: &Output, fx: f64, fy: f64, time: u32) {
    crate::vout::woken(wm, &output.name());
    let (w, h) = crate::screens::size_of(output);
    motion(wm, output, Point::from((fx * w as f64, fy * h as f64)), time);
}

/// Moves the test pointer of `output` by (dx, dy).
pub fn motion_by(wm: &mut Wm, output: &Output, dx: f64, dy: f64, time: u32) {
    crate::vout::woken(wm, &output.name());
    let Some(i) = index(wm, output) else { return };
    let p = wm.vouts.outs[i].pointer + Point::from((dx, dy));
    motion(wm, output, p, time);
}

fn motion(wm: &mut Wm, output: &Output, p: Point<f64, Logical>, time: u32) {
    let Some(i) = index(wm, output) else { return };
    let (w, h) = crate::screens::size_of(output);
    let p = Point::from((p.x.clamp(0.0, (w - 1).max(0) as f64), p.y.clamp(0.0, (h - 1).max(0) as f64)));
    wm.vouts.outs[i].pointer = p;
    let focus = under(wm, i, p);
    let Some(pointer) = wm.vouts.outs[i].seat.as_ref().and_then(|s| s.get_pointer()) else { return };
    pointer.motion(wm, focus, &MotionEvent { location: p, serial: SERIAL_COUNTER.next_serial(), time });
    pointer.frame(wm);
}

/// A button of the test pointer of `output`; a press gives the test keyboard to the window under
/// it (unless a popup holds the keyboard).
pub fn button(wm: &mut Wm, output: &Output, button: u32, state: ButtonState, time: u32) {
    crate::vout::woken(wm, &output.name());
    let Some(i) = index(wm, output) else { return };
    let Some(seat) = wm.vouts.outs[i].seat.clone() else { return };
    let serial = SERIAL_COUNTER.next_serial();
    if state == ButtonState::Pressed
        && let Some(keyboard) = seat.get_keyboard()
        && !keyboard.is_grabbed()
    {
        if let Some(t) = press_target(wm, i, wm.vouts.outs[i].pointer)
            && keyboard.current_focus().as_ref() != Some(&t)
        {
            keyboard.set_focus(wm, Some(t), serial);
        }
    }
    let Some(pointer) = seat.get_pointer() else { return };
    pointer.button(wm, &ButtonEvent { button, state, serial, time });
    pointer.frame(wm);
}

/// A scroll frame of the test pointer of `output`.
pub fn axis(wm: &mut Wm, output: &Output, frame: AxisFrame) {
    crate::vout::woken(wm, &output.name());
    let Some(i) = index(wm, output) else { return };
    let Some(pointer) = wm.vouts.outs[i].seat.as_ref().and_then(|s| s.get_pointer()) else { return };
    pointer.axis(wm, frame);
    pointer.frame(wm);
}

/// The test keyboard of output `i`, after its windows or layer surfaces changed: as the person's
/// seat does it (state.rs layer_focus), an exclusive top/overlay layer surface keeps it and one
/// that newly wants it gets it; otherwise the focused window or layer surface keeps it while it
/// is there (and still wants it), else the front window gets it.
pub fn refocus(wm: &mut Wm, i: usize) {
    let wanting = crate::vout::layers_wanting_keyboard(wm, i);
    let v = &mut wm.vouts.outs[i];
    let Some(keyboard) = v.seat.as_ref().and_then(|s| s.get_keyboard()) else { return };
    let exclusive = wanting.iter().find(|(_, e)| *e).map(|(s, _)| s.clone());
    let new = wanting.iter().find(|(s, _)| !v.focusable_layers.contains(s)).map(|(s, _)| s.clone());
    v.focusable_layers = wanting.iter().map(|(s, _)| s.clone()).collect();
    if keyboard.is_grabbed() {
        return;
    }
    let focus = keyboard.current_focus();
    let v = &wm.vouts.outs[i];
    let window = |s: &WlSurface| v.windows.iter().any(|w| crate::vout::root_of(w).as_ref() == Some(s));
    let keep = focus.clone().filter(|f| window(f) || wanting.iter().any(|(s, _)| s == f));
    let front = v.windows.last().and_then(crate::vout::root_of);
    let target = exclusive.or(new).or(keep).or(front);
    if target != focus {
        keyboard.set_focus(wm, target, SERIAL_COUNTER.next_serial());
    }
}

/// The output is going: its seat lets go of every surface.
pub fn release(wm: &mut Wm, seat: &Seat<Wm>) {
    let serial = SERIAL_COUNTER.next_serial();
    if let Some(k) = seat.get_keyboard() {
        k.set_focus(wm, None, serial);
    }
    if let Some(p) = seat.get_pointer() {
        p.motion(wm, None, &MotionEvent { location: Point::default(), serial, time: 0 });
        p.frame(wm);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_from_debug_text() {
        assert_eq!(name_in("Seat { arc: SeatRc { name: \"seat0\", inner: Mutex"), Some("seat0"));
        assert_eq!(name_in("SeatGlobalData { arc: SeatRc { name: \"LUNEO-TEST-a\""), Some("LUNEO-TEST-a"));
        assert_eq!(name_in("SeatRc { name: \"unfinish"), None);
        assert_eq!(name_in("nothing"), None);
    }

    /// The Debug text stops at the name: a field after it is never formatted.
    #[test]
    fn formatting_stops_after_the_name() {
        struct Boom;
        impl fmt::Debug for Boom {
            fn fmt(&self, _: &mut fmt::Formatter<'_>) -> fmt::Result {
                panic!("formatted past the name")
            }
        }
        #[derive(Debug)]
        #[allow(dead_code)]
        struct SeatRc {
            name: String,
            inner: Boom,
        }
        #[derive(Debug)]
        #[allow(dead_code)]
        struct Seat {
            arc: SeatRc,
        }
        let s = Seat { arc: SeatRc { name: "LUNEO-TEST-x".into(), inner: Boom } };
        assert_eq!(seat_name(&s).as_deref(), Some("LUNEO-TEST-x"));
    }

    #[test]
    fn who_sees_which_seat() {
        let (a, b) = (seat_name_for(1), seat_name_for(2));
        // The person's apps (and luneod): the person's seat only.
        assert!(visible(None, &[], Some(MAIN)));
        assert!(!visible(None, &[], Some(&a)));
        // A test app: its own output's seat only (by id: a later output of the same name is
        // another seat).
        assert!(!visible(Some(1), &[], Some(MAIN)));
        assert!(visible(Some(1), &[], Some(&a)));
        assert!(!visible(Some(1), &[], Some(&b)));
        // Unreadable: as the person's seat, never shown to a test app.
        assert!(visible(None, &[], None));
        assert!(!visible(Some(1), &[], None));
        // Another name: nobody.
        assert!(!visible(None, &[], Some("seat1")));
        assert!(!visible(Some(1), &[], Some("seat1")));
        assert!(!visible(Some(1), &[], Some("luneo-test-seat-x")));
        // luneod with show_test_seats (A-15): the person's seat and the seats it was shown.
        assert!(visible(None, &[1], Some(MAIN)));
        assert!(visible(None, &[1], Some(&a)));
        assert!(!visible(None, &[1], Some(&b)));
        // A test client is never shown more than its own seat.
        assert!(!visible(Some(2), &[1], Some(&a)));
    }
}
