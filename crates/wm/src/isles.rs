//! The archipelago as a model: islands, the cells their windows sit on, and where everything
//! lies in the world (logical px). No Wayland here: luneo-wm maps the result into its space.
//!
//! As in luneo's Hyprland layout (assets/hypr/isle.lua, B-131): all windows of an island have the
//! same size and lie on grid cells (col, row); odd rows are shifted by half a cell, so an island
//! reads as a loose cluster. Each window has a column for luneo's facts on its right (INFO). A
//! new window takes the free cell nearest to the window that had the focus. Islands lie side by
//! side in the world, a stretch of sea between them.

/// luneo's column right of each window and the gap before it (luneod's island canvas).
pub const INFO: i32 = 340;
pub const GAP: i32 = 24;
/// Free space between cells.
const SPACE_X: f64 = 110.0;
const SPACE_Y: f64 = 70.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Rect {
    pub fn center(&self) -> (f64, f64) {
        (self.x + self.w / 2.0, self.y + self.h / 2.0)
    }
    pub fn union(&self, o: &Rect) -> Rect {
        let x = self.x.min(o.x);
        let y = self.y.min(o.y);
        Rect { x, y, w: (self.x + self.w).max(o.x + o.w) - x, h: (self.y + self.h).max(o.y + o.h) - y }
    }
}

#[derive(Debug, Clone)]
pub struct Cell {
    pub win: u32,
    pub c: i32,
    pub r: i32,
    /// Order of arrival (the oldest window carries the island's facts).
    pub rank: u64,
}

#[derive(Debug, Clone)]
pub struct Island {
    pub id: u32,
    pub name: String,
    pub cells: Vec<Cell>,
    /// The window focused here last: the camera comes back to it.
    pub last: Option<u32>,
    /// World position of cell (0, 0)'s centre.
    pub origin: (f64, f64),
    /// Where the user put the island on the map (its middle); None: in the row.
    pub place: Option<(f64, f64)>,
}

#[derive(Debug, Default)]
pub struct Isles {
    pub islands: Vec<Island>,
    next_id: u32,
    seq: u64,
    /// Window size (logical px) the last layout used.
    pub dims: (i32, i32),
}

pub const DIRS: [(&str, (i32, i32)); 4] = [("l", (-1, 0)), ("r", (1, 0)), ("u", (0, -1)), ("d", (0, 1))];

pub fn dir(s: &str) -> Option<(i32, i32)> {
    DIRS.iter().find(|(n, _)| *n == s).map(|(_, d)| *d)
}

/// Centre of a cell relative to the island's origin.
fn world(c: i32, r: i32, (w, h): (i32, i32)) -> (f64, f64) {
    let px = (w + GAP + INFO) as f64 + SPACE_X;
    let py = h as f64 + SPACE_Y;
    let shift = if r.rem_euclid(2) != 0 { px / 2.0 } else { 0.0 };
    (c as f64 * px + shift, r as f64 * py)
}

/// Small fixed offset per window, so the cluster doesn't look like a table.
fn jitter(win: u32, (w, _): (i32, i32)) -> (f64, f64) {
    let span = (w as f64 * 0.08).min(70.0);
    let h = (win as u64).wrapping_mul(2_654_435_761) % 1_000_003;
    (((h % 97) as f64 / 96.0 - 0.5) * span, (((h / 97) % 89) as f64 / 88.0 - 0.5) * span)
}

/// The free cell nearest to (c0, r0) and to the middle of the island, so the cluster stays round;
/// to the right first on a tie.
fn free_near(used: &[(i32, i32)], (c0, r0): (i32, i32), dims: (i32, i32)) -> (i32, i32) {
    let (x0, y0) = world(c0, r0, dims);
    let (mut mx, mut my) = (0.0, 0.0);
    for &(c, r) in used {
        let (x, y) = world(c, r, dims);
        mx += x;
        my += y;
    }
    if used.is_empty() {
        (mx, my) = (x0, y0);
    } else {
        mx /= used.len() as f64;
        my /= used.len() as f64;
    }
    let mut best = None;
    let mut bd = f64::INFINITY;
    for r in r0 - 3..=r0 + 3 {
        for c in c0 - 3..=c0 + 3 {
            if used.contains(&(c, r)) {
                continue;
            }
            let (x, y) = world(c, r, dims);
            let d = ((x - x0).powi(2) + ((y - y0) * 1.3).powi(2)).sqrt()
                + 0.8 * ((x - mx).powi(2) + ((y - my) * 1.3).powi(2)).sqrt()
                - if x > x0 { 1.0 } else { 0.0 };
            if d < bd {
                best = Some((c, r));
                bd = d;
            }
        }
    }
    best.unwrap_or((c0 + 1, r0))
}

