//! The divider of a dual view (B-199 step 3, mockup b199-views "Trenner"): a grip in the gap between
//! the two apps. Dragging it moves the split (it snaps to 50:50, 60:40 and 70:30 either way), a
//! double click puts it back to 50:50. Each monitor keeps its split (stage.rs `ratios`, saved by
//! world.rs). luneod shows the ratio while it changes (it reads it from the tiles' places).
//! The dual view ends with the mouse (2026-12-19): an × below the grip under the pointer leaves
//! the app focused last alone; the divider pushed past an edge hides the half it squeezed (that
//! half darkens with an × while letting go would do so).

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
/// The × below the grip: its size and its distance from the grip's end (logical px).
const X_SIZE: i32 = 22;
const X_GAP: i32 = 10;
/// The divider pushed this far (share of the area) toward an edge: letting go hides that half.
const EDGE_OUT: f64 = 0.12;

#[derive(Default)]
pub struct Divider {
    /// The view whose divider has the pointer.
    hot: Option<u32>,
    drag: Option<Drag>,
    /// The last press on a divider (view, when): a second one soon after resets it.
    last: Option<(u32, Instant)>,
    /// The press of a button the divider took: its release goes nowhere either.
    eat: Option<u32>,
    /// The pointer is on the hot divider's ×.
    on_x: bool,
    ids: Vec<Id>,
}

#[derive(Clone, Copy)]
struct Drag {
    vid: u32,
    /// Pointer x and split when it started; the width the split is a share of.
    x0: f64,
    r0: f64,
    w: f64,
    /// The half (0 left, 1 right) letting go hides: the divider is past its edge.
    out: Option<usize>,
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
    if above || on_top_layer(wm, pos) {
        return None;
    }
    Some(line)
}

/// The × of view `vid`'s divider (world): below the grip, centred on the line.
fn x_box(l: &Line) -> Rectangle<f64, Logical> {
    let y = l.hit.loc.y + l.hit.size.h / 2.0 + (GRIP_HOT_H / 2 + X_GAP) as f64;
    let s = X_SIZE as f64;
    Rectangle::new((l.x - s / 2.0, y).into(), (s, s).into())
}

/// The pointer is on a top or overlay layer surface (luneod's drop-down, a menu).
fn on_top_layer(wm: &Wm, pos: Point<f64, Logical>) -> bool {
    let Some(output) = wm.output.as_ref() else { return false };
    let Some(out) = wm.space.output_geometry(output) else { return false };
    let map = smithay::desktop::layer_map_for_output(output);
    [smithay::wayland::shell::wlr_layer::Layer::Top, smithay::wayland::shell::wlr_layer::Layer::Overlay]
        .into_iter()
        .any(|l| crate::layers::under(&map, l, pos - out.loc.to_f64(), &wm.mapped_layers).is_some())
}

/// Whether `pos` is on the × of view `vid`'s divider (shown while that divider is hot), with
/// nothing on a top layer above it.
fn on_x(wm: &Wm, vid: u32, pos: Point<f64, Logical>) -> bool {
    lines(wm).iter().find(|l| l.vid == vid).is_some_and(|l| x_box(l).contains(pos)) && !on_top_layer(wm, pos)
}

/// The app that stays when view `vid`'s dual view ends by its ×: the one focused there last.
fn kept(wm: &Wm, vid: u32) -> Option<u32> {
    let v = wm.stage.view(vid)?;
    v.last.filter(|l| v.tiles.contains(l)).or_else(|| v.tiles.first().copied())
}

/// The divider has the pointer (under it or dragged): focus doesn't follow the mouse meanwhile.
pub fn holds(wm: &Wm) -> bool {
    wm.div.hot.is_some() || wm.div.drag.is_some()
}

fn set_cursor(wm: &mut Wm, icon: Option<CursorIcon>) {
    wm.cursor = icon.map_or_else(CursorImageStatus::default_named, CursorImageStatus::Named);
    // The next client under the pointer sets its own shape again.
    wm.cursor_client = None;
    crate::backend::apply_cursor(wm);
}

