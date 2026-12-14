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
}

impl Constraints {
    pub fn new(dh: &DisplayHandle) -> Constraints {
        PointerConstraintsState::new::<Wm>(dh);
        RelativePointerManagerState::new::<Wm>(dh);
        Constraints { inhibit_state: KeyboardShortcutsInhibitState::new::<Wm>(dh), inhibitors: Vec::new(), keyboard: None }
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

/// What an active constraint of the pointer's surface does to motion.
#[derive(Debug)]
enum Hold {
    Free,
    Locked,
    Confined(Option<RegionAttributes>),
}

fn hold(pointer: &PointerHandle<Wm>, under: Option<&(WlSurface, Point<f64, Logical>)>) -> Hold {
    let Some((surface, loc)) = under else { return Hold::Free };
    // The pointer's focus must be what lies under it (a window unmapped under a locked pointer
    // frees it: the next motion moves on and leaves the surface).
    if pointer.current_focus().as_ref() != Some(surface) {
        return Hold::Free;
    }
    let local = (pointer.current_location() - *loc).to_i32_round();
    with_pointer_constraint(surface, pointer, |c| match c {
        Some(c) if c.is_active() => match &*c {
            PointerConstraint::Locked(_) => Hold::Locked,
            PointerConstraint::Confined(_) if c.region().is_some_and(|r| !r.contains(local)) => Hold::Free,
            PointerConstraint::Confined(cf) => Hold::Confined(cf.region().cloned()),
        },
        _ => Hold::Free,
    })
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
    match hold(&pointer, under.as_ref()) {
        Hold::Free => crate::screens::pointer_moved(wm, delta, time),
        Hold::Locked => pointer.frame(wm),
        Hold::Confined(region) => {
            let (surface, loc) = under.expect("a confined pointer has a surface");
            // The whole step, else along one axis (the pointer slides along the edge), else none.
            let inside = |wm: &Wm, d: Point<f64, Logical>| {
                let p = pos + d;
                wm.surface_under(p).is_some_and(|(s, _)| s == surface)
                    && region.as_ref().is_none_or(|r| r.contains((p - loc).to_i32_round()))
            };
            let steps = [delta, Point::from((delta.x, 0.0)), Point::from((0.0, delta.y))];
            match steps.into_iter().find(|d| (d.x != 0.0 || d.y != 0.0) && inside(wm, *d)) {
                Some(d) => crate::screens::pointer_moved(wm, d, time),
                None => pointer.frame(wm),
            }
        }
    }
    maybe_activate(wm);
}

/// Activates the constraint of the pointer's surface when it may hold (keyboard focus, pointer in
/// its region), releases it when it may not.
pub fn maybe_activate(wm: &mut Wm) {
    let Some(pointer) = wm.seat.get_pointer() else { return };
    let Some(surface) = pointer.current_focus() else { return };
    let ok = focused(wm, &surface);
    let pos = pointer.current_location();
    let loc = if ok { wm.surface_under(pos).filter(|(s, _)| *s == surface).map(|(_, l)| l) } else { None };
    with_pointer_constraint(&surface, &pointer, |c| {
        let Some(c) = c else { return };
        if !ok {
            if c.is_active() {
                c.deactivate();
            }
            return;
        }
        let Some(loc) = loc else { return };
        if !c.is_active() && c.region().is_none_or(|r| r.contains((pos - loc).to_i32_round())) {
            c.activate();
        }
    });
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
    let allowed = !wm.lock.locked && wm.map.is_none();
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
    !wm.lock.locked && wm.map.is_none() && wm.constraints.inhibitors.iter().any(|i| i.is_active())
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
        let Some((_, loc)) = self.surface_under(pointer.current_location()).filter(|(s, _)| s == surface) else { return };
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
