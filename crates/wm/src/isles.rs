//! The archipelago as a model: islands, the cells their windows sit on, and where everything
//! lies in the world (logical px). No Wayland here: luneo-wm maps the result into its space.
//!
//! As in luneo's first island layout (B-131): all windows of an island have the
//! same size and lie on grid cells (col, row); odd rows are shifted by half a cell, so an island
//! reads as a loose cluster. Each window has a column for luneo's facts on its right (INFO). A
//! new window takes the free cell nearest to the window that had the focus. Islands lie in a
//! round cluster, the oldest in the middle, each other on its own ray as near as the sea between
//! islands allows (SPEC 2026-12-15 "Inseln im Kreis"): a growing island pushes the others out
//! along their rays, a shrinking one lets them come back.
//!
//! W4: an island can be a grid instead (its windows tile one screen, luneo's equal grid), and a window can float above its island (it keeps its own
//! place relative to the island and goes back to the cell it left).
//!
//! B-160: a window on cells may have a size of its own and a grid its own dividers (islesize.rs).
//!
//! Monitors (SPEC 2026-12-15): every monitor has a strip of the world of its own, the strips one
//! below the other in the order the monitors stand on the desk. An island belongs to one monitor
//! (`home`) and lies in its strip, sized for that monitor's work area. An island whose monitor
//! is gone is a guest at the end of the fallback strip and goes home when its monitor comes back.

use std::collections::HashMap;

use crate::islesize::{self, Sizing, Split};

/// luneo's column right of each window and the gap before it (luneod's island canvas).
pub const INFO: i32 = 340;
pub const GAP: i32 = 24;
/// Preferred tile width / height and the cost of an empty tile (as grid.lua).
const GRID_TARGET: f64 = 1.3;
const GRID_EMPTY: f64 = 0.25;

/// Columns and rows of the grid for n windows in w × h: the shape whose tiles come closest to
/// GRID_TARGET, with a penalty per empty tile; no empty last row.
pub fn grid_shape(n: usize, w: f64, h: f64) -> (usize, usize) {
    let (mut best, mut bc, mut br) = (f64::INFINITY, 1, n.max(1));
    for cols in 1..=n.max(1) {
        let rows = n.div_ceil(cols).max(1);
        if (rows - 1) * cols < n.max(1) {
            let r = (w / cols as f64) / (h / rows as f64);
            let cost = (r / GRID_TARGET).ln().abs() + GRID_EMPTY * (rows * cols - n) as f64;
            if cost < best - 1e-9 {
                (best, bc, br) = (cost, cols, rows);
            }
        }
    }
    (bc, br)
}

/// Tile i (from 0) of n in `area`, `gap` between tiles (half of it taken off each side of a tile):
/// a last row that isn't full is stretched.
pub fn grid_tile(i: usize, n: usize, area: Rect, gap: f64) -> Rect {
    let (cols, rows) = grid_shape(n, area.w, area.h);
    let h = area.h / rows as f64;
    let last = n - (rows - 1) * cols;
    let (row, col) = (i / cols, i % cols);
    let per = if row == rows - 1 { last } else { cols };
    let w = area.w / per as f64;
    let g = gap;
    // Edges rounded one way (half up), so an odd gap splits without a pixel lost or doubled.
    let r = |v: f64| (v + 0.5).floor();
    let (x0, x1) = (r(area.x + col as f64 * w + g / 2.0), r(area.x + (col + 1) as f64 * w - g / 2.0));
    let (y0, y1) = (r(area.y + row as f64 * h + g / 2.0), r(area.y + (row + 1) as f64 * h - g / 2.0));
    // A gap wider than the tile leaves it one pixel (not negative).
    Rect { x: x0, y: y0, w: (x1 - x0).max(1.0), h: (y1 - y0).max(1.0) }
}

/// Free space between cells.
pub(crate) const SPACE_X: f64 = 110.0;
pub(crate) const SPACE_Y: f64 = 70.0;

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

/// A window floating above an island: where it lies relative to the island's origin, and the
/// cell it came from.
#[derive(Debug, Clone)]
pub struct Float {
    pub win: u32,
    pub at: (f64, f64),
    pub home: Option<(i32, i32)>,
    pub rank: u64,
}

/// A minimized window (A-10): out of the layout, it keeps its island and what it left there.
#[derive(Debug, Clone)]
pub struct Hidden {
    pub win: u32,
    /// The cell it lay on (or a floating window's home cell).
    pub home: Option<(i32, i32)>,
    /// Floating: its top-left relative to the island's origin.
    pub float_at: Option<(f64, f64)>,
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
    /// Where the user dropped the island on the map (its middle, relative to its strip's
    /// middle): only its direction counts (the island lies on that ray, as near as it fits).
    pub place: Option<(f64, f64)>,
    /// The direction from its strip's middle it took at its first layout (radians): it keeps it,
    /// so a neighbour that grows or shrinks moves it only along that ray.
    pub ray: Option<f64>,
    /// Grid layout: the windows tile one view (the work area) instead of lying on cells.
    pub grid: bool,
    /// Size of the work area at the last layout (a grid fills it).
    pub view: (i32, i32),
    /// Grid gaps at the last layout: between tiles and to the edge (`[look]` gap, gap_out).
    pub gaps: Gaps,
    /// Windows floating above the island.
    pub floats: Vec<Float>,
    /// Minimized windows of the island (A-10): not laid out, not drawn.
    pub hidden: Vec<Hidden>,
    /// A grid's own dividers (B-160); None: equal tiles.
    pub split: Option<Split>,
    /// The monitor the island belongs to (`Strip::key`).
    pub home: String,
    /// Size of its windows (its strip's) at the last layout.
    pub dims: (i32, i32),
}

/// A monitor's strip of the world, as the last layout made it.
#[derive(Debug, Clone, PartialEq)]
pub struct Strip {
    /// The monitor: `desc:make model serial`, else its connector.
    pub key: String,
    /// Size of island windows on it.
    pub dims: (i32, i32),
    /// Its work area (a grid island fills it).
    pub view: (i32, i32),
    /// Sea between two of its islands.
    pub sea: f64,
    /// The world y its row of islands has its middles on (set by the layout).
    pub y: f64,
}

#[derive(Debug, Default)]
pub struct Isles {
    pub islands: Vec<Island>,
    next_id: u32,
    seq: u64,
    /// Window size (logical px) the last layout used.
    pub dims: (i32, i32),
    /// Work area size (a grid island fills it).
    pub view: (i32, i32),
    /// Grid gaps (luneo.toml `[look]`, W8).
    pub gaps: Gaps,
    /// Windows' own sizes on cells (B-160): kept by the window wherever it goes, until reset or
    /// closed.
    pub sizes: HashMap<u32, (i32, i32)>,
    /// Fullscreen island windows and their monitor's size (set before each layout): their cell
    /// is that big, so the island's other windows lie beside it, not under or over it.
    pub full: HashMap<u32, (i32, i32)>,
    /// The largest own size a window keeps on a cell (0: no limit): the largest output's work area with the column.
    pub limit: (i32, i32),
    /// The monitors' strips, top to bottom (desk order).
    pub strips: Vec<Strip>,
    /// The strip islands of a monitor that is gone lie on (as guests).
    pub fallback: usize,
    /// The monitor a new island belongs to (the active one).
    pub home_now: String,
}

