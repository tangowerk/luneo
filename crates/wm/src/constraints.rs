//! Games and remote desktops (A-06): pointer constraints (lock, confine), relative pointer motion
//! and keyboard shortcut inhibitors.
//!
//! A constraint or inhibitor holds only for the window with the keyboard: it is activated when
//! that window's surface has the pointer (and the pointer is inside the constraint's region), and
//! released when the keyboard moves to another surface, the session locks or the map opens.
//! Smithay releases a constraint itself when its surface loses the pointer.

use smithay::input::pointer::{PointerHandle, RelativeMotionEvent};
use smithay::reexports::wayland_server::{DisplayHandle, Resource};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point};
use smithay::utils::Rectangle;
use smithay::wayland::compositor::{RegionAttributes, SubsurfaceCachedState, get_parent, with_states};
use smithay::wayland::keyboard_shortcuts_inhibit::{
    KeyboardShortcutsInhibitHandler, KeyboardShortcutsInhibitState, KeyboardShortcutsInhibitor,
};
use smithay::wayland::pointer_constraints::{
    PointerConstraint, PointerConstraintsHandler, PointerConstraintsState, with_pointer_constraint,
};
use smithay::wayland::relative_pointer::RelativePointerManagerState;
use smithay::xwayland::XWaylandClientData;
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

/// The root of a surface's subsurface tree.
pub fn root(s: &WlSurface) -> WlSurface {
    let mut s = s.clone();
    while let Some(p) = get_parent(&s) {
        s = p;
    }
    s
}

/// The surface belongs to the window (or layer surface) with the keyboard, and nothing of
/// luneo-wm's (lock, map) is in front.
pub fn focused(wm: &Wm, s: &WlSurface) -> bool {
    !wm.lock.locked
        && wm.constraints.keyboard.as_ref().is_some_and(|f| *f == root(s))
}

/// What an active constraint of the pointer's focus does to motion.
#[derive(Debug)]
enum Hold {
    Free,
    Locked,
    /// The constraint's surface, its origin in global coordinates, its bounds in its own
    /// coordinates and its region.
    Confined(WlSurface, Point<f64, Logical>, Rectangle<f64, Logical>, Option<RegionAttributes>),
}

fn has_constraint(s: &WlSurface, pointer: &PointerHandle<Wm>) -> bool {
    with_pointer_constraint(s, pointer, |c| c.is_some())
}

/// The surface whose constraint applies to the pointer's focus: the focus itself (a subsurface
/// can hold one), else its root (a subsurface of the window that holds one counts as the window).
fn constraint_surface(pointer: &PointerHandle<Wm>, focus: &WlSurface) -> Option<WlSurface> {
    if has_constraint(focus, pointer) {
        return Some(focus.clone());
    }
    let r = root(focus);
    (r != *focus && has_constraint(&r, pointer)).then_some(r)
}

/// Where a surface's (0, 0) lies in global coordinates: its window's place minus the geometry
/// offset, plus the positions of the subsurfaces on the way down. None: not in a mapped window
/// (a window unmapped under a locked pointer frees it).
pub fn origin(wm: &Wm, s: &WlSurface) -> Option<Point<f64, Logical>> {
    let w = wm.window_for_surface(s)?;
    let mut o = (wm.space.element_location(&w)? - w.geometry().loc).to_f64();
    let mut cur = s.clone();
    while let Some(parent) = get_parent(&cur) {
        let at = with_states(&cur, |st| st.cached_state.get::<SubsurfaceCachedState>().current().location);
        o += at.to_f64();
        cur = parent;
    }
    Some(o)
}

/// Where a confined pointer may go, in the surface's own coordinates: its buffer area; a root
/// without a buffer size yet falls back to its window's geometry. None: unknown (the pointer
/// moves freely).
fn bounds(wm: &Wm, s: &WlSurface) -> Option<Rectangle<f64, Logical>> {
    let own = smithay::backend::renderer::utils::with_renderer_surface_state(s, |st| st.surface_size())
        .flatten()
        .filter(|z| z.w > 0 && z.h > 0);
    if let Some(z) = own {
        return Some(Rectangle::from_size(z.to_f64()));
    }
    if get_parent(s).is_some() {
        return None;
    }
    let g = wm.window_for_surface(s)?.geometry();
    (g.size.w > 0 && g.size.h > 0).then(|| g.to_f64())
}

