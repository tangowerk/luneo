//! Moving and resizing windows with the pointer (W4): luneod's pointer bindings (Super+left
//! button moves, Super+right button resizes, `bind_button` in luneo_wm_v1) and a client's own
//! move/resize requests (client-side title bars).
//!
//! A floating window follows the pointer freely and keeps its new place above its workspace. A
//! tiled window carried this way follows the pointer too and, let go over another tile, takes
//! that one's place (as Omarchy); elsewhere it goes back to its own. Resizing a floating window:
//! the corner nearest to the pointer (or the edge a client asked for) follows it, the opposite
//! one stays put. Resizing a tiled window moves the layout's divider next to that corner: the
//! master's width, a grid's lines (SPEC 2026-12-16).

use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::ResizeEdge;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::desktop::WindowSurfaceType;
use smithay::utils::{Logical, Point, Rectangle, SERIAL_COUNTER};

use crate::state::Wm;

/// Smallest size a resize gives a window (when it names none of its own).
const MIN: (i32, i32) = (160, 100);

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kind {
    Move,
    Resize,
}

pub struct WinDrag {
    pub win: u32,
    pub kind: Kind,
    /// Pointer (world) and window rectangle (world) when it started.
    start_ptr: Point<f64, Logical>,
    /// Pointer on the screen when it started (a tile's divider moves by the way on the screen).
    start_screen: Point<f64, Logical>,
    start: Rectangle<i32, Logical>,
    /// Which sides follow the pointer: -1 left/top, 1 right/bottom, 0 neither.
    edges: (i32, i32),
    /// A tiled window carried (it lands on a tile when let go) or resized (its divider).
    tiled: bool,
    /// Resizing a tiled window: the layout's dividers when it started.
    split: Option<crate::wspaces::Resize>,
    /// Started by the client: the release that ends it reaches the client too.
    client: bool,
}

/// xdg resize edge → sides that follow the pointer.
pub fn edges_of(e: ResizeEdge) -> (i32, i32) {
    match e {
        ResizeEdge::Top => (0, -1),
        ResizeEdge::Bottom => (0, 1),
        ResizeEdge::Left => (-1, 0),
        ResizeEdge::Right => (1, 0),
        ResizeEdge::TopLeft => (-1, -1),
        ResizeEdge::TopRight => (1, -1),
        ResizeEdge::BottomLeft => (-1, 1),
        _ => (1, 1),
    }
}

/// The corner of `r` nearest to `p` (the one a Super+right drag resizes).
pub fn corner(r: Rectangle<i32, Logical>, p: Point<f64, Logical>) -> (i32, i32) {
    let cx = r.loc.x as f64 + r.size.w as f64 / 2.0;
    let cy = r.loc.y as f64 + r.size.h as f64 / 2.0;
    (if p.x < cx { -1 } else { 1 }, if p.y < cy { -1 } else { 1 })
}

/// The rectangle a resize asks for: the sides in `edges` moved by `d`, the others fixed, the
/// size kept within `min`..`max` (0: no limit).
pub fn resized(
    r: Rectangle<i32, Logical>,
    edges: (i32, i32),
    d: (f64, f64),
    min: (i32, i32),
    max: (i32, i32),
) -> Rectangle<i32, Logical> {
    let limit = |v: i32, lo: i32, hi: i32| if hi > 0 { v.clamp(lo, hi.max(lo)) } else { v.max(lo) };
    let w = limit(r.size.w + (edges.0 as f64 * d.0).round() as i32, min.0, max.0);
    let h = limit(r.size.h + (edges.1 as f64 * d.1).round() as i32, min.1, max.1);
    let x = if edges.0 < 0 { r.loc.x + r.size.w - w } else { r.loc.x };
    let y = if edges.1 < 0 { r.loc.y + r.size.h - h } else { r.loc.y };
    Rectangle::new((x, y).into(), (w, h).into())
}

fn pointer_world(wm: &Wm) -> Point<f64, Logical> {
    wm.seat.get_pointer().expect("seat pointer").current_location()
}

/// Starts moving or resizing a window. `edges`: the sides a client asked for (None: the corner
/// nearest to the pointer). Refused on the map, for fullscreen and maximized windows.
pub fn start(wm: &mut Wm, id: u32, kind: Kind, edges: Option<(i32, i32)>) -> bool {
    start_from(wm, id, kind, edges, true)
}