/// Gaps of a grid island: between two tiles and between a tile and the edge of the view
/// (`[look]` gap and gap_out, as Hyprland's gaps on luneo's grid layout).
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct Gaps {
    pub inner: f64,
    pub outer: f64,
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
    /// The sizing with this island's window size (its strip's).
    fn sz<'a>(&self, sz: Sizing<'a>) -> Sizing<'a> {
        if self.dims.0 > 0 && self.dims.1 > 0 { Sizing { base: self.dims, ..sz } } else { sz }
    }

    fn used(&self) -> Vec<(i32, i32)> {
        self.cells.iter().map(|c| (c.c, c.r)).collect()
    }

    pub fn cell(&self, win: u32) -> Option<&Cell> {
        self.cells.iter().find(|c| c.win == win)
    }

    /// Grid order: windows by arrival (rank).
    fn grid_index(&self, win: u32) -> Option<usize> {
        let mut order: Vec<(u64, u32)> = self.cells.iter().map(|c| (c.rank, c.win)).collect();
        order.sort();
        order.iter().position(|(_, w)| *w == win)
    }

    /// The area a grid island tiles, relative to its origin: the view less the outer gap, plus
    /// the half inner gap each tile gives up at its edges.
    fn grid_area(&self) -> Rect {
        let (w, h) = (self.view.0 as f64, self.view.1 as f64);
        // Never smaller than one pixel (wmconf caps the gaps; a tiny view still mustn't go negative).
        let g = (self.gaps.outer - self.gaps.inner / 2.0).min((w.min(h) - 1.0) / 2.0);
        Rect { x: -w / 2.0 + g, y: -h / 2.0 + g, w: w - 2.0 * g, h: h - 2.0 * g }
    }

    pub fn float(&self, win: u32) -> Option<&Float> {
        self.floats.iter().find(|f| f.win == win)
    }

    pub fn hidden(&self, win: u32) -> Option<&Hidden> {
        self.hidden.iter().find(|h| h.win == win)
    }

    /// The grid's shape and its dividers (its own when they fit, else equal).
    pub fn split_now(&self) -> ((usize, usize), Split) {
        let n = self.cells.len();
        let a = self.grid_area();
        let shape = grid_shape(n, a.w, a.h);
        let s = self.split.clone().filter(|s| s.fits(n, shape)).unwrap_or_else(|| Split::equal(n, shape));
        (shape, s)
    }

    /// Row and column of a grid window's tile.
    pub fn grid_pos(&self, win: u32) -> Option<(usize, usize)> {
        let i = self.grid_index(win)?;
        let a = self.grid_area();
        let (cols, _) = grid_shape(self.cells.len(), a.w, a.h);
        Some((i / cols, i % cols))
    }

    /// The size of the grid's tiling area.
    pub fn grid_size(&self) -> (f64, f64) {
        let a = self.grid_area();
        (a.w, a.h)
    }

    /// Every cell the island holds, the home cells of floating and minimized windows included.
    fn all_cells(&self) -> Vec<(u32, i32, i32)> {
        let homes = self.floats.iter().filter_map(|f| f.home.map(|(c, r)| (f.win, c, r)));
        let homes = homes.chain(self.hidden.iter().filter_map(|h| h.home.map(|(c, r)| (h.win, c, r))));
        self.cells.iter().map(|c| (c.win, c.c, c.r)).chain(homes).collect()
    }

    /// The window's rectangle in the world.
    pub fn rect(&self, win: u32, sz: Sizing) -> Option<Rect> {
        if self.grid {
            let pos = self.grid_pos(win)?;
            let (_, split) = self.split_now();
            let t = islesize::tile(&split, pos, self.grid_area(), self.gaps.inner);
            return Some(Rect { x: t.x + self.origin.0, y: t.y + self.origin.1, ..t });
        }
        self.cell(win)?;
        let sz = self.sz(sz);
        let c = islesize::centres(&self.all_cells(), sz);
        let (x, y) = self.placed(win, c[&win], sz.base);
        let (w, h) = sz.of(win);
        let (w, h) = (w as f64, h as f64);
        let group = w + (GAP + INFO) as f64;
        Some(Rect { x: (x - group / 2.0).floor(), y: (y - h / 2.0).floor(), w, h })
    }

    /// A maximized window's rectangle in the world: the whole area the grid's tiles share.
    pub fn max_rect(&self, win: u32) -> Option<Rect> {
        if !self.grid || self.cell(win).is_none() {
            return None;
        }
        // The one tile of a grid of one: the same edges and rounding as a lone window's.
        let t = grid_tile(0, 1, self.grid_area(), self.gaps.inner);
        Some(Rect { x: t.x + self.origin.0, y: t.y + self.origin.1, ..t })
    }

    /// Where the camera looks when this window has the focus: the middle of the window and its column.
    pub fn focus_point(&self, win: u32, sz: Sizing) -> Option<(f64, f64)> {
        if self.grid {
            // The whole grid is in view whichever window has the focus.
            self.cell(win)?;
            return Some(self.origin);
        }
        let r = self.rect(win, sz)?;
        Some((r.x + (r.w + (GAP + INFO) as f64) / 2.0, r.y + r.h / 2.0))
    }

    /// A cell's centre in the world: the lattice's (relative to the origin) and the window's jitter.
    fn placed(&self, win: u32, (x, y): (f64, f64), base: (i32, i32)) -> (f64, f64) {
        let (jx, jy) = jitter(win, base);
        (self.origin.0 + x + jx, self.origin.1 + y + jy)
    }

    /// Everything the island covers (windows and their columns), relative to its origin.
    fn local_bounds(&self, sz: Sizing) -> Option<Rect> {
        let sz = self.sz(sz);
        let (w, h) = (sz.base.0 as f64, sz.base.1 as f64);
        let group = w + (GAP + INFO) as f64;
        if self.grid && !self.cells.is_empty() {
            let (vw, vh) = (self.view.0 as f64, self.view.1 as f64);
            return Some(Rect { x: -vw / 2.0, y: -vh / 2.0, w: vw, h: vh });
        }
        // A floating window's old cell still counts: floating a window doesn't shift the island;
        // nor does minimizing one (A-10).
        let cells = self.all_cells();
        let centres = islesize::centres(&cells, sz);
        cells
            .iter()
            .map(|&(win, _, _)| {
                let (x, y) = centres[&win];
                let (jx, jy) = jitter(win, sz.base);
                let (w, h) = sz.of(win);
                let (gw, h) = ((w + GAP + INFO) as f64, h as f64);
                Rect { x: x + jx - gw / 2.0, y: y + jy - h / 2.0, w: gw, h }
            })
            .reduce(|a, b| a.union(&b))
            // Only floating windows from nowhere: the island keeps the room of one cell.
            .or_else(|| {
                (!self.floats.is_empty() || !self.hidden.is_empty()).then_some(Rect { x: -group / 2.0, y: -h / 2.0, w: group, h })
            })
    }

    /// The island's extent in the world.
    pub fn bounds(&self, sz: Sizing) -> Option<Rect> {
        self.local_bounds(sz).map(|r| Rect { x: r.x + self.origin.0, y: r.y + self.origin.1, ..r })
    }

    /// The window the island shows first: the one focused here last, else the oldest.
    pub fn front(&self) -> Option<u32> {
        self.last
            .filter(|w| self.cell(*w).is_some())
            .or_else(|| self.cells.iter().min_by_key(|c| c.rank).map(|c| c.win))
            .or_else(|| self.floats.first().map(|f| f.win))
    }
}