fn hold(wm: &Wm, pointer: &PointerHandle<Wm>) -> Hold {
    let Some(focus) = pointer.current_focus() else { return Hold::Free };
    let Some(cs) = constraint_surface(pointer, &focus) else { return Hold::Free };
    let Some(o) = crate::squeeze::origin_at(wm, &cs, pointer.current_location()) else { return Hold::Free };
    let local = (pointer.current_location() - o).to_i32_round();
    let held = with_pointer_constraint(&cs, pointer, |c| match c {
        Some(c) if c.is_active() => match &*c {
            PointerConstraint::Locked(_) => Some(None),
            PointerConstraint::Confined(_) if c.region().is_some_and(|reg| !reg.contains(local)) => None,
            PointerConstraint::Confined(cf) => Some(Some(cf.region().cloned())),
        },
        _ => None,
    });
    match held {
        None => Hold::Free,
        Some(None) => Hold::Locked,
        Some(Some(region)) => match bounds(wm, &cs) {
            Some(b) => Hold::Confined(cs, o, b, region),
            None => Hold::Free,
        },
    }
}

/// The point a confined pointer moves to: the target clamped to the bounds (whatever else lies
/// on top of the surface there), inside the region; when the clamped target leaves the region,
/// the step along one axis, else none. In surface-local coordinates.
fn confine(
    from: Point<f64, Logical>,
    delta: Point<f64, Logical>,
    b: Rectangle<f64, Logical>,
    region: Option<&RegionAttributes>,
) -> Option<Point<f64, Logical>> {
    let clamp = |p: Point<f64, Logical>| -> Point<f64, Logical> {
        let x = p.x.clamp(b.loc.x, (b.loc.x + b.size.w - 1.0).max(b.loc.x));
        let y = p.y.clamp(b.loc.y, (b.loc.y + b.size.h - 1.0).max(b.loc.y));
        Point::from((x, y))
    };
    let inside = |p: Point<f64, Logical>| region.is_none_or(|r| r.contains(p.to_i32_round()));
    let steps = [delta, Point::from((delta.x, 0.0)), Point::from((0.0, delta.y))];
    steps.into_iter().map(|d| clamp(from + d)).find(|p| *p != from && inside(*p))
}

/// Relative motion from a mouse or touchpad: relative-pointer events to the pointer's surface,
/// then the pointer moves unless a constraint holds it.
pub fn motion(wm: &mut Wm, delta: Point<f64, Logical>, unaccel: Point<f64, Logical>, utime: u64, time: u32) {
    let pointer = wm.seat.get_pointer().expect("seat pointer");
    if wm.drag.is_some() {
        crate::screens::pointer_moved(wm, delta, time);
        maybe_activate(wm);
        return;
    }
    let pos = pointer.current_location();
    // Relative motion goes to the pointer's focus, whatever it is (a window, subsurface, popup,
    // layer surface, X11 override-redirect).
    let focus = pointer.current_focus().map(|f| {
        let at = wm.surface_under(pos).filter(|(s, _)| *s == f).map(|(_, l)| l);
        let o = at.or_else(|| origin(wm, &f)).unwrap_or(pos);
        (f, o)
    });
    pointer.relative_motion(wm, focus, &RelativeMotionEvent { delta, delta_unaccel: unaccel, utime });
    match hold(wm, &pointer) {
        Hold::Free => crate::screens::pointer_moved(wm, delta, time),
        Hold::Locked => pointer.frame(wm),
        Hold::Confined(surface, o, b, region) => match confine(pos - o, crate::squeeze::step(wm, &surface, delta), b, region.as_ref()) {
            Some(p) => {
                let t = crate::squeeze::shows_at(wm, &surface, p).unwrap_or(p + o);
                let o = t - p;
                let under = wm.surface_under(t);
                let same_root = under.as_ref().is_some_and(|(s, _)| root(s) == root(&surface));
                let out = wm.output.as_ref().and_then(|out| wm.space.output_geometry(out));
                if same_root && out.is_some_and(|g| g.to_f64().contains(t)) {
                    // Over its own window (a subsurface too) the focus stays on the confined
                    // surface: Smithay releases a constraint on every leave of its surface, and a
                    // oneshot one would be gone.
                    crate::input::pointer_to_held(wm, t, (surface, o), time)
                } else {
                    // Another window, luneo's layers (questions, notifications, panel) or
                    // another output: they get the pointer, which ends the constraint.
                    crate::screens::pointer_moved(wm, t - pos, time)
                }
            }
            None => pointer.frame(wm),
        },
    }
    maybe_activate(wm);
}

