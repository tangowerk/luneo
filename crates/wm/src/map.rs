//! The map (Super+^): the camera zooms out until every workspace with windows fits, every window
//! still drawing live. Click a window to land on it, drag it onto another workspace (onto a tile:
//! it takes that place), drag elsewhere to pan, scroll to zoom, ←/→ choose a workspace, Enter
//! lands, Esc goes back. R4 (SPEC 2026-12-16) makes it the live overview of all workspaces.

use std::collections::HashMap;

use smithay::backend::input::ButtonState;
use smithay::backend::renderer::element::Id;
use smithay::input::keyboard::keysyms;
use smithay::input::pointer::AxisFrame;
use smithay::utils::{Logical, Point};

use crate::camera::{self, View};
use crate::state::Wm;

/// Zoom range of the map.
const S_MIN: f64 = 0.05;
const S_MAX: f64 = 0.5;
/// A press that moves less than this (screen px) is a click.
const CLICK: f64 = 6.0;
const BTN_LEFT: u32 = 0x110;
/// How far a workspace's card reaches beyond its work area (world px).
pub const CARD_PAD: f64 = 60.0;

pub struct Drag {
    /// The window carried (None: panning).
    pub win: Option<u32>,
    pub start: Point<f64, Logical>,
    pub last: Point<f64, Logical>,
    pub moved: bool,
    /// Where the window's top-left lies relative to the pointer (world px).
    pub grab: Point<f64, Logical>,
}

pub struct MapState {
    /// The workspace chosen with the keys (index in `Workspaces::occupied`).
    pub selected: usize,
    pub drag: Option<Drag>,
    /// Render ids for the workspace cards (damage tracking).
    pub card_ids: std::sync::Mutex<HashMap<u32, Id>>,
}

/// The view that shows the whole world in the work area.
fn overview(wm: &Wm) -> View {
    let z = wm.zone();
    let shown = wm.ws_now.and_then(|w| wm.ws.get(w)).map(|w| w.bounds());
    let Some(b) = wm.ws.bounds().map(|b| shown.map_or(b, |s| b.union(&s))).or(shown) else {
        return View { zoom: S_MAX, ..wm.camera.view };
    };
    let margin = 0.88;
    let s = (z.size.w as f64 * margin / b.w).min(z.size.h as f64 * margin / b.h).clamp(S_MIN, S_MAX);
    let (x, y) = b.center();
    View { x, y, zoom: s }
}

/// 0 close, 1 open, 2 toggle.
pub fn request(wm: &mut Wm, state: u32) {
    let open = match state {
        0 => false,
        1 => true,
        _ => wm.map.is_none(),
    };
    if open == wm.map.is_some() {
        return;
    }
    if open && wm.lock.locked {
        // Nothing opens behind the lock (it would be waiting after the unlock).
        return;
    }
    if open {
        // A window carried with the pointer lands where it is (the map takes the release).
        crate::grab::end(wm);
        // The map opens on the active monitor (SPEC 2026-12-15).
        crate::screens::to_active(wm);
        let selected = wm.ws_now.and_then(|i| wm.ws.occupied().iter().position(|w| *w == i)).unwrap_or(0);
        wm.map = Some(MapState { selected, drag: None, card_ids: Default::default() });
        // Pointer focus leaves the windows: they are pictures now.
        let pointer = wm.seat.get_pointer().expect("seat pointer");
        let loc = pointer.current_location();
        let serial = smithay::utils::SERIAL_COUNTER.next_serial();
        let time = wm.start.elapsed().as_millis() as u32;
        pointer.motion(wm, None, &smithay::input::pointer::MotionEvent { location: loc, serial, time });
        pointer.frame(wm);
        let v = overview(wm);
        wm.fly(v, camera::ZOOM);
        crate::proto::map_state(wm, true);
    } else {
        land(wm, wm.focused);
    }
}

/// Closes the map and lands on a window (None: where the camera was before).
pub fn land(wm: &mut Wm, win: Option<u32>) {
    if wm.map.take().is_none() {
        return;
    }
    crate::proto::map_state(wm, false);
    let target = win.filter(|w| wm.win(*w).is_some()).or(wm.focused);
    // The zoom must be 1 before focus_view answers; the flight starts from the map's view.
    let from = wm.camera.view;
    wm.camera.set(View { zoom: 1.0, ..from });
    let before = wm.active_screen();
    if let Some(t) = target {
        wm.focus_id(t);
        // Focused already (on another strip): its monitor still takes over.
        crate::screens::follow_focus(wm, t);
    }
    // The window lies on another monitor's strip: that monitor shows it, the map's monitor rests
    // on a workspace of its own strip again.
    if wm.active_screen() != before {
        if let Some(v) = crate::screens::refit_parked(wm).or_else(|| wm.focus_view()) {
            wm.jump(v);
        }
        wm.schedule_redraw();
        return;
    }
    let to = wm.focus_view().unwrap_or(View { zoom: 1.0, ..from });
    wm.camera.set(from);
    wm.fly(to, camera::ZOOM);
    wm.schedule_redraw();
}

/// Screen (output) point → world point under the map's camera.
pub fn to_world(wm: &Wm, p: Point<f64, Logical>) -> Point<f64, Logical> {
    let z = wm.zone();
    let v = wm.camera.view;
    let cx = z.loc.x as f64 + z.size.w as f64 / 2.0;
    let cy = z.loc.y as f64 + z.size.h as f64 / 2.0;
    Point::from(((p.x - cx) / v.zoom + v.x, (p.y - cy) / v.zoom + v.y))
}

