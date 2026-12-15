//! Island windows of their own size (B-160): Super + right button on a window that lies on
//! cells gives it a size of its own; on a grid island it moves the divider next to the corner.
//!
//! Cells: every column is as wide as its widest window (with its column of luneo's facts) and
//! every row as high as its highest window, so neighbours move aside instead of overlapping. Odd
//! rows still lie halfway between two columns; a row whose windows would touch there is pushed
//! apart from left to right. With no window of its own size the lattice is the old one exactly
//! (`isles::world`).
//!
//! Grid: the tiles of the full rows share column widths, the last row (when it isn't full) has
//! its own, and every row its height; all as shares of the tiling area. A grid of another shape
//! (a window more or less) starts from equal tiles again.

use std::collections::{BTreeMap, HashMap};

use crate::isles::{GAP, INFO, Rect, SPACE_X, SPACE_Y};

/// What lays out an island's cells: the size every island window has, the windows' own sizes
/// and the largest size a window may take (0: no limit).
#[derive(Clone, Copy)]
pub struct Sizing<'a> {
    pub base: (i32, i32),
    pub own: &'a HashMap<u32, (i32, i32)>,
    pub limit: (i32, i32),
    /// Fullscreen island windows: their monitor's size, uncapped (the neighbours move aside).
    pub full: Option<&'a HashMap<u32, (i32, i32)>>,
}

impl Sizing<'_> {
    /// A window's size on its cell.
    pub fn of(&self, win: u32) -> (i32, i32) {
        if let Some(&size) = self.full.and_then(|f| f.get(&win)) {
            return size;
        }
        let Some(&(w, h)) = self.own.get(&win) else { return self.base };
        let cap = |v: i32, hi: i32| if hi > 0 { v.min(hi) } else { v };
        (cap(w, self.limit.0).max(1), cap(h, self.limit.1).max(1))
    }

    /// Width of a window with its column, and its height.
    fn group(&self, win: u32) -> (f64, f64) {
        let (w, h) = self.of(win);
        ((w + GAP + INFO) as f64, h as f64)
    }
}

/// Column and row pitches of one island's cells.
pub struct Lattice {
    cols: BTreeMap<i32, f64>,
    rows: BTreeMap<i32, f64>,
    px: f64,
    py: f64,
}

impl Lattice {
    /// `cells`: (window, column, row) of every cell the island holds (minimized and floating
    /// windows' home cells included: they keep their room).
    pub fn new(cells: &[(u32, i32, i32)], sz: Sizing) -> Lattice {
        let (gw, gh) = ((sz.base.0 + GAP + INFO) as f64, sz.base.1 as f64);
        let mut l = Lattice { cols: BTreeMap::new(), rows: BTreeMap::new(), px: gw + SPACE_X, py: gh + SPACE_Y };
        for &(win, c, r) in cells {
            let (w, h) = sz.group(win);
            let pc = l.cols.entry(c).or_insert(0.0);
            *pc = pc.max(w + SPACE_X);
            let pr = l.rows.entry(r).or_insert(0.0);
            *pr = pr.max(h + SPACE_Y);
        }
        l
    }

    fn pitch(m: &BTreeMap<i32, f64>, k: i32, base: f64) -> f64 {
        m.get(&k).copied().unwrap_or(base)
    }

    /// Centre of slot k along one axis: slot 0 at 0, each step half of both pitches.
    fn along(m: &BTreeMap<i32, f64>, k: i32, base: f64) -> f64 {
        let step = |a: i32| (Self::pitch(m, a, base) + Self::pitch(m, a + 1, base)) / 2.0;
        if k >= 0 { (0..k).map(step).sum() } else { -(k..0).map(step).sum::<f64>() }
    }

    /// Centre of cell (c, r) (window and column) relative to the island's origin, before the
    /// row is pushed apart: odd rows halfway between column c and c + 1.
    pub fn nominal(&self, c: i32, r: i32) -> (f64, f64) {
        let x = Self::along(&self.cols, c, self.px);
        let x = if r.rem_euclid(2) != 0 { (x + Self::along(&self.cols, c + 1, self.px)) / 2.0 } else { x };
        (x, Self::along(&self.rows, r, self.py))
    }
}

