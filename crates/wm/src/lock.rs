//! ext-session-lock-v1 (W6): luneo-lock locks the session.
//!
//! - Only luneo-lock started by luneod may see the global (privileged.rs).
//! - While locked every output shows its lock surface, or black where there is none (yet);
//!   nothing else is drawn, no binding runs (only VT switching), keyboard and pointer go to lock
//!   surfaces only.
//! - Fail-safe: when the locker dies without `unlock_and_destroy` (crash, kill -9), the session
//!   stays locked (black) and a new locker may take over (luneod restarts luneo-lock). A second locker while a live one
//!   holds the lock is refused (`finished`).
//! - Only the lock object that holds the lock can unlock: Smithay's own handler calls `unlock`
//!   for any lock object (after posting an error for an unconfirmed one), so requests go
//!   through `Dispatch` here first.
//! - `locked` goes out once every output has rendered a locked frame (or right away when there
//!   is nothing to render: no output, a paused session).

use smithay::backend::renderer::element::Kind;
use smithay::backend::renderer::element::solid::SolidColorRenderElement;
use smithay::backend::renderer::element::surface::{WaylandSurfaceRenderElement, render_elements_from_surface_tree};
use smithay::backend::renderer::element::Id;
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::backend::renderer::utils::CommitCounter;
use smithay::output::Output;
use smithay::reexports::wayland_protocols::ext::session_lock::v1::server::ext_session_lock_v1::{
    self, ExtSessionLockV1,
};
use smithay::reexports::wayland_server::protocol::wl_output::WlOutput;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{Client, DataInit, Dispatch, DisplayHandle, Resource};
use smithay::reexports::wayland_server::backend::ClientId;
use smithay::utils::{Logical, Point, Rectangle, SERIAL_COUNTER};
use smithay::wayland::session_lock::{
    LockSurface, SessionLockHandler, SessionLockManagerState, SessionLockState, SessionLocker,
};

use crate::backend::MapElement;
use crate::state::Wm;

pub struct Lock {
    state: SessionLockManagerState,
    /// The session is locked (also after the locker died).
    pub locked: bool,
    /// The lock object that holds the lock (dead after a crash of its client).
    holder: Option<ExtSessionLockV1>,
    /// A lock waiting for every output to render a locked frame before `locked` goes out.
    pending: Option<SessionLocker>,
    /// Outputs that have not rendered a locked frame yet (by name).
    unseen: Vec<String>,
    /// Lock surfaces of the holder, with their output.
    surfaces: Vec<(Output, LockSurface)>,
    /// The request being dispatched comes from the holder (new_surface checks it).
    from_holder: bool,
    /// Black behind/instead of lock surfaces, one id per output name (damage tracking).
    black: std::collections::HashMap<String, Id>,
    /// Outputs whose last queued frame was a locked one (by name; "" = the nested window).
    shown: Vec<String>,
    /// Failed locked frames, per output ("" = nested window): retry delay and next try.
    backoff: Backoff,
    /// Outputs with a retry timer pending.
    retrying: Vec<String>,
    /// The pid of the locker luneod started (luneo_wm_v1 expect_locker): the only process
    /// whose lock request is granted.
    pub expected: Option<i32>,
    /// `LUNEO_WM_TEST_LOCK_INPUT=1` (wm guest only): virtual input reaches the lock screen.
    test_input: bool,
}

/// What became of an output's frame while locked (`frame`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Frame {
    /// Queued for the next vblank (nested: submitted).
    Queued,
    /// Nothing changed: the screen keeps the previous frame.
    Unchanged,
    /// Rendering or queueing failed: the screen still shows whatever was there before.
    Failed,
}

impl Lock {
    pub fn new(dh: &DisplayHandle) -> Lock {
        Lock {
            state: SessionLockManagerState::new::<Wm, _>(dh, crate::privileged::session_lock(dh)),
            locked: false,
            holder: None,
            pending: None,
            unseen: Vec::new(),
            surfaces: Vec::new(),
            from_holder: false,
            black: Default::default(),
            shown: Vec::new(),
            backoff: Backoff::default(),
            retrying: Vec::new(),
            expected: None,
            test_input: test_input_env(),
        }
    }

