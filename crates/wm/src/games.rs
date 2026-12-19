//! Protocols games and their runtimes use (W10b, SPEC "W10 Gaming"):
//! - wp-fifo and wp-commit-timing: Mesa's Wayland WSI paces FIFO presentation with them (a game
//!   under Proton's Wayland driver, a native Vulkan game). luneo-wm releases a surface's barrier
//!   and its due commit timers when it sends the surface's frame callbacks: after the vblank of
//!   the output that shows it, else (no output shows it) about once a second. When nothing draws
//!   at all (an idle desktop sends no frame callbacks), a timer armed by a commit that set a
//!   barrier releases them after a second, so a hidden game never waits for ever. A commit that
//!   waits (on a barrier or a commit timer) applies only once released, so nothing draws for it
//!   until then: when a client asks for such a commit, a check two refreshes later releases what
//!   a shown surface waits on if no frame pass reached it meanwhile (`soon_pass`; surfaces that
//!   draw all the time keep their frame pass pacing). Without it Guppy (wgpu, Mesa FIFO: every
//!   present sets a commit timer) froze on the first key after an idle second (2026-12-19).
//! - wp-content-type: a window says it shows a game (luneod's game mode, window_flags FLAG_GAME).
//! - xdg-toplevel-icon: Wine and Proton set the game's icon (kept with the surface; nothing reads
//!   it yet).
//! - wp-pointer-warp: a game moves the pointer within its own surface (back to the centre after
//!   a menu).

use std::cell::Cell;
use std::time::{Duration, Instant};

use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::reexports::wayland_protocols::wp::content_type::v1::server::wp_content_type_v1;
use smithay::reexports::wayland_protocols::wp::pointer_warp::v1::server::wp_pointer_warp_v1::{self, WpPointerWarpV1};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource};
use smithay::utils::{Clock, Logical, Monotonic, Point, Time};
use smithay::wayland::commit_timing::{CommitTimerBarrierStateUserData, CommitTimingManagerState};
use smithay::wayland::compositor::{CompositorHandler, TraversalAction, with_states, with_surface_tree_downward};
use smithay::wayland::content_type::{ContentTypeState, ContentTypeSurfaceCachedState};
use smithay::wayland::fifo::{FifoBarrierCachedState, FifoManagerState};
use smithay::wayland::xdg_toplevel_icon::{XdgToplevelIconHandler, XdgToplevelIconManager};

use crate::state::Wm;

/// Surfaces no output shows get their barriers released this often (as their frame callbacks).
const HIDDEN: Duration = Duration::from_millis(995);
/// After a waiting commit request, a shown surface no frame pass reached for this long is
/// released (two 60 Hz refreshes: a pass usually comes first).
const SOON: Duration = Duration::from_micros(33_334);

pub struct Games {
    _fifo: FifoManagerState,
    _timing: CommitTimingManagerState,
    _content: ContentTypeState,
    _icons: XdgToplevelIconManager,
    /// When frame callbacks went out last (any output).
    last_pass: Instant,
    /// The idle timer is armed.
    armed: bool,
    /// The soon timer is armed.
    soon_armed: bool,
}

impl Games {
    pub fn new(dh: &DisplayHandle) -> Games {
        dh.create_global::<Wm, WpPointerWarpV1, _>(1, ());
        Games {
            _fifo: FifoManagerState::new::<Wm>(dh),
            _timing: CommitTimingManagerState::new::<Wm>(dh),
            _content: ContentTypeState::new::<Wm>(dh),
            _icons: XdgToplevelIconManager::new::<Wm>(dh),
            last_pass: Instant::now(),
            armed: false,
            soon_armed: false,
        }
    }
}

/// When a surface's barriers were released last while no output showed it.
struct LastHidden(Cell<Duration>);

/// When a frame pass last reached a root surface (shown).
struct LastPass(Cell<Duration>);

/// What one round of frame callbacks released: their clients hear `blocker_cleared` in `flush`.
#[derive(Default)]
pub struct Released {
    clients: Vec<Client>,
    /// When the frame that follows reaches the screen (commit timers up to it are due).
    next: Option<Time<Monotonic>>,
}

impl Released {
    /// `refresh`: the output's refresh period (the next frame is about one away).
    pub fn new(refresh: Duration) -> Released {
        Released { clients: Vec::new(), next: Some(Clock::<Monotonic>::new().now() + refresh) }
    }

    /// The refresh period of an output's current mode (60 Hz when unknown).
    pub fn for_output(output: &smithay::output::Output) -> Released {
        let mhz = output.current_mode().map_or(60_000, |m| m.refresh).max(1_000);
        Released::new(Duration::from_nanos(1_000_000_000_000 / mhz as u64))
    }

