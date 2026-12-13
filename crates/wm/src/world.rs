//! Windows in the world: which island they lie on, where, and the camera that follows the focus.

use smithay::desktop::{Window, layer_map_for_output};
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel;
use smithay::utils::{Logical, Point, Rectangle, SERIAL_COUNTER};
use smithay::wayland::compositor::with_states;
use smithay::wayland::shell::xdg::XdgToplevelSurfaceData;

use crate::camera::{self, View};
use crate::state::Wm;

/// One toplevel window.
pub struct Win {
    pub id: u32,
    pub window: Window,
    /// Placed (its first commit came): on an island or floating.
    pub placed: bool,
    /// Dialogs and fixed-size windows float above the islands, over the window they belong to.
    pub floating: bool,
    /// Top-left of a floating window in the world.
    pub float_at: Point<i32, Logical>,
    pub app_id: String,
    pub title: String,
    pub pid: i32,
}

impl Win {
    pub fn surface(&self) -> Option<smithay::reexports::wayland_server::protocol::wl_surface::WlSurface> {
        self.window.toplevel().map(|t| t.wl_surface().clone())
    }
}

/// Island windows on outputs narrower than this get a narrower window (laptop).
const DEFAULT_SIZE: (i32, i32) = (1116, 1134);

impl Wm {
    pub fn win(&self, id: u32) -> Option<&Win> {
        self.wins.iter().find(|w| w.id == id)
    }

    pub fn win_by_window(&self, window: &Window) -> Option<&Win> {
        self.wins.iter().find(|w| &w.window == window)
    }

    /// The work area relative to the output (exclusive layer zones taken off).
    pub fn zone(&self) -> Rectangle<i32, Logical> {
        let Some(output) = &self.output else { return Rectangle::default() };
        layer_map_for_output(output).non_exclusive_zone()
    }

    /// Size of island windows: luneod's choice, else the default, never wider than the work area
    /// with the column beside it.
    pub fn dims(&self) -> (i32, i32) {
        let z = self.zone();
        let (w, h) = self.size_override.unwrap_or(DEFAULT_SIZE);
        let w = w.min(z.size.w - crate::isles::INFO - crate::isles::GAP - 48).max(200);
        let h = h.min(z.size.h - 60).max(150);
        (w, h)
    }

    /// Stretch of sea between two islands: a neighbour never shows beside a window at an edge.
    fn sea(&self) -> f64 {
        self.zone().size.w as f64 * 0.6
    }

    /// Recomputes where every window lies, tells windows their size and moves them there.
    pub fn relayout(&mut self) {
        if self.output.is_none() {
            return;
        }
        let dims = self.dims();
        let sea = self.sea();
        // An island whose name has a place from an earlier session goes there.
        for isl in &mut self.isles.islands {
            if isl.place.is_none() {
                isl.place = self.places.get(&isl.name).copied();
            }
        }
        self.isles.layout(dims, sea);
        for w in &self.wins {
            if !w.placed {
                continue;
            }
            let Some(toplevel) = w.window.toplevel() else { continue };
            let loc = if w.floating {
                w.float_at
            } else {
                let Some(r) = self.isles.rect(w.id) else { continue };
                toplevel.with_pending_state(|s| {
                    s.size = Some((dims.0, dims.1).into());
                    for st in [
                        xdg_toplevel::State::TiledLeft,
                        xdg_toplevel::State::TiledRight,
                        xdg_toplevel::State::TiledTop,
                        xdg_toplevel::State::TiledBottom,
                    ] {
                        s.states.set(st);
                    }
                });
                if toplevel.is_initial_configure_sent() {
                    toplevel.send_pending_configure();
                }
                Point::from((r.x as i32, r.y as i32))
            };
            if self.space.element_location(&w.window) != Some(loc) {
                self.space.map_element(w.window.clone(), loc, false);
                self.places_dirty.insert(w.id);
            }
        }
        // Floating windows stay above the islands.
        let floats: Vec<Window> = self.wins.iter().filter(|w| w.floating && w.placed).map(|w| w.window.clone()).collect();
        for f in floats {
            self.space.raise_element(&f, false);
        }
        if !self.camera.flying() {
            if let Some(v) = self.focus_view() {
                // Layout changes (a window opened or closed) move the camera smoothly.
                self.fly(v, camera::HOP);
            }
        }
        crate::proto::changed(self);
        self.schedule_redraw();
    }

    /// The view that shows the focused window (or the camera's island) in the middle.
    pub fn focus_view(&self) -> Option<View> {
        let zoom = self.camera.target().zoom;
        if zoom < 1.0 {
            return None;
        }
        let id = self.focused.filter(|id| self.win(*id).is_some_and(|w| !w.floating)).or_else(|| {
            self.island_now.and_then(|i| self.isles.island(i)).and_then(|i| i.front())
        })?;
        let (x, y) = self.isles.focus_point(id)?;
        Some(View { x, y, zoom: 1.0 })
    }