    /// The lock surface of an output.
    pub fn surface_for(&self, output: &Output) -> Option<&WlSurface> {
        self.surfaces.iter().find(|(o, s)| o == output && s.alive()).map(|(_, s)| s.wl_surface())
    }

    pub fn is_lock_surface(&self, surface: &WlSurface) -> bool {
        self.surfaces.iter().any(|(_, s)| s.wl_surface() == surface)
    }
}

fn holder_alive(lock: &Lock) -> bool {
    lock.holder.as_ref().is_some_and(|h| h.is_alive())
}

impl SessionLockHandler for Wm {
    fn lock_state(&mut self) -> &mut SessionLockManagerState {
        &mut self.lock.state
    }

    fn lock(&mut self, confirmation: SessionLocker) {
        let pid = confirmation.ext_session_lock().client().and_then(|c| c.get_credentials(&self.dh).ok()).map(|c| c.pid);
        if !crate::privileged::lock_any() && !locker_expected(self.lock.expected, pid) {
            eprintln!("luneo-wm: lock refused: pid {pid:?} is not the locker luneod started ({:?})", self.lock.expected);
            return; // dropping the locker sends `finished`
        }
        if self.lock.locked && holder_alive(&self.lock) {
            eprintln!("luneo-wm: lock refused: another locker holds the session");
            return; // dropping the locker sends `finished`
        }
        let restore = self.lock.locked;
        // A running key capture (Setup → Keys) ends: keys belong to the lock now.
        crate::keycap::end_for_lock(self);
        eprintln!("luneo-wm: session {}", if restore { "lock taken over by a new locker" } else { "locking" });
        self.lock.holder = Some(confirmation.ext_session_lock().clone());
        self.lock.surfaces.clear();
        if restore {
            // `locked` again only once every output shows a locked frame (normally they do
            // already: the session stayed locked and black since the old locker died).
            self.lock.unseen = unseen_after_takeover(&self.lock.shown, &screen_names(self));
            self.lock.pending = Some(confirmation);
            focus(self);
            self.schedule_redraw();
            if self.lock.unseen.is_empty() || !crate::backend::can_render(self) {
                confirm(self);
            }
            return;
        }
        self.lock.locked = true;
        self.lock.shown.clear();
        self.lock.pending = Some(confirmation);
        // No client's cursor image over the lock (it could draw a fake prompt at the pointer).
        self.cursor = smithay::input::pointer::CursorImageStatus::default_named();
        crate::backend::apply_cursor(self);
        self.lock.unseen = self.screens.iter().map(|s| s.output.name()).collect();
        // Grabs (menus, drags) and the map end: input belongs to the lock now.
        let serial = SERIAL_COUNTER.next_serial();
        if let Some(k) = self.seat.get_keyboard() {
            k.unset_grab(self);
        }
        if let Some(p) = self.seat.get_pointer() {
            p.unset_grab(self, serial, 0);
        }
        if self.drag.is_some() {
            crate::grab::end(self);
        }
        if self.map.is_some() {
            crate::map::request(self, 0);
        }
        focus(self);
        refresh_pointer(self);
        self.schedule_redraw();
        if !crate::backend::can_render(self) {
            confirm(self);
        }
    }

    fn unlock(&mut self) {
        // Only reached through `Dispatch` below for the holder.
        eprintln!("luneo-wm: session unlocked");
        self.lock.locked = false;
        self.lock.shown.clear();
        // The next lock needs a newly announced locker.
        self.lock.expected = None;
        self.lock.holder = None;
        self.lock.pending = None;
        self.lock.surfaces.clear();
        let back = self.active_window();
        self.focus_window(back, SERIAL_COUNTER.next_serial());
        self.layer_focus();
        refresh_pointer(self);
        self.schedule_redraw();
    }

    fn new_surface(&mut self, surface: LockSurface, output: WlOutput) {
        let Some(output) = Output::from_resource(&output) else { return };
        if !self.lock.from_holder {
            // A refused locker: the surface stays unconfigured and is never shown.
            return;
        }
        let (w, h) = crate::screens::size_of(&output);
        surface.with_pending_state(|s| s.size = Some((w.max(1) as u32, h.max(1) as u32).into()));
        self.lock.surfaces.retain(|(o, s)| o != &output && s.alive());
        self.lock.surfaces.push((output, surface));
        focus(self);
    }
}

