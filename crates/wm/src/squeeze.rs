//! Full screen for X windows of a fixed size (Wine games): the picture keeps the window's shape, black around it. The
//! window itself still covers the monitor, or Wine would leave full screen at once, and the game stretches its picture
//! over it; luneo-wm draws that squeezed back into shape and turns pointer positions the other way.
//!
//! The same for an X window with a resolution of its own (`Win.draws`, chosen for a game): it has that many pixels
//! whatever its place's size, and its picture is made as large as fits there.

use smithay::input::pointer::{
    AxisFrame, ButtonEvent, GestureHoldBeginEvent, GestureHoldEndEvent, GesturePinchBeginEvent, GesturePinchEndEvent,
    GesturePinchUpdateEvent, GestureSwipeBeginEvent, GestureSwipeEndEvent, GestureSwipeUpdateEvent, GrabStartData, MotionEvent,
    PointerGrab, PointerInnerHandle, RelativeMotionEvent,
};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point, Rectangle, Scale, Size};

use crate::state::Wm;
use crate::world::{own_rect, Win};

/// How a window's full screen picture is squeezed: what the client drew, from `full`'s corner on, shows in `pic`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Squeeze {
    /// The monitor the window covers (world).
    pub full: Rectangle<i32, Logical>,
    /// Where the picture shows (world).
    pub pic: Rectangle<i32, Logical>,
    pub k: Scale<f64>,
}

impl Squeeze {
    /// `drawn`: the size of the client's picture, for a moment around a change not yet or no longer the monitor's.
    /// None: the shape fits the monitor (less than half a percent off).
    pub fn new(full: Rectangle<i32, Logical>, shape: (i32, i32), drawn: Size<i32, Logical>) -> Option<Squeeze> {
        if full.size.w <= 0 || full.size.h <= 0 || drawn.w <= 0 || drawn.h <= 0 {
            return None;
        }
        let pic = own_rect(full, shape);
        let less = |a: i32, b: i32| (a as f64) < b as f64 * 0.995;
        let k = Scale::from((pic.size.w as f64 / drawn.w as f64, pic.size.h as f64 / drawn.h as f64));
        (less(pic.size.w, full.size.w) || less(pic.size.h, full.size.h)).then_some(Squeeze { full, pic, k })
    }

    /// A window's picture of size `drawn`, its corner at `loc`, as large as fits into `place`.
    pub fn fit(loc: Point<i32, Logical>, place: Rectangle<i32, Logical>, drawn: Size<i32, Logical>) -> Option<Squeeze> {
        if place.size.w <= 0 || place.size.h <= 0 || drawn.w <= 0 || drawn.h <= 0 {
            return None;
        }
        let pic = own_rect(place, (drawn.w, drawn.h));
        let k = Scale::from((pic.size.w as f64 / drawn.w as f64, pic.size.h as f64 / drawn.h as f64));
        Some(Squeeze { full: Rectangle::new(loc, drawn), pic, k })
    }

    /// Where the window has what shows at `p`.
    pub fn to_window(self, p: Point<f64, Logical>) -> Point<f64, Logical> {
        let d = p - self.pic.loc.to_f64();
        self.full.loc.to_f64() + Point::from((d.x / self.k.x, d.y / self.k.y))
    }

    /// Where the window's point `p` shows.
    pub fn to_screen(self, p: Point<f64, Logical>) -> Point<f64, Logical> {
        let d = p - self.full.loc.to_f64();
        self.pic.loc.to_f64() + Point::from((d.x * self.k.x, d.y * self.k.y))
    }

    /// As `to_window`; over the black the nearest point of the window.
    pub fn to_window_inside(self, p: Point<f64, Logical>) -> Point<f64, Logical> {
        let r = self.pic.to_f64();
        let x = p.x.clamp(r.loc.x, r.loc.x + r.size.w - 1.0);
        self.to_window(Point::from((x, p.y.clamp(r.loc.y, r.loc.y + r.size.h - 1.0))))
    }
}

/// The shape a window keeps in full screen: its size now, when it is an X window of a fixed size.
pub fn shape_of(wm: &Wm, w: &Win) -> Option<(i32, i32)> {
    w.window.x11_surface()?;
    if w.own.is_some() {
        return w.own;
    }
    let (min, max): (Size<i32, Logical>, Size<i32, Logical>) = crate::xwm::min_max(&w.window);
    let size = wm.space.element_geometry(&w.window)?.size;
    (min.w > 0 && min.h > 0 && min == max && size.w > 1 && size.h > 1).then_some((size.w, size.h))
}

impl Wm {
    /// How `w`'s picture is squeezed now. After full screen too, while its old picture is held.
    pub fn squeeze(&self, w: &Win) -> Option<Squeeze> {
        if let Some(q) = self.drawn_in(w) {
            return Some(q);
        }
        let shape = w.fs_shape?;
        let (on, loc) = match w.held() {
            Some(h) => (!h.framed, h.loc),
            None => (w.fullscreen, self.space.element_location(&w.window)),
        };
        if !on {
            return None;
        }
        let full = Rectangle::new(loc?, self.fullscreen_rect(w.id)?.size);
        Squeeze::new(full, shape, w.surface().and_then(drawn).unwrap_or(full.size))
    }