    /// Releases the fifo barriers and the due commit timers of `root`'s surface tree. `seen`: an
    /// output shows it this refresh; else only once per `HIDDEN`. `now`: luneo-wm's clock (as for
    /// frame callbacks).
    pub fn tree(&mut self, root: &WlSurface, now: Duration, seen: bool) {
        if seen {
            with_states(root, |s| {
                s.data_map.insert_if_missing(|| LastPass(Cell::new(Duration::ZERO)));
                s.data_map.get::<LastPass>().expect("just inserted").0.set(now);
            });
        }
        let next = self.next.unwrap_or_else(|| Clock::<Monotonic>::new().now());
        let mut any = false;
        with_surface_tree_downward(
            root,
            (),
            |_, _, _| TraversalAction::DoChildren(()),
            |_, states, _| {
                if !seen {
                    states.data_map.insert_if_missing(|| LastHidden(Cell::new(Duration::ZERO)));
                    let last = states.data_map.get::<LastHidden>().expect("just inserted");
                    if now.saturating_sub(last.0.get()) < HIDDEN {
                        return;
                    }
                    last.0.set(now);
                }
                if let Some(b) = states.cached_state.get::<FifoBarrierCachedState>().current().barrier.take() {
                    b.signal();
                    any = true;
                }
                if let Some(t) = states.data_map.get::<CommitTimerBarrierStateUserData>() {
                    if t.lock().unwrap().signal_until(next) {
                        any = true;
                    }
                }
            },
            |_, _, _| true,
        );
        if any {
            if let Some(c) = root.client().filter(|c| !self.clients.contains(c)) {
                self.clients.push(c);
            }
        }
    }

    /// The clients whose commits waited on what was released go on.
    pub fn flush(self, wm: &mut Wm) {
        wm.games.last_pass = Instant::now();
        self.flush_quiet(wm);
    }

    /// As `flush`, but no frame pass (the idle timer still counts from the last real one).
    fn flush_quiet(self, wm: &mut Wm) {
        let dh = wm.dh.clone();
        for c in self.clients {
            wm.client_compositor_state(&c).blocker_cleared(wm, &dh);
        }
    }
}

/// A new surface: its commit requests are watched (`pre_commit`).
pub fn new_surface(surface: &WlSurface) {
    smithay::wayland::compositor::add_pre_commit_hook::<Wm, _>(surface, |wm, _dh, surface| pre_commit(wm, surface));
}

/// A client asks for a commit. If the surface waits on a barrier or uses commit timers, this commit
/// may be held back until released: make sure a pass comes soon and, for hidden surfaces, the
/// idle one.
fn pre_commit(wm: &mut Wm, surface: &WlSurface) {
    if !waits(surface) {
        return;
    }
    arm_idle(wm);
    if wm.games.soon_armed {
        return;
    }
    wm.games.soon_armed = true;
    let r = wm.handle.insert_source(Timer::from_duration(SOON), |_, _, wm| {
        wm.games.soon_armed = false;
        // Not skipped after a frame pass: that may have been another output's.
        soon_pass(wm);
        TimeoutAction::Drop
    });
    if r.is_err() {
        wm.games.soon_armed = false;
    }
}

/// No frame pass for a refresh after a waiting commit request: what shown surfaces wait on is
/// released as a frame pass would (hidden ones once per `HIDDEN`).
fn soon_pass(wm: &mut Wm) {
    let now = wm.start.elapsed();
    let mut released = Released::new(SOON);
    let mut roots: Vec<(WlSurface, bool)> = Vec::new();
    for w in &wm.wins {
        let Some(s) = w.surface() else { continue };
        let seen = wm.space.element_bbox(&w.window).is_some_and(|b| {
            wm.screens.iter().filter_map(|o| wm.space.output_geometry(&o.output)).any(|g| g.overlaps(b))
        });
        roots.push((s, seen));
    }
    roots.extend(crate::worldsurf::surfaces(wm).into_iter().map(|s| (s, false)));
    roots.extend(crate::vout::window_surfaces(wm).into_iter().map(|s| (s, true)));
    for (r, seen) in &roots {
        // A frame pass reached it lately: its output paces it.
        let last = with_states(r, |s| s.data_map.get::<LastPass>().map(|l| l.0.get()));
        if *seen && last.is_some_and(|l| now.saturating_sub(l) < SOON) {
            continue;
        }
        released.tree(r, now, *seen);
    }
    released.flush_quiet(wm);
}

/// A surface committed: if it set a fifo barrier or holds a commit timer, the idle timer makes
/// sure it is released even when nothing draws.
pub fn surface_committed(wm: &mut Wm, surface: &WlSurface) {
    if waits(surface) {
        arm_idle(wm);
    }
}