impl Dispatch<ExtSessionLockV1, SessionLockState> for Wm {
    fn request(
        wm: &mut Wm,
        client: &Client,
        resource: &ExtSessionLockV1,
        request: ext_session_lock_v1::Request,
        data: &SessionLockState,
        dh: &DisplayHandle,
        init: &mut DataInit<'_, Wm>,
    ) {
        let holder = wm.lock.holder.as_ref() == Some(resource);
        if let ext_session_lock_v1::Request::UnlockAndDestroy = request {
            if !holder || wm.lock.pending.is_some() {
                // Smithay would unlock for any lock object: only the one holding a confirmed lock may.
                resource.post_error(ext_session_lock_v1::Error::InvalidUnlock, "this lock does not hold the session");
                return;
            }
        }
        wm.lock.from_holder = holder;
        <SessionLockManagerState as Dispatch<ExtSessionLockV1, SessionLockState, Wm>>::request(
            wm, client, resource, request, data, dh, init,
        );
        wm.lock.from_holder = false;
    }

    fn destroyed(wm: &mut Wm, client: ClientId, resource: &ExtSessionLockV1, data: &SessionLockState) {
        if wm.lock.locked && wm.lock.holder.as_ref() == Some(resource) {
            // The locker went without unlocking: the session stays locked (black) until a new
            // locker takes over.
            eprintln!("luneo-wm: the locker is gone; the session stays locked");
            wm.lock.surfaces.clear();
            // A lock not yet confirmed counts as held: the next locker restores it.
            wm.lock.pending = None;
            wm.schedule_redraw();
        }
        <SessionLockManagerState as Dispatch<ExtSessionLockV1, SessionLockState, Wm>>::destroyed(
            wm, client, resource, data,
        );
    }
}

smithay::reexports::wayland_server::delegate_global_dispatch!(Wm: [
    smithay::reexports::wayland_protocols::ext::session_lock::v1::server::ext_session_lock_manager_v1::ExtSessionLockManagerV1: smithay::wayland::session_lock::SessionLockManagerGlobalData
] => SessionLockManagerState);
smithay::reexports::wayland_server::delegate_dispatch!(Wm: [
    smithay::reexports::wayland_protocols::ext::session_lock::v1::server::ext_session_lock_manager_v1::ExtSessionLockManagerV1: ()
] => SessionLockManagerState);
smithay::reexports::wayland_server::delegate_dispatch!(Wm: [
    smithay::reexports::wayland_protocols::ext::session_lock::v1::server::ext_session_lock_surface_v1::ExtSessionLockSurfaceV1: smithay::wayland::session_lock::ExtLockSurfaceUserData
] => SessionLockManagerState);

/// The pointer's focus follows what is under it now (lock surfaces while locked, windows after).
fn refresh_pointer(wm: &mut Wm) {
    let time = wm.start.elapsed().as_millis() as u32;
    crate::input::pointer_to(wm, wm.pointer_screen, time);
}

/// A lock surface committed (its first buffer): keyboard and pointer go to it.
pub fn committed(wm: &mut Wm) {
    focus(wm);
    let pointer = wm.seat.get_pointer().expect("seat pointer");
    if pointer.current_focus().is_none_or(|f| !wm.lock.is_lock_surface(&f)) {
        refresh_pointer(wm);
    }
}

/// An output showed a locked frame; once every output did, the locker hears `locked`.
pub fn rendered(wm: &mut Wm, output: Option<&Output>) {
    if wm.lock.pending.is_none() {
        return;
    }
    match output {
        Some(o) => wm.lock.unseen.retain(|n| *n != o.name()),
        None => wm.lock.unseen.clear(),
    }
    // Outputs that went away meanwhile don't count.
    let names: Vec<String> = wm.screens.iter().map(|s| s.output.name()).collect();
    wm.lock.unseen.retain(|n| names.contains(n));
    if wm.lock.unseen.is_empty() {
        confirm(wm);
    }
}