/// The pointer moved to `pos` (global). A drag moves the split; otherwise a divider under the
/// pointer lights up. True when the divider has the pointer now.
pub fn pointer(wm: &mut Wm, pos: Point<f64, Logical>) -> bool {
    if let Some(d) = wm.div.drag {
        let mut r = d.r0 + (pos.x - d.x0) / d.w;
        let out = if r < EDGE_OUT {
            Some(0)
        } else if r > 1.0 - EDGE_OUT {
            Some(1)
        } else {
            None
        };
        if out != d.out {
            if let Some(d) = wm.div.drag.as_mut() {
                d.out = out;
            }
            wm.schedule_redraw();
        }
        if let Some(s) = SNAPS.iter().find(|s| ((r - **s) * d.w).abs() < SNAP_PX) {
            r = *s;
        }
        if wm.stage.set_ratio(d.vid, r) {
            wm.ws_dirty = true;
            wm.relayout();
        }
        return true;
    }
    // The × of the hot divider keeps it hot (it lies over an app, beside the grab area).
    let hot = at(wm, pos).map(|l| l.vid).or_else(|| wm.div.hot.filter(|v| on_x(wm, *v, pos)));
    let x = hot.is_some_and(|v| on_x(wm, v, pos));
    if hot != wm.div.hot || x != wm.div.on_x {
        let icon = |h: Option<u32>, x: bool| h.map(|_| if x { CursorIcon::Pointer } else { CursorIcon::ColResize });
        let was = icon(wm.div.hot, wm.div.on_x);
        wm.div.hot = hot;
        wm.div.on_x = x;
        wm.schedule_redraw();
        if was != icon(hot, x) {
            set_cursor(wm, icon(hot, x));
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
        if let Some(d) = wm.div.drag.take() {
            if let Some(i) = d.out {
                // Pushed past an edge: the squeezed half goes, the split is the one before.
                let keep = wm.stage.view(d.vid).and_then(|v| v.tiles.get(1 - i).copied());
                wm.stage.set_ratio(d.vid, d.r0);
                if let Some(k) = keep {
                    wm.keep_alone(d.vid, k);
                }
            }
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
    if let Some(vid) = wm.div.hot.filter(|v| on_x(wm, *v, pos)) {
        wm.div.eat = Some(button);
        wm.div.last = None;
        if let Some(k) = kept(wm, vid) {
            wm.keep_alone(vid, k);
        }
        return true;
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
    wm.div.drag = Some(Drag { vid: line.vid, x0: pos.x, r0: v.ratio, w: v.area_w().max(1.0), out: None });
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
        wm.div.on_x = false;
        set_cursor(wm, None);
    }
}

type Rects = Vec<(Rectangle<i32, Logical>, [f32; 4], bool)>;

/// An × of `size` px at x, y (out-local), strokes 2 px: front to back into `rects`.
fn cross(rects: &mut Rects, x: i32, y: i32, size: i32, colour: [f32; 4], hot: bool) {
    for i in 0..size - 1 {
        rects.push((Rectangle::new((x + i, y + i).into(), (2, 2).into()), colour, hot));
        rects.push((Rectangle::new((x + size - 2 - i, y + i).into(), (2, 2).into()), colour, hot));
    }
}

/// A rounded square button (corners cut by one px): front to back into `rects`.
fn plate(rects: &mut Rects, r: Rectangle<i32, Logical>, colour: [f32; 4], hot: bool) {
    let (x, y, w, h) = (r.loc.x, r.loc.y, r.size.w, r.size.h);
    let rr = |x: i32, y: i32, w: i32, h: i32| Rectangle::<i32, Logical>::new((x, y).into(), (w, h).into());
    rects.push((rr(x, y + 2, w, h - 4), colour, hot));
    rects.push((rr(x + 2, y, w - 4, 2), colour, hot));
    rects.push((rr(x + 2, y + h - 2, w - 4, 2), colour, hot));
    rects.push((rr(x + 1, y + 1, 1, 1), colour, hot));
    rects.push((rr(x + w - 2, y + 1, 1, 1), colour, hot));
    rects.push((rr(x + 1, y + h - 2, 1, 1), colour, hot));
    rects.push((rr(x + w - 2, y + h - 2, 1, 1), colour, hot));
}

/// The grips on an output at `out_loc` (scale `os`): a short rounded bar in the middle of each
/// divider, faint; taller and in the accent colour under the pointer and while dragged, with
/// the × below it. A drag past an edge darkens the half that would go, with a large × on it.
pub fn elements(wm: &mut Wm, out: Rectangle<i32, Logical>, os: f64) -> Vec<SolidColorRenderElement> {
    let ls = lines(wm);
    let active = wm.div.drag.map(|d| d.vid).or(wm.div.hot);
    let accent = crate::focusfx::accent(wm);
    let mut rects: Rects = Vec::new();
    if let Some((vid, i)) = wm.div.drag.and_then(|d| Some((d.vid, d.out?))) {
        let tile = wm.stage.view(vid).and_then(|v| v.tiles.get(i).copied().and_then(|t| v.rect(t)));
        if let Some(t) = tile {
            let r = Rectangle::<i32, Logical>::new(
                ((t.x.round() as i32) - out.loc.x, (t.y.round() as i32) - out.loc.y).into(),
                (t.w.round() as i32, t.h.round() as i32).into(),
            );
            let s = 36.min(r.size.w - 8).max(10);
            cross(&mut rects, r.loc.x + (r.size.w - s) / 2, r.loc.y + (r.size.h - s) / 2, s, [0.95, 0.95, 0.96, 1.0], true);
            rects.push((r, [0.0, 0.0, 0.0, 0.55], true));
        }
    }
    for l in ls.iter().filter(|l| l.hit.to_i32_round::<i32>().overlaps(out)) {
        if wm.div.drag.is_none() && wm.div.hot == Some(l.vid) {
            let b = x_box(l).to_i32_round::<i32>();
            let b = Rectangle::new((b.loc.x - out.loc.x, b.loc.y - out.loc.y).into(), b.size);
            let on = wm.div.on_x;
            let bg = if on { [accent[0], accent[1], accent[2], 1.0] } else { [0.16, 0.16, 0.18, 0.92] };
            let s = X_SIZE / 2;
            cross(&mut rects, b.loc.x + (b.size.w - s) / 2, b.loc.y + (b.size.h - s) / 2, s, [0.95, 0.95, 0.96, 1.0], on);
            plate(&mut rects, b, bg, on);
        }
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
            // Premultiplied; the look's state is the commit (a change of colour damages it: the
            // ids go by position, so an element may take another's place and colour).
            let c = [c[0] * c[3], c[1] * c[3], c[2] * c[3], c[3]];
            let look = c.iter().fold(hot as usize, |k, v| k.wrapping_mul(31).wrapping_add(v.to_bits() as usize));
            SolidColorRenderElement::new(wm.div.ids[i].clone(), phys(rect), CommitCounter::from(look), c, Kind::Unspecified)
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