fn start_from(wm: &mut Wm, id: u32, kind: Kind, edges: Option<(i32, i32)>, client: bool) -> bool {
    if wm.map.is_some() || wm.drag.is_some() {
        return false;
    }
    let Some(w) = wm.win(id).filter(|w| w.placed && !w.fullscreen) else { return false };
    if kind == Kind::Resize && w.maximized {
        return false;
    }
    let tiled = !w.floating;
    if tiled && !on_tile(wm, id) {
        return false;
    }
    let window = w.window.clone();
    let Some(start) = wm.space.element_geometry(&window) else { return false };
    let ptr = pointer_world(wm);
    let edges = edges.unwrap_or_else(|| corner(start, ptr));
    let split = if tiled { wm.ws.resize_start(id) } else { None };
    let start_screen = wm.pointer_screen;
    wm.drag = Some(WinDrag { win: id, kind, start_ptr: ptr, start_screen, start, edges, tiled, split, client });
    if tiled && kind == Kind::Move {
        wm.held = Some(id);
    }
    if wm.focused != Some(id) {
        wm.focus_window(Some(window.clone()), SERIAL_COUNTER.next_serial());
    }
    wm.space.raise_element(&window, true);
    if kind == Kind::Resize {
        crate::xwm::set_resizing(&window, true);
    }
    // While the compositor carries a window, no client sees the pointer.
    if !client {
        let pointer = wm.seat.get_pointer().expect("seat pointer");
        let serial = SERIAL_COUNTER.next_serial();
        let time = wm.start.elapsed().as_millis() as u32;
        pointer.motion(wm, None, &smithay::input::pointer::MotionEvent { location: ptr, serial, time });
        pointer.frame(wm);
    }
    wm.schedule_redraw();
    true
}

/// A pointer binding pressed on whatever lies under the pointer: only a window that is the
/// topmost thing there (not a layer surface above it, a fullscreen window or the background).
pub fn start_binding(wm: &mut Wm, kind: Kind) -> bool {
    let pos = pointer_world(wm);
    let Some((surface, _)) = wm.surface_under(pos) else { return false };
    let Some((window, loc, header)) = wm.window_under(pos) else { return false };
    // A header (R3) takes its own clicks: with Super held it shows buttons.
    if header.is_some() {
        return false;
    }
    let hit = window.surface_under(pos - loc.to_f64(), WindowSurfaceType::ALL).map(|(s, _)| s);
    if hit.as_ref() != Some(&surface) {
        return false;
    }
    let Some(id) = wm.win_by_window(&window).map(|w| w.id) else { return false };
    start_from(wm, id, kind, None, false)
}

/// Whether a window is being carried (a move, not a resize): it may cross to another monitor.
pub fn moving(wm: &Wm) -> bool {
    wm.drag.as_ref().is_some_and(|d| d.kind == Kind::Move)
}

/// The pointer crossed to another monitor while carrying a window (screens::pointer_to_global):
/// its world lies elsewhere, so the drag starts over from `ptr` (the pointer's new world point)
/// with the window at the same offset from the pointer.
pub fn crossed(wm: &mut Wm, ptr: Point<f64, Logical>) {
    let old = pointer_world(wm);
    let Some(d) = wm.drag.as_mut() else { return };
    let loc = wm.wins.iter().find(|w| w.id == d.win).and_then(|w| wm.space.element_location(&w.window));
    let Some(loc) = loc else { return };
    let off = loc.to_f64() - old;
    d.start_ptr = ptr;
    d.start.loc = Point::from(((ptr.x + off.x).round() as i32, (ptr.y + off.y).round() as i32));
    d.start_screen = wm.pointer_screen;
}

/// Whether a drag the client started is going (its button release goes to the client).
pub fn client_drag(wm: &Wm) -> bool {
    wm.drag.as_ref().is_some_and(|d| d.client)
}