/// An output's frame while locked: only a frame that reached the queue (or an unchanged screen
/// that already shows a queued locked frame) counts as seen; a failed one is retried.
pub fn frame(wm: &mut Wm, output: Option<&Output>, f: Frame) {
    let key = output.map_or(String::new(), |o| o.name());
    let seen = shown_after(&mut wm.lock.shown, &key, f);
    match f {
        Frame::Queued => wm.lock.backoff.ok(&key),
        Frame::Failed => retry(wm, key),
        Frame::Unchanged => {}
    }
    if seen {
        rendered(wm, output);
    }
}

/// Whether an output may try a locked frame now (not waiting out a failure's backoff).
pub fn may_try(wm: &Wm, output: Option<&Output>) -> bool {
    let key = output.map_or(String::new(), |o| o.name());
    wm.lock.backoff.due(&key, std::time::Instant::now())
}

/// Retry delays of failing outputs, each on its own: a healthy output doesn't reset another's.
#[derive(Default)]
pub struct Backoff(std::collections::HashMap<String, (u64, std::time::Instant)>);

impl Backoff {
    /// A failure at `now`: the delay until the next try (16 ms, doubling up to 1 s); true if
    /// this starts a streak.
    fn fail(&mut self, key: &str, now: std::time::Instant) -> (u64, bool) {
        let prev = self.0.get(key).map_or(0, |e| e.0);
        let ms = next_backoff(prev);
        self.0.insert(key.to_string(), (ms, now + std::time::Duration::from_millis(ms)));
        (ms, prev == 0)
    }

    fn ok(&mut self, key: &str) {
        self.0.remove(key);
    }

    fn due(&self, key: &str, now: std::time::Instant) -> bool {
        self.0.get(key).is_none_or(|e| now >= e.1)
    }
}

/// Updates the set of outputs that show a locked frame; true if `key` shows one now.
fn shown_after(shown: &mut Vec<String>, key: &str, f: Frame) -> bool {
    match f {
        Frame::Queued => {
            if !shown.iter().any(|k| k == key) {
                shown.push(key.to_string());
            }
            true
        }
        Frame::Unchanged => shown.iter().any(|k| k == key),
        Frame::Failed => {
            shown.retain(|k| k != key);
            false
        }
    }
}

/// The outputs' contents are unknown (VT switch back, buffers reset): locked frames must be
/// queued again before they count.
pub fn forget_frames(wm: &mut Wm) {
    wm.lock.shown.clear();
}

/// Renders an output again after its locked frame failed, once its backoff is over (logged
/// once per streak); while waiting, other redraws skip it (`may_try`).
fn retry(wm: &mut Wm, key: String) {
    let (ms, first) = wm.lock.backoff.fail(&key, std::time::Instant::now());
    if first {
        eprintln!("luneo-wm: a locked frame failed on {key:?}; retrying until it shows");
    }
    if !wm.lock.locked || wm.lock.retrying.contains(&key) {
        return;
    }
    wm.lock.retrying.push(key.clone());
    let wait = std::time::Duration::from_millis(ms);
    let _ = wm.handle.insert_source(smithay::reexports::calloop::timer::Timer::from_duration(wait), move |_, _, wm| {
        wm.lock.retrying.retain(|k| *k != key);
        if wm.lock.locked && !wm.lock.shown.contains(&key) {
            crate::udev::mark_dirty(wm, &key);
            wm.schedule_redraw();
        }
        smithay::reexports::calloop::timer::TimeoutAction::Drop
    });
}

/// The lock request comes from the process luneod announced as its locker.
fn locker_expected(expected: Option<i32>, pid: Option<i32>) -> bool {
    expected.is_some() && expected == pid
}

/// The retry delay after `ms` (0: first failure).
fn next_backoff(ms: u64) -> u64 {
    if ms == 0 { 16 } else { (ms * 2).min(1000) }
}

fn screen_names(wm: &Wm) -> Vec<String> {
    wm.screens.iter().map(|s| s.output.name()).collect()
}

