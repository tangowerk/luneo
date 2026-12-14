//! Games and remote desktops (A-06): pointer constraints (lock, confine), relative pointer motion
//! and keyboard shortcut inhibitors.
//!
//! A constraint or inhibitor holds only for the window with the keyboard: it is activated when
//! that window's surface has the pointer (and the pointer is inside the constraint's region), and
//! released when the keyboard moves to another surface, the session locks or the map opens.
//! Smithay releases a constraint itself when its surface loses the pointer.

use smithay::input::pointer::{PointerHandle, RelativeMotionEvent};
use smithay::reexports::wayland_server::DisplayHandle;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point};
use smithay::wayland::compositor::{RegionAttributes, get_parent};
use smithay::wayland::keyboard_shortcuts_inhibit::{
    KeyboardShortcutsInhibitHandler, KeyboardShortcutsInhibitState, KeyboardShortcutsInhibitor,
};
use smithay::wayland::pointer_constraints::{
    PointerConstraint, PointerConstraintsHandler, PointerConstraintsState, with_pointer_constraint,
};
use smithay::wayland::relative_pointer::RelativePointerManagerState;
use smithay::{delegate_keyboard_shortcuts_inhibit, delegate_pointer_constraints, delegate_relative_pointer};

use crate::state::Wm;

pub struct Constraints {
    inhibit_state: KeyboardShortcutsInhibitState,
    inhibitors: Vec<KeyboardShortcutsInhibitor>,
    /// The keyboard's focus as SeatHandler::focus_changed last told it (the keyboard's own lock
    /// is held there: asking the keyboard would deadlock).
    keyboard: Option<WlSurface>,
    /// The root surface whose constraint luneo-wm activated last: released when the pointer's
    /// focus is no longer in its window (Smithay only releases on a leave of that very surface,
    /// not when a subsurface of it had the pointer).
    active: Option<WlSurface>,
}

impl Constraints {
    pub fn new(dh: &DisplayHandle) -> Constraints {
        PointerConstraintsState::new::<Wm>(dh);
        RelativePointerManagerState::new::<Wm>(dh);
        Constraints { inhibit_state: KeyboardShortcutsInhibitState::new::<Wm>(dh), inhibitors: Vec::new(), keyboard: None, active: None }
    }
}

fn root(s: &WlSurface) -> WlSurface {
    let mut s = s.clone();
    while let Some(p) = get_parent(&s) {
        s = p;
    }
    s
}

/// The surface belongs to the window (or layer surface) with the keyboard, and nothing of
/// luneo-wm's (lock, map) is in front.
fn focused(wm: &Wm, s: &WlSurface) -> bool {
    !wm.lock.locked
        && wm.map.is_none()
        && wm.constraints.keyboard.as_ref().is_some_and(|f| *f == root(s))
}

/// What an active constraint of the pointer's window does to motion.
#[derive(Debug)]
enum Hold {
    Free,
    Locked,
    /// The constraint's surface, its origin in global coordinates and its region.
    Confined(WlSurface, Point<f64, Logical>, Option<RegionAttributes>),
}

/// Where a root surface's (0, 0) lies in global coordinates: the window's place minus its
/// geometry offset.
fn origin(wm: &Wm, root: &WlSurface) -> Option<Point<f64, Logical>> {
    let w = wm.window_for_surface(root)?;
    Some((wm.space.element_location(&w)? - w.geometry().loc).to_f64())
}

/// The root surface of the pointer's focus when the pointer's focus is what lies under it (a
/// window unmapped under a locked pointer frees it: the next motion moves on and leaves it).
/// Constraints are looked up on the root, so a subsurface (video, a game's render surface)
/// under the pointer counts as its window.
fn pointer_root(pointer: &PointerHandle<Wm>, under: Option<&(WlSurface, Point<f64, Logical>)>) -> Option<WlSurface> {
    let (surface, _) = under?;
    let focus = pointer.current_focus()?;
    let r = root(&focus);
    (r == root(surface)).then_some(r)
}

fn hold(wm: &Wm, pointer: &PointerHandle<Wm>, under: Option<&(WlSurface, Point<f64, Logical>)>) -> Hold {
    let Some(r) = pointer_root(pointer, under) else { return Hold::Free };
    let Some(o) = origin(wm, &r) else { return Hold::Free };
    let local = (pointer.current_location() - o).to_i32_round();
    with_pointer_constraint(&r, pointer, |c| match c {
        Some(c) if c.is_active() => match &*c {
            PointerConstraint::Locked(_) => Hold::Locked,
            PointerConstraint::Confined(_) if c.region().is_some_and(|reg| !reg.contains(local)) => Hold::Free,
            PointerConstraint::Confined(cf) => Hold::Confined(r.clone(), o, cf.region().cloned()),
        },
        _ => Hold::Free,
    })
}