    /// Starts a flight (or a hop) to `to`.
    pub fn fly(&mut self, to: View, dur: f64) {
        if self.camera.fly(to, dur) {
            self.schedule_redraw();
        } else {
            self.apply_camera();
            self.camera_dirty = true;
            crate::proto::changed(self);
        }
    }

    /// Puts the output where the camera looks (zoom 1: the output's place in the space).
    pub fn apply_camera(&mut self) {
        let Some(output) = self.output.clone() else { return };
        let z = self.zone();
        let v = self.camera.view;
        let loc = Point::from((
            (v.x - z.loc.x as f64 - z.size.w as f64 / 2.0).round() as i32,
            (v.y - z.loc.y as f64 - z.size.h as f64 / 2.0).round() as i32,
        ));
        if self.space.output_geometry(&output).map(|g| g.loc) != Some(loc) {
            self.space.map_output(&output, loc);
        }
    }

    /// Advances a flight by one frame; at the landing the pointer finds what lies under it now
    /// and luneod hears how smooth the flight was.
    pub fn camera_frame(&mut self) {
        let Some(output) = self.output.clone() else { return };
        let before = self.space.output_geometry(&output).map(|g| g.loc).unwrap_or_default();
        let landed = self.camera.tick(std::time::Instant::now());
        self.apply_camera();
        if let Some(f) = landed {
            let after = self.space.output_geometry(&output).map(|g| g.loc).unwrap_or_default();
            self.pointer_follows(before, after);
            crate::proto::flight(self, f.frames, f.max_gap.as_millis() as u32, f.elapsed().as_millis() as u32);
            self.camera_dirty = true;
            crate::proto::changed(self);
        }
    }

    /// The pointer stays where it is on the screen when the world moves under it.
    fn pointer_follows(&mut self, _before: Point<i32, Logical>, after: Point<i32, Logical>) {
        let pointer = self.seat.get_pointer().expect("seat pointer");
        let screen = self.pointer_screen;
        let pos = screen + after.to_f64();
        let under = self.surface_under(pos);
        let serial = SERIAL_COUNTER.next_serial();
        let time = self.start.elapsed().as_millis() as u32;
        pointer.motion(self, under, &smithay::input::pointer::MotionEvent { location: pos, serial, time });
        pointer.frame(self);
    }

    /// Focuses a window and flies to it: a hop on the same island, a flight to another.
    pub fn focus_id(&mut self, id: u32) {
        let Some(w) = self.win(id) else { return };
        let window = w.window.clone();
        self.focus_window(Some(window), SERIAL_COUNTER.next_serial());
    }

    /// Bookkeeping when the keyboard goes to a window: focus history, the island's last window,
    /// the camera.
    pub fn window_focused(&mut self, id: Option<u32>) {
        if self.focused == id {
            return;
        }
        self.focused = id;
        self.focus_dirty = true;
        let Some(id) = id else {
            crate::proto::changed(self);
            return;
        };
        self.history.retain(|h| *h != id);
        self.history.push(id);
        let floating = self.win(id).is_some_and(|w| w.floating);
        if !floating {
            self.isles.set_last(id);
            let island = self.isles.island_of(id).map(|i| i.id);
            let dur = if island == self.island_now { camera::HOP } else { camera::FLY };
            if island.is_some() {
                self.island_now = island;
            }
            if let Some(v) = self.focus_view() {
                self.fly(v, dur);
            }
        }
        crate::proto::changed(self);
    }

    /// The window to focus after `gone` closed: the latest one on the same island, else the
    /// latest anywhere.
    pub fn next_focus(&self, island: Option<u32>) -> Option<u32> {
        let on = |id: &u32| island.is_some() && self.isles.island_of(*id).map(|i| i.id) == island;
        self.history.iter().rev().find(|id| on(id)).or_else(|| self.history.last()).copied()
    }

    /// Focus moves: l r u d on the island, next/prev/N between islands.
    pub fn go(&mut self, target: &str) {
        if let Some(d) = crate::isles::dir(target) {
            let Some(cur) = self.focused.filter(|f| self.isles.island_of(*f).is_some()) else { return };
            if let Some(t) = self.isles.toward(cur, d) {
                self.focus_id(t);
            }
            return;
        }
        if target == "cycle" || target == "cycle_prev" {
            // The next window of this island in the order they came (Alt+Tab).
            let Some(isl) = self.island_now.and_then(|i| self.isles.island(i)) else { return };
            let mut order: Vec<(u64, u32)> = isl.cells.iter().map(|c| (c.rank, c.win)).collect();
            order.sort();
            let n = order.len();
            if n < 2 {
                return;
            }
            let at = self.focused.and_then(|f| order.iter().position(|(_, w)| *w == f)).unwrap_or(0);
            let next = if target == "cycle" { (at + 1) % n } else { (at + n - 1) % n };
            self.focus_id(order[next].1);
            return;
        }
        let n = self.isles.islands.len();
        if n == 0 {
            return;
        }
        let cur = self.island_now.and_then(|i| self.isles.index_of(i));
        let idx = match target {
            "next" => cur.map_or(0, |c| (c + 1) % n),
            "prev" => cur.map_or(n - 1, |c| (c + n - 1) % n),
            t => match t.parse::<usize>() {
                Ok(k) if (1..=n).contains(&k) => k - 1,
                _ => return,
            },
        };
        let Some(front) = self.isles.islands[idx].front() else { return };
        self.focus_id(front);
    }

