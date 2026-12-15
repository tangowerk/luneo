//! Moving and resizing windows with the pointer (W4): luneod's pointer bindings (Super+left
//! button moves, Super+right button resizes, `bind_button` in luneo_wm_v1) and a client's own
//! move/resize requests (client-side title bars).
//!
//! A floating window follows the pointer freely and keeps its new place above its island. An
//! island window carried this way lands on the nearest cell of the island under its middle when
//! let go (as a drag on the map does). Resizing a floating window: the corner nearest to the
//! pointer (or the edge a client asked for) follows it, the opposite one stays put. An island
//! window let go over another island window takes its place (as Omarchy).
//!
//! B-160: resizing an island window gives it a size of its own (islesize.rs); the camera stays
//! centred on it, so it grows on both sides and by twice the pointer's way, which keeps the
//! corner under the pointer. On a grid island the divider next to that corner follows the
//! pointer instead.

use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::{self, ResizeEdge};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::desktop::WindowSurfaceType;
use smithay::utils::{Logical, Point, Rectangle, SERIAL_COUNTER};
use smithay::wayland::compositor::with_states;

use crate::camera;
use crate::state::Wm;

/// Smallest size a resize gives a window (when it names none of its own).
const MIN: (i32, i32) = (160, 100);

/// Way (px) an island window must be carried to go to the next cell.
const SNAP: f64 = 80.0;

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
    /// Pointer on the screen when it started: an island window's resize moves the camera, so
    /// its way is measured on the screen, not in the world.
    start_screen: Point<f64, Logical>,
    start: Rectangle<i32, Logical>,
    /// Which sides follow the pointer: -1 left/top, 1 right/bottom, 0 neither.
    edges: (i32, i32),
    /// An island window carried (it lands on a cell when let go) or resized (B-160).
    island: bool,
    /// Resizing an island window: its size on the cell when it started.
    own: (i32, i32),
    /// Resizing a grid island's window: the dividers when it started.
    split: Option<crate::islesize::Split>,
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

/// The corner of `r` nearest to `p` (as Hyprland's Super+right drag picks it).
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
    let island = !w.floating;
    if kind == Kind::Resize && island && !on_cell(wm, id) {
        return false;
    }
    let window = w.window.clone();
    let Some(start) = wm.space.element_geometry(&window) else { return false };
    let ptr = pointer_world(wm);
    let edges = edges.unwrap_or_else(|| corner(start, ptr));
    let own = wm.isles.size_of(id);
    let split = wm.isles.island_of(id).filter(|i| i.grid).map(|i| i.split_now().1);
    let start_screen = wm.pointer_screen;
    wm.drag = Some(WinDrag { win: id, kind, start_ptr: ptr, start_screen, start, edges, island, own, split, client });
    if island && kind == Kind::Move {
        wm.held = Some(id);
    }
    if wm.focused != Some(id) {
        wm.focus_window(Some(window.clone()), SERIAL_COUNTER.next_serial());
    }
    wm.space.raise_element(&window, true);
    if kind == Kind::Resize {
        if let Some(t) = window.toplevel() {
            t.with_pending_state(|s| s.states.set(xdg_toplevel::State::Resizing));
            t.send_pending_configure();
        }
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
    let Some((window, loc)) = wm.space.element_under(pos) else { return false };
    let hit = window.surface_under(pos - loc.to_f64(), WindowSurfaceType::ALL).map(|(s, _)| s);
    if hit.as_ref() != Some(&surface) {
        return false;
    }
    let Some(id) = wm.win_by_window(window).map(|w| w.id) else { return false };
    start_from(wm, id, kind, None, false)
}

/// Whether an island window is being resized (the camera follows it at once).
pub fn island_resize(wm: &Wm) -> bool {
    wm.drag.as_ref().is_some_and(|d| d.kind == Kind::Resize && d.island)
}

/// Whether a drag the client started is going (its button release goes to the client).
pub fn client_drag(wm: &Wm) -> bool {
    wm.drag.as_ref().is_some_and(|d| d.client)
}