/// Activates the constraint of the pointer's focus when it may hold (keyboard focus, pointer in
/// its region), releases the one luneo-wm activated when the pointer left that window.
pub fn maybe_activate(wm: &mut Wm) {
    let Some(pointer) = wm.seat.get_pointer() else { return };
    let focus = pointer.current_focus();
    if let Some(old) = wm.constraints.active.take() {
        let same = focus.as_ref().is_some_and(|f| root(f) == root(&old));
        if !same || !focused(wm, &old) {
            with_pointer_constraint(&old, &pointer, |c| {
                if let Some(c) = c.filter(|c| c.is_active()) {
                    c.deactivate();
                }
            });
        } else {
            wm.constraints.active = Some(old);
        }
    }
    let Some(surface) = focus.and_then(|f| constraint_surface(&pointer, &f)) else { return };
    let ok = focused(wm, &surface);
    let pos = pointer.current_location();
    let o = if ok { crate::squeeze::origin_at(wm, &surface, pos) } else { None };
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
    let allowed = !wm.lock.locked && rescue_keys_known(wm);
    for i in &wm.constraints.inhibitors {
        let mine = allowed && focus.as_ref().is_some_and(|f| root(i.wl_surface()) == *f);
        if mine && !i.is_active() {
            i.activate();
        } else if !mine && i.is_active() {
            i.inactivate();
        }
    }
}

/// Which of luneo's keys the focused window holds back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Inhibit {
    /// None: every binding works.
    Off,
    /// luneo-wm's keys and the bindings without the `always` flag go to the window.
    All,
    /// As All, but Super combinations stay luneo's (games, W10b).
    KeepSuper,
}

/// What the focused window holds back: its shortcuts inhibitor (A-06), and for games (W10b) the
/// window rule's `super_keys` (unset: luneo keeps Super).
pub fn inhibit(wm: &Wm) -> Inhibit {
    if wm.lock.locked || !rescue_keys_known(wm) {
        return Inhibit::Off;
    }
    let client = wm.constraints.inhibitors.iter().any(|i| i.is_active());
    let win = wm.constraints.keyboard.as_ref().and_then(|s| wm.window_for_surface(s)).and_then(|w| wm.win_by_window(&w));
    let rule = win.and_then(|w| crate::rules::effects(&wm.conf.cur, &w.app_id, &w.title).super_keys);
    inhibit_of(client, rule, win.is_some_and(is_game))
}

fn inhibit_of(client: bool, rule: Option<luneo_wmconf::SuperKeys>, game: bool) -> Inhibit {
    use luneo_wmconf::SuperKeys;
    match (rule, client) {
        (Some(SuperKeys::App), _) => Inhibit::All,
        (_, false) => Inhibit::Off,
        (Some(SuperKeys::Luneo), true) => Inhibit::KeepSuper,
        (None, true) if game => Inhibit::KeepSuper,
        (None, true) => Inhibit::All,
    }
}

/// A game: its content type says so, or Steam started it (`steam_app_*`, also Proton's X windows).
pub fn is_game(w: &crate::world::Win) -> bool {
    w.game || w.app_id.starts_with("steam_app_")
}