impl Island {
    fn used(&self) -> Vec<(i32, i32)> {
        self.cells.iter().map(|c| (c.c, c.r)).collect()
    }

    pub fn cell(&self, win: u32) -> Option<&Cell> {
        self.cells.iter().find(|c| c.win == win)
    }

    /// The window's rectangle in the world.
    pub fn rect(&self, win: u32, dims: (i32, i32)) -> Option<Rect> {
        let cell = self.cell(win)?;
        let (x, y) = self.center_of(cell, dims);
        let (w, h) = (dims.0 as f64, dims.1 as f64);
        let group = w + (GAP + INFO) as f64;
        Some(Rect { x: (x - group / 2.0).floor(), y: (y - h / 2.0).floor(), w, h })
    }

    /// Where the camera looks when this window has the focus: the middle of the window and its column.
    pub fn focus_point(&self, win: u32, dims: (i32, i32)) -> Option<(f64, f64)> {
        let r = self.rect(win, dims)?;
        Some((r.x + (r.w + (GAP + INFO) as f64) / 2.0, r.y + r.h / 2.0))
    }

    fn center_of(&self, cell: &Cell, dims: (i32, i32)) -> (f64, f64) {
        let (x, y) = world(cell.c, cell.r, dims);
        let (jx, jy) = jitter(cell.win, dims);
        (self.origin.0 + x + jx, self.origin.1 + y + jy)
    }

    /// Everything the island covers (windows and their columns), relative to its origin.
    fn local_bounds(&self, dims: (i32, i32)) -> Option<Rect> {
        let (w, h) = (dims.0 as f64, dims.1 as f64);
        let group = w + (GAP + INFO) as f64;
        self.cells
            .iter()
            .map(|cell| {
                let (x, y) = world(cell.c, cell.r, dims);
                let (jx, jy) = jitter(cell.win, dims);
                Rect { x: x + jx - group / 2.0, y: y + jy - h / 2.0, w: group, h }
            })
            .reduce(|a, b| a.union(&b))
    }

    /// The island's extent in the world.
    pub fn bounds(&self, dims: (i32, i32)) -> Option<Rect> {
        self.local_bounds(dims).map(|r| Rect { x: r.x + self.origin.0, y: r.y + self.origin.1, ..r })
    }

    /// The window the island shows first: the one focused here last, else the oldest.
    pub fn front(&self) -> Option<u32> {
        self.last
            .filter(|w| self.cell(*w).is_some())
            .or_else(|| self.cells.iter().min_by_key(|c| c.rank).map(|c| c.win))
    }
}

impl Isles {
    pub fn island(&self, id: u32) -> Option<&Island> {
        self.islands.iter().find(|i| i.id == id)
    }

    fn island_mut(&mut self, id: u32) -> Option<&mut Island> {
        self.islands.iter_mut().find(|i| i.id == id)
    }

    pub fn index_of(&self, id: u32) -> Option<usize> {
        self.islands.iter().position(|i| i.id == id)
    }

    /// The island a window lies on.
    pub fn island_of(&self, win: u32) -> Option<&Island> {
        self.islands.iter().find(|i| i.cell(win).is_some())
    }

    /// A new island at the east end of the world. An empty name becomes `#<id>`.
    pub fn create(&mut self, name: &str) -> u32 {
        self.next_id += 1;
        let id = self.next_id;
        let name = if name.is_empty() { format!("#{id}") } else { name.to_string() };
        self.islands.push(Island { id, name, cells: Vec::new(), last: None, origin: (0.0, 0.0), place: None });
        id
    }

    /// The island with this name (created when none has it).
    pub fn named(&mut self, name: &str) -> u32 {
        match self.islands.iter().find(|i| i.name == name) {
            Some(i) => i.id,
            None => self.create(name),
        }
    }