/// The pointer moved to world point `pos` during a drag.
pub fn motion(wm: &mut Wm, pos: Point<f64, Logical>) {
    let Some(d) = wm.drag.as_ref() else { return };
    let (id, kind, start, edges, island) = (d.win, d.kind, d.start, d.edges, d.island);
    let delta = pos - d.start_ptr;
    if kind == Kind::Resize && island {
        let (own, split) = (d.own, d.split.clone());
        let way = wm.pointer_screen - d.start_screen;
        resize_island(wm, id, own, split, edges, (way.x, way.y));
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
            if !island {
                set_float_loc(wm, id, loc);
            }
            wm.space.map_element(window, loc, true);
        }
        Kind::Resize => {
            let Some(t) = window.toplevel().cloned() else { return };
            let (min, max) = with_states(t.wl_surface(), |s| {
                let c = s.cached_state.get::<smithay::wayland::shell::xdg::SurfaceCachedState>().current().clone();
                (c.min_size, c.max_size)
            });
            let min = (min.w.max(MIN.0), min.h.max(MIN.1));
            let r = resized(start, edges, (delta.x, delta.y), min, (max.w, max.h));
            if let Some(w) = wm.wins.iter_mut().find(|w| w.id == id) {
                w.float_size = Some((r.size.w, r.size.h));
            }
            t.with_pending_state(|s| s.size = Some(r.size));
            t.send_pending_configure();
        }
    }
    wm.schedule_redraw();
}

/// The pointer moved `d` while resizing island window `id` (B-160): a size of its own on its
/// cell (twice the way: it grows on both sides), or the grid's divider.
fn resize_island(
    wm: &mut Wm,
    id: u32,
    own: (i32, i32),
    split: Option<crate::islesize::Split>,
    edges: (i32, i32),
    d: (f64, f64),
) {
    let Some(w) = wm.win(id) else { return };
    let Some(t) = w.window.toplevel().cloned() else { return };
    let (min, max) = with_states(t.wl_surface(), |s| {
        let c = s.cached_state.get::<smithay::wayland::shell::xdg::SurfaceCachedState>().current().clone();
        (c.min_size, c.max_size)
    });
    let min = (min.w.max(MIN.0), min.h.max(MIN.1));
    match split {
        Some(s) => wm.isles.resize_tile(id, &s, edges, d, (min.0 as f64, min.1 as f64)),
        None => {
            let lim = wm.drag_limit();
            let cap = |a: i32, b: i32| match (a > 0, b > 0) {
                (true, true) => a.min(b),
                (true, false) => a,
                _ => b,
            };
            let max = (cap(max.w, lim.0), cap(max.h, lim.1));
            let r = resized(Rectangle::new((0, 0).into(), own.into()), edges, (2.0 * d.0, 2.0 * d.1), min, max);
            let size = (r.size.w, r.size.h);
            let base = wm.isles.island_of(id).map_or(wm.isles.dims, |i| wm.isles.dims_of(i.id));
            if size == base {
                wm.isles.sizes.remove(&id);
            } else {
                wm.isles.sizes.insert(id, size);
            }
        }
    }
    wm.relayout();
}

/// A floating window's top-left: above its island, or (a dialog) in the world.
fn set_float_loc(wm: &mut Wm, id: u32, loc: Point<i32, Logical>) {
    if wm.isles.island_of(id).and_then(|i| i.float(id)).is_some() {
        wm.isles.move_float(id, (loc.x as f64, loc.y as f64));
    } else if let Some(w) = wm.wins.iter_mut().find(|w| w.id == id) {
        w.float_at = loc;
    }
}