    /// The focused window moves one place in a direction (l r u d).
    pub fn swap(&mut self, dir: &str) {
        let Some(d) = crate::isles::dir(dir) else { return };
        let Some(cur) = self.focused.filter(|f| self.isles.island_of(*f).is_some()) else { return };
        self.isles.swap(cur, d);
        self.relayout();
        if let Some(v) = self.focus_view() {
            self.fly(v, camera::HOP);
        }
    }

    /// Puts a window on the island of that name (created if missing); the camera follows when it
    /// was the focused one.
    pub fn move_to_island(&mut self, id: u32, name: &str) {
        let Some(w) = self.win(id) else { return };
        if w.floating || !w.placed {
            return;
        }
        if self.isles.island_of(id).is_some_and(|i| i.name == name) {
            return;
        }
        let old = self.isles.island_of(id).map(|i| i.id);
        let target = self.isles.named(name);
        if let Some(gone) = self.isles.remove(id) {
            self.removed_islands.push(gone);
        }
        self.isles.add(target, id);
        if self.island_now == old && self.isles.island(old.unwrap_or(0)).is_none() || self.focused == Some(id) {
            self.island_now = Some(target);
        }
        self.windows_dirty.insert(id);
        self.islands_dirty = true;
        self.focus_dirty = true;
        self.relayout();
        if self.focused == Some(id) {
            if let Some(v) = self.focus_view() {
                self.fly(v, camera::FLY);
            }
        }
    }

    /// A new toplevel's first commit: dialogs float over their parent, everything else goes on
    /// the island of the window it came from (the focused one) or a new island.
    pub fn place_new(&mut self, id: u32) {
        let Some(w) = self.win(id) else { return };
        let Some(toplevel) = w.window.toplevel().cloned() else { return };
        let (min, max) = with_states(toplevel.wl_surface(), |s| {
            let c = s.cached_state.get::<smithay::wayland::shell::xdg::SurfaceCachedState>().current().clone();
            (c.min_size, c.max_size)
        });
        let fixed = min.w > 0 && min == max;
        let parent = toplevel.parent().and_then(|p| self.wins.iter().find(|w| w.surface().as_ref() == Some(&p)).map(|w| w.id));
        let (app_id, title) = with_states(toplevel.wl_surface(), |s| {
            s.data_map
                .get::<XdgToplevelSurfaceData>()
                .map(|d| {
                    let d = d.lock().unwrap();
                    (d.app_id.clone().unwrap_or_default(), d.title.clone().unwrap_or_default())
                })
                .unwrap_or_default()
        });
        let floating = parent.is_some() || fixed;
        let anchor = parent.or(self.focused);
        let float_at = if floating {
            // Centred over the window it belongs to (or the middle of the screen).
            let size = if fixed { min } else { toplevel.current_state().size.unwrap_or_default() };
            let size = if size.w > 0 { size } else { (640, 480).into() };
            let center = anchor
                .and_then(|a| self.win(a))
                .and_then(|a| self.space.element_geometry(&a.window))
                .map(|g| g.loc.to_f64() + g.size.to_f64().downscale(2.0))
                .unwrap_or_else(|| (self.camera.view.x, self.camera.view.y).into());
            Point::from(((center.x - size.w as f64 / 2.0) as i32, (center.y - size.h as f64 / 2.0) as i32))
        } else {
            Point::default()
        };
        let island = if floating {
            None
        } else {
            let island = anchor
                .and_then(|a| self.isles.island_of(a).map(|i| i.id))
                .or(self.island_now.filter(|i| self.isles.island(*i).is_some()))
                .unwrap_or_else(|| {
                    self.islands_dirty = true;
                    self.isles.create("")
                });
            self.isles.add(island, id);
            Some(island)
        };
        if let Some(w) = self.wins.iter_mut().find(|w| w.id == id) {
            w.placed = true;
            w.floating = floating;
            w.float_at = float_at;
            w.app_id = app_id;
            w.title = title;
        }
        if island.is_some() && self.island_now.is_none() {
            self.island_now = island;
        }
        self.windows_dirty.insert(id);
        self.relayout();
    }
}