/// Inhibitors are honoured only while luneod has a binding flagged `lock` and `always`
/// (set_bind_flags bits 4 and 2): without one (an older luneod, none, the lock key unbound or
/// rebound under a new id) luneo-wm can't be sure the lock key passes, so no inhibitor becomes
/// active.
pub fn rescue_keys_known(wm: &Wm) -> bool {
    wm.proto.clients.iter().any(|c| c.luneod && c.binds.iter().any(|b| b.always && b.lock))
}

/// The scale a surface's client measures in: Xwayland's own, 1 for others.
fn client_scale(s: &WlSurface) -> f64 {
    let client = s.client();
    client.and_then(|c| c.get_data::<XWaylandClientData>().map(|d| d.compositor_state.client_scale())).unwrap_or(1.0)
}

/// A point as a client of that scale sent it, in the surface's logical coordinates.
fn hint_at(sent: Point<f64, Logical>, scale: f64) -> Point<f64, Logical> {
    sent.downscale(scale)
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
        // Smithay hands the hint on as the client sent it: Xwayland's is in X pixels (twice too far at scale 2).
        let location = hint_at(location, client_scale(surface));
        let Some(target) = crate::squeeze::shows_at(self, surface, location) else { return };
        let Some(out) = self.output.as_ref().and_then(|o| self.space.output_geometry(o)) else { return };
        pointer.set_location(target);
        self.pointer_screen = target - out.loc.to_f64();
        crate::zoom::pointer_moved(self);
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
    fn games_keep_super_for_luneo_unless_a_rule_gives_it_away() {
        use luneo_wmconf::SuperKeys::{App, Luneo};
        // A window without an inhibitor holds nothing back, unless its rule hands Super over.
        assert_eq!(inhibit_of(false, None, true), Inhibit::Off);
        assert_eq!(inhibit_of(false, Some(App), false), Inhibit::All);
        // An inhibitor: a game keeps luneo's Super combinations, any other window gets them.
        assert_eq!(inhibit_of(true, None, true), Inhibit::KeepSuper);
        assert_eq!(inhibit_of(true, None, false), Inhibit::All);
        assert_eq!(inhibit_of(true, Some(Luneo), false), Inhibit::KeepSuper);
        assert_eq!(inhibit_of(true, Some(App), true), Inhibit::All);
    }

    #[test]
    fn a_hint_in_x_pixels_is_scaled() {
        assert_eq!(hint_at(p(1800.0, 1400.0), 2.0), p(900.0, 700.0));
        assert_eq!(hint_at(p(900.0, 700.0), 1.0), p(900.0, 700.0));
    }

    #[test]
    fn a_confined_pointer_reaches_the_edge_and_slides_along_it() {
        let size = Rectangle::from_size((640.0, 400.0).into());
        // A big step right stops at the last pixel, not short of it.
        assert_eq!(confine(p(600.0, 100.0), p(500.0, 0.0), size, None), Some(p(639.0, 100.0)));
        // Diagonal into the corner: clamped on both axes.
        assert_eq!(confine(p(630.0, 390.0), p(50.0, 50.0), size, None), Some(p(639.0, 399.0)));
        // At the edge, pushing out and down: slides down.
        assert_eq!(confine(p(639.0, 100.0), p(20.0, 10.0), size, None), Some(p(639.0, 110.0)));
        // Bounds not at 0, 0 (a window geometry with a shadow offset).
        let g = Rectangle::new((10.0, 20.0).into(), (100.0, 50.0).into());
        assert_eq!(confine(p(50.0, 30.0), p(-100.0, -100.0), g, None), Some(p(10.0, 20.0)));
        assert_eq!(confine(p(50.0, 30.0), p(100.0, 100.0), g, None), Some(p(109.0, 69.0)));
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
        assert_eq!(confine(p(150.0, 150.0), p(10.0, 10.0), Rectangle::from_size((640.0, 400.0).into()), Some(&r)), Some(p(160.0, 160.0)));
        // A step out of the region on x only: the y part still moves.
        assert_eq!(confine(p(290.0, 150.0), p(50.0, 10.0), Rectangle::from_size((640.0, 400.0).into()), Some(&r)), Some(p(290.0, 160.0)));
    }
}