/// The point a confined pointer moves to: the target clamped to the surface (whatever else lies
/// on top of it there), inside the region; when the clamped target leaves the region, the step
/// along one axis, else none. In surface-local coordinates.
fn confine(
    from: Point<f64, Logical>,
    delta: Point<f64, Logical>,
    size: (f64, f64),
    region: Option<&RegionAttributes>,
) -> Option<Point<f64, Logical>> {
    let clamp = |p: Point<f64, Logical>| -> Point<f64, Logical> {
        Point::from((p.x.clamp(0.0, (size.0 - 1.0).max(0.0)), p.y.clamp(0.0, (size.1 - 1.0).max(0.0))))
    };
    let inside = |p: Point<f64, Logical>| region.is_none_or(|r| r.contains(p.to_i32_round()));
    let steps = [delta, Point::from((delta.x, 0.0)), Point::from((0.0, delta.y))];
    steps.into_iter().map(|d| clamp(from + d)).find(|p| *p != from && inside(*p))
}

/// The size of a surface's own buffer area (subsurfaces not included).
fn surface_size(s: &WlSurface) -> Option<(f64, f64)> {
    smithay::backend::renderer::utils::with_renderer_surface_state(s, |st| st.surface_size())
        .flatten()
        .map(|z| (z.w as f64, z.h as f64))
}

/// Relative motion from a mouse or touchpad: relative-pointer events to the pointer's surface,
/// then the pointer moves unless a constraint holds it.
pub fn motion(wm: &mut Wm, delta: Point<f64, Logical>, unaccel: Point<f64, Logical>, utime: u64, time: u32) {
    let pointer = wm.seat.get_pointer().expect("seat pointer");
    if wm.map.is_some() || wm.drag.is_some() {
        crate::screens::pointer_moved(wm, delta, time);
        maybe_activate(wm);
        return;
    }
    let pos = pointer.current_location();
    let under = wm.surface_under(pos);
    pointer.relative_motion(wm, under.clone(), &RelativeMotionEvent { delta, delta_unaccel: unaccel, utime });
    match hold(wm, &pointer, under.as_ref()) {
        Hold::Free => crate::screens::pointer_moved(wm, delta, time),
        Hold::Locked => pointer.frame(wm),
        Hold::Confined(surface, o, region) => {
            let to = surface_size(&surface).and_then(|size| confine(pos - o, delta, size, region.as_ref()));
            match to {
                Some(p) => crate::screens::pointer_moved(wm, p + o - pos, time),
                None => pointer.frame(wm),
            }
        }
    }
    maybe_activate(wm);
}

/// Activates the constraint of the pointer's window when it may hold (keyboard focus, pointer in
/// its region), releases it when it may not.
pub fn maybe_activate(wm: &mut Wm) {
    let Some(pointer) = wm.seat.get_pointer() else { return };
    let focus_root = pointer.current_focus().map(|f| root(&f));
    if let Some(old) = wm.constraints.active.take() {
        if Some(&old) != focus_root.as_ref() || !focused(wm, &old) {
            with_pointer_constraint(&old, &pointer, |c| {
                if let Some(c) = c.filter(|c| c.is_active()) {
                    c.deactivate();
                }
            });
        } else {
            wm.constraints.active = Some(old);
        }
    }
    let Some(surface) = focus_root else { return };
    let ok = focused(wm, &surface);
    let pos = pointer.current_location();
    let o = if ok { origin(wm, &surface) } else { None };
    with_pointer_constraint(&surface, &pointer, |c| {
        let Some(c) = c else { return };
        if !ok {
            if c.is_active() {
                c.deactivate();
            }
            return;
        }
        let Some(o) = o else { return };
        if !c.is_active() && c.region().is_none_or(|r| r.contains((pos - o).to_i32_round())) {
            c.activate();
        }
    });
    if with_pointer_constraint(&surface, &pointer, |c| c.is_some_and(|c| c.is_active())) {
        wm.constraints.active = Some(surface);
    }
}

/// The keyboard moved (SeatHandler::focus_changed): constraints and inhibitors follow it.
pub fn focus_changed(wm: &mut Wm, focused: Option<&WlSurface>) {
    wm.constraints.keyboard = focused.map(root);
    update(wm);
}