    /// A window in its place with a resolution of its own (`Win.draws`). The size it really drew counts: it may be late.
    pub fn drawn_in(&self, w: &Win) -> Option<Squeeze> {
        w.draws.filter(|_| w.own.is_none() && !w.floating && !w.hidden && w.held().map_or(!w.fullscreen, |h| h.framed))?;
        Squeeze::fit(self.space.element_location(&w.window)?, self.place_of(w)?, w.surface().and_then(drawn)?)
    }

    /// Where a window shows (world): its geometry, or its picture's.
    pub fn shown_rect(&self, window: &smithay::desktop::Window) -> Option<Rectangle<i32, Logical>> {
        let q = self.win_by_window(window).and_then(|w| self.drawn_in(w));
        q.map(|q| q.pic).or_else(|| self.space.element_geometry(window))
    }

    /// The pixels an X window draws in its place, whatever that one's size (0 0: its place's own).
    pub fn set_resolution(&mut self, id: u32, size: (u32, u32)) {
        let draws = (size.0 > 0 && size.1 > 0).then(|| (size.0.min(16384) as i32, size.1.min(16384) as i32));
        let Some(w) = self.wins.iter_mut().find(|w| w.id == id && w.window.x11_surface().is_some()) else { return };
        if w.draws == draws {
            return;
        }
        w.draws = draws;
        self.places_dirty.insert(id);
        self.relayout();
        self.schedule_redraw();
    }

    fn squeeze_of(&self, s: &WlSurface) -> Option<Squeeze> {
        self.squeeze(self.win_by_window(&self.window_for_surface(s)?)?)
    }

    /// The window went full screen by its own wish: it draws for the whole monitor.
    pub fn fills_monitor(&mut self, id: u32) {
        if let Some(w) = self.wins.iter_mut().find(|w| w.id == id) {
            w.fs_shape = None;
        }
    }
}

fn drawn(s: WlSurface) -> Option<Size<i32, Logical>> {
    smithay::backend::renderer::utils::with_renderer_surface_state(&s, |s| s.surface_size()).flatten()
}

/// `s`'s origin as a pointer at `pos` has to see it: `pos` minus this is the place in the surface.
pub fn origin_at(wm: &Wm, s: &WlSurface, pos: Point<f64, Logical>) -> Option<Point<f64, Logical>> {
    let o = crate::constraints::origin(wm, s)?;
    Some(wm.squeeze_of(s).map_or(o, |q| o + (pos - q.to_window(pos))))
}

/// The origin of a surface a finger went down on, now that the finger is at `pos`: `was`, unless it is squeezed.
pub fn moved_origin(wm: &Wm, s: &WlSurface, was: Point<f64, Logical>, pos: Point<f64, Logical>) -> Point<f64, Logical> {
    wm.squeeze_of(s).and_then(|_| origin_at(wm, s, pos)).unwrap_or(was)
}

/// Where the point `local` of surface `s` shows (world).
pub fn shows_at(wm: &Wm, s: &WlSurface, local: Point<f64, Logical>) -> Option<Point<f64, Logical>> {
    let p = crate::constraints::origin(wm, s)? + local;
    Some(wm.squeeze_of(s).map_or(p, |q| q.to_screen(p)))
}

/// A pointer step in the surface's own measure.
pub fn step(wm: &Wm, s: &WlSurface, d: Point<f64, Logical>) -> Point<f64, Logical> {
    wm.squeeze_of(s).map_or(d, |q| Point::from((d.x / q.k.x, d.y / q.k.y)))
}

/// Before a press on a squeezed window: Smithay's own click grab keeps the surface's origin of the press, with which
/// everything dragged would go too short a way.
pub fn press(wm: &mut Wm, button: u32, serial: smithay::utils::Serial) {
    let pointer = wm.seat.get_pointer().expect("seat pointer");
    if pointer.is_grabbed() {
        return;
    }
    let (Some(s), pos) = (pointer.current_focus(), pointer.current_location()) else { return };
    if wm.squeeze_of(&s).is_none() {
        return;
    }
    let Some(o) = origin_at(wm, &s, pos) else { return };
    let start = GrabStartData { focus: Some((s, o)), button, location: pos };
    pointer.set_grab(wm, Press { start }, serial, smithay::input::pointer::Focus::Keep);
}

/// Smithay's click grab, with the origin found anew at every step.
struct Press {
    start: GrabStartData<Wm>,
}

type Inner<'a> = PointerInnerHandle<'a, Wm>;
type Focus = Option<(WlSurface, Point<f64, Logical>)>;

impl PointerGrab<Wm> for Press {
    fn motion(&mut self, wm: &mut Wm, h: &mut Inner<'_>, _focus: Focus, event: &MotionEvent) {
        let focus = self.start.focus.clone().map(|(s, o)| {
            let o = origin_at(wm, &s, event.location).unwrap_or(o);
            (s, o)
        });
        h.motion(wm, focus, event);
    }

