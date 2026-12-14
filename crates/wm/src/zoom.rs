//! Desktop zoom (luneo_wm_v1 v9 set_zoom, A-12): an output's picture drawn bigger around the
//! pointer, like Hyprland's cursor:zoom_factor with an attached camera. Only the drawing changes:
//! scaled around the pointer, the point under the pointer stays where it is, so input needs no
//! mapping. The view's top-left on the output is pointer × (1 − 1/factor): it follows the pointer
//! and never leaves the output. Not zoomed (1.0) nothing is wrapped: no cost.

use smithay::backend::renderer::element::utils::RescaleRenderElement;
use smithay::output::Output;
use smithay::utils::{Logical, Physical, Point};

use crate::backend::MapElement;
use crate::state::Wm;

/// Largest factor (luneod's desktop.zoom clamps there too).
pub const MAX: f64 = 20.0;

/// Zoom factors set by luneod. Runtime only.
#[derive(Default)]
pub struct Zoom {
    /// For the output the pointer is on (set_zoom with an empty name); 1.0: off.
    pub follow: f64,
    /// Per output (connector name); entries are > 1.
    pub named: Vec<(String, f64)>,
}

impl Zoom {
    pub fn any(&self) -> bool {
        self.follow > 1.0 || !self.named.is_empty()
    }
}

/// A factor as the request gives it: ≤ 1 (and NaN) is off, at most [`MAX`], two decimals.
pub fn clamp(f: f64) -> f64 {
    if !(f > 1.0) {
        return 1.0;
    }
    let f = (f.min(MAX) * 100.0).round() / 100.0;
    if f <= 1.0 { 1.0 } else { f }
}

/// set_zoom: `name` empty zooms the output the pointer is on.
pub fn set(wm: &mut Wm, name: &str, factor: f64) {
    let f = clamp(factor);
    if !name.is_empty() && !wm.screens.iter().any(|s| s.output.name() == name) {
        eprintln!("luneo-wm: set_zoom: no output {name:?}: ignored");
        return;
    }
    let z = &mut wm.zoom;
    if name.is_empty() {
        z.follow = f;
    } else {
        z.named.retain(|(n, _)| n != name);
        if f > 1.0 {
            z.named.push((name.to_string(), f));
        }
    }
    eprintln!("luneo-wm: zoom {} {f}", if name.is_empty() { "(pointer's output)" } else { name });
    redraw_all(wm);
}

/// The last luneod went away: nobody can take a zoom back, so it ends.
pub fn reset(wm: &mut Wm) {
    if wm.zoom.any() {
        eprintln!("luneo-wm: no luneod left: zoom off");
        wm.zoom = Zoom::default();
        redraw_all(wm);
    }
}

/// An output went away: a zoom named for it is forgotten.
pub fn output_gone(wm: &mut Wm, name: &str) {
    wm.zoom.named.retain(|(n, _)| n != name);
}

fn redraw_all(wm: &mut Wm) {
    // The damage trackers see every element's geometry change and redraw the whole output.
    crate::udev::mark_dirty(wm, "");
    wm.schedule_redraw();
}

/// The factor `output` is drawn with now (1.0: not zoomed).
pub fn factor(wm: &Wm, output: &Output) -> f64 {
    if let Some((_, f)) = wm.zoom.named.iter().find(|(n, _)| *n == output.name()) {
        return *f;
    }
    if wm.zoom.follow > 1.0 && wm.output.as_ref() == Some(output) {
        return wm.zoom.follow;
    }
    1.0
}

/// The pointer moved: a zoomed output follows it (its view moves with the pointer).
pub fn pointer_moved(wm: &mut Wm) {
    if wm.zoom.any() {
        wm.schedule_redraw();
    }
}