/// Centres of all cells (window and column, relative to the island's origin, before jitter):
/// the lattice's, a row pushed apart from left to right where two windows would come closer
/// than SPACE_X.
pub fn centres(cells: &[(u32, i32, i32)], sz: Sizing) -> HashMap<u32, (f64, f64)> {
    let l = Lattice::new(cells, sz);
    let mut rows: BTreeMap<i32, Vec<(f64, u32)>> = BTreeMap::new();
    let mut out = HashMap::new();
    for &(win, c, r) in cells {
        let (x, y) = l.nominal(c, r);
        rows.entry(r).or_default().push((x, win));
        out.insert(win, (x, y));
    }
    for row in rows.values_mut() {
        row.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
        let mut prev: Option<(f64, f64)> = None;
        for (x, win) in row.iter_mut() {
            let w = sz.group(*win).0;
            if let Some((px, pw)) = prev {
                *x = x.max(px + (pw + w) / 2.0 + SPACE_X);
            }
            prev = Some((*x, w));
            if let Some(p) = out.get_mut(win) {
                p.0 = *x;
            }
        }
    }
    out
}

/// Shares of a grid island's tiling area (see the module text). Each list sums to 1.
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
fn shift(v: &mut [f64], k: usize, side: i32, f: f64, min: f64) {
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

    const BASE: (i32, i32) = (1000, 800);

    fn sz(own: &HashMap<u32, (i32, i32)>) -> Sizing<'_> {
        Sizing { base: BASE, own, limit: (0, 0), full: None }
    }

    /// Window rectangles (without column) from centres, as Island::rect lays them.
    fn rects(cells: &[(u32, i32, i32)], s: Sizing) -> Vec<(u32, Rect)> {
        let c = centres(cells, s);
        cells
            .iter()
            .map(|&(win, _, _)| {
                let (x, y) = c[&win];
                let (gw, h) = s.group(win);
                (win, Rect { x: x - gw / 2.0, y: y - h / 2.0, w: gw, h })
            })
            .collect()
    }

    fn apart(a: &Rect, b: &Rect) -> bool {
        a.x + a.w + SPACE_X - 0.01 <= b.x
            || b.x + b.w + SPACE_X - 0.01 <= a.x
            || a.y + a.h + SPACE_Y - 0.01 <= b.y
            || b.y + b.h + SPACE_Y - 0.01 <= a.y
    }

    const CLUSTER: [(u32, i32, i32); 7] = [(1, 0, 0), (2, 0, -1), (3, 1, 0), (4, -1, 0), (5, -1, 1), (6, 0, 1), (7, 1, -1)];

    #[test]
    fn without_own_sizes_the_lattice_is_the_old_one() {
        let own = HashMap::new();
        let c = centres(&CLUSTER, sz(&own));
        let px = (BASE.0 + GAP + INFO) as f64 + SPACE_X;
        let py = BASE.1 as f64 + SPACE_Y;
        for &(win, col, row) in &CLUSTER {
            let shift = if row.rem_euclid(2) != 0 { px / 2.0 } else { 0.0 };
            assert_eq!(c[&win], (col as f64 * px + shift, row as f64 * py), "window {win}");
        }
    }

    #[test]
    fn a_bigger_window_pushes_its_neighbours_away() {
        let mut own = HashMap::new();
        for (w, size) in [(1, (2000, 1300)), (5, (400, 300)), (7, (1600, 900))] {
            own.insert(w, size);
            let r = rects(&CLUSTER, sz(&own));
            for (i, (a, ra)) in r.iter().enumerate() {
                for (b, rb) in &r[i + 1..] {
                    assert!(apart(ra, rb), "{w}: {a} {ra:?} / {b} {rb:?}");
                }
            }
        }
    }

    #[test]
    fn a_fullscreen_window_takes_its_monitor_and_ignores_the_limit() {
        let own = HashMap::new();
        let mut full = HashMap::new();
        full.insert(1, (3440, 1440));
        let s = Sizing { base: BASE, own: &own, limit: (1800, 1000), full: Some(&full) };
        assert_eq!(s.of(1), (3440, 1440));
        let r = rects(&CLUSTER, s);
        for (i, (a, ra)) in r.iter().enumerate() {
            for (b, rb) in &r[i + 1..] {
                assert!(apart(ra, rb), "{a} {ra:?} / {b} {rb:?}");
            }
        }
    }

    #[test]
    fn odd_rows_keep_their_order() {
        // A huge window in column 0 of an odd row: its right neighbour moves, the left stays.
        let cells = [(1, -1, 1), (2, 0, 1), (3, 1, 1)];
        let mut own = HashMap::new();
        let before = centres(&cells, sz(&own));
        own.insert(2, (3000, 800));
        let after = centres(&cells, sz(&own));
        assert!(after[&1].0 < after[&2].0 && after[&2].0 < after[&3].0);
        assert!(after[&3].0 > before[&3].0);
    }

    #[test]
    fn the_limit_caps_own_sizes() {
        let mut own = HashMap::new();
        own.insert(1, (5000, 5000));
        let s = Sizing { base: BASE, own: &own, limit: (1800, 1000), full: None };
        assert_eq!(s.of(1), (1800, 1000));
        assert_eq!(s.of(2), BASE);
    }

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