    /// Puts a window on an island, on the free cell nearest to the window focused there last.
    pub fn add(&mut self, island: u32, win: u32) {
        self.remove(win);
        self.seq += 1;
        let rank = self.seq;
        let dims = self.dims;
        let Some(isl) = self.island_mut(island) else { return };
        let used = isl.used();
        let near = isl.last.and_then(|l| isl.cell(l)).map(|c| (c.c, c.r)).or_else(|| used.first().copied());
        let (c, r) = match near {
            Some(n) => free_near(&used, n, dims),
            None => (0, 0),
        };
        isl.cells.push(Cell { win, c, r, rank });
    }

    /// Takes a window off its island. Returns the island's id when that left it empty (it is gone).
    pub fn remove(&mut self, win: u32) -> Option<u32> {
        let i = self.islands.iter().position(|i| i.cell(win).is_some())?;
        let isl = &mut self.islands[i];
        isl.cells.retain(|c| c.win != win);
        if isl.last == Some(win) {
            isl.last = None;
        }
        if isl.cells.is_empty() {
            return Some(self.islands.remove(i).id);
        }
        None
    }

    pub fn set_last(&mut self, win: u32) {
        if let Some(isl) = self.islands.iter_mut().find(|i| i.cell(win).is_some()) {
            isl.last = Some(win);
        }
    }

    /// Lays the islands out: those the user placed where they were put, the others side by side
    /// in a row, `sea` apart, their middles on y = 0, around the placed ones.
    pub fn layout(&mut self, dims: (i32, i32), sea: f64) {
        self.dims = dims;
        let mut taken: Vec<Rect> = Vec::new();
        for isl in &mut self.islands {
            let (Some(p), Some(b)) = (isl.place, isl.local_bounds(dims)) else { continue };
            isl.origin = ((p.0 - b.x - b.w / 2.0).round(), (p.1 - b.y - b.h / 2.0).round());
            taken.push(Rect { x: p.0 - b.w / 2.0, y: p.1 - b.h / 2.0, w: b.w, h: b.h });
        }
        let mut cursor = 0.0;
        for isl in &mut self.islands {
            if isl.place.is_some() {
                continue;
            }
            let Some(b) = isl.local_bounds(dims) else {
                isl.origin = (cursor, 0.0);
                continue;
            };
            // Past every placed island it would touch.
            loop {
                let r = Rect { x: cursor, y: -b.h / 2.0, w: b.w, h: b.h };
                let hit = taken.iter().find(|t| {
                    r.x < t.x + t.w + sea && t.x < r.x + r.w + sea && r.y < t.y + t.h + sea && t.y < r.y + r.h + sea
                });
                match hit {
                    Some(t) => cursor = t.x + t.w + sea,
                    None => break,
                }
            }
            isl.origin = ((cursor - b.x).round(), (-(b.y + b.h / 2.0)).round());
            taken.push(Rect { x: cursor, y: -b.h / 2.0, w: b.w, h: b.h });
            cursor += b.w + sea;
        }
    }

    /// Puts an island's middle at a world point (dragged on the map).
    pub fn place(&mut self, id: u32, at: (f64, f64)) {
        if let Some(i) = self.island_mut(id) {
            i.place = Some(at);
        }
    }

    pub fn rect(&self, win: u32) -> Option<Rect> {
        self.island_of(win)?.rect(win, self.dims)
    }

    pub fn focus_point(&self, win: u32) -> Option<(f64, f64)> {
        self.island_of(win)?.focus_point(win, self.dims)
    }

    /// The nearest window of the same island in direction `d`, by the windows' places.
    pub fn toward(&self, win: u32, d: (i32, i32)) -> Option<u32> {
        let isl = self.island_of(win)?;
        let (fx, fy) = isl.rect(win, self.dims)?.center();
        let (dx, dy) = (d.0 as f64, d.1 as f64);
        let mut best = None;
        let mut bs = f64::INFINITY;
        for cell in &isl.cells {
            if cell.win == win {
                continue;
            }
            let Some(r) = isl.rect(cell.win, self.dims) else { continue };
            let (vx, vy) = (r.center().0 - fx, r.center().1 - fy);
            let along = vx * dx + vy * dy;
            let across = (vx * dy - vy * dx).abs();
            if along > 1.0 {
                let s = along + across * 2.0;
                if s < bs {
                    best = Some(cell.win);
                    bs = s;
                }
            }
        }
        best
    }