/// Outputs a new locker must still wait for after taking over: those without a queued locked
/// frame ("" in `shown` stands for the whole nested window).
fn unseen_after_takeover(shown: &[String], screens: &[String]) -> Vec<String> {
    if shown.iter().any(|k| k.is_empty()) {
        return Vec::new();
    }
    screens.iter().filter(|n| !shown.contains(n)).cloned().collect()
}

/// `LUNEO_WM_TEST_LOCK_INPUT=1` with `LUNEO_GUEST=1`, in debug builds only (release binaries
/// don't contain the name: scripts/check-lock-release.sh).
#[cfg(debug_assertions)]
fn test_input_env() -> bool {
    let on = |k: &str| std::env::var_os(k).is_some_and(|v| v == "1");
    let t = on("LUNEO_GUEST") && on("LUNEO_WM_TEST_LOCK_INPUT");
    if t {
        eprintln!("luneo-wm: test guest: virtual input reaches the lock screen");
    }
    t
}

#[cfg(not(debug_assertions))]
fn test_input_env() -> bool {
    false
}

/// Virtual keyboard and pointer input is dropped while locked (no agent typing a password, no
/// synthetic wake or idle reset); the wm guest's lock tests opt out (`test_input`).
pub fn drops_virtual_input(wm: &Wm) -> bool {
    wm.lock.locked && !wm.lock.test_input
}

/// While locked only the lock client may set a cursor image (else the named default).
pub fn cursor_allowed(wm: &Wm, image: &smithay::input::pointer::CursorImageStatus) -> bool {
    let smithay::input::pointer::CursorImageStatus::Surface(s) = image else { return true };
    if !wm.lock.locked {
        return true;
    }
    let Ok(client) = wm.dh.get_client(s.id()) else { return false };
    wm.lock.surfaces.iter().any(|(_, l)| wm.dh.get_client(l.wl_surface().id()).is_ok_and(|c| c == client))
}

/// Every output rendered a locked frame: the locker hears `locked`.
pub fn confirm(wm: &mut Wm) {
    if let Some(l) = wm.lock.pending.take() {
        eprintln!("luneo-wm: session locked");
        l.lock();
    }
}

/// The keyboard goes to the lock surface of the active output (else any).
pub fn focus(wm: &mut Wm) {
    let surface = wm
        .output
        .as_ref()
        .and_then(|o| wm.lock.surface_for(o))
        .or_else(|| wm.lock.surfaces.iter().find(|(_, s)| s.alive()).map(|(_, s)| s.wl_surface()))
        .cloned();
    let keyboard = wm.seat.get_keyboard().expect("seat keyboard");
    if keyboard.current_focus() != surface {
        keyboard.set_focus(wm, surface, SERIAL_COUNTER.next_serial());
    }
}

/// What the pointer is over while locked: the lock surface of the output at `pos` (global).
pub fn surface_under(wm: &Wm, pos: Point<f64, Logical>) -> Option<(WlSurface, Point<f64, Logical>)> {
    let output = wm.output.as_ref()?;
    let loc = wm.space.output_geometry(output)?.loc.to_f64();
    let s = wm.lock.surface_for(output)?;
    smithay::desktop::utils::under_from_surface_tree(s, pos - loc, (0, 0), smithay::desktop::WindowSurfaceType::ALL)
        .map(|(s, p)| (s, p.to_f64() + loc))
}

/// An output's picture while locked: its lock surface, black behind it (and everywhere when
/// there is none).
pub fn elements(wm: &mut Wm, renderer: &mut GlesRenderer, output: &Output) -> Vec<MapElement> {
    let scale = output.current_scale().fractional_scale();
    let mut out: Vec<MapElement> = Vec::new();
    if let Some(s) = wm.lock.surface_for(output).cloned() {
        out.extend(
            render_elements_from_surface_tree::<_, WaylandSurfaceRenderElement<GlesRenderer>>(
                renderer,
                &s,
                (0, 0),
                scale,
                1.0,
                Kind::Unspecified,
            )
            .into_iter()
            .map(MapElement::from),
        );
    }
    let (w, h) = crate::screens::size_of(output);
    let size = smithay::utils::Size::<f64, Logical>::from((w as f64, h as f64)).to_physical(scale).to_i32_ceil();
    let id = wm.lock.black.entry(output.name()).or_insert_with(Id::new).clone();
    out.push(MapElement::from(SolidColorRenderElement::new(
        id,
        Rectangle::new((0, 0).into(), size),
        CommitCounter::default(),
        [0.0, 0.0, 0.0, 1.0],
        Kind::Unspecified,
    )));
    out
}