/// The pointer moved to world point `pos` during a drag.
pub fn motion(wm: &mut Wm, pos: Point<f64, Logical>) {
    let Some(d) = wm.drag.as_ref() else { return };
    let (id, kind, start, edges, tiled) = (d.win, d.kind, d.start, d.edges, d.tiled);
    let delta = pos - d.start_ptr;
    if kind == Kind::Resize && tiled {
        if let Some(split) = d.split.clone() {
            let way = wm.pointer_screen - d.start_screen;
            let min = wm.tile_min();
            wm.ws.resize_tile(id, &split, edges, (way.x, way.y), (min.0 as f64, min.1 as f64));
            wm.relayout();
        }
        return;
    }
    let Some(w) = wm.win(id) else {
        wm.drag = None;
        return;
    };
    let window = w.window.clone();
    match kind {
        Kind::Move => {
            let loc = Point::from(((start.loc.x as f64 + delta.x).round() as i32, (start.loc.y as f64 + delta.y).round() as i32));
            if !tiled {
                set_float_loc(wm, id, loc);
            }
            wm.space.map_element(window, loc, true);
        }
        Kind::Resize => {
            let (min, max) = crate::xwm::min_max(&window);
            let min = (min.w.max(MIN.0), min.h.max(MIN.1));
            let r = resized(start, edges, (delta.x, delta.y), min, (max.w, max.h));
            if let Some(w) = wm.wins.iter_mut().find(|w| w.id == id) {
                w.float_size = Some((r.size.w, r.size.h));
            }
            if window.x11_surface().is_some() {
                // X windows take the size at once: the place follows here, not at a commit.
                wm.space.map_element(window.clone(), r.loc, false);
                set_float_loc(wm, id, r.loc);
            }
            crate::xwm::request_size(wm, &window, r.size);
        }
    }
    wm.schedule_redraw();
}

/// A floating window's top-left: above its workspace, or (a dialog) in the world.
fn set_float_loc(wm: &mut Wm, id: u32, loc: Point<i32, Logical>) {
    if wm.ws.of(id).and_then(|w| w.float(id)).is_some() {
        wm.ws.move_float(id, (loc.x as f64, loc.y as f64));
    } else if let Some(w) = wm.wins.iter_mut().find(|w| w.id == id) {
        w.float_at = loc;
    }
}

/// A commit during a resize: the sides that don't follow the pointer stay where they were,
/// whatever size the client took (terminals round to their cells).
pub fn commit(wm: &mut Wm, surface: &WlSurface) {
    let Some(d) = wm.drag.as_ref().filter(|d| d.kind == Kind::Resize && !d.tiled) else { return };
    let (id, start, edges) = (d.win, d.start, d.edges);
    let Some(w) = wm.win(id) else { return };
    if w.surface().as_ref() != Some(surface) || w.window.x11_surface().is_some() {
        return;
    }
    let window = w.window.clone();
    let size = window.geometry().size;
    let x = if edges.0 < 0 { start.loc.x + start.size.w - size.w } else { start.loc.x };
    let y = if edges.1 < 0 { start.loc.y + start.size.h - size.h } else { start.loc.y };
    let loc = Point::from((x, y));
    set_float_loc(wm, id, loc);
    if wm.space.element_location(&window) != Some(loc) {
        wm.space.map_element(window, loc, false);
    }
}

fn on_tile(wm: &Wm, id: u32) -> bool {
    wm.win(id).is_some_and(|w| !w.floating && !w.fullscreen) && wm.ws.of(id).is_some_and(|w| w.tiled(id))
}

/// The workspace whose work area holds world point `p`.
pub fn ws_at(wm: &Wm, p: (f64, f64)) -> Option<u32> {
    wm.ws.list.iter().find(|w| w.bounds().contains(p)).map(|w| w.id)
}

/// The workspace the pointer's monitor shows when that is not the monitor of workspace `own`
/// (a window carried over the edge).
fn other_monitor(wm: &mut Wm, own: Option<u32>) -> Option<u32> {
    let own = own?;
    let here = wm.active_screen()?;
    if crate::screens::screen_of_ws(wm, own) == Some(here) {
        return None;
    }
    wm.active_ws()
}

/// Drops a drag of window `id` (or any, `None`) without landing it: the window's state changed
/// under it (floated, back on its cell, fullscreen). The caller lays out.
pub fn cancel(wm: &mut Wm, id: Option<u32>) {
    if !wm.drag.as_ref().is_some_and(|d| id.is_none_or(|id| d.win == id)) {
        return;
    }
    let Some(d) = wm.drag.take() else { return };
    wm.held = None;
    if d.kind == Kind::Resize {
        if let Some(w) = wm.win(d.win) {
            crate::xwm::set_resizing(&w.window, false);
        }
    }
    wm.places_dirty.insert(d.win);
    if wm.map.is_none() {
        let screen = wm.pointer_screen;
        crate::input::pointer_to(wm, screen, wm.start.elapsed().as_millis() as u32);
    }
    wm.schedule_redraw();
}