/// Constraints and inhibitors after a change of focus, lock or map.
pub fn update(wm: &mut Wm) {
    maybe_activate(wm);
    let focus = wm.constraints.keyboard.clone();
    let allowed = !wm.lock.locked && wm.map.is_none() && rescue_keys_known(wm);
    for i in &wm.constraints.inhibitors {
        let mine = allowed && focus.as_ref().is_some_and(|f| root(i.wl_surface()) == *f);
        if mine && !i.is_active() {
            i.activate();
        } else if !mine && i.is_active() {
            i.inactivate();
        }
    }
}

/// The focused window holds back luneo-wm's keys and the bindings without the `always` flag.
pub fn shortcuts_inhibited(wm: &Wm) -> bool {
    !wm.lock.locked && wm.map.is_none() && rescue_keys_known(wm) && wm.constraints.inhibitors.iter().any(|i| i.is_active())
}

/// Inhibitors are granted only once luneod has flagged at least one binding `always`
/// (set_bind_flags bit 2): before that (an older luneod, or none) luneo-wm can't tell the lock
/// key from the rest, and an inhibitor would swallow it. Then no inhibitor ever becomes active.
pub fn rescue_keys_known(wm: &Wm) -> bool {
    wm.proto.clients.iter().any(|c| c.luneod && c.binds.iter().any(|b| b.always))
}

impl PointerConstraintsHandler for Wm {
    fn new_constraint(&mut self, _surface: &WlSurface, _pointer: &PointerHandle<Self>) {
        maybe_activate(self);
    }

    fn cursor_position_hint(&mut self, surface: &WlSurface, pointer: &PointerHandle<Self>, location: Point<f64, Logical>) {
        // The client draws its own cursor while locked: the real one goes there, so it appears
        // where the client's was when the lock ends.
        if !with_pointer_constraint(surface, pointer, |c| c.is_some_and(|c| c.is_active())) {
            return;
        }
        let Some(loc) = origin(self, surface) else { return };
        let Some(out) = self.output.as_ref().and_then(|o| self.space.output_geometry(o)) else { return };
        let target = loc + location;
        pointer.set_location(target);
        self.pointer_screen = target - out.loc.to_f64();
    }
}

impl KeyboardShortcutsInhibitHandler for Wm {
    fn keyboard_shortcuts_inhibit_state(&mut self) -> &mut KeyboardShortcutsInhibitState {
        &mut self.constraints.inhibit_state
    }

    fn new_inhibitor(&mut self, inhibitor: KeyboardShortcutsInhibitor) {
        eprintln!("luneo-wm: a window asks to inhibit shortcuts");
        self.constraints.inhibitors.push(inhibitor);
        update(self);
    }

    fn inhibitor_destroyed(&mut self, inhibitor: KeyboardShortcutsInhibitor) {
        self.constraints.inhibitors.retain(|i| *i != inhibitor);
    }
}

delegate_pointer_constraints!(Wm);
delegate_relative_pointer!(Wm);
delegate_keyboard_shortcuts_inhibit!(Wm);

#[cfg(test)]
mod tests {
    use super::*;

    fn p(x: f64, y: f64) -> Point<f64, Logical> {
        Point::from((x, y))
    }

    #[test]
    fn a_confined_pointer_reaches_the_edge_and_slides_along_it() {
        let size = (640.0, 400.0);
        // A big step right stops at the last pixel, not short of it.
        assert_eq!(confine(p(600.0, 100.0), p(500.0, 0.0), size, None), Some(p(639.0, 100.0)));
        // Diagonal into the corner: clamped on both axes.
        assert_eq!(confine(p(630.0, 390.0), p(50.0, 50.0), size, None), Some(p(639.0, 399.0)));
        // At the edge, pushing out and down: slides down.
        assert_eq!(confine(p(639.0, 100.0), p(20.0, 10.0), size, None), Some(p(639.0, 110.0)));
        // Already in the corner and pushing out: stays.
        assert_eq!(confine(p(0.0, 0.0), p(-5.0, -5.0), size, None), None);
    }

    #[test]
    fn a_region_limits_the_step() {
        let mut r = RegionAttributes::default();
        r.rects.push((
            smithay::wayland::compositor::RectangleKind::Add,
            smithay::utils::Rectangle::new((100, 100).into(), (200, 100).into()),
        ));
        // Inside the region: free.
        assert_eq!(confine(p(150.0, 150.0), p(10.0, 10.0), (640.0, 400.0), Some(&r)), Some(p(160.0, 160.0)));
        // A step out of the region on x only: the y part still moves.
        assert_eq!(confine(p(290.0, 150.0), p(50.0, 10.0), (640.0, 400.0), Some(&r)), Some(p(290.0, 160.0)));
    }
}