/// World point → screen point.
pub fn to_screen(wm: &Wm, p: Point<f64, Logical>) -> Point<f64, Logical> {
    let z = wm.zone();
    let v = wm.camera.view;
    let cx = z.loc.x as f64 + z.size.w as f64 / 2.0;
    let cy = z.loc.y as f64 + z.size.h as f64 / 2.0;
    Point::from(((p.x - v.x) * v.zoom + cx, (p.y - v.y) * v.zoom + cy))
}

/// The tiled window at a world point (topmost first).
fn window_at(wm: &Wm, p: Point<f64, Logical>) -> Option<u32> {
    wm.wins.iter().rev().filter(|w| w.placed && !w.floating).find_map(|w| {
        let r = wm.ws.rect(w.id)?;
        r.contains((p.x, p.y)).then_some(w.id)
    })
}

pub fn pointer(wm: &mut Wm, screen: Point<f64, Logical>) {
    let zoom = wm.camera.view.zoom;
    let Some(m) = wm.map.as_mut() else { return };
    let Some(d) = m.drag.as_mut() else { return };
    let delta = screen - d.last;
    d.last = screen;
    if (screen - d.start).x.hypot((screen - d.start).y) > CLICK {
        d.moved = true;
    }
    if d.win.is_none() && d.moved {
        // Panning moves the camera with the pointer.
        let v = wm.camera.view;
        wm.camera.set(View { x: v.x - delta.x / zoom, y: v.y - delta.y / zoom, ..v });
    }
    wm.schedule_redraw();
}

pub fn button(wm: &mut Wm, button: u32, state: ButtonState) {
    if button != BTN_LEFT || wm.camera.flying() {
        return;
    }
    let screen = wm.pointer_screen;
    match state {
        ButtonState::Pressed => {
            let p = to_world(wm, screen);
            let win = window_at(wm, p);
            // The window's top-left from the pointer.
            let grab = win.and_then(|w| wm.ws.rect(w)).map_or(Point::default(), |r| Point::from((r.x - p.x, r.y - p.y)));
            if let Some(m) = wm.map.as_mut() {
                m.drag = Some(Drag { win, start: screen, last: screen, moved: false, grab });
            }
        }
        ButtonState::Released => {
            let Some(d) = wm.map.as_mut().and_then(|m| m.drag.take()) else { return };
            match (d.win, d.moved) {
                (Some(w), false) => land(wm, Some(w)),
                (Some(w), true) => drop_window(wm, w),
                // A click on a workspace's card picks it (Enter lands there).
                (None, false) => {
                    let p = to_world(wm, screen);
                    let occupied = wm.ws.occupied();
                    let hit = card_at(wm, p).and_then(|id| occupied.iter().position(|o| *o == id));
                    if let (Some(idx), Some(m)) = (hit, wm.map.as_mut()) {
                        m.selected = idx;
                    }
                    wm.schedule_redraw();
                }
                (None, true) => wm.schedule_redraw(),
            }
        }
    }
}

/// The workspace card under a world point (the card reaches CARD_PAD around its work area).
fn card_at(wm: &Wm, p: Point<f64, Logical>) -> Option<u32> {
    wm.ws.list.iter().find_map(|w| {
        let b = w.bounds();
        (p.x >= b.x - CARD_PAD && p.x < b.x + b.w + CARD_PAD && p.y >= b.y - CARD_PAD && p.y < b.y + b.h + CARD_PAD)
            .then_some(w.id)
    })
}

/// A window let go on the map: onto the workspace under the pointer (over a tile: that place);
/// elsewhere it stays.
fn drop_window(wm: &mut Wm, win: u32) {
    let p = to_world(wm, wm.pointer_screen);
    let old = wm.ws.id_of(win);
    if let Some(target) = card_at(wm, p) {
        wm.ws.drop_at(win, target, (p.x, p.y));
        if Some(target) != old {
            wm.windows_dirty.insert(win);
            wm.ws_dirty = true;
        }
    }
    wm.relayout();
    // The world grew or shrank: the map keeps it all in view.
    let v = overview(wm);
    wm.fly(v, camera::HOP);
}

pub fn axis(wm: &mut Wm, frame: &AxisFrame) {
    let dy = frame.axis.1;
    if dy == 0.0 || wm.camera.flying() {
        return;
    }
    // Zoom about the pointer: the world point under it stays put.
    let screen = wm.pointer_screen;
    let before = to_world(wm, screen);
    let v = wm.camera.view;
    let zoom = (v.zoom * (-dy / 200.0).exp()).clamp(S_MIN, S_MAX * 2.0);
    wm.camera.set(View { zoom, ..v });
    let after = to_world(wm, screen);
    let v = wm.camera.view;
    wm.camera.set(View { x: v.x + before.x - after.x, y: v.y + before.y - after.y, ..v });
    wm.schedule_redraw();
}

pub fn key(wm: &mut Wm, sym: u32) {
    let occupied = wm.ws.occupied();
    let n = occupied.len();
    let Some(m) = wm.map.as_mut() else { return };
    match sym {
        keysyms::KEY_Escape | keysyms::KEY_asciicircum | keysyms::KEY_grave | keysyms::KEY_dead_circumflex
        | keysyms::KEY_dead_grave => land(wm, None),
        keysyms::KEY_Return | keysyms::KEY_KP_Enter => {
            let front = occupied.get(m.selected).and_then(|id| wm.ws.get(*id)).and_then(|w| w.front());
            land(wm, front);
        }
        keysyms::KEY_Left | keysyms::KEY_Up if n > 0 => {
            m.selected = (m.selected + n - 1) % n;
            wm.schedule_redraw();
        }
        keysyms::KEY_Right | keysyms::KEY_Down | keysyms::KEY_Tab if n > 0 => {
            m.selected = (m.selected + 1) % n;
            wm.schedule_redraw();
        }
        _ => {}
    }
}