fn arm_idle(wm: &mut Wm) {
    if wm.games.armed {
        return;
    }
    wm.games.armed = true;
    let _ = wm.handle.insert_source(Timer::from_duration(HIDDEN), |_, _, wm| {
        wm.games.armed = false;
        if wm.games.last_pass.elapsed() >= HIDDEN - Duration::from_millis(100) {
            idle_pass(wm);
        }
        TimeoutAction::Drop
    });
}

/// The surface set a fifo barrier or uses commit timers (its next commit may wait on either:
/// that commit isn't applied yet, so this one arms the timer).
fn waits(surface: &WlSurface) -> bool {
    with_states(surface, |s| {
        s.cached_state.get::<FifoBarrierCachedState>().current().barrier.is_some()
            || s.data_map.get::<CommitTimerBarrierStateUserData>().is_some()
    })
}

/// No frame callbacks went out for a second: every window and world surface is released as a
/// hidden one (at most once per `HIDDEN` each).
fn idle_pass(wm: &mut Wm) {
    let now = wm.start.elapsed();
    let mut released = Released::new(HIDDEN);
    let mut roots: Vec<WlSurface> = wm.wins.iter().filter_map(|w| w.surface()).collect();
    roots.extend(crate::worldsurf::surfaces(wm));
    for r in &roots {
        released.tree(r, now, false);
    }
    released.flush(wm);
}

/// The content type a surface's current state names "game".
pub fn is_game(surface: &WlSurface) -> bool {
    with_states(surface, |s| {
        *s.cached_state.get::<ContentTypeSurfaceCachedState>().current().content_type() == wp_content_type_v1::Type::Game
    })
}

/// A window's root surface committed: a changed content type goes out with its window_flags.
pub fn committed(wm: &mut Wm, root: &WlSurface) {
    let Some(w) = wm.wins.iter_mut().find(|w| w.surface().as_ref() == Some(root)) else { return };
    let game = is_game(root);
    if w.game == game {
        return;
    }
    w.game = game;
    if w.placed {
        let id = w.id;
        wm.windows_dirty.insert(id);
        wm.pseudo_became_game(id);
        crate::proto::changed(wm);
    }
}

smithay::delegate_fifo!(Wm);
smithay::delegate_commit_timing!(Wm);
smithay::delegate_content_type!(Wm);
smithay::delegate_xdg_toplevel_icon!(Wm);

impl XdgToplevelIconHandler for Wm {}

impl GlobalDispatch<WpPointerWarpV1, ()> for Wm {
    fn bind(_: &mut Wm, _: &DisplayHandle, _: &Client, resource: New<WpPointerWarpV1>, _: &(), init: &mut DataInit<'_, Wm>) {
        init.init(resource, ());
    }
}

impl Dispatch<WpPointerWarpV1, ()> for Wm {
    fn request(
        wm: &mut Wm,
        _: &Client,
        _: &WpPointerWarpV1,
        request: wp_pointer_warp_v1::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Wm>,
    ) {
        let wp_pointer_warp_v1::Request::WarpPointer { surface, pointer, x, y, serial } = request else { return };
        let Some(handle) = smithay::input::pointer::PointerHandle::<Wm>::from_resource(&pointer) else { return };
        // The desk's pointer only (not a test seat's), into the surface it is over, with the
        // serial of its enter.
        let main = wm.seat.get_pointer();
        if main.as_ref() != Some(&handle) || handle.last_enter().map(u32::from) != Some(serial) {
            return;
        }
        warp(wm, &surface, Point::from((x, y)));
    }
}

/// Moves the desk's pointer to `at` in `surface` when the pointer is over a surface of that
/// window, the window has the keyboard, and `at` lies inside the surface.
fn warp(wm: &mut Wm, surface: &WlSurface, at: Point<f64, Logical>) {
    let pointer = wm.seat.get_pointer().expect("seat pointer");
    let root = crate::constraints::root(surface);
    if pointer.current_focus().is_none_or(|f| crate::constraints::root(&f) != root) {
        return;
    }
    if !crate::constraints::focused(wm, surface) {
        return;
    }
    let size = smithay::backend::renderer::utils::with_renderer_surface_state(surface, |s| s.surface_size()).flatten();
    if size.is_none_or(|z| at.x < 0.0 || at.y < 0.0 || at.x >= z.w as f64 || at.y >= z.h as f64) {
        return;
    }
    let Some(origin) = crate::constraints::origin(wm, surface) else { return };
    let Some(out) = wm.output.as_ref().and_then(|o| wm.space.output_geometry(o)) else { return };
    let time = wm.start.elapsed().as_millis() as u32;
    crate::input::pointer_to(wm, origin + at - out.loc.to_f64(), time);
}
