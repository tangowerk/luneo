//! Windows in the world: which workspace they lie on, where, and the camera on the workspace an
//! output shows.

use smithay::desktop::{Window, layer_map_for_output};
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel;
use smithay::utils::{Logical, Point, Rectangle, SERIAL_COUNTER};

use crate::camera::View;
use crate::state::Wm;

/// One toplevel window.
pub struct Win {
    pub id: u32,
    pub window: Window,
    /// Placed (its first commit came): on a workspace or floating.
    pub placed: bool,
    /// Dialogs and fixed-size windows float above the tiles, over the window they belong to.
    pub floating: bool,
    /// Top-left of a dialog floating over its parent in the world (windows floated by the user
    /// float above their workspace instead: `Workspaces::float_at`).
    pub float_at: Point<i32, Logical>,
    /// Size luneo-wm gives a floating window (None: the client's own, dialogs).
    pub float_size: Option<(i32, i32)>,
    /// Covers the output where the camera shows it (W4).
    pub fullscreen: bool,
    /// Asked for fullscreen before its first commit.
    pub want_fullscreen: bool,
    /// Pseudo fullscreen (P1, pseudofs.rs): the app hears fullscreen, the window keeps its place.
    pub pseudo_fs: bool,
    /// Fills its workspace's tiling area above the other tiles (A-07; never floating).
    pub maximized: bool,
    /// Asked for the focus without a valid xdg-activation token (A-07); cleared when focused.
    pub urgent: bool,
    /// Minimized (A-10): out of the layout and the space (not drawn, takes no input); its
    /// workspace keeps its place (`Workspaces::hide`).
    pub minimized: bool,
    /// When it was minimized last (`Wm::minimize_seq`): set_minimized with window 0 restores the
    /// newest.
    pub minimized_at: u64,
    /// Where the camera looks at a fullscreen floating window (a tiled one its workspace's middle).
    pub fs_at: Option<(f64, f64)>,
    /// Where and how big it was before it went fullscreen (world).
    pub before_fs: Option<Rectangle<i32, Logical>>,
    /// Drawn as before a fullscreen change until the client has its new size (`Held`).
    pub held: Option<Held>,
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

/// A window whose place changes keeps its old picture (place, frame) until every client that got
/// a new size in the same change has committed it: the old buffer at the new place, with a frame
/// of its old size, showed for a frame or two (Super+F, then every tiling change: frame audit
/// B-195, KC 2026-12-19). All of them change in one frame instead, a new window appears in it;
/// clients that don't answer are let go after `hold_time`.
#[derive(Clone, Copy, Debug)]
pub struct Held {
    /// Its place in the space before the change (None: it is new, not drawn yet).
    pub loc: Option<Point<i32, Logical>>,
    /// Whether it had a frame (it wasn't fullscreen).
    pub framed: bool,
    /// Its client hasn't committed the size it was configured to yet.
    pub wait: bool,
    pub until: std::time::Instant,
}

/// A window before a relayout: id, place, fullscreen, configured size.
type Was = (u32, Option<Point<i32, Logical>>, bool, Option<(i32, i32)>);

/// The size luneo-wm last sent `window` (xdg toplevels).
fn configured(window: &Window) -> Option<(i32, i32)> {
    use smithay::wayland::compositor::with_states;
    use smithay::wayland::shell::xdg::XdgToplevelSurfaceData;
    let t = window.toplevel()?;
    with_states(t.wl_surface(), |states| {
        let d = states.data_map.get::<XdgToplevelSurfaceData>()?.lock().ok()?;
        d.current_server_state().size.map(|s| (s.w, s.h))
    })
}

/// Whether `window`'s client has committed the last size luneo-wm configured (X windows: always).
pub fn caught_up(window: &Window) -> bool {
    use smithay::wayland::compositor::with_states;
    use smithay::wayland::shell::xdg::XdgToplevelSurfaceData;
    let Some(t) = window.toplevel() else { return true };
    with_states(t.wl_surface(), |states| {
        states.data_map.get::<XdgToplevelSurfaceData>().and_then(|d| d.lock().ok()).is_none_or(|d| d.current_server_state().size == d.current.size)
    })
}

/// The longest a window waits for its client's new size (LUNEO_WM_HOLD_MS for tests with a
/// stopped client).
fn hold_time() -> std::time::Duration {
    static T: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    std::time::Duration::from_millis(*T.get_or_init(|| {
        std::env::var("LUNEO_WM_HOLD_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(150)
    }))
}

impl Win {
    /// Its hold, while it lasts.
    pub fn held(&self) -> Option<&Held> {
        self.held.as_ref().filter(|h| std::time::Instant::now() < h.until)
    }

    pub fn surface(&self) -> Option<smithay::reexports::wayland_server::protocol::wl_surface::WlSurface> {
        use smithay::wayland::seat::WaylandFocus;
        self.window.wl_surface().map(|s| s.into_owned())
    }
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

    /// Every monitor's strip, in desk order (top to bottom, then left to right), and the one
    /// workspaces of a gone monitor lie on as guests: the largest monitor's.
    pub fn strips(&self) -> (Vec<crate::wspaces::Strip>, usize) {
        let (rects, _) = crate::screens::layout(self);
        let mut v: Vec<((i32, i32), i64, crate::wspaces::Strip)> = self
            .screens
            .iter()
            .zip(rects)
            .map(|(s, r)| {
                let mut z = layer_map_for_output(&s.output).non_exclusive_zone();
                if z.size.w <= 0 || z.size.h <= 0 {
                    let (w, h) = crate::screens::size_of(&s.output);
                    z = Rectangle::new((0, 0).into(), (w.max(1), h.max(1)).into());
                }
                let strip = crate::wspaces::Strip { key: crate::screens::key_of(&s.output), view: (z.size.w, z.size.h), y: 0.0 };
                ((r.loc.y, r.loc.x), z.size.w as i64 * z.size.h as i64, strip)
            })
            .collect();
        v.sort_by_key(|(at, _, _)| *at);
        let fallback = v.iter().enumerate().max_by_key(|(i, (_, area, _))| (*area, -(*i as i64))).map_or(0, |(i, _)| i);
        (v.into_iter().map(|(_, _, s)| s).collect(), fallback)
    }

    /// The smallest size a tile gets when its divider is dragged.
    pub fn tile_min(&self) -> (i32, i32) {
        (160, 100)
    }

    /// A workspace's dividers back to the default (palette, `reset_layout`).
    /// A tiled window's tile grows by dx, dy px through a divider it shares (grow_window, B-194).
    pub fn grow_window(&mut self, id: u32, dx: i32, dy: i32) {
        let min = self.tile_min();
        if self.ws.grow_tile(id, (dx as f64, dy as f64), (min.0 as f64, min.1 as f64)) {
            self.relayout();
        }
    }

    pub fn reset_split(&mut self, ws: u32) {
        if self.ws.reset_split(ws) {
            self.relayout();
        }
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
        self.ws.fallback = fallback;
        self.ws.home_now = self.active_key.clone();
        let look = &self.conf.cur.look;
        self.ws.gaps = crate::wspaces::Gaps { inner: look.gap as f64, outer: look.gap_out as f64 };
        self.ws.single = crate::wspaces::Single {
            ratio: look.single_ratio().unwrap_or(0.0),
            min_aspect: look.single_min_aspect,
            margin: look.single_margin as f64,
        };
        self.ws.set_default(crate::wspaces::Layout::parse(&look.layout).unwrap_or_default());
        let before = self.ws.list.len();
        let mut moves = Vec::new();
        // Where each window was before (a change shows in one frame: `Held`).
        let was: Vec<Was> =
            self.wins.iter().map(|w| (w.id, self.space.element_location(&w.window), w.fullscreen, configured(&w.window))).collect();
        self.ws.layout(strips);
        if self.ws.list.len() != before {
            self.ws_dirty = true;
        }
        for w in &self.wins {
            if !w.placed || w.minimized || self.held == Some(w.id) {
                continue;
            }
            let (loc, size, tiled) = if w.fullscreen {
                let Some(r) = self.fullscreen_rect(w.id) else { continue };
                (r.loc, Some((r.size.w, r.size.h)), false)
            } else if w.floating {
                // Pseudo fullscreen with the client's own size: that size, not one it picks.
                (self.float_loc(w), w.float_size.or(w.pseudo_fs.then_some(w.size)), false)
            } else {
                let maxed = if w.maximized { self.ws.max_rect(w.id) } else { None };
                let Some(r) = maxed.or_else(|| self.ws.rect(w.id)) else { continue };
                // A header (R3) takes the top of the tile.
                let h = self.header_space(w).min(r.h as i32 - 1).max(0);
                (Point::from((r.x as i32, r.y as i32 + h)), Some((r.w as i32, r.h as i32 - h)), maxed.is_none())
            };
            // A pseudo fullscreen app hears fullscreen at its place's size.
            let fullscreen = w.fullscreen || w.pseudo_fs;
            let maximized = w.maximized && !w.fullscreen;
            if let Some(x) = w.window.x11_surface() {
                let size = size.map_or(x.geometry().size, Into::into);
                crate::xwm::configure(self, x, Rectangle::new(loc, size), fullscreen, maximized);
                if let Some(old) = self.space.element_location(&w.window).filter(|o| *o != loc) {
                    moves.push((w.id, old, loc));
                }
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
            if let Some(old) = self.space.element_location(&w.window).filter(|o| *o != loc) {
                moves.push((w.id, old, loc));
            }
            if self.space.element_location(&w.window) != Some(loc) {
                self.space.map_element(w.window.clone(), loc, false);
                self.places_dirty.insert(w.id);
            }
        }
        for (id, old, new) in moves {
            crate::look::moved(self, id, old, new);
        }
        self.hold_changed(&was);
        // Floating windows stay above the tiles (a focused fullscreen window above them).
        self.restack();
        // Every camera on a workspace of its own strip (a monitor came or went).
        if let Some(v) = crate::screens::refit_parked(self).filter(|_| self.map.is_none()) {
            self.jump(v);
        } else if self.map.is_none() && !self.camera.flying() {
            if let Some(v) = self.focus_view() {
                self.jump(v);
            }
        }
        crate::proto::changed(self);
        self.schedule_redraw();
    }

    /// After a relayout: when a client still has to answer a new size, every window that moved or
    /// is new keeps its old picture until all have answered (`Held`). Not with sliding windows
    /// (look.rs animates the move), nor while the pointer drags a divider or window (each motion
    /// relayouts: the tiles follow at once).
    fn hold_changed(&mut self, was: &[Was]) {
        if crate::look::slides(self) || self.drag.is_some() {
            return;
        }
        // A client that got a new size now and hasn't committed it (one that lags from before,
        // e.g. a stopped one, doesn't hold this change).
        let resized = |w: &Win| {
            was.iter().find(|x| x.0 == w.id).is_some_and(|x| x.3 != configured(&w.window)) && !caught_up(&w.window)
        };
        if !self.wins.iter().any(|w| w.placed && !w.minimized && resized(w)) {
            return;
        }
        let until = std::time::Instant::now() + hold_time();
        let mut any = false;
        let waits: Vec<u32> = self.wins.iter().filter(|w| resized(w)).map(|w| w.id).collect();
        for w in self.wins.iter_mut().filter(|w| w.placed && !w.minimized) {
            let Some(&(_, old, fullscreen, _)) = was.iter().find(|x| x.0 == w.id) else { continue };
            let now = self.space.element_location(&w.window);
            let wait = waits.contains(&w.id);
            if w.held.is_some_and(|h| h.until > std::time::Instant::now()) {
                // Already held (an earlier change): it keeps that picture, maybe waits now.
                if let Some(h) = w.held.as_mut() {
                    h.wait |= wait;
                }
                continue;
            }
            if now.is_none() || (old == now && !wait) {
                continue;
            }
            w.held = Some(Held { loc: old, framed: !fullscreen, wait, until });
            any = true;
        }
        if any {
            self.hold_timer();
        }
    }

    /// Holds end after `hold_time` even if a client never answers.
    fn hold_timer(&mut self) {
        let _ = self.handle.insert_source(smithay::reexports::calloop::timer::Timer::from_duration(hold_time()), |_, _, wm| {
            let now = std::time::Instant::now();
            let mut ended = false;
            for w in wm.wins.iter_mut().filter(|w| w.held.is_some_and(|h| h.until <= now)) {
                wm.lat.hold_timeout(&w.app_id);
                if crate::audit::on() {
                    eprintln!("luneo-wm: audit hold of window {} ({}) timed out{}", w.id, w.app_id, if w.held.is_some_and(|h| h.wait) { " waiting" } else { "" });
                }
                w.held = None;
                ended = true;
            }
            if ended {
                wm.schedule_redraw();
            }
            smithay::reexports::calloop::timer::TimeoutAction::Drop
        });
    }

    /// `window` committed: once no held window waits for its client any more, all show their new
    /// places in the next frame.
    pub fn held_commit(&mut self, window: &Window) {
        let Some(w) = self.wins.iter_mut().find(|w| &w.window == window && w.held.is_some_and(|h| h.wait)) else { return };
        if !caught_up(&w.window) {
            return;
        }
        if let Some(h) = w.held.as_mut() {
            h.wait = false;
        }
        let now = std::time::Instant::now();
        if self.wins.iter().any(|w| w.held.is_some_and(|h| h.wait && h.until > now)) {
            return;
        }
        let mut n = 0;
        for w in &mut self.wins {
            if let Some(h) = w.held.take() {
                n += 1;
                if crate::audit::on() && n == 1 {
                    let ms = hold_time().saturating_sub(h.until.saturating_duration_since(now)).as_millis();
                    eprintln!("luneo-wm: audit hold released after {ms} ms");
                }
            }
        }
        self.schedule_redraw();
    }

    /// The view on the workspace the active output shows.
    pub fn focus_view(&self) -> Option<View> {
        if self.camera.target().zoom < 1.0 {
            return None;
        }
        let w = self.ws.get(self.ws_now?)?;
        Some(View { x: w.origin.0, y: w.origin.1, zoom: 1.0 })
    }

    /// The world point a camera centres on for this window: its workspace's middle.
    pub fn view_point(&self, id: u32) -> Option<(f64, f64)> {
        let w = self.win(id)?;
        match (w.fullscreen, w.fs_at) {
            (true, Some(p)) => Some(p),
            _ if w.floating && !w.fullscreen && self.ws.of(id).is_none() => None,
            _ => self.ws.of(id).map(|w| w.origin),
        }
    }

    /// Where a fullscreen window lies: exactly the output's rectangle when the camera looks at its
    /// view point (the same arithmetic as `apply_camera`). The output is the one its workspace
    /// lies on, not the active one.
    pub fn fullscreen_rect(&self, id: u32) -> Option<Rectangle<i32, Logical>> {
        let (x, y) = self.view_point(id)?;
        let shows = self.ws.id_of(id).and_then(|i| crate::screens::screen_of_ws(self, i));
        let output = shows.and_then(|i| self.screens.get(i)).map(|s| &s.output).or(self.output.as_ref())?;
        let size = self.space.output_geometry(output)?.size;
        let z = layer_map_for_output(output).non_exclusive_zone();
        let loc = Point::from((
            (x - z.loc.x as f64 - z.size.w as f64 / 2.0).round() as i32,
            (y - z.loc.y as f64 - z.size.h as f64 / 2.0).round() as i32,
        ));
        Some(Rectangle::new(loc, size))
    }

    /// Top-left of a floating window: above its workspace, or (dialogs) where it was put.
    pub fn float_loc(&self, w: &Win) -> Point<i32, Logical> {
        self.ws.float_at(w.id).map_or(w.float_at, |(x, y)| Point::from((x.round() as i32, y.round() as i32)))
    }

    /// The fullscreen window the output shows right now (camera at rest on it, the focused window,
    /// no map): drawn alone over everything but overlay layers. A single opaque surface here is
    /// what direct scanout (W5) can put on the primary plane.
    pub fn fullscreen_shown(&self) -> Option<&Win> {
        if self.map.is_some() || self.camera.flying() || (self.camera.view.zoom - 1.0).abs() > 1e-6 {
            return None;
        }
        let w = self.focused.and_then(|id| self.win(id)).filter(|w| w.fullscreen && w.placed && w.held().is_none())?;
        let out = self.space.output_geometry(self.output.as_ref()?)?;
        let at = self.space.element_location(&w.window)?;
        // The window's geometry origin is where luneo-wm put it.
        (at == out.loc).then_some(w)
    }

    /// Stacking: floating windows above tiles, a focused fullscreen window above all, an unfocused
    /// fullscreen window below the others (it would cover its neighbours).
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
        // A maximized window lies above its workspace's tiles (relayout's map_element may have
        // raised a tile), then a focused other tile of the same workspace above it.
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
        let ws_maxed = tile.is_some_and(|t| {
            let ws = self.ws.id_of(t.id);
            self.wins.iter().any(|w| w.maximized && self.ws.id_of(w.id) == ws)
        });
        if let Some(t) = tile.filter(|_| ws_maxed) {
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

    /// Floats a window above its workspace (1), puts it back into the tiling (0) or toggles (2).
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
            self.ws.float(id, (g.loc.x as f64, g.loc.y as f64));
            if let Some(w) = self.wins.iter_mut().find(|w| w.id == id) {
                w.floating = true;
                w.float_size = Some((g.size.w, g.size.h));
            }
        } else {
            if self.ws.of(id).and_then(|w| w.float(id)).is_some() {
                self.ws.unfloat(id);
            } else if let Some(ws) = self.ws_now.or_else(|| self.active_ws()) {
                // A dialog: onto the workspace the active output shows.
                self.ws.add(ws, id);
            }
            if let Some(w) = self.wins.iter_mut().find(|w| w.id == id) {
                w.floating = false;
                w.float_size = None;
            }
            if self.focused == Some(id) {
                self.ws.set_last(id);
                self.focus_dirty = true;
            }
        }
        self.windows_dirty.insert(id);
        self.ws_dirty = true;
        self.relayout();
    }

    /// A workspace's layout: master, grid, dwindle, columns, or the next one (`next`, Super+L;
    /// `toggle` too, as before R2).
    pub fn set_layout(&mut self, ws: u32, layout: &str) {
        let Some(w) = self.ws.get(ws) else { return };
        let to = match layout {
            "next" | "toggle" => w.layout.next(),
            l => match crate::wspaces::Layout::parse(l) {
                Some(l) => l,
                None => return,
            },
        };
        if !self.ws.set_layout(ws, to) {
            return;
        }
        self.ws_dirty = true;
        self.relayout();
    }

    /// Whether a window may be maximized: a tiled one.
    fn may_maximize(&self, w: &Win) -> bool {
        !w.floating && self.ws.of(w.id).is_some_and(|ws| ws.tiled(w.id))
    }

    /// Maximized on (1), off (0) or toggled (2): the window fills its workspace's tiling area
    /// above the other tiles. Returns whether the state changed (a configure with it is on its
    /// way then).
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
    /// the space (not drawn, no input, no frame callbacks); its workspace keeps its place for it, and the focus moves on as if it had closed. Restored, it lies where it was,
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
            let ws = self.ws.id_of(id);
            self.ws.hide(id);
            self.space.unmap_elem(&window);
            let was_focused = self.focused == Some(id);
            if was_focused {
                self.focused = None;
                self.focus_dirty = true;
            }
            self.relayout();
            if was_focused {
                let next = self.next_focus(ws).and_then(|id| self.win(id)).map(|w| w.window.clone());
                if self.keyboard_on_layer() {
                    // The palette or panel has the keyboard: it keeps it; only the window the
                    // keyboard comes back to changes.
                    self.focus_window_keep_keyboard(next);
                } else {
                    self.focus_window(next, SERIAL_COUNTER.next_serial());
                }
            }
        } else {
            self.ws.unhide(id);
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
        if self.ws.of(id).is_some() {
            self.ws.move_float(id, (at.0 as f64, at.1 as f64));
        }
        if let Some(w) = self.wins.iter_mut().find(|w| w.id == id) {
            // A dialog without a workspace keeps its place on the Win.
            w.float_at = Point::from(at);
            if let Some((sw, sh)) = size {
                w.float_size = Some((sw.max(1), sh.max(1)));
            }
        }
        self.places_dirty.insert(id);
        self.relayout();
    }

    /// Fullscreen on (1), off (0) or toggled (2): the window covers the output its workspace lies
    /// on; the camera doesn't move for it.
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
        let held = self.space.element_location(&w.window).map(|loc| Held {
            loc: Some(loc),
            framed: !w.fullscreen,
            wait: true,
            until: std::time::Instant::now() + hold_time(),
        });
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
            w.pseudo_fs &= !on;
            w.fs_at = fs_at;
            w.before_fs = before_fs;
            w.held = held;
        }
        if held.is_some() {
            self.hold_timer();
        }
        self.windows_dirty.insert(id);
        self.relayout();
        self.schedule_redraw();
    }

    /// The camera goes to `to` at once (a workspace switch: no animation).
    pub fn jump(&mut self, to: View) {
        let moved = self.camera.flying() || self.camera.view != to;
        self.camera.set(to);
        self.apply_camera();
        if moved {
            let screen = self.pointer_screen;
            let after = self.output.as_ref().and_then(|o| self.space.output_geometry(o)).map(|g| g.loc).unwrap_or_default();
            if self.map.is_none() && self.drag.is_none() {
                self.pointer_follows(screen, after);
            }
            if crate::screens::mixed_scales(self) {
                self.send_scale_all();
            }
            self.camera_dirty = true;
            crate::proto::changed(self);
            self.schedule_redraw();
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

    /// Advances a flight by one frame; at the landing the pointer finds what lies under it now.
    pub fn camera_frame(&mut self) {
        let Some(output) = self.output.clone() else { return };
        let landed = self.camera.tick(std::time::Instant::now());
        self.apply_camera();
        if landed.is_some() {
            // Other windows are on screen now: on mixed scales they hear this output's.
            if crate::screens::mixed_scales(self) {
                self.send_scale_all();
            }
            let after = self.space.output_geometry(&output).map(|g| g.loc).unwrap_or_default();
            self.pointer_follows(self.pointer_screen, after);
            self.camera_dirty = true;
            crate::proto::changed(self);
        }
    }

    /// The pointer stays where it is on the screen when the world moves under it.
    fn pointer_follows(&mut self, screen: Point<f64, Logical>, after: Point<i32, Logical>) {
        let pointer = self.seat.get_pointer().expect("seat pointer");
        let pos = screen + after.to_f64();
        let under = self.surface_under(pos);
        let serial = SERIAL_COUNTER.next_serial();
        let time = self.start.elapsed().as_millis() as u32;
        pointer.motion(self, under, &smithay::input::pointer::MotionEvent { location: pos, serial, time });
        pointer.frame(self);
        crate::input::cursor_follows_focus(self);
        crate::constraints::maybe_activate(self);
    }

    /// Focuses a window; its monitor shows its workspace.
    pub fn focus_id(&mut self, id: u32) {
        let Some(w) = self.win(id) else { return };
        let window = w.window.clone();
        self.focus_window(Some(window), SERIAL_COUNTER.next_serial());
    }

    /// Bookkeeping when the keyboard goes to a window: focus history, the workspace's last
    /// window, the monitor that shows it.
    pub fn window_focused(&mut self, id: Option<u32>) {
        if self.focused == id {
            return;
        }
        let coloured = self.focused.or_else(|| self.history.last().copied());
        self.focused = id;
        self.focus_dirty = true;
        let Some(id) = id else {
            crate::proto::changed(self);
            return;
        };
        crate::look::focus_changed(self, id, coloured);
        self.history.retain(|h| *h != id);
        self.history.push(id);
        self.set_urgent(id, false);
        // The window's monitor becomes the active one and shows its workspace.
        crate::screens::follow_focus(self, id);
        // Columns: the focused one comes into sight.
        let scrolled = self.ws.set_last(id);
        if let Some(ws) = self.ws.id_of(id).filter(|ws| Some(*ws) != self.ws_now) {
            self.ws_now = Some(ws);
            self.ws_dirty = true;
            if let Some(v) = self.focus_view() {
                self.jump(v);
            }
        } else if let Some(v) = self.float_view(id) {
            // A dialog without a workspace out of sight: the camera goes to its middle.
            self.jump(v);
        }
        if scrolled {
            self.relayout();
        }
        crate::proto::changed(self);
    }

    /// The view on a floating window without a workspace that lies out of sight.
    fn float_view(&self, id: u32) -> Option<View> {
        if (self.camera.target().zoom - 1.0).abs() > 1e-6 || self.ws.of(id).is_some() {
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

    /// The window to focus after one on workspace `ws` closed: the latest one there, else the
    /// latest on a workspace an output shows.
    pub fn next_focus(&self, ws: Option<u32>) -> Option<u32> {
        let on = |id: &u32| ws.is_some() && self.ws.id_of(*id) == ws;
        let shown = |id: &&u32| self.win(**id).is_some_and(|w| !w.minimized);
        let visible = |id: &&u32| self.ws.id_of(**id).is_none_or(|w| crate::screens::shown(self, w));
        self.history
            .iter()
            .rev()
            .filter(shown)
            .find(|id| on(id))
            .or_else(|| self.history.iter().rev().filter(shown).find(visible))
            .copied()
    }

    /// The workspace the active monitor shows (made when it has none yet).
    pub fn active_ws(&mut self) -> Option<u32> {
        if let Some(w) = self.ws_now.filter(|w| self.ws.get(*w).is_some()) {
            return Some(w);
        }
        let key = self.active_key.clone();
        (!key.is_empty()).then(|| self.ws.at(&key, 1))
    }

    /// Workspace `ws` on its monitor: that monitor becomes the active one and shows it, its
    /// front window gets the keyboard (none: the keyboard leaves the windows).
    pub fn show_ws(&mut self, ws: u32) {
        let Some(w) = self.ws.get(ws) else { return };
        let front = w.front();
        if let Some(i) = crate::screens::screen_of_ws(self, ws) {
            crate::screens::set_active(self, i);
            crate::screens::to_active(self);
        }
        self.ws_now = Some(ws);
        self.ws_dirty = true;
        if let Some(v) = self.focus_view() {
            self.jump(v);
        }
        match front {
            Some(f) => self.focus_id(f),
            None if self.focused.is_some() && !self.keyboard_on_layer() => {
                self.focus_window(None, SERIAL_COUNTER.next_serial());
            }
            None => {}
        }
        crate::proto::changed(self);
    }

    /// Focus moves: l r u d on the workspace, cycle/cycle_prev through its windows, N the active
    /// monitor's workspace N, next/prev through the workspaces with windows of every monitor.
    pub fn go(&mut self, target: &str) {
        if let Some(d) = dir(target) {
            let Some(cur) = self.focused.filter(|f| self.ws.of(*f).is_some_and(|w| w.tiled(*f))) else { return };
            if let Some(t) = self.ws.toward(cur, d) {
                self.focus_id(t);
            }
            return;
        }
        if target == "cycle" || target == "cycle_prev" {
            // The next window of this workspace in the order they came (Alt+Tab).
            let Some(w) = self.ws_now.and_then(|i| self.ws.get(i)) else { return };
            let mut order: Vec<(u64, u32)> = w.tiles.iter().map(|t| (t.rank, t.win)).chain(w.floats.iter().map(|f| (f.rank, f.win))).collect();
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
        if let Ok(k) = target.parse::<u32>() {
            if (1..=crate::wspaces::SLOTS).contains(&k) && !self.active_key.is_empty() {
                let key = self.active_key.clone();
                let ws = self.ws.at(&key, k);
                self.show_ws(ws);
            }
            return;
        }
        // Super+Tab: every workspace with windows, monitor by monitor; the focus follows onto
        // the other monitor (KC 2026-12-15).
        let row = self.ws.occupied();
        let n = row.len();
        if n == 0 || !matches!(target, "next" | "prev") {
            return;
        }
        let cur = self.ws_now.and_then(|w| row.iter().position(|r| *r == w));
        let idx = match target {
            "next" => cur.map_or(0, |c| (c + 1) % n),
            _ => cur.map_or(n - 1, |c| (c + n - 1) % n),
        };
        self.show_ws(row[idx]);
    }

    /// The focused window moves one place in a direction (l r u d), or becomes the master
    /// ("master").
    pub fn swap(&mut self, to: &str) {
        let Some(cur) = self.focused.filter(|f| self.ws.of(*f).is_some_and(|w| w.tiled(*f))) else { return };
        if to == "master" {
            self.ws.swap_master(cur);
        } else {
            let Some(d) = dir(to) else { return };
            self.ws.swap(cur, d);
        }
        self.relayout();
    }

    /// Puts a window on the workspace of that name: the workspace that has it, else the lowest
    /// free one of the active monitor, named so (none free: the window stays). The focus goes
    /// with a focused window.
    pub fn move_to_named(&mut self, id: u32, name: &str) {
        if self.ws.of(id).is_some_and(|w| w.name == name) {
            return;
        }
        let Some(target) = self.ws.named(name) else {
            eprintln!("luneo-wm: no free workspace for {name:?}: window {id} stays");
            return;
        };
        self.move_to_ws(id, target, self.focused == Some(id));
    }

    /// Puts a window on workspace `target`; `follow`: the focus goes with it (its monitor shows
    /// that workspace).
    pub fn move_to_ws(&mut self, id: u32, target: u32, follow: bool) {
        let Some(w) = self.win(id) else { return };
        if !w.placed || self.ws.get(target).is_none() {
            return;
        }
        let minimized = w.minimized;
        let floating = w.floating;
        if self.ws.id_of(id) == Some(target) {
            return;
        }
        // A floating window keeps its place on the screen: the same offset from its new workspace.
        let float_rel = floating.then(|| self.ws.float_at(id)).flatten().zip(self.ws.of(id).map(|w| w.origin));
        self.ws.remove(id);
        self.ws.add(target, id);
        if let Some(((x, y), (ox, oy))) = float_rel {
            let o = self.ws.get(target).map_or((0.0, 0.0), |w| w.origin);
            self.ws.float(id, (x - ox + o.0, y - oy + o.1));
        }
        if minimized {
            self.ws.hide(id);
        }
        self.windows_dirty.insert(id);
        self.ws_dirty = true;
        self.relayout();
        if follow && !minimized {
            self.ws.set_last(id);
            self.show_ws(target);
        } else if self.focused == Some(id) {
            // Sent away without the focus: the next window of the workspace left behind.
            let next = self.next_focus(self.ws_now).filter(|n| *n != id).and_then(|n| self.win(n)).map(|w| w.window.clone());
            self.focus_window(next, SERIAL_COUNTER.next_serial());
        }
    }

    /// A new toplevel's first commit: dialogs float over their parent, everything else goes on
    /// the workspace its rules name, else the one the active monitor shows.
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
        // Floated by a rule, not a dialog: it floats above a workspace (as floated by hand).
        let ws_float = floating && fx.floating == Some(true) && parent.is_none();
        let floating = floating && !ws_float;
        // An output rule makes that monitor the active one (a workspace rule's name wins over it
        // for a window that goes on a workspace; a floating dialog has none, so its output counts).
        let shown = crate::rules::output_applies(&fx, !floating)
            && crate::screens::show_output(self, fx.output.as_deref().unwrap_or_default());
        if !shown && parent.is_none() {
            crate::screens::to_active(self);
        }
        let float_at = if floating {
            // Centred over the window it belongs to (or the middle of the screen).
            let size = if fixed { min } else { own_size() };
            let size = fx.size.map(Into::into).unwrap_or(size);
            let size = if size.w > 0 { size } else { (640, 480).into() };
            let center = parent
                .and_then(|a| self.win(a))
                .and_then(|a| self.space.element_geometry(&a.window))
                .map(|g| g.loc.to_f64() + g.size.to_f64().downscale(2.0))
                .unwrap_or_else(|| (self.camera.view.x, self.camera.view.y).into());
            Point::from(((center.x - size.w as f64 / 2.0) as i32, (center.y - size.h as f64 / 2.0) as i32))
        } else {
            Point::default()
        };
        let ws = if floating {
            None
        } else {
            let ruled = fx.workspace.as_deref().and_then(|r| self.ruled_ws(r));
            let ws = ruled.or_else(|| self.active_ws());
            if let Some(ws) = ws {
                self.ws.add(ws, id);
                self.ws_dirty = true;
                if ws_float {
                    // Above its workspace in the middle, at its own (or the rule's) size.
                    let size = fx.size.unwrap_or_else(|| {
                        let s = own_size();
                        if s.w > 0 { (s.w, s.h) } else { (640, 480) }
                    });
                    let o = self.ws.get(ws).map_or((0.0, 0.0), |w| w.origin);
                    self.ws.float(id, (o.0 - size.0 as f64 / 2.0, o.1 - size.1 as f64 / 2.0));
                }
            }
            ws
        };
        if let Some(w) = self.wins.iter_mut().find(|w| w.id == id) {
            w.placed = true;
            w.floating = floating || ws_float;
            w.float_at = float_at;
            if floating || ws_float {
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
        if ws.is_some() && self.ws_now.is_none() {
            self.ws_now = ws;
        }
        self.windows_dirty.insert(id);
        let want_fs = self.win(id).is_some_and(|w| w.want_fullscreen);
        if let Some(w) = self.wins.iter_mut().find(|w| w.id == id) {
            w.want_fullscreen = false;
        }
        if want_fs {
            self.app_fullscreen(id, true);
        }
        crate::look::mapped(self, id);
        self.relayout();
        // A window ruled onto a workspace another output doesn't show yet: its monitor shows it.
        if let Some(ws) = ws.filter(|ws| !crate::screens::shown(self, *ws)) {
            self.show_ws(ws);
        }
    }

    /// The workspace a `workspace` rule names: 1–9 the active monitor's of that number, else the
    /// workspace of that name (see `move_to_named`).
    fn ruled_ws(&mut self, r: &str) -> Option<u32> {
        match r.trim().parse::<u32>() {
            Ok(k) if (1..=crate::wspaces::SLOTS).contains(&k) && !self.active_key.is_empty() => {
                let key = self.active_key.clone();
                Some(self.ws.at(&key, k))
            }
            _ => self.ws.named(r),
        }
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
        // A workspace rule wins over an output rule (as at placement), only while it holds; a
        // window not on a workspace (a floating dialog) keeps its output.
        let on_ws = self.ws.of(id).is_some();
        if crate::rules::late_output(&old, &new, on_ws) {
            let output = new.output.clone().unwrap_or_default();
            // A window on a workspace goes to the workspace that output shows; a floating dialog
            // only brings the output to the front.
            if crate::screens::show_output(self, &output) && on_ws && new.workspace.is_none() {
                if let Some(ws) = self.active_ws() {
                    self.move_to_ws(id, ws, self.focused == Some(id));
                }
            }
        }
        // As at placement: a floating dialog gets no workspace.
        if let Some(r) = new.workspace.as_deref().filter(|_| new.workspace != old.workspace && on_ws) {
            if let Some(ws) = self.ruled_ws(r) {
                self.move_to_ws(id, ws, self.focused == Some(id));
            }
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

    /// luneod's folder routing would move a window that a rule put on its workspace right after
    /// it opened: the rule wins for `rules::KEEP`.
    pub fn rule_keeps_ws(&self, id: u32) -> bool {
        self.win(id).is_some_and(|w| {
            (w.ruled.workspace.is_some() || w.ruled.output.is_some())
                && w.placed_at.is_some_and(|t| t.elapsed() < crate::rules::KEEP)
        })
    }
}

/// Directions as luneo_wm_v1 names them.
pub const DIRS: [(&str, (i32, i32)); 4] = [("l", (-1, 0)), ("r", (1, 0)), ("u", (0, -1)), ("d", (0, 1))];

pub fn dir(s: &str) -> Option<(i32, i32)> {
    DIRS.iter().find(|(n, _)| *n == s).map(|(_, d)| *d)
}