    /// Moves a window one place in direction `d`: the window there trades places with it, else it
    /// takes the neighbouring cell.
    pub fn swap(&mut self, win: u32, d: (i32, i32)) {
        let other = self.toward(win, d);
        let Some(isl) = self.islands.iter_mut().find(|i| i.cell(win).is_some()) else { return };
        let me = isl.cells.iter().position(|c| c.win == win).expect("cell");
        match other.and_then(|o| isl.cells.iter().position(|c| c.win == o)) {
            Some(o) => {
                let (c, r) = (isl.cells[o].c, isl.cells[o].r);
                isl.cells[o].c = isl.cells[me].c;
                isl.cells[o].r = isl.cells[me].r;
                isl.cells[me].c = c;
                isl.cells[me].r = r;
            }
            None => {
                let (c, r) = (isl.cells[me].c + d.0, isl.cells[me].r + d.1);
                if !isl.cells.iter().any(|x| x.c == c && x.r == r) {
                    isl.cells[me].c = c;
                    isl.cells[me].r = r;
                }
            }
        }
    }

    /// Puts a window down at world point (x, y) on an island: the nearest cell there. On its own
    /// island it trades places with a window in that cell; from elsewhere it takes a free cell.
    pub fn drop_at(&mut self, win: u32, island: u32, (x, y): (f64, f64)) {
        let dims = self.dims;
        let same = self.island_of(win).map(|i| i.id) == Some(island);
        if !same {
            self.remove(win);
        }
        self.seq += 1;
        let rank = self.seq;
        let Some(isl) = self.island_mut(island) else { return };
        let (w, h) = dims;
        // The point is where the window's middle lands; cells are measured at the window+column middle.
        let (lx, ly) = (x - isl.origin.0 + (GAP + INFO) as f64 / 2.0, y - isl.origin.1);
        let px = (w + GAP + INFO) as f64 + SPACE_X;
        let py = h as f64 + SPACE_Y;
        let (r0, c0) = ((ly / py).round() as i32, (lx / px).round() as i32);
        let holder = |isl: &Island, c: i32, r: i32| isl.cells.iter().find(|x| x.win != win && x.c == c && x.r == r).map(|x| x.win);
        let mut best = None;
        let mut bd = f64::INFINITY;
        for r in r0 - 2..=r0 + 2 {
            for c in c0 - 2..=c0 + 2 {
                if !same && holder(isl, c, r).is_some() {
                    continue;
                }
                let (wx, wy) = world(c, r, dims);
                let d = (wx - lx).powi(2) + (wy - ly).powi(2);
                if d < bd {
                    best = Some((c, r));
                    bd = d;
                }
            }
        }
        let Some((c, r)) = best else { return };
        if same {
            let me = isl.cells.iter().position(|x| x.win == win).expect("cell");
            if let Some(o) = holder(isl, c, r).and_then(|o| isl.cells.iter().position(|x| x.win == o)) {
                isl.cells[o].c = isl.cells[me].c;
                isl.cells[o].r = isl.cells[me].r;
            }
            isl.cells[me].c = c;
            isl.cells[me].r = r;
        } else {
            isl.cells.push(Cell { win, c, r, rank });
        }
    }

