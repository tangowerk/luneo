//! Windows in the world: where the stage (stage.rs) shows them, and the camera on the view an
//! output shows. A hidden app (and a dialog of one) is out of the space: not drawn, no input,
//! no frame callbacks; its client hears `suspended` (B-199 T5).

use smithay::desktop::{Window, layer_map_for_output};
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel;
use smithay::utils::{Logical, Point, Rectangle, SERIAL_COUNTER, Size};

use crate::camera::View;
use crate::state::Wm;

/// How long after it opened a window's own wish to be maximized doesn't count.
const OPENING: std::time::Duration = std::time::Duration::from_secs(1);

/// One toplevel window.
pub struct Win {
    pub id: u32,
    pub window: Window,
    /// Placed (its first commit came): on a workspace or floating.
    pub placed: bool,
    /// Dialogs and fixed-size windows float above the tiles, over the window they belong to.
    pub floating: bool,
    /// Top-left of a dialog floating over its parent in the world (floating apps lie above
    /// their view instead: `Stage::float_at`).
    pub float_at: Point<i32, Logical>,
    /// A dialog's parent window (dialogs are no apps: shown with their parent, moved with it).
    pub parent: Option<u32>,
    /// The parent's top-left when `float_at` was set (the dialog moves along when it changes).
    pub parent_at: Option<Point<i32, Logical>>,
    /// A dialog nobody moved yet: it stays centred over its parent (its own size may come late).
    /// A floating app: its size wasn't known when it was placed, its first frame centres it.
    pub centred: bool,
    /// Size luneo-wm gives a floating window (None: the client's own, dialogs).
    pub float_size: Option<(i32, i32)>,
    /// Covers the output where the camera shows it (W4).
    pub fullscreen: bool,
    /// Asked for fullscreen before its first commit.
    pub want_fullscreen: bool,
    /// Pseudo fullscreen (P1, pseudofs.rs): the app hears fullscreen, the window keeps its place.
    pub pseudo_fs: bool,
    /// An X window of a fixed size with a place (Wine games): it keeps that shape, as large as fits (`own_rect`).
    pub own: Option<(i32, i32)>,
    /// The resolution chosen for an X window (its own pixels; None: its place's size), shown as large as fits (squeeze.rs).
    pub draws: Option<(i32, i32)>,
    /// The shape its picture keeps in full screen (squeeze.rs; None: it fills the monitor).
    pub fs_shape: Option<(i32, i32)>,
    /// The black around it (render element).
    pub band: smithay::backend::renderer::element::Id,
    /// Fills its workspace's tiling area above the other tiles (A-07; never floating).
    pub maximized: bool,
    /// Asked for the focus without a valid xdg-activation token (A-07); cleared when focused.
    pub urgent: bool,
    /// Not shown (B-199): a hidden app, or a dialog of one; out of the space (not drawn, takes no
    /// input). The stage keeps its place in the list.
    pub hidden: bool,
    /// Where the camera looks at a fullscreen floating window (a tiled one its view's middle).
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
/// B-195, 2026-12-19). All of them change in one frame instead, a new window appears in it;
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

/// wl-copy and wl-paste: only luneod has data control (clipctl.rs), so they open an invisible 1x1 window
/// and take the keyboard for a moment to reach the clipboard. As an app of its own that window
/// took the focused half of a dual view and left the other half alone (Claude Code copies its
/// selection with wl-copy; 2026-12-22): it counts as a dialog of the focused window instead.
pub fn clipboard_helper(app_id: &str) -> bool {
    matches!(app_id, "io.github.bugaevc.wl-clipboard" | "wl-clipboard")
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
    /// The window at a world point, front to back as stacked, and where its surface tree's origin lies.
    pub fn window_under(&self, pos: Point<f64, Logical>) -> Option<(smithay::desktop::Window, Point<i32, Logical>)> {
        use smithay::desktop::space::SpaceElement;
        self.space.elements().rev().find_map(|e| {
            let loc = self.space.element_location(e)? - e.geometry().loc;
            if let Some(q) = self.win_by_window(e).and_then(|w| self.drawn_in(w)) {
                return q.pic.to_f64().contains(pos).then(|| (e.clone(), loc));
            }
            let bbox = e.bbox();
            let inside = Rectangle::new(bbox.loc + loc, bbox.size).to_f64().contains(pos);
            (inside && e.is_in_input_region(&(pos - loc.to_f64()))).then(|| (e.clone(), loc))
        })
    }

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

    /// Every monitor's strip, in desk order (top to bottom, then left to right).
    pub fn strips(&self) -> Vec<crate::stage::Strip> {
        let (rects, _) = crate::screens::layout(self);
        let mut v: Vec<((i32, i32), crate::stage::Strip)> = self
            .screens
            .iter()
            .zip(rects)
            .map(|(s, r)| {
                let mut z = layer_map_for_output(&s.output).non_exclusive_zone();
                if z.size.w <= 0 || z.size.h <= 0 {
                    let (w, h) = crate::screens::size_of(&s.output);
                    z = Rectangle::new((0, 0).into(), (w.max(1), h.max(1)).into());
                }
                let strip = crate::stage::Strip { key: crate::screens::key_of(&s.output), view: (z.size.w, z.size.h), y: 0.0 };
                ((r.loc.y, r.loc.x), strip)
            })
            .collect();
        v.sort_by_key(|(at, _)| *at);
        v.into_iter().map(|(_, s)| s).collect()
    }

    /// A tile of a dual view grows by dx px through the divider (grow_window, B-194; Super+−/+).
    pub fn grow_window(&mut self, id: u32, dx: i32, _dy: i32) {
        if self.stage.grow(id, dx as f64) {
            self.ws_dirty = true;
            self.relayout();
            self.save_ratios();
        }
    }

    /// A view's divider back to 50:50 (`reset_layout`, a double click on the divider).
    pub fn reset_split(&mut self, ws: u32) {
        if self.stage.set_ratio(ws, crate::stage::RATIO) {
            self.ws_dirty = true;
            self.relayout();
            self.save_ratios();
        }
    }

    /// The monitors' splits changed: they are kept for the next start (`key<TAB>ratio` lines,
    /// `$XDG_STATE_HOME/luneo/view-ratios`).
    pub fn save_ratios(&mut self) {
        if !std::mem::take(&mut self.stage.ratios_dirty) {
            return;
        }
        let Some(path) = state_path("view-ratios") else { return };
        let mut lines: Vec<String> =
            self.stage.ratios.iter().map(|(k, r)| format!("{}\t{r:.4}\n", k.replace(['\n', '\t'], " "))).collect();
        lines.sort();
        if let Err(e) = std::fs::write(&path, lines.concat()) {
            eprintln!("luneo-wm: {}: {e}", path.display());
        }
    }

    /// Whether a window is an app of the stage (not a dialog).
    pub fn is_app(&self, id: u32) -> bool {
        self.stage.app(id).is_some()
    }

    /// Whether the stage shows a window now: an app its view shows, a dialog with its parent.
    pub fn visible(&self, id: u32) -> bool {
        let mut id = id;
        // A dialog's parent may be a dialog itself (a short chain).
        for _ in 0..8 {
            // A parent that is gone (its dialog is an app of its own soon): shown.
            let Some(w) = self.win(id) else { return true };
            // A website app's tab it doesn't show (B-217).
            if self.stage.tab_owner(id).is_some() {
                return false;
            }
            if self.is_app(id) {
                return self.stage.shown(id);
            }
            match w.parent {
                Some(p) => id = p,
                None => return true,
            }
        }
        true
    }

    /// The window of app `app` that gets the keyboard: the one of its windows (the app or a
    /// dialog of it) focused last that is shown, else the app.
    pub fn focus_target(&self, app: u32) -> u32 {
        self.history
            .iter()
            .rev()
            .copied()
            .find(|id| self.app_of(*id) == Some(app) && self.win(*id).is_some_and(|w| w.placed && !w.hidden))
            .unwrap_or(app)
    }

    /// The app a window belongs to: itself, or a dialog's (grand)parent.
    pub fn app_of(&self, id: u32) -> Option<u32> {
        let mut id = id;
        for _ in 0..8 {
            if self.is_app(id) {
                return Some(id);
            }
            id = self.win(id)?.parent?;
        }
        None
    }

    /// The stage's places changed: they are kept for the next start (identities in place order,
    /// `$XDG_STATE_HOME/luneo/app-places`).
    pub fn save_places(&mut self) {
        if !std::mem::take(&mut self.stage.places_dirty) {
            return;
        }
        let Some(path) = places_path() else { return };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let text: String = self.stage.places.iter().map(|k| format!("{}\n", k.replace('\n', " "))).collect();
        if let Err(e) = std::fs::write(&path, text) {
            eprintln!("luneo-wm: {}: {e}", path.display());
        }
    }

    /// The places kept by `save_places` and the splits kept by `save_ratios`.
    pub fn load_places(&mut self) {
        let Some(path) = places_path() else { return };
        if let Ok(text) = std::fs::read_to_string(path) {
            self.stage.places = text.lines().filter(|l| !l.is_empty()).map(String::from).collect();
        }
        if let Some(text) = state_path("view-ratios").and_then(|p| std::fs::read_to_string(p).ok()) {
            self.stage.ratios = parse_ratios(&text);
        }
    }

    /// An app's identity (luneod's set_app_key): it takes that identity's place.
    pub fn set_app_key(&mut self, id: u32, key: &str) {
        let before: Vec<u32> = self.stage.apps.iter().map(|a| a.win).collect();
        self.stage.set_key(id, key);
        self.save_places();
        if self.stage.apps.iter().map(|a| a.win).ne(before) {
            self.apps_dirty = true;
            crate::proto::changed(self);
        }
    }

    /// A window becomes a dialog of `parent` (luneod, v30: a tab born from a tab lies over its
    /// app): it leaves the app list, its parent takes its place in the view, and it floats
    /// centred over the parent, shown and hidden with it, at `size` (0: the size it has).
    pub fn set_parent(&mut self, id: u32, parent: u32, size: (i32, i32)) {
        if id == parent || parent == 0 || self.win(parent).is_none() || self.win(id).is_none_or(|w| w.parent.is_some()) {
            return;
        }
        // Its parent's chain must not lead back to it.
        let mut p = Some(parent);
        while let Some(q) = p {
            if q == id {
                return;
            }
            p = self.win(q).and_then(|w| w.parent);
        }
        if let Some(v) = self.stage.app(id).and_then(|a| a.view) {
            self.stage.show(self.app_of(parent).unwrap_or(parent), v, false);
        }
        self.stage.remove(id);
        if let Some(w) = self.wins.iter_mut().find(|w| w.id == id) {
            w.parent = Some(parent);
            w.centred = true;
            w.parent_at = None;
            // Dialogs float (target(): at float_at, its own size).
            w.floating = true;
            w.float_size = (size.0 > 0 && size.1 > 0).then_some(size);
            w.maximized = false;
        }
        self.ws_dirty = true;
        self.apps_dirty = true;
        self.windows_dirty.insert(id);
        self.relayout();
        self.focus_id(id);
    }

    /// App `id` becomes a tab of the app with `group` (B-217, luneod v35); group 0: it leaves its
    /// app. The keyboard follows the tab shown when its app had it (or the new tab had it).
    pub fn set_tab(&mut self, id: u32, group: u32, show: bool) {
        let had = self.focused.and_then(|f| self.app_of(f));
        let owner = if group == 0 { self.stage.tab_owner(id) } else { self.app_of(group).or_else(|| self.stage.tab_owner(group)) };
        let changed = if group == 0 {
            let home = self.active_key.clone();
            self.stage.untab(id, &home)
        } else {
            self.stage.set_tab(id, group, show)
        };
        if !changed {
            return;
        }
        self.ws_dirty = true;
        self.apps_dirty = true;
        self.windows_dirty.insert(id);
        self.relayout();
        let shown = if group == 0 { owner } else { self.app_of(id).or(owner) };
        if let Some(s) = shown.filter(|_| had.is_some_and(|h| h == id || Some(h) == owner) || self.focused.is_none()) {
            let target = self.focus_target(s);
            self.focus_id(target);
        }
    }

    /// The app with hidden tab `id` shows it (B-217).
    pub fn show_tab(&mut self, id: u32) {
        let Some(old) = self.stage.tab_owner(id) else { return };
        let had = self.focused.and_then(|f| self.app_of(f)) == Some(old);
        if !self.stage.show_tab(id) {
            return;
        }
        self.ws_dirty = true;
        self.apps_dirty = true;
        self.windows_dirty.insert(id);
        self.windows_dirty.insert(old);
        self.relayout();
        if had {
            let target = self.focus_target(id);
            self.focus_id(target);
        }
    }

    /// An app moves to place n (1-based).
    pub fn move_place(&mut self, id: u32, n: u32) {
        self.stage.move_place(id, n as usize);
        self.save_places();
        self.apps_dirty = true;
        crate::proto::changed(self);
    }

    /// Two apps come side by side: one that is maximized from before (kitty asks for it at its start; alone it makes no
    /// difference) would cover the other. The newer wish counts; maximizing one of them later still works.
    fn new_pairs(&mut self) {
        let pair = |t: &[u32]| if let [a, b] = *t { Some([a.min(b), a.max(b)]) } else { None };
        let now: Vec<[u32; 2]> = self.stage.views.iter().filter_map(|v| pair(&v.tiles)).collect();
        for id in now.iter().filter(|p| !self.pairs.contains(p)).flatten() {
            if let Some(w) = self.wins.iter_mut().find(|w| w.id == *id && w.maximized) {
                w.maximized = false;
                self.windows_dirty.insert(*id);
            }
        }
        self.pairs = now;
    }

    /// Recomputes where every window lies, tells windows their size and moves them there.
    pub fn relayout(&mut self) {
        if self.output.is_none() {
            return;
        }
        self.new_pairs();
        let strips = self.strips();
        if self.active_key.is_empty() || !strips.iter().any(|s| s.key == self.active_key) {
            self.active_key = self.output.as_ref().map(crate::screens::key_of).unwrap_or_default();
        }
        let look = &self.conf.cur.look;
        self.stage.gaps = crate::stage::Gaps { inner: look.gap as f64, outer: look.gap_out as f64 };
        self.stage.single = crate::stage::Single {
            ratio: look.single_ratio().unwrap_or(0.0),
            min_aspect: look.single_min_aspect,
            margin: look.single_margin as f64,
        };
        let before: Vec<u32> = self.stage.views.iter().map(|v| v.id).collect();
        let mut moves = Vec::new();
        // Where each window was before (a change shows in one frame: `Held`).
        let was: Vec<Was> =
            self.wins.iter().map(|w| (w.id, self.space.element_location(&w.window), w.fullscreen, configured(&w.window))).collect();
        self.stage.layout(strips);
        if self.stage.views.iter().map(|v| v.id).ne(before) {
            self.ws_dirty = true;
        }
        // Apps the stage hides leave the space, those it shows come back (placed below).
        self.sync_hidden();
        // A dialog stays centred over its parent until it is moved, then moves with it (by the
        // parent's place this layout gives it).
        let parents: Vec<(u32, Rectangle<i32, Logical>)> = self
            .wins
            .iter()
            .filter(|w| w.placed && !w.hidden)
            .filter_map(|w| {
                let p = self.win(w.parent?)?;
                let (loc, size, _) = self.target(p)?;
                let size = size.map_or_else(|| p.window.geometry().size, Into::into);
                Some((w.id, Rectangle::new(loc, size)))
            })
            .collect();
        for (id, pr) in parents {
            if let Some(w) = self.wins.iter_mut().find(|w| w.id == id) {
                // The size it was given, before the client answered.
                let own = w.float_size.map_or_else(|| w.window.geometry().size, Into::into);
                if w.centred && own.w > 0 && own.h > 0 {
                    w.float_at = Point::from((pr.loc.x + (pr.size.w - own.w) / 2, pr.loc.y + (pr.size.h - own.h) / 2));
                } else if let Some(old) = w.parent_at.filter(|o| *o != pr.loc) {
                    w.float_at += pr.loc - old;
                }
                w.parent_at = Some(pr.loc);
            }
        }
        for w in &self.wins {
            if !w.placed || w.hidden || self.held == Some(w.id) {
                continue;
            }
            let Some((loc, size, tiled)) = self.target(w) else { continue };
            // A pseudo fullscreen app hears fullscreen at its place's size.
            let fullscreen = w.fullscreen || w.pseudo_fs;
            let maximized = w.maximized && !w.fullscreen;
            if let Some(x) = w.window.x11_surface() {
                let size = size.map_or(x.geometry().size, Into::into);
                crate::xwm::configure(self, x, Rectangle::new(loc, size), fullscreen, maximized);
                if let Some(old) = self.space.element_location(&w.window).filter(|o| *o != loc) {
                    moves.push((w.id, old, loc));
                }
                // Its picture may have another size at the same corner.
                if w.draws.is_some() {
                    self.places_dirty.insert(w.id);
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
        // Every camera on its own monitor's view (a monitor came or went).
        if let Some(v) = crate::screens::refit_parked(self) {
            self.jump(v);
        } else if let Some(v) = self.focus_view() {
            self.jump(v);
        }
        if self.stage.apps.iter().map(|a| (a.win, a.view)).ne(self.apps_sig.iter().copied()) {
            // A shown app moving to another view stays visible (sync_hidden doesn't mark it): its
            // window event carries the new view, clients would keep the old one.
            for a in &self.stage.apps {
                if !self.apps_sig.contains(&(a.win, a.view)) {
                    self.windows_dirty.insert(a.win);
                }
            }
            self.apps_sig = self.stage.apps.iter().map(|a| (a.win, a.view)).collect();
            self.apps_dirty = true;
            self.ws_dirty = true;
        }
        crate::divider::check(self);
        crate::proto::changed(self);
        self.schedule_redraw();
    }

    /// Windows the stage hides leave the space (their menus close, they lose the activated
    /// state and hear `suspended`); windows it shows again lose `hidden` (relayout maps them).
    fn sync_hidden(&mut self) {
        let change: Vec<(u32, bool)> = self
            .wins
            .iter()
            .filter(|w| w.placed)
            .filter_map(|w| {
                let hide = !self.visible(w.id);
                (hide != w.hidden).then_some((w.id, hide))
            })
            .collect();
        for (id, hide) in change {
            let Some(w) = self.wins.iter_mut().find(|w| w.id == id) else { continue };
            w.hidden = hide;
            let window = w.window.clone();
            self.windows_dirty.insert(id);
            if !hide {
                crate::xwm::shown(self, &window);
            }
            if let Some(t) = window.toplevel() {
                // A window a live view shows (PiP, live.rs) stays awake.
                let suspend = hide && !crate::live::shows_window(self, id);
                t.with_pending_state(|s| {
                    if suspend {
                        s.states.set(xdg_toplevel::State::Suspended);
                    } else {
                        s.states.unset(xdg_toplevel::State::Suspended);
                    }
                });
                if t.is_initial_configure_sent() && !hide {
                    // Shown again: relayout sends its configure with the place.
                } else if t.is_initial_configure_sent() {
                    t.send_pending_configure();
                }
            }
            if hide {
                crate::grab::cancel(self, Some(id));
                self.hide_popups(&window);
                if window.set_activated(false) {
                    crate::xwm::send_pending(&window);
                }
                // Frames it committed and that won't be shown now: discarded, not left hanging.
                crate::present::discard(self, &window);
                self.space.unmap_elem(&window);
                if self.focused == Some(id) {
                    self.focused = None;
                    self.focus_dirty = true;
                }
            }
        }
    }

    /// The place around a window that keeps its own size in it: drawn black.
    pub fn band(&self, w: &Win) -> Option<Rectangle<i32, Logical>> {
        if self.drawn_in(w).is_some() {
            return self.place_of(w);
        }
        if let Some(q) = self.squeeze(w) {
            return Some(q.full);
        }
        if w.own.is_none() || w.fullscreen || w.floating || w.hidden {
            return None;
        }
        self.place_of(w)
    }

    /// The place the stage gives an app (world).
    pub fn place_of(&self, w: &Win) -> Option<Rectangle<i32, Logical>> {
        let r = if w.maximized { self.stage.max_rect(w.id) } else { None }.or_else(|| self.stage.rect(w.id))?;
        Some(Rectangle::new((r.x as i32, r.y as i32).into(), (r.w as i32, r.h as i32).into()))
    }

    /// Where relayout puts a window: top-left, size (None: its own), tiled.
    fn target(&self, w: &Win) -> Option<(Point<i32, Logical>, Option<(i32, i32)>, bool)> {
        if w.fullscreen {
            let r = self.fullscreen_rect(w.id)?;
            Some((r.loc, Some((r.size.w, r.size.h)), false))
        } else if w.floating {
            // Pseudo fullscreen with the client's own size: that size, not one it picks.
            Some((self.float_loc(w), w.float_size.or(w.pseudo_fs.then_some(w.size)), false))
        } else {
            let maxed = if w.maximized { self.stage.max_rect(w.id) } else { None };
            let r = maxed.or_else(|| self.stage.rect(w.id))?;
            let place = Rectangle::new((r.x as i32, r.y as i32).into(), (r.w as i32, r.h as i32).into());
            if let Some(draws) = w.draws.filter(|_| w.own.is_none()) {
                let scale = crate::xwm::client_scale(self);
                let size = (draws.0 as f64 / scale, draws.1 as f64 / scale);
                let size = (size.0.round().max(1.0) as i32, size.1.round().max(1.0) as i32);
                return Some((own_rect(place, size).loc, Some(size), maxed.is_none()));
            }
            let r = w.own.map_or(place, |own| own_rect(place, own));
            Some((r.loc, Some((r.size.w, r.size.h)), maxed.is_none()))
        }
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
        if !self.wins.iter().any(|w| w.placed && !w.hidden && resized(w)) {
            return;
        }
        if crate::audit::on() {
            for w in self.wins.iter().filter(|w| w.placed && !w.hidden && resized(w)) {
                let old = was.iter().find(|x| x.0 == w.id).and_then(|x| x.3);
                eprintln!("luneo-wm: audit resize {} ({}) {:?} -> {:?}", w.id, w.app_id, old, configured(&w.window));
            }
        }
        let until = std::time::Instant::now() + hold_time();
        let mut any = false;
        let waits: Vec<u32> = self.wins.iter().filter(|w| resized(w)).map(|w| w.id).collect();
        for w in self.wins.iter_mut().filter(|w| w.placed && !w.hidden) {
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

    /// The view on the stage view the active output shows.
    pub fn focus_view(&self) -> Option<View> {
        let w = self.stage.view(self.ws_now?)?;
        Some(View { x: w.origin.0, y: w.origin.1 })
    }

    /// The view that shows a window: its app's (a dialog's parent's).
    pub fn view_of_win(&self, id: u32) -> Option<u32> {
        self.stage.id_of(self.app_of(id)?)
    }

    /// The world point a camera centres on for this window: its view's middle.
    pub fn view_point(&self, id: u32) -> Option<(f64, f64)> {
        let w = self.win(id)?;
        match (w.fullscreen, w.fs_at) {
            (true, Some(p)) => Some(p),
            _ => self.view_of_win(id).and_then(|v| self.stage.view(v)).map(|v| v.origin),
        }
    }

    /// Where a fullscreen window lies: exactly the output's rectangle when the camera looks at its
    /// view point (the same arithmetic as `apply_camera`). The output is the one its view lies
    /// on, not the active one.
    pub fn fullscreen_rect(&self, id: u32) -> Option<Rectangle<i32, Logical>> {
        let (x, y) = self.view_point(id)?;
        let shows = self.view_of_win(id).and_then(|i| crate::screens::screen_of_ws(self, i));
        let output = shows.and_then(|i| self.screens.get(i)).map(|s| &s.output).or(self.output.as_ref())?;
        let size = self.space.output_geometry(output)?.size;
        let z = layer_map_for_output(output).non_exclusive_zone();
        let loc = Point::from((
            (x - z.loc.x as f64 - z.size.w as f64 / 2.0).round() as i32,
            (y - z.loc.y as f64 - z.size.h as f64 / 2.0).round() as i32,
        ));
        Some(Rectangle::new(loc, size))
    }

    /// Top-left of a floating window: above its view (a floating app), or (dialogs) where it
    /// was put.
    pub fn float_loc(&self, w: &Win) -> Point<i32, Logical> {
        self.stage.float_at(w.id).map_or(w.float_at, |(x, y)| Point::from((x.round() as i32, y.round() as i32)))
    }

    /// The fullscreen window the output shows right now (camera at rest on it, the focused window,
    /// no map): drawn alone over everything but overlay layers. A single opaque surface here is
    /// what direct scanout (W5) can put on the primary plane.
    pub fn fullscreen_shown(&self) -> Option<&Win> {
        let w = self.focused.and_then(|id| self.win(id)).filter(|w| w.fullscreen && w.placed && w.held().is_none())?;
        let out = self.space.output_geometry(self.output.as_ref()?)?;
        let at = self.space.element_location(&w.window)?;
        // The window's geometry origin is where luneo-wm put it. With a dialog of its own above it isn't alone.
        let over = |d: &Win| crate::xwm::dialog_of(d, w) && self.space.element_bbox(&d.window).is_some_and(|b| b.overlaps(out));
        (at == out.loc && !self.wins.iter().any(over)).then_some(w)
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
            .filter(|w| w.maximized && w.placed && !w.hidden && !w.fullscreen && !w.floating)
            .map(|w| w.window.clone())
            .collect();
        for m in maxed {
            self.space.raise_element(&m, false);
        }
        let tile = focused.and_then(|id| self.win(id)).filter(|w| !w.floating && !w.fullscreen && !w.maximized);
        let ws_maxed = tile.is_some_and(|t| {
            let ws = self.stage.id_of(t.id);
            self.wins.iter().any(|w| w.maximized && self.stage.id_of(w.id) == ws)
        });
        if let Some(t) = tile.filter(|_| ws_maxed) {
            let t = t.window.clone();
            self.space.raise_element(&t, false);
        }
        let active_fs = focused.and_then(|id| self.win(id)).filter(|w| w.fullscreen).map(|w| w.window.clone());
        let floats: Vec<Window> = self
            .wins
            .iter()
            .filter(|w| w.floating && w.placed && !w.hidden && !w.fullscreen && Some(w.id) != focused)
            .map(|w| w.window.clone())
            .collect();
        for f in floats {
            self.space.raise_element(&f, false);
        }
        let focused_float =
            focused.and_then(|id| self.win(id)).filter(|w| w.floating && !w.fullscreen).map(|w| w.window.clone());
        if let Some(f) = focused_float {
            self.space.raise_element(&f, false);
            // Its dialogs stay above it: it may be waiting for their answer.
            let own: Vec<Window> = self
                .wins
                .iter()
                .filter(|d| d.parent.is_some() && d.parent == focused && d.floating && d.placed && !d.hidden && !d.fullscreen)
                .map(|d| d.window.clone())
                .collect();
            for d in own {
                self.space.raise_element(&d, false);
            }
        }
        if let Some(f) = active_fs {
            self.space.raise_element(&f, false);
            // Its own dialogs stay in sight: it may wait for their answer.
            let fs = self.win_by_window(&f);
            let own: Vec<Window> =
                self.wins.iter().filter(|d| fs.is_some_and(|f| crate::xwm::dialog_of(d, f))).map(|d| d.window.clone()).collect();
            for d in own {
                self.space.raise_element(&d, false);
            }
        }
        // X menus and tooltips above all.
        crate::xwm::raise_ors(self);
    }

    /// Floats an app above its view (1), puts it back into the view's tiles (0) or toggles (2).
    /// Dialogs always float.
    pub fn set_floating(&mut self, id: u32, state: u32) {
        let Some(w) = self.win(id).filter(|w| w.placed && !w.hidden) else { return };
        if !self.is_app(id) {
            return;
        }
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
            self.stage.float(id, (g.loc.x as f64, g.loc.y as f64));
            if let Some(w) = self.wins.iter_mut().find(|w| w.id == id) {
                w.floating = true;
                w.float_size = Some((g.size.w, g.size.h));
            }
        } else {
            self.stage.unfloat(id);
            // Stretched, a Wine game's picture would be too wide or too narrow, and Wine draws a title bar's height too little.
            let own = self.win(id).filter(|w| w.window.x11_surface().is_some()).and_then(|w| {
                let (min, max) = crate::xwm::min_max(&w.window);
                (min.w > 0 && min == max).then(|| geo.map(|g| (g.size.w, g.size.h))).flatten()
            });
            if let Some(w) = self.wins.iter_mut().find(|w| w.id == id) {
                w.own = own.or(w.own);
                w.floating = false;
                w.float_size = None;
            }
            if self.focused == Some(id) {
                self.stage.touch(id);
                self.focus_dirty = true;
            }
        }
        self.windows_dirty.insert(id);
        self.ws_dirty = true;
        self.relayout();
    }

    /// Whether a window may be maximized: a tile of a dual view.
    fn may_maximize(&self, w: &Win) -> bool {
        !w.floating && self.stage.tiled(w.id)
    }

    /// Maximized on (1), off (0) or toggled (2): the window fills its view's tiling area above
    /// the other tile. Returns whether the state changed (a configure with it is on its way then).
    pub fn set_maximized(&mut self, id: u32, state: u32) -> bool {
        let Some(w) = self.win(id).filter(|w| w.placed && !w.hidden) else { return false };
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

    /// The client itself asks to be maximized. Right after it opened that is a memory of its last run, not a wish of now
    /// (kitty, milliseconds after its first picture): beside another app it would cover it (B-224).
    pub fn wish_maximized(&mut self, id: u32) -> bool {
        let opening = self.win(id).and_then(|w| w.placed_at).is_some_and(|t| t.elapsed() < OPENING);
        !opening && self.set_maximized(id, 1)
    }

    /// Hidden on (1), shown (0) or toggled (2) (luneo_wm_v1 set_minimized, an app's own
    /// minimize): a hidden app leaves its view, which shows the most recently used hidden app
    /// (B-199 Q18); shown, it comes onto the active monitor (in place of the focused half), with
    /// the focus. A dialog stands for its app.
    pub fn set_minimized(&mut self, id: u32, state: u32) {
        let Some(app) = self.app_of(id) else { return };
        let on = match state {
            0 => false,
            1 => true,
            _ => self.stage.shown(app),
        };
        if on != self.stage.shown(app) {
            return;
        }
        if on {
            let view = self.stage.id_of(app);
            let was_focused = self.focused.and_then(|f| self.app_of(f)) == Some(app);
            self.stage.hide(app);
            self.ws_dirty = true;
            self.relayout();
            if was_focused {
                self.focus_front(view);
            }
        } else {
            self.show_app(app, None, false);
        }
        // The pointer finds what lies under it now (not the hidden window, or the one back).
        if self.drag.is_none() {
            let screen = self.pointer_screen;
            crate::input::pointer_to(self, screen, self.start.elapsed().as_millis() as u32);
        }
        crate::proto::changed(self);
        self.schedule_redraw();
    }

    /// The keyboard goes to the front app of view `view` (none: it leaves the windows), unless a
    /// layer (palette, panel) holds it: then only the window it comes back to changes.
    pub fn focus_front(&mut self, view: Option<u32>) {
        let next = view
            .and_then(|v| self.stage.view(v))
            .and_then(|v| v.front(&self.stage.apps))
            .map(|a| self.focus_target(a))
            .or_else(|| self.next_focus(view))
            .and_then(|id| self.win(id))
            .map(|w| w.window.clone());
        if self.keyboard_on_layer() {
            self.focus_window_keep_keyboard(next);
        } else {
            self.focus_window(next, SERIAL_COUNTER.next_serial());
        }
    }

    /// Shows app `id` on the monitor `output` names (None: the active one): in place of the
    /// focused half, or `beside` it as a dual view. It gets the focus. Shown on another monitor,
    /// it moves here (Q10); the monitor it left shows its most recent hidden app.
    pub fn show_app(&mut self, id: u32, output: Option<&str>, beside: bool) {
        // A hidden tab: its app shows it.
        self.stage.show_tab(id);
        let Some(app) = self.app_of(id) else { return };
        if let Some(name) = output.filter(|n| !n.is_empty()) {
            let Some(i) = self.screens.iter().position(|s| s.output.name() == name) else { return };
            crate::screens::set_active(self, i);
        }
        crate::screens::to_active(self);
        let Some(view) = self.active_ws() else { return };
        self.stage.show(app, view, beside);
        self.ws_dirty = true;
        self.relayout();
        // A dialog asked: it gets the focus with its app; else the app's window focused last.
        let target = if id != app && self.win(id).is_some_and(|w| !w.hidden) { id } else { self.focus_target(app) };
        self.focus_id(target);
    }

    /// No window is hidden for luneo-wm alone: every app is in its list (Super+1–9). Kept for
    /// set_minimized with window 0 and state 0: the app hidden last comes back.
    pub fn last_minimized(&self) -> Option<u32> {
        self.stage.apps.iter().filter(|a| a.view.is_none()).max_by_key(|a| a.used).map(|a| a.win)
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
        if self.stage.floating(id) {
            self.stage.move_float(id, (at.0 as f64, at.1 as f64));
        }
        if let Some(w) = self.wins.iter_mut().find(|w| w.id == id) {
            // A dialog keeps its place on the Win.
            w.float_at = Point::from(at);
            w.centred = false;
            if let Some((sw, sh)) = size {
                w.float_size = Some((sw.max(1), sh.max(1)));
            }
        }
        self.places_dirty.insert(id);
        self.relayout();
    }

    /// Fullscreen on (1), off (0) or toggled (2): the window covers the output its view lies on;
    /// the camera doesn't move for it.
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
        let fs_shape = if on { crate::squeeze::shape_of(self, w) } else { w.fs_shape };
        let held = self.space.element_location(&w.window).map(|loc| Held {
            loc: Some(loc),
            framed: !w.fullscreen,
            wait: true,
            until: std::time::Instant::now() + hold_time(),
        });
        // Every window goes fullscreen on its view's monitor (view_point).
        let fs_at: Option<(f64, f64)> = None;
        if let Some(w) = self.wins.iter_mut().find(|w| w.id == id) {
            w.fullscreen = on;
            w.want_fullscreen = false;
            w.pseudo_fs &= !on;
            w.fs_at = fs_at;
            w.before_fs = before_fs;
            w.fs_shape = fs_shape;
            w.held = held;
        }
        if held.is_some() {
            self.hold_timer();
        }
        self.windows_dirty.insert(id);
        self.relayout();
        self.schedule_redraw();
    }

    /// The camera goes to `to` at once (no animation).
    pub fn jump(&mut self, to: View) {
        let moved = self.camera.view != to;
        self.camera.set(to);
        self.apply_camera();
        if moved {
            let screen = self.pointer_screen;
            let after = self.output.as_ref().and_then(|o| self.space.output_geometry(o)).map(|g| g.loc).unwrap_or_default();
            if self.drag.is_none() {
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

    /// Puts the output where the camera looks (the output's place in the space).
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
        // X windows hear where they show now.
        crate::xwm::sync(self);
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

    /// Bookkeeping when the keyboard goes to a window: focus history, the app's use, the monitor
    /// that shows it.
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
        // The window's monitor becomes the active one.
        crate::screens::follow_focus(self, id);
        if let Some(app) = self.app_of(id) {
            self.stage.touch(app);
            self.apps_dirty = true;
        }
        if let Some(v) = self.view_of_win(id).filter(|v| Some(*v) != self.ws_now) {
            self.ws_now = Some(v);
            self.ws_dirty = true;
            if let Some(v) = self.focus_view() {
                self.jump(v);
            }
        }
        crate::proto::changed(self);
    }

    /// The window to focus after one in view `ws` went: the latest one shown there, else the
    /// latest shown anywhere.
    pub fn next_focus(&self, ws: Option<u32>) -> Option<u32> {
        let shown = |id: &&u32| self.win(**id).is_some_and(|w| !w.hidden && w.placed);
        self.history
            .iter()
            .rev()
            .filter(shown)
            .find(|id| ws.is_some() && self.view_of_win(**id) == ws)
            .or_else(|| self.history.iter().rev().filter(shown).next())
            .copied()
    }

    /// The view the active monitor shows.
    pub fn active_ws(&mut self) -> Option<u32> {
        if let Some(w) = self.ws_now.filter(|w| self.stage.view(*w).is_some()) {
            return Some(w);
        }
        let v = self.stage.view_on(&self.active_key).map(|v| v.id);
        if v.is_some() {
            self.ws_now = v;
        }
        v
    }

    /// View `ws`'s monitor becomes the active one, its front app gets the keyboard (none: the
    /// keyboard leaves the windows).
    pub fn show_ws(&mut self, ws: u32) {
        let Some(v) = self.stage.view(ws) else { return };
        let front = v.front(&self.stage.apps).map(|a| self.focus_target(a));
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

    /// An app gets the focus: shown somewhere, its monitor becomes the active one; hidden, it
    /// comes onto the active monitor (Super+1–9, Super+Tab, Alt+Tab, the app list).
    pub fn activate_app(&mut self, id: u32) {
        if self.stage.shown(id) {
            let t = self.focus_target(id);
            self.focus_id(t);
        } else {
            self.show_app(id, None, false);
        }
    }

    /// The focused app (a dialog's app).
    fn focused_app(&self) -> Option<u32> {
        self.focused.and_then(|f| self.app_of(f))
    }

    /// Focus moves (luneo_wm_v1 go): l r the other half of a dual view; N the app in place N;
    /// next/prev the app after/before the focused one in the list; last the app used before;
    /// cycle/cycle_prev through the apps by use (Alt+Tab).
    pub fn go(&mut self, target: &str) {
        if let Some((dx, _)) = dir(target) {
            let Some(cur) = self.focused_app() else { return };
            if let Some(t) = self.stage.toward(cur, dx) {
                self.focus_id(t);
            }
            return;
        }
        crate::screens::to_active(self);
        if let Ok(k) = target.parse::<usize>() {
            if let Some(id) = self.stage.at_place(k) {
                self.activate_app(id);
            }
            return;
        }
        let n = self.stage.apps.len();
        if n == 0 {
            return;
        }
        let cur = self.focused_app();
        let id = match target {
            "next" | "prev" => {
                let at = cur.and_then(|c| self.stage.apps.iter().position(|a| a.win == c));
                let i = match (target, at) {
                    ("next", Some(i)) => (i + 1) % n,
                    ("next", None) => 0,
                    (_, Some(i)) => (i + n - 1) % n,
                    (_, None) => n - 1,
                };
                self.stage.apps[i].win
            }
            "last" | "cycle" | "cycle_prev" => {
                let order = self.stage.by_use();
                let at = cur.and_then(|c| order.iter().position(|w| *w == c)).unwrap_or(0);
                let i = match target {
                    "cycle_prev" => (at + n - 1) % n,
                    _ if cur.is_none() => 0,
                    _ => (at + 1) % n,
                };
                order[i]
            }
            _ => return,
        };
        if Some(id) != cur {
            self.activate_app(id);
        }
    }

    /// The halves of the focused app's dual view change sides (l, r).
    pub fn swap(&mut self, to: &str) {
        if !matches!(to, "l" | "r") {
            return;
        }
        let Some(v) = self.focused_app().and_then(|a| self.stage.id_of(a)) else { return };
        if self.stage.swap(v) {
            self.ws_dirty = true;
            self.relayout();
        }
    }

    /// View `vid`'s dual view ends with `keep` alone (the divider's ×, the divider pushed to an
    /// edge); it gets the focus.
    pub fn keep_alone(&mut self, vid: u32, keep: u32) {
        if !self.stage.keep_alone(vid, keep) {
            return;
        }
        self.ws_dirty = true;
        self.relayout();
        self.focus_id(keep);
    }

    /// Dual view on (1), off (0) or toggled (2) on the active monitor (Super+D).
    pub fn set_dual(&mut self, state: u32) {
        let Some(v) = self.active_ws() else { return };
        let focused = self.focused_app();
        if !self.stage.set_dual(v, state) {
            return;
        }
        self.ws_dirty = true;
        self.relayout();
        // The new half gets the focus (on); off, the focus stays with the app left.
        let front = self.stage.view(v).and_then(|v| if v.dual() { v.tiles.get(1).copied() } else { v.tiles.first().copied() });
        match front {
            Some(f) if focused.is_none_or(|a| !self.stage.shown(a)) || self.stage.view(v).is_some_and(|v| v.dual()) => {
                self.focus_id(f)
            }
            _ => {}
        }
    }

    /// The start page on (1), off (0) or toggled (2) on `output` (empty: the active monitor;
    /// B-199 step 2). On, that monitor's apps are hidden and the keyboard leaves the windows
    /// (luneod's start page takes it); off, they come back and the front one gets the keyboard.
    pub fn set_start(&mut self, output: Option<&str>, state: u32) {
        // A named monitor's own view: `active_ws` may still be the monitor active before (a start
        // page left on there, 2026-12-19). Turning one off leaves the active monitor as it is.
        let named = match output.filter(|n| !n.is_empty()) {
            Some(name) => {
                let Some(i) = self.screens.iter().position(|s| s.output.name() == name) else { return };
                if state != 0 {
                    crate::screens::set_active(self, i);
                }
                let key = crate::screens::key_of(&self.screens[i].output);
                Some(self.stage.view_on(&key).map(|v| v.id))
            }
            None => None,
        };
        let Some(v) = named.unwrap_or_else(|| self.active_ws()) else { return };
        let active = self.active_ws() == Some(v);
        let on = match state {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        };
        if !self.stage.set_start(v, on) {
            return;
        }
        self.ws_dirty = true;
        self.relayout();
        // Off on another monitor (the start page moved to the active one): its apps come back
        // there, the keyboard and the pointer stay.
        if on != Some(false) || active {
            self.show_ws(v);
        }
    }

    /// Shows app `id` in view `target` (its monitor's); `follow`: the focus goes with it.
    pub fn move_to_ws(&mut self, id: u32, target: u32, follow: bool) {
        let Some(app) = self.app_of(id) else { return };
        if self.stage.view(target).is_none() || self.stage.id_of(app) == Some(target) {
            return;
        }
        let from = self.stage.id_of(app);
        self.stage.show(app, target, false);
        self.windows_dirty.insert(app);
        self.ws_dirty = true;
        self.relayout();
        if follow {
            self.show_ws(target);
            self.focus_id(app);
        } else if self.focused_app() == Some(app) {
            self.focus_front(from);
        }
    }

    /// The window a clipboard helper's belongs to: the focused one, else the active view's front app.
    fn helper_parent(&mut self) -> Option<u32> {
        if self.focused.is_some() {
            return self.focused;
        }
        let v = self.active_ws()?;
        self.stage.view(v)?.front(&self.stage.apps)
    }

    /// A floating app's own size is known now: into the middle of its view.
    pub fn centre_app(&mut self, id: u32) {
        let Some(w) = self.wins.iter_mut().find(|w| w.id == id) else { return };
        w.centred = false;
        let (sw, sh) = w.size;
        if self.stage.float_at(id).is_some() {
            let o = self.stage.view_of(id).map_or((0.0, 0.0), |v| v.origin);
            self.stage.float(id, (o.0 - sw as f64 / 2.0, o.1 - sh as f64 / 2.0));
        }
    }

    /// A new toplevel's first commit: a dialog (a window with a parent) floats over its parent;
    /// everything else is a new app, shown at once on the active monitor (B-199 Q17; a window
    /// rule's output first makes that monitor the active one), in place of the focused half.
    pub fn place_new(&mut self, id: u32) {
        let Some(w) = self.win(id) else { return };
        let window = w.window.clone();
        let (min, max) = crate::xwm::min_max(&window);
        let fixed = min.w > 0 && min == max;
        let (app_id, title) = crate::xwm::names(&window);
        let helper = clipboard_helper(&app_id);
        let parent = crate::xwm::parent_id(self, &window)
            .or_else(|| if helper { self.helper_parent() } else { None })
            .filter(|p| self.win(*p).is_some_and(|w| w.placed));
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
        let dialog = parent.is_some();
        // One that opens minimized is in the list, but takes neither the view nor the keyboard.
        let iconic = !dialog && crate::xwm::opens_iconic(&window);
        // Fixed-size windows and X dialogs without a parent float as apps of their own.
        let floating = fx.floating.unwrap_or(dialog || helper || fixed || crate::xwm::x_dialog(&window));
        let shown = !iconic
            && fx.output.is_some()
            && crate::screens::show_output(self, fx.output.as_deref().unwrap_or_default());
        if !shown && !dialog && !iconic {
            crate::screens::to_active(self);
        }
        let size = || {
            let s = if fixed { min } else { own_size() };
            let s = fx.size.map(Into::into).unwrap_or(s);
            if s.w > 0 { s } else { (640, 480).into() }
        };
        let unsized_float = floating && !fixed && fx.size.is_none() && own_size().w == 0;
        let parent_geo = parent.and_then(|a| self.win(a)).and_then(|a| self.space.element_geometry(&a.window));
        let float_at = if dialog {
            // Centred over the window it belongs to.
            let size = size();
            let center = parent_geo
                .map(|g| g.loc.to_f64() + g.size.to_f64().downscale(2.0))
                .unwrap_or_else(|| (self.camera.view.x, self.camera.view.y).into());
            Point::from(((center.x - size.w as f64 / 2.0) as i32, (center.y - size.h as f64 / 2.0) as i32))
        } else {
            Point::default()
        };
        if !dialog {
            let home = self.active_key.clone();
            self.stage.add(id, "", &home);
            if let Some(v) = self.active_ws().filter(|_| !iconic) {
                if floating {
                    // Above its view in the middle, at its own (or the rule's) size.
                    let size = size();
                    let o = self.stage.view(v).map_or((0.0, 0.0), |v| v.origin);
                    self.stage.show_floating(id, v, (o.0 - size.w as f64 / 2.0, o.1 - size.h as f64 / 2.0));
                } else {
                    self.stage.show(id, v, false);
                }
            }
            self.ws_dirty = true;
            self.apps_dirty = true;
        }
        if let Some(w) = self.wins.iter_mut().find(|w| w.id == id) {
            w.placed = true;
            w.floating = floating;
            w.float_at = float_at;
            w.parent = parent;
            w.parent_at = parent_geo.map(|g| g.loc);
            w.centred = dialog || unsized_float;
            if floating {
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
        self.windows_dirty.insert(id);
        let want_fs = !iconic && self.win(id).is_some_and(|w| w.want_fullscreen);
        if let Some(w) = self.wins.iter_mut().find(|w| w.id == id) {
            w.want_fullscreen = false;
        }
        if want_fs {
            self.app_fullscreen(id, true);
            if fx.fullscreen != Some(true) {
                self.fills_monitor(id);
            }
        }
        if iconic {
            crate::xwm::iconified(self, &window);
        } else {
            crate::look::mapped(self, id);
        }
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
        // An app goes to the monitor an output rule names now (a dialog stays with its parent).
        let app = self.is_app(id);
        if app && crate::rules::late_output(&old, &new) {
            let output = new.output.clone().unwrap_or_default();
            let i = self.screens.iter().position(|s| crate::screens::output_named(&s.output, &output));
            let view = i.and_then(|i| self.stage.view_on(&crate::screens::key_of(&self.screens[i].output))).map(|v| v.id);
            if let (Some(v), true) = (view, app) {
                self.move_to_ws(id, v, self.focused == Some(id));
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
}

/// A window of size `own` in the middle of its place: as large as fits, with the same shape.
pub fn own_rect(place: Rectangle<i32, Logical>, own: (i32, i32)) -> Rectangle<i32, Logical> {
    let k = (place.size.w as f64 / own.0.max(1) as f64).min(place.size.h as f64 / own.1.max(1) as f64);
    let size = Size::<i32, Logical>::from(((own.0 as f64 * k).round().max(1.0) as i32, (own.1 as f64 * k).round().max(1.0) as i32));
    Rectangle::new((place.loc.x + (place.size.w - size.w) / 2, place.loc.y + (place.size.h - size.h) / 2).into(), size)
}

/// Where the stage's places are kept.
fn places_path() -> Option<std::path::PathBuf> {
    state_path("app-places")
}

/// `$XDG_STATE_HOME/luneo/<name>` (its folder made).
fn state_path(name: &str) -> Option<std::path::PathBuf> {
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".local/state")))?;
    let dir = base.join("luneo");
    let _ = std::fs::create_dir_all(&dir);
    Some(dir.join(name))
}

/// `key<TAB>ratio` lines (`save_ratios`); others are skipped.
fn parse_ratios(text: &str) -> std::collections::HashMap<String, f64> {
    text.lines()
        .filter_map(|l| {
            let (k, r) = l.rsplit_once('\t')?;
            let r: f64 = r.trim().parse().ok().filter(|r: &f64| r.is_finite())?;
            Some((k.to_string(), r))
        })
        .collect()
}

/// Directions as luneo_wm_v1 names them.
pub const DIRS: [(&str, (i32, i32)); 4] = [("l", (-1, 0)), ("r", (1, 0)), ("u", (0, -1)), ("d", (0, 1))];

pub fn dir(s: &str) -> Option<(i32, i32)> {
    DIRS.iter().find(|(n, _)| *n == s).map(|(_, d)| *d)
}

#[cfg(test)]
mod own_tests {
    use super::*;

    #[test]
    fn a_fixed_window_keeps_its_shape() {
        let place = |w, h| Rectangle::<i32, Logical>::new((-100, 50).into(), (w, h).into());
        // Larger: black only above and below.
        assert_eq!(own_rect(place(1920, 1280), (640, 360)), Rectangle::new((-100, 150).into(), (1920, 1080).into()));
        // Half a monitor: smaller, not squeezed.
        assert_eq!(own_rect(place(960, 1080), (1280, 720)), Rectangle::new((-100, 320).into(), (960, 540).into()));
    }
}
