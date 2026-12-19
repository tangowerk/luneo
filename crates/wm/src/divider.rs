//! The divider of a dual view (B-199 step 3, mockup b199-views "Trenner"): a grip in the gap between
//! the two apps. Dragging it moves the split (it snaps to 50:50, 60:40 and 70:30 either way), a
//! double click puts it back to 50:50. Each monitor keeps its split (stage.rs `ratios`, saved by
//! world.rs). luneod shows the ratio while it changes (it reads it from the tiles' places).

use std::time::Instant;

use smithay::backend::input::ButtonState;
use smithay::backend::renderer::element::Id;
use smithay::backend::renderer::element::Kind;
use smithay::backend::renderer::element::solid::SolidColorRenderElement;
use smithay::backend::renderer::utils::CommitCounter;
use smithay::input::pointer::{CursorIcon, CursorImageStatus};
use smithay::utils::{Logical, Physical, Point, Rectangle, Size};

use crate::state::Wm;

const BTN_LEFT: u32 = 0x110;
/// The grab area reaches this far into each app beside the gap (logical px), and is at least
/// `MIN_HIT` wide (no gap at all: `[look] gap = 0`).
const REACH: f64 = 3.0;
const MIN_HIT: f64 = 10.0;
/// Splits the divider snaps to (left share), and how close it must come (px).
const SNAPS: [f64; 5] = [0.3, 0.4, 0.5, 0.6, 0.7];
const SNAP_PX: f64 = 14.0;
/// Two presses within this time are a double click.
const DOUBLE_MS: u128 = 400;
/// The grip: width, height; height under the pointer and while dragged (mockup: 3×44, 80 active).
const GRIP_W: i32 = 3;
const GRIP_H: i32 = 44;
const GRIP_HOT_H: i32 = 80;

#[derive(Default)]
pub struct Divider {
    /// The view whose divider has the pointer.
    hot: Option<u32>,
    drag: Option<Drag>,
    /// The last press on a divider (view, when): a second one soon after resets it.
    last: Option<(u32, Instant)>,
    /// The press of a button the divider took: its release goes nowhere either.
    eat: Option<u32>,
    ids: Vec<Id>,
}

#[derive(Clone, Copy)]
struct Drag {
    vid: u32,
    /// Pointer x and split when it started; the width the split is a share of.
    x0: f64,
    r0: f64,
    w: f64,
}

/// Where a view's divider lies: its view, the centre line's x and the grab area (world).
struct Line {
    vid: u32,
    x: f64,
    hit: Rectangle<f64, Logical>,
}

/// The dividers of every dual view whose two apps lie in their tiles (no fullscreen, no
/// maximized app, no start page).
fn lines(wm: &Wm) -> Vec<Line> {
    let mut out = Vec::new();
    for v in wm.stage.views.iter().filter(|v| v.dual() && v.start.is_none()) {
        let plain = v.tiles.iter().all(|t| wm.win(*t).is_some_and(|w| !w.fullscreen && !w.maximized && !w.hidden));
        if !plain {
            continue;
        }
        let (Some(a), Some(b)) = (v.rect(v.tiles[0]), v.rect(v.tiles[1])) else { continue };
        let (l, r) = (a.x + a.w, b.x);
        let x = (l + r) / 2.0;
        let half = ((r - l) / 2.0 + REACH).max(MIN_HIT / 2.0);
        let (y0, y1) = (a.y.max(b.y), (a.y + a.h).min(b.y + b.h));
        if y1 <= y0 {
            continue;
        }
        out.push(Line { vid: v.id, x, hit: Rectangle::new((x - half, y0).into(), (2.0 * half, y1 - y0).into()) });
    }
    out
}

/// The divider under `pos` (global = world): only where nothing floats above the gap (a dialog,
/// a floating app, a top layer such as luneod's popup).
fn at(wm: &Wm, pos: Point<f64, Logical>) -> Option<Line> {
    let line = lines(wm).into_iter().find(|l| l.hit.contains(pos))?;
    let tiles = wm.stage.view(line.vid).map(|v| v.tiles.clone()).unwrap_or_default();
    let above = wm.space.element_under(pos).and_then(|(e, _)| wm.win_by_window(e)).is_some_and(|w| !tiles.contains(&w.id));
    if above || crate::headers::on_top_layer(wm, pos) {
        return None;
    }
    Some(line)
}

/// The divider has the pointer (under it or dragged): focus doesn't follow the mouse meanwhile.
pub fn holds(wm: &Wm) -> bool {
    wm.div.hot.is_some() || wm.div.drag.is_some()
}

fn set_cursor(wm: &mut Wm, on: bool) {
    wm.cursor = if on { CursorImageStatus::Named(CursorIcon::ColResize) } else { CursorImageStatus::default_named() };
    // The next client under the pointer sets its own shape again.
    wm.cursor_client = None;
    crate::backend::apply_cursor(wm);
}

