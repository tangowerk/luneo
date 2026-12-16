//! Windows in the world: which island they lie on, where, and the camera that follows the focus.

use smithay::desktop::{Window, layer_map_for_output};
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel;
use smithay::utils::{Logical, Point, Rectangle, SERIAL_COUNTER};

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
    /// Top-left of a dialog floating over its parent in the world (windows floated by the user
    /// float above their island instead: `Isles::float_at`).
    pub float_at: Point<i32, Logical>,
    /// Size luneo-wm gives a floating window (None: the client's own, dialogs).
    pub float_size: Option<(i32, i32)>,
    /// Covers the output where the camera shows it (W4).
    pub fullscreen: bool,
    /// Asked for fullscreen before its first commit.
    pub want_fullscreen: bool,
    /// Fills its grid island's tiling area, above the island's tiles (A-07; only on a grid
    /// island, never floating: relayout clears it elsewhere).
    pub maximized: bool,
    /// Asked for the focus without a valid xdg-activation token (A-07); cleared when focused.
    pub urgent: bool,
    /// Minimized (A-10): out of the layout and the space (not drawn, takes no input); its
    /// island keeps what it left (`Isles::hide`).
    pub minimized: bool,
    /// When it was minimized last (`Wm::minimize_seq`): set_minimized with window 0 restores the
    /// newest.
    pub minimized_at: u64,
    /// Where the camera looks at a fullscreen floating window (an island window uses its cell's).
    pub fs_at: Option<(f64, f64)>,
    /// Where and how big it was before it went fullscreen (world).
    pub before_fs: Option<Rectangle<i32, Logical>>,
    /// Size at the last commit (a change is sent as its place).
    pub size: (i32, i32),
    pub app_id: String,
    pub title: String,
    /// The app's pid as luneod hears it: an X window's from the X server (XRes), 0 unknown.
    pub pid: i32,
    /// The Wayland client's pid (Xwayland's for an X window).
    pub client_pid: i32,
    /// What window rules gave it at placement (W8, rules.rs).
    pub ruled: crate::rules::Effects,
    /// When it was placed (rules look at title changes for a moment after).
    pub placed_at: Option<std::time::Instant>,
    /// Darkened behind a modal dialog of its own (W8, look.rs).
    pub dimmed: bool,
    /// A modal dialog (xdg-dialog-v1).
    pub modal: bool,
    /// Its content type says "game" (wp-content-type, W10b).
    pub game: bool,
}

impl Win {
    pub fn surface(&self) -> Option<smithay::reexports::wayland_server::protocol::wl_surface::WlSurface> {
        use smithay::wayland::seat::WaylandFocus;
        self.window.wl_surface().map(|s| s.into_owned())
    }
}

/// Island windows on outputs narrower than this get a narrower window (laptop).
const DEFAULT_SIZE: (i32, i32) = (1116, 1134);