    /// The world's extent.
    pub fn bounds(&self) -> Option<Rect> {
        self.islands.iter().filter_map(|i| i.bounds(self.dims)).reduce(|a, b| a.union(&b))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIMS: (i32, i32) = (1000, 800);

    fn isles(n: u32) -> Isles {
        let mut s = Isles { dims: DIMS, ..Default::default() };
        let a = s.create("a");
        for w in 1..=n {
            s.add(a, w);
            s.set_last(w);
        }
        s.layout(DIMS, 800.0);
        s
    }

    #[test]
    fn cells_never_overlap() {
        let s = isles(12);
        let isl = &s.islands[0];
        for a in &isl.cells {
            for b in &isl.cells {
                if a.win != b.win {
                    assert!((a.c, a.r) != (b.c, b.r), "{a:?} {b:?}");
                    let (ra, rb) = (isl.rect(a.win, DIMS).unwrap(), isl.rect(b.win, DIMS).unwrap());
                    let apart = ra.x + ra.w + (GAP + INFO) as f64 <= rb.x
                        || rb.x + rb.w + (GAP + INFO) as f64 <= ra.x
                        || ra.y + ra.h <= rb.y
                        || rb.y + rb.h <= ra.y;
                    assert!(apart, "{ra:?} {rb:?}");
                }
            }
        }
    }

    #[test]
    fn second_window_goes_right() {
        let s = isles(2);
        let (a, b) = (s.rect(1).unwrap(), s.rect(2).unwrap());
        // As in isle.lua: the second window takes the shifted row, up and to the right.
        assert!(b.x > a.x, "{a:?} {b:?}");
        assert_eq!(s.toward(1, (1, 0)), Some(2));
        assert_eq!(s.toward(2, (-1, 0)), Some(1));
        assert_eq!(s.toward(1, (-1, 0)), None);
    }

    #[test]
    fn islands_lie_apart() {
        let mut s = isles(3);
        let b = s.create("b");
        s.add(b, 10);
        s.add(b, 11);
        s.layout(DIMS, 800.0);
        let (ba, bb) = (s.islands[0].bounds(DIMS).unwrap(), s.islands[1].bounds(DIMS).unwrap());
        assert!((bb.x - (ba.x + ba.w) - 800.0).abs() < 1.5, "{ba:?} {bb:?}");
        assert!((ba.center().1).abs() < 1.0 && (bb.center().1).abs() < 1.0);
    }

    #[test]
    fn empty_island_goes() {
        let mut s = isles(1);
        let b = s.create("b");
        s.add(b, 5);
        assert_eq!(s.remove(5), Some(b));
        assert!(s.island(b).is_none());
        // Moving the last window to another island empties the first.
        let c = s.named("c");
        s.add(c, 1);
        assert_eq!(s.islands.len(), 1);
        assert_eq!(s.islands[0].name, "c");
    }

    #[test]
    fn swap_trades_places() {
        let mut s = isles(2);
        let (a, b) = (s.rect(1).unwrap(), s.rect(2).unwrap());
        s.swap(1, (1, 0));
        let (a2, b2) = (s.rect(1).unwrap(), s.rect(2).unwrap());
        // Jitter is per window: compare cells, not pixels.
        assert!(a2.x > b2.x, "{a:?} {b:?} → {a2:?} {b2:?}");
        // No neighbour above: the window moves up a row.
        let r = s.islands[0].cell(1).unwrap().r;
        s.swap(1, (0, -1));
        assert_eq!(s.islands[0].cell(1).unwrap().r, r - 1);
    }

    #[test]
    fn drop_takes_nearest_cell() {
        let mut s = isles(2);
        let b = s.create("b");
        s.add(b, 7);
        s.layout(DIMS, 800.0);
        // Drop window 2 right of b's window 7.
        let r7 = s.rect(7).unwrap();
        let px = (DIMS.0 + GAP + INFO) as f64 + SPACE_X;
        s.drop_at(2, b, (r7.center().0 + px, r7.center().1));
        assert_eq!(s.island_of(2).unwrap().id, b);
        let c7 = s.island(b).unwrap().cell(7).unwrap().clone();
        let c2 = s.island(b).unwrap().cell(2).unwrap().clone();
        assert_eq!((c2.c, c2.r), (c7.c + 1, c7.r));
    }

    #[test]
    fn placed_islands_stay_and_others_go_around() {
        let mut s = isles(2);
        let b = s.create("b");
        s.add(b, 9);
        let a = s.islands[0].id;
        // a placed right where b would go: b moves on past it.
        s.place(a, (3000.0, 0.0));
        s.layout(DIMS, 800.0);
        let (ba, bb) = (s.island(a).unwrap().bounds(DIMS).unwrap(), s.island(b).unwrap().bounds(DIMS).unwrap());
        assert!((ba.center().0 - 3000.0).abs() < 1.0 && ba.center().1.abs() < 1.0, "{ba:?}");
        let apart = bb.x + bb.w + 800.0 <= ba.x + 0.5 || ba.x + ba.w + 800.0 <= bb.x + 0.5;
        assert!(apart, "{ba:?} {bb:?}");
    }

    #[test]
    fn front_is_last_focused_or_oldest() {
        let mut s = isles(3);
        assert_eq!(s.islands[0].front(), Some(3));
        s.remove(3);
        assert_eq!(s.islands[0].front(), Some(1));
    }
}
