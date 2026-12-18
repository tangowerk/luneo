//! A grid's own dividers (B-160, kept for workspaces): Super + right button on a tile moves the
//! divider next to the corner. The tiles of the full rows share column widths, the last row (when
//! it isn't full) has its own, and every row its height; all as shares of the tiling area. A grid
//! of another shape (a window more or less) starts from equal tiles again. The master layout lays
//! its two columns out with the same arithmetic (wspaces.rs).

use crate::wspaces::Rect;

/// Shares of a grid's tiling area (see the module text). Each list sums to 1.
#[derive(Debug, Clone, PartialEq)]
pub struct Split {
    pub n: usize,
    pub cols: Vec<f64>,
    pub rows: Vec<f64>,
    /// The last row's tiles, when it isn't full (else empty).
    pub last: Vec<f64>,
}

impl Split {
    pub fn equal(n: usize, (cols, rows): (usize, usize)) -> Split {
        let last = n.saturating_sub((rows.max(1) - 1) * cols);
        let even = |k: usize| vec![1.0 / k.max(1) as f64; k.max(1)];
        Split { n, cols: even(cols), rows: even(rows), last: if last != cols { even(last) } else { Vec::new() } }
    }

    /// Whether it was made for a grid of n windows of this shape.
    pub fn fits(&self, n: usize, shape: (usize, usize)) -> bool {
        let e = Split::equal(n, shape);
        self.n == n && self.cols.len() == e.cols.len() && self.rows.len() == e.rows.len() && self.last.len() == e.last.len()
    }

    /// The shares a tile in `row` is laid out by across.
    fn across(&self, row: usize) -> &[f64] {
        if row + 1 == self.rows.len() && !self.last.is_empty() { &self.last } else { &self.cols }
    }

    /// The divider next to tile (row, col) on the sides in `edges` moved by `d` px of an area
    /// `size`; no tile gets narrower or lower than `min`.
    pub fn moved(&self, (row, col): (usize, usize), edges: (i32, i32), d: (f64, f64), size: (f64, f64), min: (f64, f64)) -> Split {
        let mut s = self.clone();
        let across = if row + 1 == s.rows.len() && !s.last.is_empty() { &mut s.last } else { &mut s.cols };
        shift(across, col, edges.0, d.0 / size.0.max(1.0), min.0 / size.0.max(1.0));
        shift(&mut s.rows, row, edges.1, d.1 / size.1.max(1.0), min.1 / size.1.max(1.0));
        s
    }
}

/// Moves the divider on side `side` (-1 before, 1 after) of share k by f, both neighbours at
/// least `min`.
pub fn shift(v: &mut [f64], k: usize, side: i32, f: f64, min: f64) {
    let b = match side {
        1 if k + 1 < v.len() => k,
        -1 if k > 0 => k - 1,
        _ => return,
    };
    let total = v[b] + v[b + 1];
    let a = if total <= 2.0 * min { total / 2.0 } else { (v[b] + f).clamp(min, total - min) };
    v[b] = a;
    v[b + 1] = total - a;
}

/// Tile (row, col) of a split `area`, `gap` between tiles (half of it taken off each side), the
/// edges rounded one way (half up) so neighbours share them.
pub fn tile(s: &Split, (row, col): (usize, usize), area: Rect, gap: f64) -> Rect {
    let edge = |v: &[f64], k: usize| v[..k].iter().sum::<f64>();
    let across = s.across(row);
    let (fx0, fx1) = (edge(across, col), edge(across, col + 1));
    let (fy0, fy1) = (edge(&s.rows, row), edge(&s.rows, row + 1));
    let r = |v: f64| (v + 0.5).floor();
    let g = gap / 2.0;
    let (x0, x1) = (r(area.x + fx0 * area.w + g), r(area.x + fx1 * area.w - g));
    let (y0, y1) = (r(area.y + fy0 * area.h + g), r(area.y + fy1 * area.h - g));
    Rect { x: x0, y: y0, w: (x1 - x0).max(1.0), h: (y1 - y0).max(1.0) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_divider_moves_and_neighbours_share_it() {
        let area = Rect { x: 0.0, y: 0.0, w: 1600.0, h: 900.0 };
        // 3 windows on a wide screen: one row of three.
        let s = Split::equal(3, (3, 1));
        let s2 = s.moved((0, 0), (1, 1), (200.0, 50.0), (area.w, area.h), (160.0, 100.0));
        let (a, b, c) = (tile(&s2, (0, 0), area, 0.0), tile(&s2, (0, 1), area, 0.0), tile(&s2, (0, 2), area, 0.0));
        assert_eq!(a.x + a.w, b.x);
        assert!((a.w - (1600.0 / 3.0 + 200.0)).abs() <= 1.0, "{a:?}");
        assert_eq!(c, tile(&s, (0, 2), area, 0.0), "the third tile stays");
        assert_eq!(a.h, 900.0, "one row: no divider below");
        // Not below the smallest tile.
        let s3 = s.moved((0, 1), (-1, 0), (-2000.0, 0.0), (area.w, area.h), (160.0, 100.0));
        assert!((tile(&s3, (0, 0), area, 0.0).w - 160.0).abs() <= 1.0);
    }

    #[test]
    fn the_last_row_has_its_own_dividers() {
        let area = Rect { x: 0.0, y: 0.0, w: 1600.0, h: 900.0 };
        // 5 windows: 3 + 2.
        let s = Split::equal(5, (3, 2));
        assert_eq!(s.last.len(), 2);
        let s2 = s.moved((1, 0), (1, -1), (100.0, -100.0), (area.w, area.h), (160.0, 100.0));
        assert_eq!(s2.cols, s.cols, "full rows keep their columns");
        assert!(s2.last[0] > s.last[0]);
        assert!(s2.rows[0] < s.rows[0]);
        assert!(s2.fits(5, (3, 2)) && !s2.fits(6, (3, 2)) && !s2.fits(5, (2, 3)));
    }
}