/// Frame callbacks for an output's lock surface (after its frame reached the screen).
pub fn send_frames(wm: &mut Wm, output: &Output) {
    let Some(s) = wm.lock.surface_for(output).cloned() else { return };
    let now = wm.start.elapsed();
    smithay::desktop::utils::send_frames_surface_tree(&s, output, now, None, |_, _| Some(output.clone()));
    let mut released = crate::games::Released::for_output(output);
    released.tree(&s, now, true);
    released.flush(wm);
}

/// An output's size changed (mode, scale): its lock surface gets the new size.
pub fn output_changed(wm: &Wm, output: &Output) {
    let (w, h) = crate::screens::size_of(output);
    for (o, s) in &wm.lock.surfaces {
        if o == output {
            s.with_pending_state(|st| st.size = Some((w.max(1) as u32, h.max(1) as u32).into()));
            s.send_configure();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_queued_locked_frame_counts_as_seen() {
        let mut shown = Vec::new();
        // A failed or unchanged first frame never confirms the lock.
        assert!(!shown_after(&mut shown, "DP-1", Frame::Failed));
        assert!(!shown_after(&mut shown, "DP-1", Frame::Unchanged));
        assert!(shown_after(&mut shown, "DP-1", Frame::Queued));
        // After a queued locked frame an unchanged screen still shows it.
        assert!(shown_after(&mut shown, "DP-1", Frame::Unchanged));
        assert!(!shown_after(&mut shown, "eDP-1", Frame::Unchanged));
        // A failure forgets it: the next unchanged frame doesn't count.
        assert!(!shown_after(&mut shown, "DP-1", Frame::Failed));
        assert!(!shown_after(&mut shown, "DP-1", Frame::Unchanged));
    }

    #[test]
    fn takeover_waits_for_outputs_without_a_locked_frame() {
        let screens = vec!["DP-1".to_string(), "eDP-1".to_string()];
        assert!(unseen_after_takeover(&["DP-1".into(), "eDP-1".into()], &screens).is_empty());
        assert_eq!(unseen_after_takeover(&["DP-1".into()], &screens), vec!["eDP-1".to_string()]);
        assert_eq!(unseen_after_takeover(&[], &screens), screens);
        assert!(unseen_after_takeover(&["".into()], &screens).is_empty());
    }

    #[test]
    fn only_the_announced_locker_may_lock() {
        assert!(locker_expected(Some(42), Some(42)));
        assert!(!locker_expected(Some(42), Some(43)));
        assert!(!locker_expected(None, Some(42)));
        assert!(!locker_expected(Some(42), None));
        assert!(!locker_expected(None, None));
    }

    #[test]
    fn a_healthy_output_does_not_reset_a_failing_ones_backoff() {
        let mut b = Backoff::default();
        let t = std::time::Instant::now();
        let mut delays = Vec::new();
        for _ in 0..9 {
            let (ms, _) = b.fail("eDP-1", t);
            delays.push(ms);
            b.ok("DP-1"); // the other output keeps queuing frames
        }
        assert_eq!(*delays.last().unwrap(), 1000);
        assert!(!b.due("eDP-1", t));
        assert!(b.due("eDP-1", t + std::time::Duration::from_millis(1000)));
        assert!(b.due("DP-1", t));
        // The first failure starts a streak (one log line), later ones don't.
        let mut c = Backoff::default();
        assert!(c.fail("x", t).1);
        assert!(!c.fail("x", t).1);
        c.ok("x");
        assert!(c.fail("x", t).1);
    }

    #[test]
    fn retry_backs_off_to_a_second() {
        let mut ms = 0;
        let mut seen = Vec::new();
        for _ in 0..10 {
            ms = next_backoff(ms);
            seen.push(ms);
        }
        assert_eq!(&seen[..7], &[16, 32, 64, 128, 256, 512, 1000]);
        assert!(seen.iter().all(|m| *m <= 1000));
    }
}