/// The pointer moved to `pos` (global). A drag moves the split; otherwise a divider under the
/// pointer lights up. True when the divider has the pointer now.
pub fn pointer(wm: &mut Wm, pos: Point<f64, Logical>) -> bool {
    if let Some(d) = wm.div.drag {
        let mut r = d.r0 + (pos.x - d.x0) / d.w;
        if let Some(s) = SNAPS.iter().find(|s| ((r - **s) * d.w).abs() < SNAP_PX) {
            r = *s;
        }
        if wm.stage.set_ratio(d.vid, r) {
            wm.ws_dirty = true;
            wm.relayout();
        }
        return true;
    }
    let hot = at(wm, pos).map(|l| l.vid);
    if hot != wm.div.hot {
        let was = wm.div.hot.is_some();
        wm.div.hot = hot;
        wm.schedule_redraw();
        if was != hot.is_some() {
            set_cursor(wm, hot.is_some());
        }
    }
    hot.is_some()
}

/// A button at `pos` (global). True when the divider takes it: a left press starts a drag (a
/// second one soon after puts the split back to 50:50), its release ends it.
pub fn button(wm: &mut Wm, button: u32, state: ButtonState, pos: Point<f64, Logical>) -> bool {
    if state == ButtonState::Released {
        if wm.div.eat.take_if(|b| *b == button).is_none() {
            return false;
        }
        if wm.div.drag.take().is_some() {
            wm.save_ratios();
            // The pointer may have left the divider while dragging.
            pointer(wm, pos);
            wm.schedule_redraw();
        }
        return true;
    }
    if button != BTN_LEFT || wm.div.drag.is_some() {
        return wm.div.drag.is_some();
    }
    let Some(line) = at(wm, pos) else { return false };
    wm.div.eat = Some(button);
    let double = wm.div.last.take().is_some_and(|(v, t)| v == line.vid && t.elapsed().as_millis() < DOUBLE_MS);
    if double {
        wm.reset_split(line.vid);
        return true;
    }
    wm.div.last = Some((line.vid, Instant::now()));
    let Some(v) = wm.stage.view(line.vid) else { return true };
    wm.div.drag = Some(Drag { vid: line.vid, x0: pos.x, r0: v.ratio, w: v.area_w().max(1.0) });
    wm.div.hot = Some(line.vid);
    wm.schedule_redraw();
    true
}

/// The views changed (a view or its dual view went away): a stale divider lets go.
pub fn check(wm: &mut Wm) {
    let alive = |vid: u32| wm.stage.view(vid).is_some_and(|v| v.dual());
    if wm.div.drag.is_some_and(|d| !alive(d.vid)) {
        wm.div.drag = None;
    }
    if wm.div.hot.is_some_and(|v| !alive(v)) {
        wm.div.hot = None;
        set_cursor(wm, false);
    }
}

/// The grips on an output at `out_loc` (scale `os`): a short rounded bar in the middle of each
/// divider, faint; taller and in the accent colour under the pointer and while dragged.
pub fn elements(wm: &mut Wm, out: Rectangle<i32, Logical>, os: f64) -> Vec<SolidColorRenderElement> {
    let ls = lines(wm);
    let active = wm.div.drag.map(|d| d.vid).or(wm.div.hot);
    let accent = crate::focusfx::accent(wm);
    let mut rects = Vec::new();
    for l in ls.iter().filter(|l| l.hit.to_i32_round::<i32>().overlaps(out)) {
        let hot = active == Some(l.vid);
        let h = if hot { GRIP_H.max(GRIP_HOT_H) } else { GRIP_H }.min(l.hit.size.h as i32 - 4);
        if h < 8 {
            continue;
        }
        let x = (l.x - GRIP_W as f64 / 2.0).round() as i32 - out.loc.x;
        let y = (l.hit.loc.y + (l.hit.size.h - h as f64) / 2.0).round() as i32 - out.loc.y;
        let colour = if hot { [accent[0], accent[1], accent[2], 1.0] } else { [0.55, 0.55, 0.58, 0.55] };
        let r = |x: i32, y: i32, w: i32, h: i32| Rectangle::<i32, Logical>::new((x, y).into(), (w, h).into());
        // Rounded ends: the end rows one px narrower on each side.
        rects.push((r(x, y + 1, GRIP_W, h - 2), colour, hot));
        rects.push((r(x + 1, y, GRIP_W - 2, 1), colour, hot));
        rects.push((r(x + 1, y + h - 1, GRIP_W - 2, 1), colour, hot));
    }
    while wm.div.ids.len() < rects.len() {
        wm.div.ids.push(Id::new());
    }
    let phys = |r: Rectangle<i32, Logical>| -> Rectangle<i32, Physical> {
        let loc: Point<i32, Physical> = r.loc.to_f64().to_physical(os).to_i32_round();
        let end: Point<i32, Physical> = (r.loc + Point::from((r.size.w, r.size.h))).to_f64().to_physical(os).to_i32_round();
        Rectangle::new(loc, Size::from((end.x - loc.x, end.y - loc.y)))
    };
    rects
        .into_iter()
        .enumerate()
        .map(|(i, (rect, c, hot))| {
            // Premultiplied; the look's state is the commit (a change of colour damages it).
            let c = [c[0] * c[3], c[1] * c[3], c[2] * c[3], c[3]];
            SolidColorRenderElement::new(wm.div.ids[i].clone(), phys(rect), CommitCounter::from(hot as usize), c, Kind::Unspecified)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::SNAPS;

    #[test]
    fn snaps_are_symmetric() {
        for s in SNAPS {
            assert!(SNAPS.iter().any(|t| (t + s - 1.0).abs() < 1e-9), "{s} has no mirror");
        }
    }
}