    fn relative_motion(&mut self, wm: &mut Wm, h: &mut Inner<'_>, focus: Focus, event: &RelativeMotionEvent) {
        h.relative_motion(wm, focus, event);
    }

    fn button(&mut self, wm: &mut Wm, h: &mut Inner<'_>, event: &ButtonEvent) {
        h.button(wm, event);
        if h.current_pressed().is_empty() {
            h.unset_grab(self, wm, event.serial, event.time, false);
        }
    }

    fn axis(&mut self, wm: &mut Wm, h: &mut Inner<'_>, details: AxisFrame) {
        h.axis(wm, details);
    }

    fn frame(&mut self, wm: &mut Wm, h: &mut Inner<'_>) {
        h.frame(wm);
    }

    fn gesture_swipe_begin(&mut self, wm: &mut Wm, h: &mut Inner<'_>, event: &GestureSwipeBeginEvent) {
        h.gesture_swipe_begin(wm, event);
    }

    fn gesture_swipe_update(&mut self, wm: &mut Wm, h: &mut Inner<'_>, event: &GestureSwipeUpdateEvent) {
        h.gesture_swipe_update(wm, event);
    }

    fn gesture_swipe_end(&mut self, wm: &mut Wm, h: &mut Inner<'_>, event: &GestureSwipeEndEvent) {
        h.gesture_swipe_end(wm, event);
    }

    fn gesture_pinch_begin(&mut self, wm: &mut Wm, h: &mut Inner<'_>, event: &GesturePinchBeginEvent) {
        h.gesture_pinch_begin(wm, event);
    }

    fn gesture_pinch_update(&mut self, wm: &mut Wm, h: &mut Inner<'_>, event: &GesturePinchUpdateEvent) {
        h.gesture_pinch_update(wm, event);
    }

    fn gesture_pinch_end(&mut self, wm: &mut Wm, h: &mut Inner<'_>, event: &GesturePinchEndEvent) {
        h.gesture_pinch_end(wm, event);
    }

    fn gesture_hold_begin(&mut self, wm: &mut Wm, h: &mut Inner<'_>, event: &GestureHoldBeginEvent) {
        h.gesture_hold_begin(wm, event);
    }

    fn gesture_hold_end(&mut self, wm: &mut Wm, h: &mut Inner<'_>, event: &GestureHoldEndEvent) {
        h.gesture_hold_end(wm, event);
    }

    fn start_data(&self) -> &GrabStartData<Wm> {
        &self.start
    }

    fn unset(&mut self, _wm: &mut Wm) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(x: f64, y: f64) -> Point<f64, Logical> {
        (x, y).into()
    }

    #[test]
    fn a_wide_game_on_a_three_to_two_monitor() {
        let full = Rectangle::new((-100, 50).into(), (1920, 1280).into());
        let q = Squeeze::new(full, (640, 360), full.size).unwrap();
        assert_eq!((q.k.x, q.k.y), (1.0, 0.84375));
        // The picture begins 100 below the monitor's top; its corners are the window's.
        assert_eq!(q.to_window(p(-100.0, 150.0)), p(-100.0, 50.0));
        assert_eq!(q.to_screen(p(1820.0, 1330.0)), p(1820.0, 1230.0));
        // The black takes the picture's edge.
        assert_eq!(q.to_window_inside(p(300.0, 60.0)), p(300.0, 50.0));
        assert!((q.to_window_inside(p(300.0, 1329.0)).y - 1328.8).abs() < 0.1);
        // Still or already another size: the same place on the monitor.
        let q = Squeeze::new(full, (640, 360), (1920, 1080).into()).unwrap();
        assert_eq!((q.pic.loc, q.k), ((-100, 150).into(), Scale::from((1.0, 1.0))));
    }

    #[test]
    fn a_resolution_of_its_own() {
        // 1600x1200 pixels at scale 2 in a wide place, larger and centred.
        let place = Rectangle::new((100, 10).into(), (2000, 1200).into());
        let q = Squeeze::fit((300, 10).into(), place, (800, 600).into()).unwrap();
        assert_eq!((q.pic, q.k), (Rectangle::new((300, 10).into(), (1600, 1200).into()), Scale::from((2.0, 2.0))));
        assert_eq!(q.to_window(p(1100.0, 610.0)), p(700.0, 310.0));
        assert_eq!(q.to_screen(p(700.0, 310.0)), p(1100.0, 610.0));
        // Half a monitor: smaller.
        let place = Rectangle::new((0, 0).into(), (400, 1200).into());
        assert_eq!(Squeeze::fit((0, 450).into(), place, (800, 600).into()).unwrap().k, Scale::from((0.5, 0.5)));
    }

    #[test]
    fn a_picture_of_the_monitors_shape_stays_as_it_is() {
        let full = Rectangle::new((0, 0).into(), (1920, 1080).into());
        assert_eq!(Squeeze::new(full, (1280, 720), full.size), None);
        assert_eq!(Squeeze::new(full, (1366, 768), full.size), None);
        assert!(Squeeze::new(full, (1024, 768), full.size).is_some_and(|q| q.k.x < 0.76 && q.k.y == 1.0));
    }
}