/// The button was let go: the window stays (floating), lands on a tile (tiled window), or keeps
/// its new size.
pub fn end(wm: &mut Wm) {
    let Some(d) = wm.drag.take() else { return };
    wm.held = None;
    let id = d.win;
    let Some(w) = wm.win(id) else { return };
    let window = w.window.clone();
    match d.kind {
        Kind::Resize => {
            crate::xwm::set_resizing(&window, false);
            if d.tiled {
                wm.relayout();
            }
        }
        // Still a tile (it may have floated or gone fullscreen since): over another tile it takes
        // that one's place (another workspace's too: the map, another monitor's), else it goes
        // back. Let go on another monitor, it joins the workspace shown there.
        Kind::Move if d.tiled && on_tile(wm, id) => {
            let p = pointer_world(wm);
            let own = wm.ws.id_of(id);
            if let Some(t) = ws_at(wm, (p.x, p.y)).or_else(|| other_monitor(wm, own)).or(own) {
                wm.ws.drop_at(id, t, (p.x, p.y));
                if Some(t) != own {
                    wm.ws_dirty = true;
                    wm.windows_dirty.insert(id);
                }
            }
            wm.relayout();
        }
        // A floating window let go on another monitor: it floats above the workspace shown there,
        // where it was let go.
        Kind::Move => {
            let own = wm.ws.id_of(id);
            let float = wm.ws.float_at(id).is_some();
            if let (Some(t), true) = (other_monitor(wm, own), float) {
                let at = wm.space.element_location(&window).unwrap_or_default();
                wm.ws.remove(id);
                wm.ws.add(t, id);
                wm.ws.float(id, (at.x as f64, at.y as f64));
                wm.ws.set_last(id);
                wm.ws_dirty = true;
                wm.windows_dirty.insert(id);
                wm.relayout();
                wm.show_ws(t);
            }
        }
    }
    wm.places_dirty.insert(id);
    crate::proto::changed(wm);
    // The pointer finds what lies under it again.
    let screen = wm.pointer_screen;
    crate::input::pointer_to(wm, screen, wm.start.elapsed().as_millis() as u32);
    wm.schedule_redraw();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(x: i32, y: i32, w: i32, h: i32) -> Rectangle<i32, Logical> {
        Rectangle::new((x, y).into(), (w, h).into())
    }

    #[test]
    fn resize_keeps_the_opposite_corner() {
        let s = r(100, 100, 400, 300);
        // Bottom-right grows with the pointer, the top-left stays.
        assert_eq!(resized(s, (1, 1), (50.0, 20.0), MIN, (0, 0)), r(100, 100, 450, 320));
        // Top-left: dragging up-left grows it, the bottom-right corner stays at (500, 400).
        let t = resized(s, (-1, -1), (-50.0, -20.0), MIN, (0, 0));
        assert_eq!(t, r(50, 80, 450, 320));
        assert_eq!((t.loc.x + t.size.w, t.loc.y + t.size.h), (500, 400));
        // An edge alone leaves the other axis.
        assert_eq!(resized(s, (0, 1), (80.0, 30.0), MIN, (0, 0)), r(100, 100, 400, 330));
    }

    #[test]
    fn resize_respects_limits() {
        let s = r(0, 0, 400, 300);
        let t = resized(s, (-1, 1), (1000.0, -1000.0), MIN, (0, 0));
        assert_eq!(t.size, (MIN.0, MIN.1).into());
        // Shrunk from the left: the right side stays at 400.
        assert_eq!(t.loc.x + t.size.w, 400);
        let t = resized(s, (1, 1), (1000.0, 1000.0), MIN, (600, 500));
        assert_eq!(t.size, (600, 500).into());
    }

    #[test]
    fn nearest_corner() {
        let s = r(0, 0, 400, 300);
        assert_eq!(corner(s, (10.0, 10.0).into()), (-1, -1));
        assert_eq!(corner(s, (390.0, 20.0).into()), (1, -1));
        assert_eq!(corner(s, (300.0, 290.0).into()), (1, 1));
    }
}
