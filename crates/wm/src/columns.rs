//! Scrolling columns (R2, SPEC 2026-12-16 "Inseln verworfen"; KC: one window per column, a new
//! column half the width, centred while all of them fit): the tiles stand side by side in their
//! order, each as wide as its share of the tiling area. When they are wider than the area, the
//! workspace scrolls so the focused column is whole on the screen (as little as needed).
//!
//! A column that lies wholly out of sight is put right next to the work area's edge: no window of
//! a workspace reaches farther out than one work area's width, so it never shows on the
//! neighbouring workspace (they lie two widths apart).

use crate::gridsplit::{self, Split};
use crate::wspaces::Rect;

/// A new column's share of the tiling area's width.
pub const WIDTH: f64 = 0.5;

/// Left edge (from the first column's) and width of every column, in px of an area `aw` wide.
fn spans(widths: &[f64], aw: f64) -> Vec<(f64, f64)> {
    let mut x = 0.0;
    widths
        .iter()
        .map(|w| {
            let w = (w * aw).round().max(1.0);
            let s = (x, w);
            x += w;
            s
        })
        .collect()
}

/// The scroll (px from the first column's left edge to the area's) that keeps `scroll` within
/// the columns; 0 when they all fit.
fn clamp(spans: &[(f64, f64)], scroll: f64, aw: f64) -> f64 {
    let total = spans.last().map_or(0.0, |(x, w)| x + w);
    if total <= aw { 0.0 } else { scroll.clamp(0.0, total - aw) }
}

/// The scroll that shows column `i` whole, moving as little as needed from `scroll`.
pub fn reveal(widths: &[f64], i: usize, scroll: f64, aw: f64) -> f64 {
    let sp = spans(widths, aw);
    let mut s = clamp(&sp, scroll, aw);
    if let Some(&(x, w)) = sp.get(i) {
        if x < s {
            s = x;
        } else if x + w > s + aw {
            s = x + w - aw;
        }
    }
    clamp(&sp, s, aw)
}

/// Every column's tile in `area` (relative to the workspace's middle, `view_w` the work area's
/// width), half the inner gap taken off each side.
pub fn rects(widths: &[f64], scroll: f64, area: Rect, view_w: f64, gap: f64) -> Vec<Rect> {
    let sp = spans(widths, area.w);
    let total = sp.last().map_or(0.0, |(x, w)| x + w);
    let left = if total <= area.w { area.x + ((area.w - total) / 2.0).round() } else { area.x - clamp(&sp, scroll, area.w) };
    let one = Split::equal(1, (1, 1));
    let half = view_w / 2.0;
    sp.iter()
        .map(|&(x, w)| {
            let mut r = gridsplit::tile(&one, (0, 0), Rect { x: left + x, w, ..area }, gap);
            if r.x + r.w <= -half {
                r.x = -half - r.w;
            } else if r.x >= half {
                r.x = half;
            }
            r
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const AREA: Rect = Rect { x: -800.0, y: -450.0, w: 1600.0, h: 900.0 };

    #[test]
    fn few_columns_stand_in_the_middle() {
        let r = rects(&[WIDTH], 0.0, AREA, 1600.0, 0.0);
        assert_eq!(r[0], Rect { x: -400.0, y: -450.0, w: 800.0, h: 900.0 });
        let r = rects(&[WIDTH, WIDTH], 300.0, AREA, 1600.0, 0.0);
        assert_eq!((r[0].x, r[1].x), (-800.0, 0.0), "they fit: no scrolling");
    }

    #[test]
    fn the_focused_column_comes_into_sight() {
        let w = [WIDTH; 4];
        assert_eq!(reveal(&w, 0, 0.0, 1600.0), 0.0);
        assert_eq!(reveal(&w, 1, 0.0, 1600.0), 0.0, "already whole");
        assert_eq!(reveal(&w, 2, 0.0, 1600.0), 800.0);
        assert_eq!(reveal(&w, 3, 0.0, 1600.0), 1600.0);
        assert_eq!(reveal(&w, 1, 1600.0, 1600.0), 800.0, "back left as little as needed");
        // Never past the last column.
        assert_eq!(reveal(&w, 3, 9000.0, 1600.0), 1600.0);
    }

    #[test]
    fn columns_out_of_sight_stay_next_to_the_area() {
        let w = [WIDTH, WIDTH, 1.0, WIDTH, WIDTH];
        let r = rects(&w, 1600.0, AREA, 1600.0, 0.0);
        // Scrolled to the wide third column: the first two are out of sight on the left.
        assert_eq!(r[2], Rect { x: -800.0, y: -450.0, w: 1600.0, h: 900.0 });
        assert_eq!(r[0].x + r[0].w, -800.0);
        assert_eq!(r[1].x + r[1].w, -800.0);
        assert_eq!((r[3].x, r[4].x), (800.0, 800.0));
        // A column partly in sight keeps its place.
        let r = rects(&w, 1200.0, AREA, 1600.0, 0.0);
        assert_eq!(r[1].x, -1200.0);
    }
}