/// The point (output-relative, logical) the picture of `output` is scaled around: the pointer, or
/// on an output without it the pointer's nearest point there.
fn centre(wm: &Wm, output: &Output) -> Point<f64, Logical> {
    if wm.output.as_ref() == Some(output) {
        // pointer_screen can lie outside after a mode/scale change or an activation, until the
        // pointer moves: the view must still stay on the output.
        let (w, h) = crate::screens::size_of(output);
        return inside(wm.pointer_screen, Point::default(), (w as f64, h as f64));
    }
    let (rects, _) = crate::screens::layout(wm);
    let Some(r) = wm.screens.iter().position(|s| &s.output == output).and_then(|i| rects.get(i)) else {
        return wm.pointer_screen;
    };
    let r = r.to_f64();
    inside(crate::screens::pointer_global(wm), r.loc, (r.size.w, r.size.h)) - r.loc
}

/// `p` clamped into the rectangle at `loc` of size `size` (its last pixel included).
fn inside(p: Point<f64, Logical>, loc: Point<f64, Logical>, size: (f64, f64)) -> Point<f64, Logical> {
    let (w, h) = (size.0.max(1.0), size.1.max(1.0));
    Point::from((p.x.clamp(loc.x, loc.x + w - 1.0), p.y.clamp(loc.y, loc.y + h - 1.0)))
}

/// `elems` of `output` scaled around its zoom centre, when it is zoomed (None: draw them as they are).
pub fn wrap(
    wm: &Wm,
    output: &Output,
    elems: Vec<MapElement>,
) -> Result<Vec<RescaleRenderElement<MapElement>>, Vec<MapElement>> {
    let f = factor(wm, output);
    if f <= 1.0 {
        return Err(elems);
    }
    let scale = output.current_scale().fractional_scale();
    let at: Point<i32, Physical> = centre(wm, output).to_physical(scale).to_i32_round();
    Ok(elems.into_iter().map(|e| RescaleRenderElement::from_element(e, at, f)).collect())
}

/// Where a point of the zoomed picture of an output lies on the output: (p − c) · f + c.
#[cfg(test)]
fn shown_at(p: f64, c: f64, f: f64) -> f64 {
    (p - c) * f + c
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn factors() {
        assert_eq!(clamp(0.5), 1.0);
        assert_eq!(clamp(f64::NAN), 1.0);
        assert_eq!(clamp(1.0), 1.0);
        assert_eq!(clamp(1.004), 1.0);
        assert_eq!(clamp(1.5), 1.5);
        assert_eq!(clamp(99.0), MAX);
    }

    /// The centre stays on the output: a pointer past its edge (after a mode or scale change)
    /// is taken to the nearest pixel, so the view never shows what lies beyond.
    #[test]
    fn centre_is_clamped() {
        let o = Point::default();
        let p = inside(Point::from((2400.0, -30.0)), o, (1600.0, 900.0));
        assert_eq!((p.x, p.y), (1599.0, 0.0));
        let p = inside(Point::from((300.0, 200.0)), o, (1600.0, 900.0));
        assert_eq!((p.x, p.y), (300.0, 200.0));
        // Another output's rectangle at 1600,0.
        let p = inside(Point::from((100.0, 1200.0)), Point::from((1600.0, 0.0)), (1280.0, 800.0));
        assert_eq!((p.x, p.y), (1600.0, 799.0));
        // An output without a mode yet (0×0) never panics (clamp needs min ≤ max).
        let p = inside(Point::from((5.0, 5.0)), o, (0.0, 0.0));
        assert_eq!((p.x, p.y), (0.0, 0.0));
    }

    /// The pointer's point stays, and the output's corner shows pointer × (1 − 1/f) (Hyprland's
    /// attached camera, luneod's desktop::zoom_view).
    #[test]
    fn view_follows_the_pointer() {
        let (c, f) = (300.0, 2.0);
        assert_eq!(shown_at(c, c, f), c);
        let corner = c * (1.0 - 1.0 / f);
        assert_eq!(shown_at(corner, c, f), 0.0);
        // The far edge of a 1600 wide output: the view never leaves it.
        let far = corner + 1600.0 / f;
        assert_eq!(shown_at(far, c, f), 1600.0);
    }
}