/// The largest island window in work area `z`: with the column beside it.
fn limit_in(z: Rectangle<i32, Logical>) -> (i32, i32) {
    (z.size.w - crate::isles::INFO - crate::isles::GAP - 48, z.size.h - 60)
}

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

    /// Size of island windows in work area `z`: luneod's choice, else the default, never wider
    /// than the work area with the column beside it.
    fn dims_in(&self, z: Rectangle<i32, Logical>) -> (i32, i32) {
        let (lw, lh) = limit_in(z);
        let (w, h) = self.size_override.unwrap_or(DEFAULT_SIZE);
        (w.min(lw).max(200), h.min(lh).max(150))
    }

    /// An island got its name: one with a home from an earlier session goes there, and the
    /// focus with it.
    pub fn island_named(&mut self, id: u32) {
        let before = self.isles.island(id).map(|i| i.home.clone());
        self.relayout();
        let after = self.isles.island(id).map(|i| i.home.clone());
        if before == after {
            return;
        }
        let Some(f) = self.focused.filter(|f| self.isles.island_of(*f).is_some_and(|i| i.id == id)) else { return };
        crate::screens::follow_focus(self, f);
        self.island_now = Some(id);
        if let Some(v) = self.focus_view() {
            self.fly(v, camera::FLY);
        }
    }

    /// Every monitor's strip, in desk order (top to bottom, then left to right), and the one
    /// islands of a gone monitor lie on as guests: the largest monitor's (SPEC 2026-12-15).
    pub fn strips(&self) -> (Vec<crate::isles::Strip>, usize) {
        let (rects, _) = crate::screens::layout(self);
        let mut v: Vec<((i32, i32), i64, crate::isles::Strip)> = self
            .screens
            .iter()
            .zip(rects)
            .map(|(s, r)| {
                let mut z = layer_map_for_output(&s.output).non_exclusive_zone();
                if z.size.w <= 0 || z.size.h <= 0 {
                    let (w, h) = crate::screens::size_of(&s.output);
                    z = Rectangle::new((0, 0).into(), (w.max(1), h.max(1)).into());
                }
                let strip = crate::isles::Strip {
                    key: crate::screens::key_of(&s.output),
                    dims: self.dims_in(z),
                    view: (z.size.w, z.size.h),
                    // A neighbour never shows beside a window at an edge.
                    sea: (z.size.w as f64 * 0.6).round(),
                    y: 0.0,
                };
                ((r.loc.y, r.loc.x), z.size.w as i64 * z.size.h as i64, strip)
            })
            .collect();
        v.sort_by_key(|(at, _, _)| *at);
        let fallback = v.iter().enumerate().max_by_key(|(i, (_, area, _))| (*area, -(*i as i64))).map_or(0, |(i, _)| i);
        (v.into_iter().map(|(_, _, s)| s).collect(), fallback)
    }

    /// Homes of named islands (SPEC 2026-12-15): an island that gets a name known from an earlier
    /// session goes to that monitor; every named island's home is kept in `wm-homes.tsv`. Without
    /// that file yet (the first session), named islands of the first two minutes go to the
    /// largest monitor (KC: all of today's islands onto DP-2).
    fn sync_homes(&mut self, largest: &str) {
        let migrating = self.homes_migrating && self.start.elapsed() < std::time::Duration::from_secs(120);
        let mut dirty = false;
        let ids: Vec<u32> = self.isles.islands.iter().map(|i| i.id).collect();
        for id in ids {
            let Some(isl) = self.isles.island(id) else { continue };
            if isl.home.is_empty() {
                self.isles.set_home(id, largest);
            }
            let Some(isl) = self.isles.island(id) else { continue };
            if isl.name.starts_with('#') {
                continue;
            }
            let name = isl.name.clone();
            if self.homes_seen.insert(id) {
                match self.homes.get(&name).cloned() {
                    Some(key) => {
                        self.isles.set_home(id, &key);
                    }
                    None if migrating => {
                        self.isles.set_home(id, largest);
                    }
                    None => {}
                }
            }
            let Some(home) = self.isles.island(id).map(|i| i.home.clone()) else { continue };
            if self.homes.get(&name) != Some(&home) {
                self.homes.insert(name, home);
                dirty = true;
            }
        }
        self.homes_seen.retain(|id| self.isles.island(*id).is_some());
        if dirty || (self.homes_migrating && !self.homes.is_empty()) {
            self.homes_migrating = self.homes_migrating && migrating;
            crate::places::save_homes(&self.homes);
        }
    }

    /// The largest island window on the smallest output: the work area with the column beside it.
    fn size_limit(&self) -> (i32, i32) {
        limit_in(self.sizing_zone())
    }

    /// The largest own size a window keeps (B-160): the largest output's, so a window made big on
    /// a wide monitor stays big there (a smaller output shows part of it).
    fn own_limit(&self) -> (i32, i32) {
        self.screens
            .iter()
            .map(|s| layer_map_for_output(&s.output).non_exclusive_zone())
            .filter(|z| z.size.w > 0 && z.size.h > 0)
            .max_by_key(|z| z.size.w as i64 * z.size.h as i64)
            .map_or_else(|| self.size_limit(), limit_in)
    }

    /// The largest size a resize with the pointer gives an island window: the work area of the
    /// output it happens on, as Omarchy's Super+right drag (B-160).
    pub fn drag_limit(&self) -> (i32, i32) {
        let z = self.zone();
        if z.size.w > 0 && z.size.h > 0 { limit_in(z) } else { self.size_limit() }
    }

    /// Fullscreen windows on cells and the size of the monitor that shows their island.
    fn full_sizes(&self) -> std::collections::HashMap<u32, (i32, i32)> {
        let active = self.output.as_ref().map(crate::screens::size_of);
        self.wins
            .iter()
            .filter(|w| w.fullscreen && !w.floating && w.placed && !w.minimized)
            .filter_map(|w| {
                let isl = self.isles.island_of(w.id).filter(|i| !i.grid)?.id;
                let screen = crate::screens::screen_of_island(self, isl).and_then(|i| self.screens.get(i));
                Some((w.id, screen.map(|s| crate::screens::size_of(&s.output)).or(active)?))
            })
            .collect()
    }

    /// A window's own size or its grid's dividers back to the island's (B-160, palette).
    pub fn reset_window_size(&mut self, id: u32) {
        if self.win(id).is_some_and(|w| !w.floating) && self.isles.reset_size(id) {
            self.relayout();
        }
    }

    /// The work area island windows are sized for: the smallest output's (W5: one size on every
    /// output, so a window fits wherever a camera shows it).
    fn sizing_zone(&self) -> Rectangle<i32, Logical> {
        self.screens
            .iter()
            .map(|s| layer_map_for_output(&s.output).non_exclusive_zone())
            .filter(|z| z.size.w > 0 && z.size.h > 0)
            .min_by_key(|z| z.size.w as i64 * z.size.h as i64)
            .unwrap_or_else(|| self.zone())
    }

    /// Recomputes where every window lies, tells windows their size and moves them there.
    pub fn relayout(&mut self) {
        if self.output.is_none() {
            return;
        }
        let (strips, fallback) = self.strips();
        if self.active_key.is_empty() || !strips.iter().any(|s| s.key == self.active_key) {
            self.active_key = self.output.as_ref().map(crate::screens::key_of).unwrap_or_default();
        }
        self.isles.fallback = fallback;
        self.isles.home_now = self.active_key.clone();
        let largest = strips.get(fallback).map(|s| s.key.clone()).unwrap_or_default();
        self.sync_homes(&largest);
        // An island whose name has a place from an earlier session goes there.
        for isl in &mut self.isles.islands {
            if isl.place.is_none() {
                isl.place = self.places.get(&isl.name).copied();
            }
        }
        let look = &self.conf.cur.look;
        self.isles.gaps = crate::isles::Gaps { inner: look.gap as f64, outer: look.gap_out as f64 };
        self.isles.limit = self.own_limit();
        self.isles.full = self.full_sizes();
        self.isles.layout_strips(strips);
        // Maximized means a grid tile: a window that floats or left the grid loses it.
        for i in 0..self.wins.len() {
            let w = &self.wins[i];
            if w.maximized && w.placed && !w.minimized && !self.may_maximize(w) {
                let id = w.id;
                self.wins[i].maximized = false;
                self.windows_dirty.insert(id);
            }
        }
        for w in &self.wins {
            if !w.placed || w.minimized || self.held == Some(w.id) {
                continue;
            }
            let (loc, size, tiled) = if w.fullscreen {
                let Some(r) = self.fullscreen_rect(w.id) else { continue };
                (r.loc, Some((r.size.w, r.size.h)), false)
            } else if w.floating {
                (self.float_loc(w), w.float_size, false)
            } else {
                let maxed = if w.maximized { self.isles.max_rect(w.id) } else { None };
                let Some(r) = maxed.or_else(|| self.isles.rect(w.id)) else { continue };
                (Point::from((r.x as i32, r.y as i32)), Some((r.w as i32, r.h as i32)), maxed.is_none())
            };
            let fullscreen = w.fullscreen;
            let maximized = w.maximized && !w.fullscreen;
            if let Some(x) = w.window.x11_surface() {
                let size = size.map_or(x.geometry().size, Into::into);
                crate::xwm::configure(self, x, Rectangle::new(loc, size), fullscreen, maximized);
                if self.space.element_location(&w.window) != Some(loc) {
                    self.space.map_element(w.window.clone(), loc, false);
                    self.places_dirty.insert(w.id);
                }
                continue;
            }
            let Some(toplevel) = w.window.toplevel() else { continue };
            toplevel.with_pending_state(|s| {
                if let Some((w, h)) = size {
                    s.size = Some((w, h).into());
                }
                for st in [
                    xdg_toplevel::State::TiledLeft,
                    xdg_toplevel::State::TiledRight,
                    xdg_toplevel::State::TiledTop,
                    xdg_toplevel::State::TiledBottom,
                ] {
                    if tiled {
                        s.states.set(st);
                    } else {
                        s.states.unset(st);
                    }
                }
                if fullscreen {
                    s.states.set(xdg_toplevel::State::Fullscreen);
                } else {
                    s.states.unset(xdg_toplevel::State::Fullscreen);
                }
                if maximized {
                    s.states.set(xdg_toplevel::State::Maximized);
                } else {
                    s.states.unset(xdg_toplevel::State::Maximized);
                }
            });
            if toplevel.is_initial_configure_sent() {
                toplevel.send_pending_configure();
            }
            if self.space.element_location(&w.window) != Some(loc) {
                self.space.map_element(w.window.clone(), loc, false);
                self.places_dirty.insert(w.id);
            }
        }
        // Floating windows stay above the islands (a focused fullscreen window above them).
        self.restack();
        // The active camera's island left its strip (another monitor's now, or closed).
        // (Not while the map is open: an island dragged onto another strip leaves it open.)
        if let Some(v) = crate::screens::refit_parked(self).filter(|_| self.map.is_none()) {
            self.fly(v, camera::FLY);
            // The focused window went with its island: its monitor takes the focus.
            if let Some(f) = self.focused.filter(|f| self.isles.island_of(*f).is_some()) {
                crate::screens::follow_focus(self, f);
            }
        }
        // Resizing an island window: the camera stays on it at once (the corner follows the
        // pointer), no hop per pointer motion.
        if crate::grab::island_resize(self) {
            if let Some(v) = self.focus_view() {
                self.camera.set(v);
                self.apply_camera();
                self.camera_dirty = true;
            }
        } else if !self.camera.flying() && !self.quiet_focus {
            // An agent's quiet focus (a window restored for it) leaves the camera to window_focused.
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
        // A floating window has the focus: the camera stays where it is.
        if let Some(w) = self.focused.and_then(|id| self.win(id)) {
            if w.floating && !w.fullscreen {
                return None;
            }
        }
        // Only what lies on this camera's strip: the focused window may sit on another monitor
        // while the pointer (and with it `camera`) is here (else this monitor mirrors that one).
        let strip = crate::screens::active_screen_strip(self);
        let here = |id: u32| self.isles.island_of(id).is_none_or(|i| strip.is_none() || self.isles.strip_of(i.id) == strip);
        let id = self
            .focused
            .filter(|id| self.win(*id).is_some_and(|w| !w.floating || w.fullscreen) && here(*id))
            .or_else(|| self.island_now.and_then(|i| self.isles.island(i)).and_then(|i| i.front()))?;
        let (x, y) = self.view_point(id)?;
        Some(View { x, y, zoom: 1.0 })
    }

    /// The view on a floating window that lies out of sight (its middle off the output).
    fn float_view(&self, id: u32) -> Option<View> {
        if (self.camera.target().zoom - 1.0).abs() > 1e-6 {
            return None;
        }
        let w = self.win(id).filter(|w| w.floating && !w.fullscreen)?;
        let g = self.space.element_geometry(&w.window)?;
        let (cx, cy) = (g.loc.x as f64 + g.size.w as f64 / 2.0, g.loc.y as f64 + g.size.h as f64 / 2.0);
        let t = self.camera.target();
        let z = self.zone();
        let seen = (cx - t.x).abs() < z.size.w as f64 / 2.0 && (cy - t.y).abs() < z.size.h as f64 / 2.0;
        (!seen).then_some(View { x: cx, y: cy, zoom: 1.0 })
    }

    /// The world point the camera centres on for this window.
    pub fn view_point(&self, id: u32) -> Option<(f64, f64)> {
        let w = self.win(id)?;
        match (w.fullscreen, w.fs_at) {
            (true, Some(p)) => Some(p),
            _ if w.floating && !w.fullscreen => None,
            _ => self.isles.focus_point(id),
        }
    }

    /// Where a fullscreen window lies: exactly the output's rectangle when the camera looks at its
    /// view point (the same arithmetic as `apply_camera`). The output is the one that shows the
    /// window's island, not the active one: a fullscreen window on another monitor keeps that
    /// monitor's size.
    pub fn fullscreen_rect(&self, id: u32) -> Option<Rectangle<i32, Logical>> {
        let (x, y) = self.view_point(id)?;
        let shows = self.isles.island_of(id).and_then(|i| crate::screens::screen_of_island(self, i.id));
        let output = shows.and_then(|i| self.screens.get(i)).map(|s| &s.output).or(self.output.as_ref())?;
        let size = self.space.output_geometry(output)?.size;
        let z = layer_map_for_output(output).non_exclusive_zone();
        let loc = Point::from((
            (x - z.loc.x as f64 - z.size.w as f64 / 2.0).round() as i32,
            (y - z.loc.y as f64 - z.size.h as f64 / 2.0).round() as i32,
        ));
        Some(Rectangle::new(loc, size))
    }

    /// Top-left of a floating window: above its island, or (dialogs) where it was put.
    pub fn float_loc(&self, w: &Win) -> Point<i32, Logical> {
        self.isles.float_at(w.id).map_or(w.float_at, |(x, y)| Point::from((x.round() as i32, y.round() as i32)))
    }

    /// The fullscreen window the output shows right now (camera at rest on it, the focused window,
    /// no map): drawn alone over everything but overlay layers. A single opaque surface here is
    /// what direct scanout (W5) can put on the primary plane.
    pub fn fullscreen_shown(&self) -> Option<&Win> {
        if self.map.is_some() || self.camera.flying() || (self.camera.view.zoom - 1.0).abs() > 1e-6 {
            return None;
        }
        let w = self.focused.and_then(|id| self.win(id)).filter(|w| w.fullscreen && w.placed)?;
        let out = self.space.output_geometry(self.output.as_ref()?)?;
        let at = self.space.element_location(&w.window)?;
        // The window's geometry origin is where luneo-wm put it.
        (at == out.loc).then_some(w)
    }

    /// Stacking: floating windows above island windows, a focused fullscreen window above all,
    /// an unfocused fullscreen window below the others (it would cover its neighbours).
    pub fn restack(&mut self) {
        let focused = self.focused;
        let low: Vec<Window> =
            self.wins.iter().filter(|w| w.fullscreen && Some(w.id) != focused).map(|w| w.window.clone()).collect();
        if !low.is_empty() {
            let others: Vec<Window> = self.space.elements().filter(|e| !low.contains(e)).cloned().collect();
            for e in others {
                self.space.raise_element(&e, false);
            }
        }
        // A maximized window lies above its island's tiles (relayout's map_element may have
        // raised a tile), then a focused other tile of the same island above it.
        let maxed: Vec<Window> = self
            .wins
            .iter()
            .filter(|w| w.maximized && w.placed && !w.minimized && !w.fullscreen && !w.floating)
            .map(|w| w.window.clone())
            .collect();
        for m in maxed {
            self.space.raise_element(&m, false);
        }
        let tile = focused.and_then(|id| self.win(id)).filter(|w| !w.floating && !w.fullscreen && !w.maximized);
        let island_maxed = tile.is_some_and(|t| {
            let isl = self.isles.island_of(t.id).map(|i| i.id);
            self.wins.iter().any(|w| w.maximized && self.isles.island_of(w.id).map(|i| i.id) == isl)
        });
        if let Some(t) = tile.filter(|_| island_maxed) {
            let t = t.window.clone();
            self.space.raise_element(&t, false);
        }
        let active_fs = focused.and_then(|id| self.win(id)).filter(|w| w.fullscreen).map(|w| w.window.clone());
        let floats: Vec<Window> = self
            .wins
            .iter()
            .filter(|w| w.floating && w.placed && !w.minimized && !w.fullscreen && Some(w.id) != focused)
            .map(|w| w.window.clone())
            .collect();
        for f in floats {
            self.space.raise_element(&f, false);
        }
        let focused_float =
            focused.and_then(|id| self.win(id)).filter(|w| w.floating && !w.fullscreen).map(|w| w.window.clone());
        if let Some(f) = focused_float {
            self.space.raise_element(&f, false);
        }
        if let Some(f) = active_fs {
            self.space.raise_element(&f, false);
        }
        // X menus and tooltips above all.
        crate::xwm::raise_ors(self);
    }

    /// Floats a window above its island (1), puts it back on its cell (0) or toggles (2).
    pub fn set_floating(&mut self, id: u32, state: u32) {
        let Some(w) = self.win(id).filter(|w| w.placed && !w.minimized) else { return };
        let on = match state {
            0 => false,
            1 => true,
            _ => !w.floating,
        };
        if w.floating == on {
            return;
        }
        // A fullscreen window floats where and at the size it had before (the client hasn't
        // shrunk yet).
        let fullscreen = w.fullscreen;
        let before_fs = w.before_fs.filter(|_| fullscreen);
        crate::grab::cancel(self, Some(id));
        if fullscreen {
            self.set_fullscreen(id, 0);
        }
        let Some(w) = self.win(id) else { return };
        let geo = before_fs.or_else(|| self.space.element_geometry(&w.window));
        if on {
            // It stays where it is, at its size.
            let Some(g) = geo else { return };
            self.isles.float(id, (g.loc.x as f64, g.loc.y as f64));
            if let Some(w) = self.wins.iter_mut().find(|w| w.id == id) {
                w.floating = true;
                w.float_size = Some((g.size.w, g.size.h));
            }
        } else {
            if self.isles.island_of(id).and_then(|i| i.float(id)).is_some() {
                self.isles.unfloat(id);
            } else {
                // A dialog: onto the island of the window it belongs to (or the camera's).
                let island = self
                    .island_now
                    .filter(|i| self.isles.island(*i).is_some())
                    .unwrap_or_else(|| {
                        self.islands_dirty = true;
                        self.isles.create("")
                    });
                self.isles.add(island, id);
            }
            if let Some(w) = self.wins.iter_mut().find(|w| w.id == id) {
                w.floating = false;
                w.float_size = None;
            }
            if self.focused == Some(id) {
                self.isles.set_last(id);
                self.island_now = self.isles.island_of(id).map(|i| i.id).or(self.island_now);
                self.focus_dirty = true;
            }
        }
        self.windows_dirty.insert(id);
        self.relayout();
    }

    /// An island's layout: "islands", "grid" or "toggle". The camera stays on the island (on the
    /// focused window's view point).
    pub fn set_layout(&mut self, island: u32, layout: &str) {
        let Some(isl) = self.isles.island(island) else { return };
        let grid = match layout {
            "grid" => true,
            "islands" => false,
            "toggle" => !isl.grid,
            _ => return,
        };
        if !self.isles.set_grid(island, grid) {
            return;
        }
        self.islands_dirty = true;
        self.relayout();
        if let Some(v) = self.focus_view() {
            self.fly(v, camera::HOP);
        }
    }

    /// Whether a window may be maximized: a tile of a grid island (not floating).
    fn may_maximize(&self, w: &Win) -> bool {
        !w.floating && self.isles.island_of(w.id).is_some_and(|i| i.grid && i.cell(w.id).is_some())
    }

    /// Maximized on (1), off (0) or toggled (2): on a grid island the window fills the island's
    /// tiling area above the other tiles (maximized); elsewhere nothing changes.
    /// Returns whether the state changed (a configure with it is on its way then).
    pub fn set_maximized(&mut self, id: u32, state: u32) -> bool {
        let Some(w) = self.win(id).filter(|w| w.placed && !w.minimized) else { return false };
        let on = match state {
            0 => false,
            1 => true,
            _ => !w.maximized,
        };
        if w.maximized == on || (on && !self.may_maximize(w)) {
            return false;
        }
        if let Some(w) = self.wins.iter_mut().find(|w| w.id == id) {
            w.maximized = on;
        }
        self.windows_dirty.insert(id);
        self.relayout();
        true
    }

    /// Minimized on (1), off (0) or toggled (2) (A-10). Minimized, a window leaves the layout and
    /// the space (not drawn, no input, no frame callbacks); its island keeps its cell or floating
    /// place for it, and the focus moves on as if it had closed. Restored, it lies where it was,
    /// without the focus (focus_window restores and focuses).
    pub fn set_minimized(&mut self, id: u32, state: u32) {
        let Some(w) = self.win(id).filter(|w| w.placed) else { return };
        let on = match state {
            0 => false,
            1 => true,
            _ => !w.minimized,
        };
        if w.minimized == on {
            return;
        }
        crate::grab::cancel(self, Some(id));
        let Some(w) = self.win(id) else { return };
        let window = w.window.clone();
        self.minimize_seq += 1;
        let seq = self.minimize_seq;
        if let Some(w) = self.wins.iter_mut().find(|w| w.id == id) {
            w.minimized = on;
            if on {
                w.minimized_at = seq;
            }
        }
        self.windows_dirty.insert(id);
        if on {
            self.hide_popups(&window);
            // No longer the active window (its configure says so before it leaves the screen).
            if window.set_activated(false) {
                crate::xwm::send_pending(&window);
            }
            // Frames it committed and that won't be shown now: discarded, not left hanging.
            crate::present::discard(self, &window);
            let island = self.isles.island_of(id).map(|i| i.id);
            self.isles.hide(id);
            self.space.unmap_elem(&window);
            let was_focused = self.focused == Some(id);
            if was_focused {
                self.focused = None;
                self.focus_dirty = true;
            }
            self.relayout();
            if was_focused {
                let next = self.next_focus(island).and_then(|id| self.win(id)).map(|w| w.window.clone());
                if self.keyboard_on_layer() {
                    // The palette or panel has the keyboard: it keeps it; only the window the
                    // keyboard comes back to changes.
                    self.focus_window_keep_keyboard(next);
                } else {
                    self.focus_window(next, SERIAL_COUNTER.next_serial());
                }
            }
        } else {
            self.isles.unhide(id);
            // relayout maps it again where it belongs.
            self.relayout();
        }
        // The pointer finds what lies under it now (not the hidden window, or the one back).
        if self.map.is_none() && self.drag.is_none() {
            let screen = self.pointer_screen;
            crate::input::pointer_to(self, screen, self.start.elapsed().as_millis() as u32);
        }
        crate::proto::changed(self);
        self.schedule_redraw();
    }

    /// The window minimized last (set_minimized's window 0 when restoring).
    pub fn last_minimized(&self) -> Option<u32> {
        self.wins.iter().filter(|w| w.minimized).max_by_key(|w| w.minimized_at).map(|w| w.id)
    }

    /// A window going away from the screen closes its menus; a menu's grab of keyboard and
    /// pointer ends with them (else the keys go to a menu nobody sees).
    fn hide_popups(&mut self, window: &Window) {
        let Some(surface) = window.toplevel().map(|t| t.wl_surface().clone()) else { return };
        let popups: Vec<_> = smithay::desktop::PopupManager::popups_for_surface(&surface).map(|(p, _)| p).collect();
        if popups.is_empty() {
            return;
        }
        for p in popups {
            if let smithay::desktop::PopupKind::Xdg(x) = p {
                x.send_popup_done();
            }
        }
        if let Some(k) = self.seat.get_keyboard() {
            k.unset_grab(self);
        }
        if let Some(p) = self.seat.get_pointer() {
            p.unset_grab(self, SERIAL_COUNTER.next_serial(), self.start.elapsed().as_millis() as u32);
        }
    }

    /// Moves and sizes a floating window (A-10, luneo_wm_v1 set_window_geometry): top-left at a
    /// world point, `size` None keeps its size. Tiled and fullscreen windows refuse (logged).
    pub fn set_window_geometry(&mut self, id: u32, at: (i32, i32), size: Option<(i32, i32)>) {
        let Some(w) = self.win(id).filter(|w| w.placed) else { return };
        if !w.floating || w.fullscreen {
            eprintln!("luneo-wm: set_window_geometry: window {id} isn't floating (or is fullscreen): ignored");
            return;
        }
        crate::grab::cancel(self, Some(id));
        if self.isles.island_of(id).is_some() {
            self.isles.move_float(id, (at.0 as f64, at.1 as f64));
        }
        if let Some(w) = self.wins.iter_mut().find(|w| w.id == id) {
            // A dialog without an island keeps its place on the Win.
            w.float_at = Point::from(at);
            if let Some((sw, sh)) = size {
                w.float_size = Some((sw.max(1), sh.max(1)));
            }
        }
        self.places_dirty.insert(id);
        self.relayout();
    }

    /// Fullscreen on (1), off (0) or toggled (2): the window covers the output where the camera
    /// shows it; the camera doesn't move for it.
    pub fn set_fullscreen(&mut self, id: u32, state: u32) {
        let Some(w) = self.win(id) else { return };
        if !w.placed {
            // Before its first commit: applied when it is placed.
            let on = match state {
                0 => false,
                1 => true,
                _ => !w.want_fullscreen,
            };
            if let Some(w) = self.wins.iter_mut().find(|w| w.id == id) {
                w.want_fullscreen = on;
            }
            return;
        }
        let on = match state {
            0 => false,
            1 => true,
            _ => !w.fullscreen,
        };
        if w.fullscreen == on {
            return;
        }
        crate::grab::cancel(self, Some(id));
        let Some(w) = self.win(id) else { return };
        let before_fs = if on { self.space.element_geometry(&w.window) } else { None };
        // A floating window goes fullscreen where the camera looks now (at its middle on the map).
        let fs_at = if on && w.floating {
            let t = self.camera.target();
            if (t.zoom - 1.0).abs() < 1e-6 {
                Some((t.x, t.y))
            } else {
                self.space.element_geometry(&w.window).map(|g| {
                    (g.loc.x as f64 + g.size.w as f64 / 2.0, g.loc.y as f64 + g.size.h as f64 / 2.0)
                })
            }
        } else {
            None
        };
        if let Some(w) = self.wins.iter_mut().find(|w| w.id == id) {
            w.fullscreen = on;
            w.want_fullscreen = false;
            w.fs_at = fs_at;
            w.before_fs = before_fs;
        }
        self.windows_dirty.insert(id);
        self.relayout();
        self.schedule_redraw();
    }

    /// Starts a flight (or a hop) to `to`.
    pub fn fly(&mut self, to: View, dur: f64) {
        // Game mode (set_calm): the camera jumps.
        let calm = self.output.as_ref().is_some_and(|o| self.calm.contains(&o.name()));
        if calm {
            self.camera.set(to);
            self.schedule_redraw();
        }
        if !calm && self.camera.fly(to, dur) {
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
        // X windows hear where they show now (not during a flight: W10a, xwm.rs).
        if !self.camera.flying() {
            crate::xwm::sync(self);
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
            // Other windows are on screen now: on mixed scales they hear this output's.
            if crate::screens::mixed_scales(self) {
                self.send_scale_all();
            }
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
        crate::input::cursor_follows_focus(self);
        crate::constraints::maybe_activate(self);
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
        self.set_urgent(id, false);
        // Another output shows its island: that output takes the focus instead of a flight.
        crate::screens::follow_focus(self, id);
        // An agent's quiet focus (A-10): the camera stays when the window is on screen already.
        let still = self.quiet_focus && self.on_screen(id);
        let floating = self.win(id).is_some_and(|w| w.floating);
        if !floating {
            self.isles.set_last(id);
            let island = self.isles.island_of(id).map(|i| i.id);
            let dur = if island == self.island_now { camera::HOP } else { camera::FLY };
            if island.is_some() {
                self.island_now = island;
            }
            if let Some(v) = self.focus_view().filter(|_| !still) {
                self.fly(v, dur);
            }
        } else {
            let island = self.isles.island_of(id).map(|i| i.id);
            let dur = if island.is_some() && island != self.island_now { camera::FLY } else { camera::HOP };
            if island.is_some() {
                self.island_now = island;
            }
            // A floating window out of sight: the camera goes to its middle (else it stays).
            if let Some(v) = self.float_view(id).filter(|_| !still) {
                self.fly(v, dur);
            }
        }
        crate::proto::changed(self);
    }

    /// Whether an output shows the whole window now (camera at rest, no map).
    pub fn on_screen(&self, id: u32) -> bool {
        if self.map.is_some() || self.camera.flying() || (self.camera.view.zoom - 1.0).abs() > 1e-6 {
            return false;
        }
        let Some(g) = self.win(id).and_then(|w| self.space.element_geometry(&w.window)) else { return false };
        self.screens.iter().any(|s| self.space.output_geometry(&s.output).is_some_and(|o| o.contains_rect(g)))
    }

    /// The window to focus after `gone` closed: the latest one on the same island, else the
    /// latest anywhere.
    pub fn next_focus(&self, island: Option<u32>) -> Option<u32> {
        let on = |id: &u32| island.is_some() && self.isles.island_of(*id).map(|i| i.id) == island;
        let shown = |id: &&u32| self.win(**id).is_some_and(|w| !w.minimized);
        self.history.iter().rev().filter(shown).find(|id| on(id)).or_else(|| self.history.iter().rev().find(shown)).copied()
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
        crate::screens::to_active(self);
        // Super+Tab: all shown islands, monitor by monitor in strip order; the focus follows onto
        // the other monitor (KC 2026-12-15). Super+1–9: the active monitor's islands only.
        let row = if target == "next" || target == "prev" {
            let shown = |id: &u32| crate::screens::screen_of_island(self, *id).is_some();
            self.isles.in_row().into_iter().filter(shown).collect()
        } else {
            match crate::screens::active_screen_strip(self) {
                Some(k) => self.isles.row(k),
                None => self.isles.in_row(),
            }
        };
        let n = row.len();
        if n == 0 {
            return;
        }
        let cur = self.island_now.and_then(|i| row.iter().position(|r| *r == i));
        let idx = match target {
            "next" => cur.map_or(0, |c| (c + 1) % n),
            "prev" => cur.map_or(n - 1, |c| (c + n - 1) % n),
            // Super+1–9: the n-th island of the strip (the middle one, then by age).
            t => match t.parse::<usize>() {
                Ok(k) if (1..=n).contains(&k) => k - 1,
                _ => return,
            },
        };
        let Some(idx) = self.isles.index_of(row[idx]) else { return };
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
        let w_minimized = w.minimized;
        if self.isles.island_of(id).is_some_and(|i| i.name == name) {
            return;
        }
        let old = self.isles.island_of(id).map(|i| i.id);
        let target = self.isles.named(name);
        if let Some(gone) = self.isles.remove(id) {
            self.removed_islands.push(gone);
        }
        self.isles.add(target, id);
        if w_minimized {
            // Stays minimized, on the new island (it comes back on the cell it got there).
            self.isles.hide(id);
        }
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
        let window = w.window.clone();
        let (min, max) = crate::xwm::min_max(&window);
        let fixed = min.w > 0 && min == max;
        let parent = crate::xwm::parent_id(self, &window);
        let (app_id, title) = crate::xwm::names(&window);
        // The size the window asked for (X: its own geometry).
        let own_size = || match window.x11_surface() {
            Some(x) => x.geometry().size,
            None => window.toplevel().and_then(|t| t.current_state().size).unwrap_or_default(),
        };
        // Window rules (W8): an output first becomes the active one, so the window opens there.
        let fx = crate::rules::effects(&self.conf.cur, &app_id, &title);
        if !fx.is_empty() {
            eprintln!("luneo-wm: window {id} ({app_id:?}, {title:?}): rules {}", fx.names.join(", "));
        }
        let dialog = parent.is_some() || fixed || crate::xwm::x_dialog(&window);
        let floating = fx.floating.unwrap_or(dialog);
        // Floated by a rule, not a dialog: it floats above an island (as floated by hand).
        let island_float = floating && fx.floating == Some(true) && parent.is_none();
        let floating = floating && !island_float;
        // With an island too the island wins for a window that goes on one: no output switch, no
        // island for the output. A floating dialog gets no island, so its output still counts.
        let shown = Some(())
            .filter(|_| crate::rules::output_applies(&fx, !floating))
            .and_then(|_| crate::screens::show_output(self, fx.output.as_deref().unwrap_or_default()));
        // New windows open on the active monitor (the focused window's, or the one clicked or
        // switched to last); on an empty strip they get an island there.
        if shown.is_none() && parent.is_none() {
            crate::screens::to_active(self);
        }
        let empty = self.island_now.is_none_or(|i| self.isles.island(i).is_none()) && parent.is_none();
        let focused_here = self.focused.filter(|f| {
            let strip = |id: u32| self.isles.island_of(id).and_then(|i| self.isles.strip_of(i.id));
            strip(*f).is_none() || strip(*f) == self.island_now.and_then(|i| self.isles.strip_of(i))
        });
        let anchor = if fx.output.is_some() || fx.island.is_some() || empty { parent } else { parent.or(focused_here) };
        let float_at = if floating {
            // Centred over the window it belongs to (or the middle of the screen).
            let size = if fixed { min } else { own_size() };
            let size = fx.size.map(Into::into).unwrap_or(size);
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
            let named = fx.island.as_deref().map(|name| {
                if !self.isles.islands.iter().any(|i| i.name == name) {
                    self.islands_dirty = true;
                }
                self.isles.named(name)
            });
            // An output's rule: the island it shows (none yet: a new one). Only without an island
            // rule (`shown` is None then).
            let on_output = || {
                shown.map(|s| {
                    s.unwrap_or_else(|| {
                        self.islands_dirty = true;
                        self.isles.create("")
                    })
                })
            };
            let island = named
                .or_else(on_output)
                .or_else(|| anchor.and_then(|a| self.isles.island_of(a).map(|i| i.id)))
                .or(self.island_now.filter(|i| self.isles.island(*i).is_some()))
                .unwrap_or_else(|| {
                    self.islands_dirty = true;
                    self.isles.create("")
                });
            self.isles.add(island, id);
            if island_float {
                // Above its island where the camera looks, at its own (or the rule's) size.
                let size = fx.size.unwrap_or_else(|| {
                    let s = own_size();
                    if s.w > 0 { (s.w, s.h) } else { (640, 480) }
                });
                let c = self.camera.target();
                self.isles.float(id, (c.x - size.0 as f64 / 2.0, c.y - size.1 as f64 / 2.0));
            }
            Some(island)
        };
        if let Some(w) = self.wins.iter_mut().find(|w| w.id == id) {
            w.placed = true;
            w.floating = floating || island_float;
            w.float_at = float_at;
            if floating || island_float {
                w.float_size = fx.size.or(w.float_size);
            }
            w.app_id = app_id;
            w.title = title;
            w.placed_at = Some(std::time::Instant::now());
            w.ruled = fx.clone();
        }
        // An X window that is fullscreen already, or a borderless one of a monitor's size (W10a).
        let x_fs = crate::xwm::wants_fullscreen(self, &window);
        if let Some(on) = fx.fullscreen.or(x_fs.then_some(true)) {
            if let Some(w) = self.wins.iter_mut().find(|w| w.id == id) {
                w.want_fullscreen = on;
            }
        }
        if crate::xwm::x_modal(&window) {
            if let Some(w) = self.wins.iter_mut().find(|w| w.id == id) {
                w.modal = true;
            }
        }
        if island.is_some() && self.island_now.is_none() {
            self.island_now = island;
        }
        self.windows_dirty.insert(id);
        let want_fs = self.win(id).is_some_and(|w| w.want_fullscreen);
        if let Some(w) = self.wins.iter_mut().find(|w| w.id == id) {
            w.want_fullscreen = false;
        }
        if want_fs {
            self.set_fullscreen(id, 1);
        }
        crate::look::mapped(self, id);
        self.relayout();
    }

    /// A title (or app id) changed shortly after placement: rules that match now and didn't
    /// before apply what they change (rules.rs `LATE`).
    pub fn rules_late(&mut self, id: u32) {
        let Some(w) = self.win(id) else { return };
        if w.placed_at.is_none_or(|t| t.elapsed() > crate::rules::LATE) {
            return;
        }
        let new = crate::rules::effects(&self.conf.cur, &w.app_id, &w.title);
        let old = w.ruled.clone();
        if new == old {
            return;
        }
        eprintln!("luneo-wm: window {id} ({:?}, {:?}): rules now {}", w.app_id, w.title, new.names.join(", "));
        if let Some(w) = self.wins.iter_mut().find(|w| w.id == id) {
            w.ruled = new.clone();
        }
        // An island rule wins over an output rule (as at placement), only while it holds; a
        // window not on an island (a floating dialog) keeps its output.
        let on_island = self.isles.island_of(id).is_some();
        if crate::rules::late_output(&old, &new, on_island) {
            let output = new.output.clone().unwrap_or_default();
            // A window on an island goes to the island that output shows; a floating dialog only
            // brings the output to the front.
            if let Some(shown) = crate::screens::show_output(self, &output).filter(|_| on_island && new.island.is_none()) {
                let target = match shown {
                    Some(i) => self.isles.island(i).map(|i| i.name.clone()),
                    None => {
                        self.islands_dirty = true;
                        let i = self.isles.create("");
                        self.isles.island(i).map(|i| i.name.clone())
                    }
                };
                // A fresh island has no window yet: the move creates it under that name.
                if let Some(name) = target {
                    self.move_to_island(id, &name);
                }
            }
        }
        // As at placement: a floating dialog gets no island.
        if let Some(name) = new.island.as_deref().filter(|_| new.island != old.island && on_island) {
            self.move_to_island(id, name);
        }
        if let Some(f) = new.floating.filter(|_| new.floating != old.floating) {
            self.set_floating(id, f as u32);
        }
        if let Some(size) = new.size.filter(|_| new.size != old.size) {
            if let Some(w) = self.wins.iter_mut().find(|w| w.id == id && w.floating) {
                w.float_size = Some(size);
            }
            self.relayout();
        }
        if let Some(f) = new.fullscreen.filter(|_| new.fullscreen != old.fullscreen) {
            self.set_fullscreen(id, f as u32);
        }
    }

    /// luneod's island routing would move a window that a rule put on its island right after
    /// it opened: the rule wins for `rules::KEEP`.
    pub fn rule_keeps_island(&self, id: u32) -> bool {
        self.win(id).is_some_and(|w| {
            (w.ruled.island.is_some() || w.ruled.output.is_some())
                && w.placed_at.is_some_and(|t| t.elapsed() < crate::rules::KEEP)
        })
    }
}
