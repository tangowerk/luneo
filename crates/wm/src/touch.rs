//! Touch (B-183 step 2): fingers of a network display's device, sent by luneod
//! (luneo_wm_v1 v25 network_touch). One wl_touch on the seat; a point goes to the surface under
//! it at down and stays with it until it lifts. Built-in touchscreens through libinput are not
//! handled yet (none to test on).

use std::collections::HashMap;

use smithay::backend::input::TouchSlot;
use smithay::input::touch::{DownEvent, MotionEvent, UpEvent};
use smithay::reexports::wayland_server::backend::ObjectId;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point, SERIAL_COUNTER};

use crate::state::Wm;

pub const DOWN: u32 = 0;
pub const MOTION: u32 = 1;
pub const UP: u32 = 2;
pub const CANCEL: u32 = 3;

/// A point that is down.
#[derive(Clone)]
struct Down {
    /// The surface it went to and that surface's origin.
    under: Option<(WlSurface, Point<f64, Logical>)>,
    slot: TouchSlot,
    /// Where it is now (global).
    at: Point<f64, Logical>,
}

/// Points that are down by (display, device id).
#[derive(Default)]
pub struct Touch {
    points: HashMap<(String, u32), Down>,
}

fn now(wm: &Wm) -> u32 {
    wm.start.elapsed().as_millis() as u32
}

/// network_touch from luneod.
pub fn network(wm: &mut Wm, owner: &ObjectId, name: &str, kind: u32, id: u32, x: f64, y: f64) {
    let Some(output) = crate::netout::owned(wm, owner, name) else {
        eprintln!("luneo-wm: network_touch: no network display {name:?} of this client");
        return;
    };
    if kind == CANCEL {
        cancel_all(wm);
        return;
    }
    let Some(handle) = wm.seat.get_touch() else { return };
    let key = (name.to_string(), id);
    let time = now(wm);
    match kind {
        DOWN => {
            if wm.touch.points.contains_key(&key) {
                return;
            }
            // As virtual keyboard and pointer: nothing from the network reaches a locked session or wakes it.
            if crate::lock::drops_virtual_input(wm) {
                return;
            }
            let Some(i) = wm.screens.iter().position(|s| s.output == output) else { return };
            crate::screens::activate(wm, i);
            let Some(geo) = wm.space.output_geometry(&output) else { return };
            let local = Point::from((x.clamp(0.0, geo.size.w as f64 - 1.0), y.clamp(0.0, geo.size.h as f64 - 1.0)));
            let pos = local + geo.loc.to_f64();
            let serial = SERIAL_COUNTER.next_serial();
            if !wm.lock.locked {
                crate::screens::clicked(wm);
                crate::input::touch_focus(wm, pos, serial);
            }
            let under = wm.surface_under(pos);
            // wl_touch ids are per seat (devices' ids per display): the lowest free one (smithay
            // keeps a state per slot it saw).
            let slot = TouchSlot::from((0..).find(|&n| !wm.touch.points.values().any(|d| d.slot == TouchSlot::from(Some(n)))));
            wm.touch.points.insert(key, Down { under: under.clone(), slot, at: pos });
            handle.down(wm, under, &DownEvent { slot, location: pos, serial, time });
        }
        MOTION => {
            let Some(geo) = wm.space.output_geometry(&output) else { return };
            let Some(d) = wm.touch.points.get_mut(&key) else { return };
            let local = Point::from((x.clamp(0.0, geo.size.w as f64 - 1.0), y.clamp(0.0, geo.size.h as f64 - 1.0)));
            d.at = local + geo.loc.to_f64();
            let mut d = d.clone();
            if let Some((s, o)) = d.under.as_mut() {
                *o = crate::squeeze::moved_origin(wm, s, *o, d.at);
            }
            handle.motion(wm, d.under, &MotionEvent { slot: d.slot, location: d.at, time });
        }
        UP => {
            let Some(d) = wm.touch.points.remove(&key) else { return };
            handle.up(wm, &UpEvent { slot: d.slot, serial: SERIAL_COUNTER.next_serial(), time });
        }
        _ => return,
    }
    handle.frame(wm);
}

/// Every point ends (a device's cancel, a network display going away).
pub fn cancel_all(wm: &mut Wm) {
    if wm.touch.points.is_empty() {
        return;
    }
    let points: Vec<Down> = wm.touch.points.drain().map(|(_, d)| d).collect();
    let Some(handle) = wm.seat.get_touch() else { return };
    // smithay 0.7 sends cancel only to points with events after their last frame: one motion
    // where each point is makes it go out (the client drops that frame with the cancel).
    let time = now(wm);
    for d in points {
        handle.motion(wm, None, &MotionEvent { slot: d.slot, location: d.at, time });
    }
    handle.cancel(wm);
}