/// A commit during a resize: the sides that don't follow the pointer stay where they were,
/// whatever size the client took (terminals round to their cells).
pub fn commit(wm: &mut Wm, surface: &WlSurface) {
    let Some(d) = wm.drag.as_ref().filter(|d| d.kind == Kind::Resize && !d.island) else { return };
    let (id, start, edges) = (d.win, d.start, d.edges);
    let Some(w) = wm.win(id) else { return };
    if w.window.toplevel().map(|t| t.wl_surface()) != Some(surface) {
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

/// A carried island window's way along one axis, made at least one cell `pitch` long once it is
/// longer than `SNAP` (as Omarchy, where a short drag reaches the neighbouring tile).
fn snap(way: f64, pitch: f64) -> f64 {
    if way.abs() >= SNAP && way.abs() < pitch { pitch.copysign(way) } else { way }
}

/// The rectangle of the topmost island window on a cell (not `me`) under world point `p`.
fn tile_under(wm: &Wm, me: u32, p: Point<f64, Logical>) -> Option<Rectangle<i32, Logical>> {
    let mut hits = wm.space.elements().rev().filter_map(|e| {
        let w = wm.win_by_window(e).filter(|w| w.id != me && on_cell(wm, w.id))?;
        let g = wm.space.element_geometry(&w.window)?;
        g.to_f64().contains(p).then_some(g)
    });
    hits.next()
}

fn on_cell(wm: &Wm, id: u32) -> bool {
    wm.win(id).is_some_and(|w| !w.floating && !w.fullscreen)
        && wm.isles.island_of(id).is_some_and(|i| i.float(id).is_none())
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
        if let Some(t) = wm.win(d.win).and_then(|w| w.window.toplevel().cloned()) {
            t.with_pending_state(|s| s.states.unset(xdg_toplevel::State::Resizing));
            t.send_pending_configure();
        }
    }
    wm.places_dirty.insert(d.win);
    if wm.map.is_none() {
        let screen = wm.pointer_screen;
        crate::input::pointer_to(wm, screen, wm.start.elapsed().as_millis() as u32);
    }
    wm.schedule_redraw();
}

/// The button was let go: the window stays (floating), lands on a cell (island window), or
/// keeps its new size.
pub fn end(wm: &mut Wm) {
    let Some(d) = wm.drag.take() else { return };
    wm.held = None;
    let id = d.win;
    let Some(w) = wm.win(id) else { return };
    let window = w.window.clone();
    match d.kind {
        Kind::Resize => {
            if let Some(t) = window.toplevel() {
                t.with_pending_state(|s| s.states.unset(xdg_toplevel::State::Resizing));
                t.send_pending_configure();
            }
            if d.island {
                // Neighbours and the island settle; the camera on the window as always.
                wm.relayout();
            }
        }
        // Still on a cell (it may have floated or gone fullscreen since).
        Kind::Move if d.island && on_cell(wm, id) => {
            // As Omarchy: let go over another island window, it takes that one's place; else its
            // middle picks the cell, and a short drag already reaches the next cell that way.
            let mid = match tile_under(wm, id, pointer_world(wm)) {
                Some(g) => (g.loc.x as f64 + g.size.w as f64 / 2.0, g.loc.y as f64 + g.size.h as f64 / 2.0),
                None => {
                    let geo = wm.space.element_geometry(&window).unwrap_or(d.start);
                    let (w, h) = wm.isles.island_of(id).map_or(wm.isles.dims, |i| wm.isles.dims_of(i.id));
                    let pitch = ((w + crate::isles::GAP + crate::isles::INFO) as f64 + crate::isles::SPACE_X, h as f64 + crate::isles::SPACE_Y);
                    let way = ((geo.loc.x - d.start.loc.x) as f64, (geo.loc.y - d.start.loc.y) as f64);
                    let (sx, sy) = (snap(way.0, pitch.0), snap(way.1, pitch.1));
                    (d.start.loc.x as f64 + d.start.size.w as f64 / 2.0 + sx, d.start.loc.y as f64 + d.start.size.h as f64 / 2.0 + sy)
                }
            };
            let own = wm.isles.island_of(id).map(|i| i.id);
            let target = crate::map::island_at(wm, Point::from(mid)).or(own);
            if let Some(t) = target {
                let before: Vec<u32> = wm.isles.islands.iter().map(|i| i.id).collect();
                wm.isles.drop_at(id, t, mid);
                for gone in before.into_iter().filter(|i| wm.isles.island(*i).is_none()) {
                    wm.removed_islands.push(gone);
                }
                if Some(t) != own {
                    wm.islands_dirty = true;
                    wm.windows_dirty.insert(id);
                }
                if wm.focused == Some(id) {
                    wm.island_now = Some(t);
                    wm.isles.set_last(id);
                    wm.focus_dirty = true;
                }
            }
            wm.relayout();
            if let Some(v) = wm.focus_view() {
                wm.fly(v, camera::HOP);
            }
        }
        Kind::Move => {}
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
    fn a_short_carry_reaches_the_next_cell() {
        assert_eq!(snap(40.0, 1500.0), 40.0, "a twitch stays");
        assert_eq!(snap(120.0, 1500.0), 1500.0);
        assert_eq!(snap(-120.0, 1000.0), -1000.0);
        assert_eq!(snap(2000.0, 1500.0), 2000.0, "a long way stays as it is");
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