impl Isles {
    /// How cells are laid out now (the last layout's window size, the windows' own sizes).
    pub fn sizing(&self) -> Sizing<'_> {
        Sizing { base: self.dims, own: &self.sizes, limit: self.limit, full: Some(&self.full) }
    }

    /// A window's size on its cell (its own, else its island's).
    pub fn size_of(&self, win: u32) -> (i32, i32) {
        let sz = self.sizing();
        self.island_of(win).map_or(sz, |i| i.sz(sz)).of(win)
    }

    /// The size island windows have on the island's strip.
    pub fn dims_of(&self, id: u32) -> (i32, i32) {
        self.island(id).map(|i| i.dims).filter(|d| d.0 > 0).unwrap_or(self.dims)
    }

    /// The strip an island lies on: its monitor's, else (a guest) the fallback.
    pub fn strip_of_island(&self, isl: &Island) -> Option<usize> {
        if self.strips.is_empty() {
            return None;
        }
        Some(self.strips.iter().position(|s| s.key == isl.home).unwrap_or(self.fallback.min(self.strips.len() - 1)))
    }

    /// The strip of island `id`.
    pub fn strip_of(&self, id: u32) -> Option<usize> {
        self.strip_of_island(self.island(id)?)
    }

    /// The strip of a monitor.
    pub fn strip_index(&self, key: &str) -> Option<usize> {
        self.strips.iter().position(|s| s.key == key)
    }

    /// Whether the island lies on another monitor's strip (its own is gone).
    pub fn is_guest(&self, isl: &Island) -> bool {
        !self.strips.is_empty() && !self.strips.iter().any(|s| s.key == isl.home)
    }

    /// The island moves to another monitor (it keeps no place from its old strip). Returns
    /// whether it changed.
    pub fn set_home(&mut self, id: u32, key: &str) -> bool {
        let Some(i) = self.island_mut(id) else { return false };
        if i.home == key {
            return false;
        }
        i.home = key.to_string();
        i.place = None;
        i.ray = None;
        true
    }

    pub fn island(&self, id: u32) -> Option<&Island> {
        self.islands.iter().find(|i| i.id == id)
    }

    fn island_mut(&mut self, id: u32) -> Option<&mut Island> {
        self.islands.iter_mut().find(|i| i.id == id)
    }

    pub fn index_of(&self, id: u32) -> Option<usize> {
        self.islands.iter().position(|i| i.id == id)
    }

    /// The island a window lies on (on a cell or floating above it, or minimized there).
    pub fn island_of(&self, win: u32) -> Option<&Island> {
        self.islands.iter().find(|i| i.cell(win).is_some() || i.float(win).is_some() || i.hidden(win).is_some())
    }

    /// A new island at the east end of the active monitor's strip (`home_now`). An empty name
    /// becomes `#<id>`.
    pub fn create(&mut self, name: &str) -> u32 {
        self.next_id += 1;
        let id = self.next_id;
        let name = if name.is_empty() { format!("#{id}") } else { name.to_string() };
        let home = self.home_now.clone();
        let strip = self.strips.iter().find(|s| s.key == home);
        let (view, dims) = strip.map_or((self.view, self.dims), |s| (s.view, s.dims));
        self.islands.push(Island {
            id,
            name,
            cells: Vec::new(),
            last: None,
            origin: (0.0, 0.0),
            place: None,
            ray: None,
            grid: false,
            view,
            gaps: self.gaps,
            floats: Vec::new(),
            hidden: Vec::new(),
            split: None,
            home,
            dims,
        });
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
        let dims = self.dims_of(island);
        let Some(isl) = self.island_mut(island) else { return };
        // A minimized window's cell stays its own (A-10): a new window takes another.
        let mut used = isl.used();
        used.extend(isl.hidden.iter().filter_map(|h| h.home.filter(|_| h.float_at.is_none())));
        let near = isl.last.and_then(|l| isl.cell(l)).map(|c| (c.c, c.r)).or_else(|| used.first().copied());
        let (c, r) = match near {
            Some(n) => free_near(&used, n, dims),
            None => (0, 0),
        };
        isl.cells.push(Cell { win, c, r, rank });
    }

    /// Takes a window off its island. Returns the island's id when that left it empty (it is gone).
    pub fn remove(&mut self, win: u32) -> Option<u32> {
        let i = self.islands.iter().position(|i| i.cell(win).is_some() || i.float(win).is_some() || i.hidden(win).is_some())?;
        let isl = &mut self.islands[i];
        isl.cells.retain(|c| c.win != win);
        isl.floats.retain(|f| f.win != win);
        isl.hidden.retain(|h| h.win != win);
        if isl.last == Some(win) {
            isl.last = None;
        }
        if isl.cells.is_empty() && isl.floats.is_empty() && isl.hidden.is_empty() {
            return Some(self.islands.remove(i).id);
        }
        None
    }

    pub fn set_last(&mut self, win: u32) {
        if let Some(isl) = self.islands.iter_mut().find(|i| i.cell(win).is_some()) {
            isl.last = Some(win);
        }
    }

    /// Lays the islands out on one strip (tests, a single monitor without a name).
    #[cfg(test)]
    pub fn layout(&mut self, dims: (i32, i32), view: (i32, i32), sea: f64) {
        let key = self.strips.first().map(|s| s.key.clone()).unwrap_or_default();
        self.layout_strips(vec![Strip { key, dims, view, sea, y: 0.0 }]);
    }

    /// Lays the islands out, each monitor's on its strip, in a round cluster around the strip's
    /// middle (SPEC 2026-12-15 "Inseln im Kreis"): the oldest island in the middle, every further
    /// one (creation order, guests of a gone monitor last) on its ray from the middle, as near as
    /// it fits without coming closer than the strip's sea to one before it. A new island takes
    /// the ray where it lies nearest; an island the user dropped on the map takes the drop's
    /// direction. The first strip has its middle on y = 0, each further one lies below, a screen
    /// height of sea apart.
    pub fn layout_strips(&mut self, mut strips: Vec<Strip>) {
        if strips.is_empty() {
            return;
        }
        self.fallback = self.fallback.min(strips.len() - 1);
        let fb = self.fallback;
        self.dims = strips[fb].dims;
        self.view = strips[fb].view;
        let keys: Vec<String> = strips.iter().map(|s| s.key.clone()).collect();
        for isl in &mut self.islands {
            let k = keys.iter().position(|k| *k == isl.home).unwrap_or(fb);
            isl.view = strips[k].view;
            isl.dims = strips[k].dims;
            isl.gaps = self.gaps;
            // Dividers made for another grid (a window more or less): equal tiles again.
            if isl.split.is_some() {
                let n = isl.cells.len();
                let a = isl.grid_area();
                if isl.split.as_ref().is_some_and(|s| !s.fits(n, grid_shape(n, a.w, a.h))) {
                    isl.split = None;
                }
            }
        }
        let sz = Sizing { base: self.dims, own: &self.sizes, limit: self.limit, full: Some(&self.full) };
        // A camera at a strip's edge never sees the next strip.
        let apart = strips.iter().map(|s| s.view.1 as f64).fold(0.0, f64::max);
        let mut top = 0.0;
        for k in 0..strips.len() {
            let sea = strips[k].sea;
            let idx = order(&self.islands, &keys, fb, k);
            let mut taken: Vec<Rect> = Vec::new();
            for &i in &idx {
                let isl = &mut self.islands[i];
                let Some(b) = isl.local_bounds(sz) else {
                    isl.origin = (0.0, 0.0);
                    continue;
                };
                let dropped = isl.place.filter(|p| p.0 != 0.0 || p.1 != 0.0).map(|p| p.1.atan2(p.0));
                let (ray, d) = match dropped.or(isl.ray) {
                    _ if taken.is_empty() => (isl.ray, 0.0),
                    Some(a) => (Some(a), ray_free(&taken, a, b.w, b.h, sea)),
                    None => {
                        let (a, d) = nearest_ray(&taken, b.w, b.h, sea);
                        (Some(a), d)
                    }
                };
                isl.ray = ray;
                let (cx, cy) = ray.map_or((0.0, 0.0), |a| (d * a.cos(), d * a.sin()));
                isl.origin = ((cx - b.x - b.w / 2.0).round(), (cy - b.y - b.h / 2.0).round());
                taken.push(Rect { x: isl.origin.0 + b.x, y: isl.origin.1 + b.y, w: b.w, h: b.h });
            }
            // The strip's extent around its middle line, at least a screen high.
            let half = strips[k].view.1 as f64 / 2.0;
            let (y_min, y_max) = taken.iter().fold((-half, half), |(a, b), t| (a.min(t.y), b.max(t.y + t.h)));
            let y0 = if k == 0 { 0.0 } else { (top - y_min).round() };
            for &i in &idx {
                self.islands[i].origin.1 += y0;
            }
            strips[k].y = y0;
            top = y0 + y_max + apart;
        }
        self.strips = strips;
    }

    /// Puts an island's middle at a world point (dragged on the map): dropped on another
    /// monitor's strip it belongs to that monitor now.
    pub fn place(&mut self, id: u32, at: (f64, f64)) {
        let near = self
            .strips
            .iter()
            .enumerate()
            .min_by(|a, b| (a.1.y - at.1).abs().total_cmp(&(b.1.y - at.1).abs()))
            .map(|(k, s)| (k, s.key.clone(), s.y));
        let (y0, key) = match near {
            Some((_, key, y)) => (y, Some(key)),
            None => (0.0, None),
        };
        if let Some(key) = key {
            // A guest dropped on the strip it is a guest on stays the other monitor's.
            let guest_here = self.island(id).is_some_and(|i| self.is_guest(i) && self.strip_index(&key) == self.strip_of(id));
            if !guest_here {
                self.set_home(id, &key);
            }
        }
        // Only the drop's direction from the strip's middle counts (layout_strips).
        if let Some(i) = self.island_mut(id) {
            i.place = Some((at.0, at.1 - y0));
        }
    }

    pub fn rect(&self, win: u32) -> Option<Rect> {
        self.island_of(win)?.rect(win, self.sizing())
    }

    pub fn max_rect(&self, win: u32) -> Option<Rect> {
        self.island_of(win)?.max_rect(win)
    }

    pub fn focus_point(&self, win: u32) -> Option<(f64, f64)> {
        self.island_of(win)?.focus_point(win, self.sizing())
    }

    /// The nearest window of the same island in direction `d`, by the windows' places.
    pub fn toward(&self, win: u32, d: (i32, i32)) -> Option<u32> {
        let isl = self.island_of(win)?;
        let (fx, fy) = isl.rect(win, self.sizing())?.center();
        let (dx, dy) = (d.0 as f64, d.1 as f64);
        let mut best = None;
        let mut bs = f64::INFINITY;
        for cell in &isl.cells {
            if cell.win == win {
                continue;
            }
            let Some(r) = isl.rect(cell.win, self.sizing()) else { continue };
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
        if isl.grid {
            // A grid's order is its ranks: the two windows trade them.
            if let Some(o) = other.and_then(|o| isl.cells.iter().position(|c| c.win == o)) {
                let r = isl.cells[o].rank;
                isl.cells[o].rank = isl.cells[me].rank;
                isl.cells[me].rank = r;
            }
            return;
        }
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
        let dims = self.dims_of(island);
        let same = self.island_of(win).map(|i| i.id) == Some(island);
        if same && self.island(island).is_some_and(|i| i.grid) {
            // On a grid: trade places with the window whose tile holds the point.
            let isl = self.island(island).expect("island");
            let hit = isl.cells.iter().map(|c| c.win).find(|w| {
                *w != win
                    && isl.rect(*w, self.sizing()).is_some_and(|r| x >= r.x && x < r.x + r.w && y >= r.y && y < r.y + r.h)
            });
            let isl = self.island_mut(island).expect("island");
            if let (Some(o), Some(me)) = (hit, isl.cells.iter().position(|c| c.win == win)) {
                let o = isl.cells.iter().position(|c| c.win == o).expect("cell");
                let r = isl.cells[o].rank;
                isl.cells[o].rank = isl.cells[me].rank;
                isl.cells[me].rank = r;
            }
            return;
        }
        if !same {
            self.remove(win);
        }
        self.seq += 1;
        let rank = self.seq;
        let sz = Sizing { base: dims, own: &self.sizes, limit: self.limit, full: Some(&self.full) };
        let Some(isl) = self.islands.iter_mut().find(|i| i.id == island) else { return };
        let (w, h) = dims;
        // The point is where the window's middle lands; cells are measured at the window+column middle.
        let (lx, ly) = (x - isl.origin.0 + (GAP + INFO) as f64 / 2.0, y - isl.origin.1);
        let px = (w + GAP + INFO) as f64 + SPACE_X;
        let py = h as f64 + SPACE_Y;
        let (r0, c0) = ((ly / py).round() as i32, (lx / px).round() as i32);
        // Windows of their own size stretch the lattice: look around every cell it has too.
        let cells = isl.all_cells();
        let lattice = islesize::Lattice::new(&cells, sz);
        let (cmin, cmax) = cells.iter().fold((c0, c0), |(a, b), x| (a.min(x.1), b.max(x.1)));
        let (rmin, rmax) = cells.iter().fold((r0, r0), |(a, b), x| (a.min(x.2), b.max(x.2)));
        let holder = |isl: &Island, c: i32, r: i32| isl.cells.iter().find(|x| x.win != win && x.c == c && x.r == r).map(|x| x.win);
        let mut best = None;
        let mut bd = f64::INFINITY;
        for r in rmin - 2..=rmax + 2 {
            for c in cmin - 2..=cmax + 2 {
                if !same && holder(isl, c, r).is_some() {
                    continue;
                }
                let (wx, wy) = lattice.nominal(c, r);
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

    /// Takes a window off its cell to float at world point `at` (its top-left) above the same
    /// island; it remembers the cell for later.
    pub fn float(&mut self, win: u32, at: (f64, f64)) {
        let Some(isl) = self.islands.iter_mut().find(|i| i.cell(win).is_some()) else { return };
        let me = isl.cells.iter().position(|c| c.win == win).expect("cell");
        let cell = isl.cells.remove(me);
        let at = (at.0 - isl.origin.0, at.1 - isl.origin.1);
        isl.floats.push(Float { win, at, home: Some((cell.c, cell.r)), rank: cell.rank });
    }

    /// A floating window back onto a cell: the one it left when that is free, else the nearest
    /// free one.
    pub fn unfloat(&mut self, win: u32) {
        let Some(id) = self.island_of(win).map(|i| i.id) else { return };
        let dims = self.dims_of(id);
        let Some(isl) = self.islands.iter_mut().find(|i| i.float(win).is_some()) else { return };
        let f = isl.floats.remove(isl.floats.iter().position(|f| f.win == win).expect("float"));
        let used = isl.used();
        let (c, r) = match f.home {
            Some(h) if !used.contains(&h) => h,
            Some(h) => free_near(&used, h, dims),
            None => match isl.last.and_then(|l| isl.cell(l)).map(|c| (c.c, c.r)).or_else(|| used.first().copied()) {
                Some(n) => free_near(&used, n, dims),
                None => (0, 0),
            },
        };
        isl.cells.push(Cell { win, c, r, rank: f.rank });
    }

    /// Minimizes a window (A-10): off its cell (or out of the floats), remembered for `unhide`.
    /// Returns whether it was on an island.
    pub fn hide(&mut self, win: u32) -> bool {
        let Some(isl) = self.islands.iter_mut().find(|i| i.cell(win).is_some() || i.float(win).is_some()) else {
            return false;
        };
        let h = if let Some(me) = isl.cells.iter().position(|c| c.win == win) {
            let c = isl.cells.remove(me);
            Hidden { win, home: Some((c.c, c.r)), float_at: None, rank: c.rank }
        } else {
            let me = isl.floats.iter().position(|f| f.win == win).expect("float");
            let f = isl.floats.remove(me);
            Hidden { win, home: f.home, float_at: Some(f.at), rank: f.rank }
        };
        if isl.last == Some(win) {
            isl.last = None;
        }
        isl.hidden.push(h);
        true
    }

    /// A minimized window back: on the cell it left when that is free (else the nearest free
    /// one), or floating where it floated.
    pub fn unhide(&mut self, win: u32) {
        let Some(id) = self.island_of(win).map(|i| i.id) else { return };
        let dims = self.dims_of(id);
        let Some(isl) = self.islands.iter_mut().find(|i| i.hidden(win).is_some()) else { return };
        let h = isl.hidden.remove(isl.hidden.iter().position(|h| h.win == win).expect("hidden"));
        if let Some(at) = h.float_at {
            isl.floats.push(Float { win, at, home: h.home, rank: h.rank });
            return;
        }
        let used = isl.used();
        let (c, r) = match h.home {
            Some(home) if !used.contains(&home) => home,
            Some(home) => free_near(&used, home, dims),
            None => match used.first().copied() {
                Some(n) => free_near(&used, n, dims),
                None => (0, 0),
            },
        };
        isl.cells.push(Cell { win, c, r, rank: h.rank });
    }

    /// Where a floating window's top-left lies in the world.
    pub fn float_at(&self, win: u32) -> Option<(f64, f64)> {
        let isl = self.island_of(win)?;
        let f = isl.float(win)?;
        Some((isl.origin.0 + f.at.0, isl.origin.1 + f.at.1))
    }

    /// Moves a floating window's top-left to a world point.
    pub fn move_float(&mut self, win: u32, at: (f64, f64)) {
        let Some(isl) = self.islands.iter_mut().find(|i| i.float(win).is_some() || i.hidden(win).is_some()) else {
            return;
        };
        let o = isl.origin;
        let rel = (at.0 - o.0, at.1 - o.1);
        if let Some(f) = isl.floats.iter_mut().find(|f| f.win == win) {
            f.at = rel;
        }
        // Minimized while floating: it comes back there.
        if let Some(h) = isl.hidden.iter_mut().find(|h| h.win == win && h.float_at.is_some()) {
            h.float_at = Some(rel);
        }
    }

    /// Switches an island between cells and grid. Returns whether it changed.
    pub fn set_grid(&mut self, island: u32, grid: bool) -> bool {
        let Some(isl) = self.island_mut(island) else { return false };
        let changed = isl.grid != grid;
        isl.grid = grid;
        changed
    }

    /// A window's own size on cells (B-160), or the grid's dividers moved: `start` (the split
    /// when the drag began) with the divider next to the window's tile moved by `d` px.
    pub fn resize_tile(&mut self, win: u32, start: &Split, edges: (i32, i32), d: (f64, f64), min: (f64, f64)) {
        let Some(isl) = self.islands.iter_mut().find(|i| i.grid && i.cell(win).is_some()) else { return };
        let Some(pos) = isl.grid_pos(win) else { return };
        isl.split = Some(start.moved(pos, edges, d, isl.grid_size(), min));
    }

    /// Back to the size every window has (B-160): a window's own size on cells, or its grid's
    /// dividers. Returns whether anything changed.
    pub fn reset_size(&mut self, win: u32) -> bool {
        if let Some(isl) = self.islands.iter_mut().find(|i| i.grid && i.cell(win).is_some()) {
            return isl.split.take().is_some();
        }
        self.sizes.remove(&win).is_some()
    }

    /// Island ids strip by strip, each strip's in its layout order: the middle one first, then
    /// by age (Super+1–9 and Super+Tab count them so).
    pub fn in_row(&self) -> Vec<u32> {
        let keys: Vec<String> = self.strips.iter().map(|s| s.key.clone()).collect();
        if keys.is_empty() {
            let mut v: Vec<u32> = self.islands.iter().map(|i| i.id).collect();
            v.sort();
            return v;
        }
        let fb = self.fallback.min(keys.len() - 1);
        (0..keys.len()).flat_map(|k| order(&self.islands, &keys, fb, k)).map(|i| self.islands[i].id).collect()
    }

    /// The islands of one strip in layout order (Super+1–9 counts them so).
    pub fn row(&self, strip: usize) -> Vec<u32> {
        self.in_row().into_iter().filter(|id| self.strip_of(*id) == Some(strip)).collect()
    }

    /// The world's extent.
    pub fn bounds(&self) -> Option<Rect> {
        self.islands.iter().filter_map(|i| i.bounds(self.sizing())).reduce(|a, b| a.union(&b))
    }
}

/// Indexes of strip k's islands in layout order: the middle one (the oldest the user didn't drop
/// somewhere, else the oldest), then the others by age, guests of a gone monitor last.
fn order(islands: &[Island], keys: &[String], fallback: usize, k: usize) -> Vec<usize> {
    let strip_of = |isl: &Island| keys.iter().position(|key| *key == isl.home).unwrap_or(fallback);
    let by_age = |guest: bool| {
        let mut v: Vec<usize> = (0..islands.len())
            .filter(|&i| strip_of(&islands[i]) == k && (keys.get(k) != Some(&islands[i].home)) == guest)
            .collect();
        v.sort_by_key(|&i| islands[i].id);
        v
    };
    let mut v = by_age(false);
    if let Some(m) = v.iter().position(|&i| islands[i].place.is_none()) {
        let mid = v.remove(m);
        v.insert(0, mid);
    }
    v.extend(by_age(true));
    v
}

/// How far from the middle a w × h island lies on the ray at angle `a`: the nearest distance at
/// which it keeps `sea` from every rect in `taken` (exact: the ray against each rect grown by
/// half the island and the sea).
fn ray_free(taken: &[Rect], a: f64, w: f64, h: f64, sea: f64) -> f64 {
    let (dx, dy) = (a.cos(), a.sin());
    let mut spans: Vec<(f64, f64)> = taken
        .iter()
        .filter_map(|t| {
            let (x0, x1) = (t.x - w / 2.0 - sea, t.x + t.w + w / 2.0 + sea);
            let (y0, y1) = (t.y - h / 2.0 - sea, t.y + t.h + h / 2.0 + sea);
            let (mut lo, mut hi) = (f64::NEG_INFINITY, f64::INFINITY);
            for (d, a0, a1) in [(dx, x0, x1), (dy, y0, y1)] {
                if d.abs() < 1e-12 {
                    if 0.0 <= a0 || 0.0 >= a1 {
                        return None;
                    }
                } else {
                    let (t0, t1) = (a0 / d, a1 / d);
                    lo = lo.max(t0.min(t1));
                    hi = hi.min(t0.max(t1));
                }
            }
            (lo < hi && hi > 0.0).then_some((lo.max(0.0), hi))
        })
        .collect();
    spans.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut d = 0.0;
    for (lo, hi) in spans {
        if lo > d {
            break;
        }
        d = f64::max(d, hi);
    }
    d.ceil()
}

/// The ray on which a new w × h island lies nearest to the middle, and that distance; on a tie
/// the one nearest to "right", then below before above (monitors are wide: flights go sideways).
fn nearest_ray(taken: &[Rect], w: f64, h: f64, sea: f64) -> (f64, f64) {
    const STEPS: usize = 144;
    let mut best = (0.0, f64::INFINITY);
    for s in 0..STEPS {
        // 0, +step, -step, +2 step … : the tie order.
        let n = s.div_ceil(2) as f64 * if s % 2 == 1 { 1.0 } else { -1.0 };
        let a = n * std::f64::consts::TAU / STEPS as f64;
        let d = ray_free(taken, a, w, h, sea);
        if d < best.1 - 0.5 {
            best = (a, d);
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIMS: (i32, i32) = (1000, 800);
    const VIEW: (i32, i32) = (1600, 900);

    fn isles(n: u32) -> Isles {
        let mut s = Isles { dims: DIMS, ..Default::default() };
        let a = s.create("a");
        for w in 1..=n {
            s.add(a, w);
            s.set_last(w);
        }
        s.layout(DIMS, VIEW, 800.0);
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
                    let (ra, rb) = (isl.rect(a.win, s.sizing()).unwrap(), isl.rect(b.win, s.sizing()).unwrap());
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

    /// Every two islands at least `sea` apart (on x or on y).
    fn assert_apart(s: &Isles, sea: f64) {
        let b: Vec<Rect> = s.islands.iter().filter_map(|i| i.bounds(s.sizing())).collect();
        for (i, r) in b.iter().enumerate() {
            for o in &b[i + 1..] {
                let apart = r.x + r.w + sea <= o.x + 1.0
                    || o.x + o.w + sea <= r.x + 1.0
                    || r.y + r.h + sea <= o.y + 1.0
                    || o.y + o.h + sea <= r.y + 1.0;
                assert!(apart, "{r:?} {o:?}");
            }
        }
    }

    fn mid(s: &Isles, id: u32) -> (f64, f64) {
        s.island(id).unwrap().bounds(s.sizing()).unwrap().center()
    }

    #[test]
    fn islands_lie_round_and_apart() {
        let mut s = isles(3);
        let a = s.islands[0].id;
        let ids: Vec<u32> = (0..6)
            .map(|n| {
                let id = s.create(&format!("i{n}"));
                s.add(id, 10 + n);
                id
            })
            .collect();
        s.layout(DIMS, VIEW, 800.0);
        assert_apart(&s, 800.0);
        // The oldest in the middle, the others around it: none farther than two rings out.
        let (ax, ay) = mid(&s, a);
        assert!(ax.abs() < 1.0 && ay.abs() < 1.0, "{ax} {ay}");
        let far = 2.0 * (s.island(a).unwrap().bounds(s.sizing()).unwrap().w + 800.0);
        for &id in &ids {
            let (x, y) = mid(&s, id);
            assert!(x.hypot(y) < far, "{id}: {x} {y}");
        }
        // Not a row: some lie above or below the middle one.
        assert!(ids.iter().any(|&id| mid(&s, id).1.abs() > 100.0));
    }

    #[test]
    fn a_growing_island_pushes_the_others_along_their_rays() {
        let mut s = isles(1);
        let a = s.islands[0].id;
        let b = s.create("b");
        s.add(b, 20);
        let c = s.create("c");
        s.add(c, 30);
        s.layout(DIMS, VIEW, 800.0);
        let angle = |s: &Isles, id: u32| {
            let (x, y) = mid(s, id);
            (y.atan2(x), x.hypot(y))
        };
        let (b0, c0) = (angle(&s, b), angle(&s, c));
        for w in 2..=7 {
            s.add(a, w);
        }
        s.layout(DIMS, VIEW, 800.0);
        assert_apart(&s, 800.0);
        let (b1, c1) = (angle(&s, b), angle(&s, c));
        assert!(b1.1 > b0.1 && c1.1 > c0.1, "{b0:?} {b1:?} {c0:?} {c1:?}");
        // Same directions; a's middle may shift with its cells, so loosely.
        assert!((b1.0 - b0.0).abs() < 0.35 && (c1.0 - c0.0).abs() < 0.35, "{b0:?} {b1:?} {c0:?} {c1:?}");
        // Shrinking again brings them back.
        for w in 2..=7 {
            s.remove(w);
        }
        s.layout(DIMS, VIEW, 800.0);
        assert_eq!((angle(&s, b), angle(&s, c)), (b0, c0));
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
        s.layout(DIMS, VIEW, 800.0);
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
    fn a_dropped_island_takes_the_drop_direction_as_near_as_it_fits() {
        let mut s = isles(2);
        let a = s.islands[0].id;
        let b = s.create("b");
        s.add(b, 9);
        // Dropped far to the left: b lies left of a, the sea apart, not where it was dropped.
        s.place(b, (-9000.0, 0.0));
        s.layout(DIMS, VIEW, 800.0);
        let (ba, bb) = (s.island(a).unwrap().bounds(s.sizing()).unwrap(), s.island(b).unwrap().bounds(s.sizing()).unwrap());
        assert!((bb.x + bb.w + 800.0 - ba.x).abs() <= 1.5, "{ba:?} {bb:?}");
        assert!((bb.center().1 - ba.center().1).abs() < 1.0 || bb.center().1.abs() < 1.0, "{ba:?} {bb:?}");
        // The oldest island dropped somewhere: the oldest undropped one takes the middle.
        s.island_mut(b).unwrap().place = None;
        s.place(a, (0.0, -5000.0));
        s.layout(DIMS, VIEW, 800.0);
        let (bx, by) = mid(&s, b);
        assert!(bx.abs() < 1.0 && by.abs() < 1.0, "{bx} {by}");
        assert!(mid(&s, a).1 < -800.0);
        assert_apart(&s, 800.0);
    }

    #[test]
    fn huge_gaps_leave_tiles_positive() {
        let a = Rect { x: 0.0, y: 0.0, w: 300.0, h: 200.0 };
        for i in 0..5 {
            let t = grid_tile(i, 5, a, 400.0);
            assert!(t.w >= 1.0 && t.h >= 1.0, "{t:?}");
        }
        let mut s = isles(3);
        let id = s.islands[0].id;
        s.set_grid(id, true);
        s.gaps = Gaps { inner: 0.0, outer: 5000.0 };
        s.layout(DIMS, VIEW, 800.0);
        for w in 1..=3 {
            let r = s.rect(w).unwrap();
            assert!(r.w >= 1.0 && r.h >= 1.0, "{r:?}");
        }
    }

    #[test]
    fn row_order_is_middle_then_age() {
        let mut s = isles(1);
        let a = s.islands[0].id;
        let b = s.create("b");
        s.add(b, 5);
        let c = s.create("c");
        s.add(c, 6);
        s.layout(DIMS, VIEW, 800.0);
        assert_eq!(s.in_row(), vec![a, b, c]);
        // Where an island lies doesn't change its number.
        s.place(c, (-9000.0, 0.0));
        s.layout(DIMS, VIEW, 800.0);
        assert_eq!(s.in_row(), vec![a, b, c]);
        // The middle one counts first.
        s.place(a, (9000.0, 0.0));
        s.layout(DIMS, VIEW, 800.0);
        assert_eq!(s.in_row(), vec![b, a, c]);
    }

    #[test]
    fn front_is_last_focused_or_oldest() {
        let mut s = isles(3);
        assert_eq!(s.islands[0].front(), Some(3));
        s.remove(3);
        assert_eq!(s.islands[0].front(), Some(1));
    }

    #[test]
    fn grid_shapes_as_grid_lua() {
        // Wide screen: 2 side by side, 3 in a row, 4 as 2×2.
        assert_eq!(grid_shape(1, 1600.0, 900.0), (1, 1));
        assert_eq!(grid_shape(2, 1600.0, 900.0), (2, 1));
        assert_eq!(grid_shape(4, 1600.0, 900.0), (2, 2));
        // 5: two rows, the last one stretched.
        let a = Rect { x: 0.0, y: 0.0, w: 1600.0, h: 900.0 };
        let (cols, rows) = grid_shape(5, a.w, a.h);
        assert_eq!(rows, 2);
        let last = grid_tile(4, 5, a, 12.0);
        let first = grid_tile(0, 5, a, 12.0);
        assert!(last.w >= first.w, "{first:?} {last:?}");
        assert_eq!(cols * rows >= 5, true);
    }

    #[test]
    fn a_maximized_window_covers_every_tile_of_its_grid() {
        let mut s = Isles::default();
        let a = s.create("a");
        for w in 1..=4 {
            s.add(a, w);
        }
        s.gaps = Gaps { inner: 10.0, outer: 20.0 };
        s.layout((800, 600), (1600, 900), 900.0);
        assert_eq!(s.max_rect(1), None, "islands layout: no maximize");
        s.set_grid(a, true);
        s.layout((800, 600), (1600, 900), 900.0);
        let m = s.max_rect(2).unwrap();
        for w in 1..=4 {
            let t = s.rect(w).unwrap();
            assert!(m.x <= t.x && m.y <= t.y && m.x + m.w >= t.x + t.w && m.y + m.h >= t.y + t.h, "{m:?} ⊇ {t:?}");
        }
        // Inside the outer gap, like a lone tile.
        let o = s.island(a).unwrap().origin;
        assert_eq!((m.x - o.0, m.w), (-800.0 + 20.0, 1600.0 - 40.0));
    }

    #[test]
    fn grid_tiles_fill_the_view_without_overlap() {
        let mut s = isles(5);
        let a = s.islands[0].id;
        assert!(s.set_grid(a, true));
        s.layout(DIMS, VIEW, 800.0);
        let isl = &s.islands[0];
        let rects: Vec<Rect> = (1..=5).map(|w| s.rect(w).unwrap()).collect();
        for (i, r) in rects.iter().enumerate() {
            // Inside the view around the island's origin.
            assert!(r.x >= isl.origin.0 - 800.0 && r.x + r.w <= isl.origin.0 + 800.0, "{r:?}");
            assert!(r.y >= isl.origin.1 - 450.0 && r.y + r.h <= isl.origin.1 + 450.0, "{r:?}");
            for o in &rects[i + 1..] {
                let apart = r.x + r.w <= o.x || o.x + o.w <= r.x || r.y + r.h <= o.y || o.y + o.h <= r.y;
                assert!(apart, "{r:?} {o:?}");
            }
        }
        // Every window's focus point is the grid's middle: the camera shows all of it.
        assert_eq!(s.focus_point(1), s.focus_point(4));
        // Back to cells: the windows' cells are where they were.
        let before = isles(5);
        s.set_grid(a, false);
        s.layout(DIMS, VIEW, 800.0);
        for w in 1..=5 {
            assert_eq!(s.islands[0].cell(w).map(|c| (c.c, c.r)), before.islands[0].cell(w).map(|c| (c.c, c.r)));
        }
    }

    #[test]
    fn grid_gaps_follow_look() {
        let mut s = isles(2);
        let a = s.islands[0].id;
        s.set_grid(a, true);
        s.gaps = Gaps { inner: 5.0, outer: 5.0 };
        s.layout(DIMS, VIEW, 800.0);
        let (r1, r2) = (s.rect(1).unwrap(), s.rect(2).unwrap());
        let o = s.islands[0].origin;
        // 5 px to the view's edges, 5 px between the two tiles.
        assert_eq!(r1.x - (o.0 - VIEW.0 as f64 / 2.0), 5.0);
        assert_eq!(r1.y - (o.1 - VIEW.1 as f64 / 2.0), 5.0);
        assert_eq!(r2.x - (r1.x + r1.w), 5.0);
        assert_eq!((o.0 + VIEW.0 as f64 / 2.0) - (r2.x + r2.w), 5.0);
        // No gaps (luneo's default look): the tiles cover the view.
        s.gaps = Gaps::default();
        s.layout(DIMS, VIEW, 800.0);
        let (r1, r2) = (s.rect(1).unwrap(), s.rect(2).unwrap());
        assert_eq!(r2.x, r1.x + r1.w);
        assert_eq!(r1.w + r2.w, VIEW.0 as f64);
    }

    #[test]
    fn grid_swap_trades_order() {
        let mut s = isles(2);
        let a = s.islands[0].id;
        s.set_grid(a, true);
        s.layout(DIMS, VIEW, 800.0);
        let (r1, r2) = (s.rect(1).unwrap(), s.rect(2).unwrap());
        assert!(r1.x < r2.x);
        s.swap(1, (1, 0));
        assert_eq!(s.rect(1).unwrap(), r2);
        assert_eq!(s.rect(2).unwrap(), r1);
    }

    #[test]
    fn float_and_back_to_its_cell() {
        let mut s = isles(3);
        let cell = s.islands[0].cell(2).unwrap().clone();
        let r = s.rect(2).unwrap();
        s.float(2, (r.x + 40.0, r.y + 30.0));
        assert!(s.islands[0].cell(2).is_none());
        assert_eq!(s.island_of(2).map(|i| i.id), Some(s.islands[0].id));
        assert_eq!(s.float_at(2), Some((r.x + 40.0, r.y + 30.0)));
        // The float moves with its island (dropped right of a younger one in the middle).
        let a = s.islands[0].id;
        let b = s.create("b");
        s.add(b, 40);
        s.place(a, (5000.0, 0.0));
        s.layout(DIMS, VIEW, 800.0);
        let at = s.float_at(2).unwrap();
        assert!(at.0 > 2000.0, "{at:?}");
        s.unfloat(2);
        let back = s.islands[0].cell(2).unwrap();
        assert_eq!((back.c, back.r, back.rank), (cell.c, cell.r, cell.rank));
    }

    #[test]
    fn float_alone_keeps_the_island() {
        let mut s = isles(1);
        s.float(1, (0.0, 0.0));
        assert_eq!(s.islands.len(), 1);
        assert_eq!(s.islands[0].front(), Some(1));
        // Its cell taken meanwhile: back on the nearest free one.
        let a = s.islands[0].id;
        s.add(a, 2);
        let taken = (s.islands[0].cell(2).unwrap().c, s.islands[0].cell(2).unwrap().r);
        s.islands[0].floats[0].home = Some(taken);
        s.unfloat(1);
        let c1 = s.islands[0].cell(1).unwrap();
        assert_ne!((c1.c, c1.r), taken);
        assert_eq!(s.remove(2), None);
        assert_eq!(s.remove(1), Some(a));
    }

    #[test]
    fn a_minimized_window_keeps_its_island_and_comes_back_to_its_cell() {
        let mut s = isles(3);
        let a = s.islands[0].id;
        let cell = s.islands[0].cell(2).unwrap().clone();
        assert!(s.hide(2));
        assert!(s.islands[0].cell(2).is_none());
        assert!(s.rect(2).is_none(), "out of the layout");
        assert_eq!(s.island_of(2).map(|i| i.id), Some(a));
        s.unhide(2);
        let back = s.islands[0].cell(2).unwrap();
        assert_eq!((back.c, back.r, back.rank), (cell.c, cell.r, cell.rank));
        // Its cell taken meanwhile: the nearest free one.
        s.hide(2);
        s.add(a, 4);
        s.islands[0].hidden[0].home = s.islands[0].cell(4).map(|c| (c.c, c.r));
        s.unhide(2);
        let (c2, c4) = (s.islands[0].cell(2).unwrap(), s.islands[0].cell(4).unwrap());
        assert_ne!((c2.c, c2.r), (c4.c, c4.r));
    }

    #[test]
    fn a_new_window_leaves_a_minimized_windows_cell_free() {
        let mut s = isles(2);
        let a = s.islands[0].id;
        let home = s.islands[0].cell(2).map(|c| (c.c, c.r)).unwrap();
        s.hide(2);
        s.add(a, 3);
        let c3 = s.islands[0].cell(3).map(|c| (c.c, c.r)).unwrap();
        assert_ne!(c3, home);
        s.unhide(2);
        assert_eq!(s.islands[0].cell(2).map(|c| (c.c, c.r)), Some(home));
        // Only minimized windows: a new one still avoids their cells.
        let mut s = isles(1);
        let home = s.islands[0].cell(1).map(|c| (c.c, c.r)).unwrap();
        s.hide(1);
        let b = s.islands[0].id;
        s.add(b, 5);
        assert_ne!(s.islands[0].cell(5).map(|c| (c.c, c.r)), Some(home));
    }

    #[test]
    fn minimizing_doesnt_shift_the_island() {
        let mut s = isles(3);
        let b = s.islands[0].bounds(s.sizing());
        let r1 = s.rect(1);
        s.hide(3);
        s.layout(DIMS, VIEW, 800.0);
        assert_eq!(s.islands[0].bounds(s.sizing()).map(|r| (r.x, r.y, r.w, r.h)), b.map(|r| (r.x, r.y, r.w, r.h)));
        assert_eq!(s.rect(1).map(|r| (r.x, r.y)), r1.map(|r| (r.x, r.y)));
    }

    #[test]
    fn minimized_alone_keeps_the_island_and_floats_back() {
        let mut s = isles(1);
        let a = s.islands[0].id;
        s.float(1, (100.0, 50.0));
        let at = s.float_at(1);
        assert!(s.hide(1));
        assert_eq!(s.islands.len(), 1, "an island with only minimized windows stays");
        assert_eq!(s.islands[0].front(), None);
        // Moved while minimized (set_window_geometry): it comes back there.
        s.move_float(1, (300.0, 60.0));
        s.unhide(1);
        assert!(s.islands[0].float(1).is_some());
        assert_ne!(s.float_at(1), at);
        assert_eq!(s.float_at(1), Some((300.0, 60.0)));
        s.hide(1);
        assert_eq!(s.remove(1), Some(a));
        assert!(!s.hide(9));
    }
    #[test]
    fn an_own_size_moves_neighbours_and_travels_with_the_window() {
        let mut s = isles(5);
        s.sizes.insert(1, (1800, 1200));
        s.layout(DIMS, VIEW, 800.0);
        assert_eq!(s.rect(1).map(|r| (r.w, r.h)), Some((1800.0, 1200.0)));
        let rects: Vec<Rect> = (1..=5).map(|w| s.rect(w).unwrap()).collect();
        for (i, a) in rects.iter().enumerate() {
            for b in &rects[i + 1..] {
                let apart = a.x + a.w + (GAP + INFO) as f64 <= b.x
                    || b.x + b.w + (GAP + INFO) as f64 <= a.x
                    || a.y + a.h <= b.y
                    || b.y + b.h <= a.y;
                assert!(apart, "{a:?} {b:?}");
            }
        }
        // To another island: the size comes along; reset: the island's size again.
        let b = s.create("b");
        s.add(b, 1);
        s.layout(DIMS, VIEW, 800.0);
        assert_eq!(s.rect(1).map(|r| (r.w, r.h)), Some((1800.0, 1200.0)));
        assert!(s.reset_size(1));
        assert_eq!(s.rect(1).map(|r| (r.w, r.h)), Some((DIMS.0 as f64, DIMS.1 as f64)));
        assert!(!s.reset_size(1));
    }

    #[test]
    fn a_grid_divider_moves_and_resets() {
        let mut s = isles(2);
        let a = s.islands[0].id;
        s.set_grid(a, true);
        s.layout(DIMS, VIEW, 800.0);
        let (r1, r2) = (s.rect(1).unwrap(), s.rect(2).unwrap());
        let start = s.islands[0].split_now().1;
        s.resize_tile(1, &start, (1, 1), (200.0, 50.0), (160.0, 100.0));
        let (m1, m2) = (s.rect(1).unwrap(), s.rect(2).unwrap());
        assert!((m1.w - r1.w - 200.0).abs() <= 1.0, "{r1:?} → {m1:?}");
        assert_eq!(m1.x + m1.w, m2.x);
        assert_eq!(m2.x + m2.w, r2.x + r2.w);
        // A third window: equal tiles again.
        s.add(a, 3);
        s.layout(DIMS, VIEW, 800.0);
        assert!(s.islands[0].split.is_none());
        s.remove(3);
        s.resize_tile(1, &start, (1, 1), (200.0, 50.0), (160.0, 100.0));
        assert!(s.reset_size(2));
        assert_eq!(s.rect(1), Some(r1));
    }

    fn two_strips(s: &mut Isles) {
        s.layout_strips(vec![
            Strip { key: "big".into(), dims: (1100, 1300), view: (3440, 1400), sea: 2000.0, y: 0.0 },
            Strip { key: "lap".into(), dims: (800, 700), view: (1280, 780), sea: 700.0, y: 0.0 },
        ]);
    }

    #[test]
    fn every_monitor_has_its_strip() {
        let mut s = Isles::default();
        s.home_now = "big".into();
        let a = s.create("a");
        s.add(a, 1);
        s.home_now = "lap".into();
        let b = s.create("b");
        s.add(b, 2);
        let c = s.create("c");
        s.add(c, 3);
        two_strips(&mut s);
        assert_eq!(s.rect(1).map(|r| (r.w, r.h)), Some((1100.0, 1300.0)));
        assert_eq!(s.rect(2).map(|r| (r.w, r.h)), Some((800.0, 700.0)));
        let (ba, bb) = (s.island(a).unwrap().bounds(s.sizing()).unwrap(), s.island(b).unwrap().bounds(s.sizing()).unwrap());
        // The laptop's strip lies below, more than a screen height apart.
        assert!(bb.y > ba.y + ba.h + 1400.0, "{ba:?} {bb:?}");
        assert_eq!(s.row(0), vec![a]);
        assert_eq!(s.row(1), vec![b, c]);
        assert_eq!(s.strip_of(c), Some(1));
        assert!((s.strips[1].y - bb.center().1).abs() < 1.0);
    }

    #[test]
    fn a_gone_monitors_islands_are_guests_and_go_home() {
        let mut s = Isles::default();
        s.home_now = "big".into();
        let a = s.create("a");
        s.add(a, 1);
        s.home_now = "lap".into();
        let b = s.create("b");
        s.add(b, 2);
        two_strips(&mut s);
        // The big monitor unplugged: a is a guest on the laptop, after b, at the laptop's size.
        s.fallback = 0;
        s.layout_strips(vec![Strip { key: "lap".into(), dims: (800, 700), view: (1280, 780), sea: 700.0, y: 0.0 }]);
        assert_eq!(s.row(0), vec![b, a]);
        assert!(s.is_guest(s.island(a).unwrap()));
        assert_eq!(s.rect(1).map(|r| (r.w, r.h)), Some((800.0, 700.0)));
        // Back: home again.
        two_strips(&mut s);
        assert_eq!(s.row(0), vec![a]);
        assert_eq!(s.rect(1).map(|r| (r.w, r.h)), Some((1100.0, 1300.0)));
    }

    #[test]
    fn dropped_on_another_strip_moves_the_island() {
        let mut s = Isles::default();
        s.home_now = "big".into();
        let a = s.create("a");
        s.add(a, 1);
        let b = s.create("b");
        s.add(b, 2);
        two_strips(&mut s);
        let y = s.strips[1].y;
        s.place(b, (100.0, y + 20.0));
        two_strips(&mut s);
        assert_eq!(s.island(b).unwrap().home, "lap");
        assert_eq!(s.island(b).unwrap().place, Some((100.0, 20.0)));
        assert_eq!(s.row(1), vec![b]);
        assert!(s.set_home(b, "big"));
        two_strips(&mut s);
        assert_eq!(s.row(0), vec![a, b]);
    }
}
