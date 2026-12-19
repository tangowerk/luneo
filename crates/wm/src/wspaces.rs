//! Workspaces as a model (SPEC 2026-12-16 "Inseln verworfen"): every monitor has the workspaces
//! 1–9, each window lies on one of them, tiled by its workspace's layout. No Wayland here:
//! luneo-wm maps the result into its space.
//!
//! The world stays what it was for islands: every monitor has a strip of it (the strips one below
//! the other in desk order), and its nine workspaces lie side by side in that strip, each the size
//! of the monitor's work area, two widths apart (room for scrolled columns). A camera shows one workspace; switching moves it at once. A
//! workspace whose monitor is gone lies as a guest after the ninth on the fallback strip (the
//! largest monitor's) and goes home when its monitor comes back.
//!
//! Layouts: master and stack (the default: the master left at 55 %, a new window on top of the
//! stack, one window fills the area), grid (luneo's equal grid, as grid.lua), dwindle (dwindle.rs)
//! and scrolling columns (columns.rs). `[look] layout` is the one a workspace starts with and
//! goes back to when it empties; Super+L steps through them. A window can float
//! above its workspace (its place is kept relative to the workspace) or be minimized (it keeps its
//! place in the order).
//!
//! A workspace may carry a name: the folder of the windows on it (luneod's routing). A folder that
//! has no workspace yet takes the lowest free one of the active monitor; a workspace that empties
//! loses its name.

use crate::dwindle::{self, Node};
use crate::gridsplit::{self, Split};

/// Preferred tile width / height and the cost of an empty tile (as grid.lua).
const GRID_TARGET: f64 = 1.3;
const GRID_EMPTY: f64 = 0.25;
/// Workspaces per monitor.
pub const SLOTS: u32 = 9;
/// The master's share of the width by default.
pub const MASTER: f64 = 0.55;
/// The master's share never goes below or above this.
const MASTER_MIN: f64 = 0.1;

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
    pub fn contains(&self, (x, y): (f64, f64)) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }
}

/// A workspace's layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Layout {
    #[default]
    Master,
    Grid,
    Dwindle,
    Columns,
}

impl Layout {
    pub fn name(self) -> &'static str {
        match self {
            Layout::Master => "master",
            Layout::Grid => "grid",
            Layout::Dwindle => "dwindle",
            Layout::Columns => "columns",
        }
    }

    pub fn parse(s: &str) -> Option<Layout> {
        match s {
            "master" => Some(Layout::Master),
            "grid" => Some(Layout::Grid),
            "dwindle" => Some(Layout::Dwindle),
            "columns" => Some(Layout::Columns),
            _ => None,
        }
    }

    /// The next one (Super+L): master → grid → dwindle → columns → master.
    pub fn next(self) -> Layout {
        match self {
            Layout::Master => Layout::Grid,
            Layout::Grid => Layout::Dwindle,
            Layout::Dwindle => Layout::Columns,
            Layout::Columns => Layout::Master,
        }
    }
}

/// A tiled window and its order of arrival (Alt+Tab goes by it).
#[derive(Debug, Clone)]
pub struct Tile {
    pub win: u32,
    pub rank: u64,
    /// Its column's share of the tiling area's width (columns layout).
    pub width: f64,
}

impl Tile {
    fn new(win: u32, rank: u64) -> Tile {
        Tile { win, rank, width: crate::columns::WIDTH }
    }
}

/// A window floating above a workspace: its top-left relative to the workspace's origin.
#[derive(Debug, Clone)]
pub struct Float {
    pub win: u32,
    pub at: (f64, f64),
    pub rank: u64,
}

/// A minimized window (A-10): out of the layout, it keeps its workspace and its place there.
#[derive(Debug, Clone)]
pub struct Hidden {
    pub win: u32,
    /// Its place in the tiling order (None: it floated).
    pub index: Option<usize>,
    /// Floating: its top-left relative to the workspace's origin.
    pub float_at: Option<(f64, f64)>,
    pub rank: u64,
    /// Its column's width.
    pub width: f64,
}

/// Gaps between two tiles and between a tile and the edge of the work area (`[look]` gap and
/// gap_out).
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct Gaps {
    pub inner: f64,
    pub outer: f64,
}

/// `[look] single`: a window alone on a very wide screen, centred in an aspect ratio.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct Single {
    /// width / height; 0: off.
    pub ratio: f64,
    /// The work area's width / height from which it applies.
    pub min_aspect: f64,
    /// px above and below.
    pub margin: f64,
}

#[derive(Debug, Clone)]
pub struct Workspace {
    pub id: u32,
    /// 1–9 on its monitor.
    pub slot: u32,
    /// The monitor it belongs to (`Strip::key`).
    pub home: String,
    /// Its folder (luneod's routing), empty: none.
    pub name: String,
    pub layout: Layout,
    /// Tiled windows in layout order (master first).
    pub tiles: Vec<Tile>,
    pub floats: Vec<Float>,
    pub hidden: Vec<Hidden>,
    /// The window focused here last: it gets the keyboard when the workspace is shown.
    pub last: Option<u32>,
    /// The master's share of the width.
    pub master: f64,
    /// The master layout's stack: each window's share of the height (dragged dividers); empty or
    /// another count than the stack has: equal rows.
    pub stack: Vec<f64>,
    /// A grid's own dividers; None: equal tiles.
    pub split: Option<Split>,
    /// The dwindle tree (kept in line with `tiles` while the layout is dwindle).
    pub tree: Option<Node>,
    /// Columns: px from the first column's left edge to the tiling area's.
    pub scroll: f64,
    /// World position of the middle of its work area (set by the layout).
    pub origin: (f64, f64),
    /// Its work area's size at the last layout.
    pub view: (i32, i32),
    pub gaps: Gaps,
    pub single: Single,
}

impl Workspace {
    fn new(id: u32, home: &str, slot: u32, layout: Layout) -> Workspace {
        Workspace {
            id,
            slot,
            home: home.to_string(),
            name: String::new(),
            layout,
            tiles: Vec::new(),
            floats: Vec::new(),
            hidden: Vec::new(),
            last: None,
            master: MASTER,
            stack: Vec::new(),
            split: None,
            tree: None,
            scroll: 0.0,
            origin: (0.0, 0.0),
            view: (0, 0),
            gaps: Gaps::default(),
            single: Single::default(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.tiles.is_empty() && self.floats.is_empty() && self.hidden.is_empty()
    }

    pub fn index(&self, win: u32) -> Option<usize> {
        self.tiles.iter().position(|t| t.win == win)
    }

    pub fn tiled(&self, win: u32) -> bool {
        self.index(win).is_some()
    }

    pub fn float(&self, win: u32) -> Option<&Float> {
        self.floats.iter().find(|f| f.win == win)
    }

    pub fn hidden(&self, win: u32) -> Option<&Hidden> {
        self.hidden.iter().find(|h| h.win == win)
    }

    pub fn holds(&self, win: u32) -> bool {
        self.tiled(win) || self.float(win).is_some() || self.hidden(win).is_some()
    }

    /// The work area relative to the origin, less the outer gap, plus the half inner gap each
    /// tile gives up at its edges.
    fn area(&self) -> Rect {
        let (w, h) = (self.view.0 as f64, self.view.1 as f64);
        // Never smaller than one pixel (wmconf caps the gaps; a tiny view still mustn't go negative).
        let g = (self.gaps.outer - self.gaps.inner / 2.0).min((w.min(h) - 1.0) / 2.0);
        Rect { x: -w / 2.0 + g, y: -h / 2.0 + g, w: w - 2.0 * g, h: h - 2.0 * g }
    }

    /// The work area in the world (what a camera on this workspace shows).
    pub fn bounds(&self) -> Rect {
        let (w, h) = (self.view.0 as f64, self.view.1 as f64);
        Rect { x: self.origin.0 - w / 2.0, y: self.origin.1 - h / 2.0, w, h }
    }

    /// The grid's shape and its dividers (its own when they fit, else equal).
    pub fn split_now(&self) -> ((usize, usize), Split) {
        let n = self.tiles.len();
        let a = self.area();
        let shape = grid_shape(n, a.w, a.h);
        let s = self.split.clone().filter(|s| s.fits(n, shape)).unwrap_or_else(|| Split::equal(n, shape));
        (shape, s)
    }

    /// Row and column of a grid window's tile.
    pub fn grid_pos(&self, win: u32) -> Option<(usize, usize)> {
        let i = self.index(win)?;
        let a = self.area();
        let (cols, _) = grid_shape(self.tiles.len(), a.w, a.h);
        Some((i / cols, i % cols))
    }

    /// The size of the tiling area (without the outer gap).
    pub fn area_size(&self) -> (f64, f64) {
        let a = self.area();
        (a.w, a.h)
    }

    /// Tile i of the master layout relative to the origin.
    /// The master stack's row shares: the dragged ones while they fit the stack, else equal.
    fn stack_rows(&self) -> Vec<f64> {
        let k = self.tiles.len().saturating_sub(1).max(1);
        if self.stack.len() == k { self.stack.clone() } else { vec![1.0 / k as f64; k] }
    }

    fn master_tile(&self, i: usize) -> Rect {
        let a = self.area();
        let n = self.tiles.len();
        let one = Split::equal(1, (1, 1));
        if n <= 1 {
            return gridsplit::tile(&one, (0, 0), a, self.gaps.inner);
        }
        let m = self.master.clamp(MASTER_MIN, 1.0 - MASTER_MIN);
        let split = Split { n: 2, cols: vec![m, 1.0 - m], rows: vec![1.0], last: Vec::new() };
        if i == 0 {
            return gridsplit::tile(&split, (0, 0), a, self.gaps.inner);
        }
        // The stack: the right column, one row per window.
        let k = n - 1;
        let stack = Split { n: k, cols: vec![m, 1.0 - m], rows: self.stack_rows(), last: Vec::new() };
        gridsplit::tile(&stack, (i - 1, 1), a, self.gaps.inner)
    }

    /// The only tile on a very wide work area (`[look] single`): centred in its aspect ratio, as
    /// high as the area less the margins. None: not that case.
    pub fn single_rect(&self) -> Option<Rect> {
        let s = self.single;
        let a = self.area();
        if self.tiles.len() != 1 || s.ratio <= 0.0 || a.h <= 0.0 || a.w / a.h < s.min_aspect {
            return None;
        }
        let h = (a.h - 2.0 * s.margin).max(a.h / 2.0);
        let w = (h * s.ratio).round();
        if w >= a.w {
            return None;
        }
        Some(Rect { x: a.x + ((a.w - w) / 2.0).round(), y: a.y + ((a.h - h) / 2.0).round(), w, h })
    }

    /// The window's rectangle in the world.
    pub fn rect(&self, win: u32) -> Option<Rect> {
        let i = self.index(win)?;
        let single = self.single_rect();
        let t = match self.layout {
            _ if single.is_some() => single?,
            Layout::Master => self.master_tile(i),
            Layout::Grid => {
                let pos = self.grid_pos(win)?;
                let (_, split) = self.split_now();
                gridsplit::tile(&split, pos, self.area(), self.gaps.inner)
            }
            Layout::Dwindle => {
                let tree = self.tree.as_ref()?;
                dwindle::rects(tree, self.area(), self.gaps.inner).into_iter().find(|(w, _)| *w == win)?.1
            }
            Layout::Columns => {
                let widths = self.widths();
                crate::columns::rects(&widths, self.scroll, self.area(), self.view.0 as f64, self.gaps.inner).get(i).copied()?
            }
        };
        Some(Rect { x: t.x + self.origin.0, y: t.y + self.origin.1, ..t })
    }

    /// The columns' shares of the width, in order.
    pub fn widths(&self) -> Vec<f64> {
        self.tiles.iter().map(|t| t.width).collect()
    }

    /// Where a new tile goes in the order: master on top of the stack, a column right of the
    /// focused one, else at the end.
    fn insert_at(&self) -> usize {
        match self.layout {
            Layout::Master => self.tiles.len().min(1),
            Layout::Columns => self.last.and_then(|l| self.index(l)).map_or(self.tiles.len(), |i| i + 1),
            Layout::Grid | Layout::Dwindle => self.tiles.len(),
        }
    }

    /// After the tiles changed: the dwindle tree follows them, the columns scroll to the window
    /// focused here (as little as needed). Returns whether the scroll changed.
    fn fix(&mut self) -> bool {
        if self.layout == Layout::Dwindle {
            let wins: Vec<u32> = self.tiles.iter().map(|t| t.win).collect();
            let area = self.area();
            dwindle::sync(&mut self.tree, &wins, self.last, area);
        }
        if self.layout != Layout::Columns {
            return false;
        }
        let i = self.last.and_then(|l| self.index(l)).unwrap_or(0);
        let s = crate::columns::reveal(&self.widths(), i, self.scroll, self.area().w);
        let moved = (s - self.scroll).abs() > 0.5;
        self.scroll = s;
        moved
    }

    /// A maximized window's rectangle in the world: the whole tiling area.
    pub fn max_rect(&self, win: u32) -> Option<Rect> {
        self.index(win)?;
        let t = gridsplit::tile(&Split::equal(1, (1, 1)), (0, 0), self.area(), self.gaps.inner);
        Some(Rect { x: t.x + self.origin.0, y: t.y + self.origin.1, ..t })
    }

    /// The window that gets the keyboard when the workspace is shown: the one focused here last,
    /// else the master, else a floating one.
    pub fn front(&self) -> Option<u32> {
        self.last
            .filter(|w| self.tiled(*w) || self.float(*w).is_some())
            .or_else(|| self.tiles.first().map(|t| t.win))
            .or_else(|| self.floats.first().map(|f| f.win))
    }
}

/// A monitor's strip of the world, as the last layout made it.
#[derive(Debug, Clone, PartialEq)]
pub struct Strip {
    /// The monitor: `desc:make model serial`, else its connector.
    pub key: String,
    /// Its work area.
    pub view: (i32, i32),
    /// The world y its workspaces have their middles on (set by the layout).
    pub y: f64,
}

#[derive(Debug, Default)]
pub struct Workspaces {
    pub list: Vec<Workspace>,
    next_id: u32,
    seq: u64,
    /// Gaps (luneo.toml `[look]`).
    pub gaps: Gaps,
    /// `[look] single`.
    pub single: Single,
    /// The monitors' strips, top to bottom (desk order).
    pub strips: Vec<Strip>,
    /// The strip workspaces of a monitor that is gone lie on (as guests).
    pub fallback: usize,
    /// The active monitor (new windows, folders without a workspace).
    pub home_now: String,
    /// The layout a workspace starts with and goes back to when it empties (`[look] layout`).
    pub default_layout: Layout,
}

impl Workspaces {
    pub fn get(&self, id: u32) -> Option<&Workspace> {
        self.list.iter().find(|w| w.id == id)
    }

    fn get_mut(&mut self, id: u32) -> Option<&mut Workspace> {
        self.list.iter_mut().find(|w| w.id == id)
    }

    /// Workspace `slot` of monitor `home` (made when it doesn't exist yet).
    pub fn at(&mut self, home: &str, slot: u32) -> u32 {
        if let Some(w) = self.list.iter().find(|w| w.home == home && w.slot == slot) {
            return w.id;
        }
        self.next_id += 1;
        let id = self.next_id;
        let mut w = Workspace::new(id, home, slot, self.default_layout);
        w.gaps = self.gaps;
        w.single = self.single;
        if let Some(s) = self.strips.iter().find(|s| s.key == home) {
            w.view = s.view;
        }
        self.list.push(w);
        id
    }

    /// The workspace of `slot` on monitor `home`, if it exists.
    pub fn find(&self, home: &str, slot: u32) -> Option<u32> {
        self.list.iter().find(|w| w.home == home && w.slot == slot).map(|w| w.id)
    }

    /// The workspace a window lies on (tiled, floating or minimized there).
    pub fn of(&self, win: u32) -> Option<&Workspace> {
        self.list.iter().find(|w| w.holds(win))
    }

    pub fn id_of(&self, win: u32) -> Option<u32> {
        self.of(win).map(|w| w.id)
    }

    /// The workspace of that name, else the lowest free one of the active monitor, named so now.
    /// None: every workspace of the active monitor is taken.
    pub fn named(&mut self, name: &str) -> Option<u32> {
        if let Some(w) = self.list.iter().find(|w| !name.is_empty() && w.name == name) {
            return Some(w.id);
        }
        let home = self.home_now.clone();
        let free = (1..=SLOTS).find(|&s| self.find(&home, s).and_then(|id| self.get(id)).is_none_or(|w| w.is_empty() && w.name.is_empty()))?;
        let id = self.at(&home, free);
        if let Some(w) = self.get_mut(id) {
            w.name = name.to_string();
        }
        Some(id)
    }

    /// Renames a workspace; refused (false) when another one has the name.
    pub fn rename(&mut self, id: u32, name: &str) -> bool {
        if self.list.iter().any(|w| w.id != id && !name.is_empty() && w.name == name) {
            return false;
        }
        match self.get_mut(id) {
            Some(w) if w.name != name => {
                w.name = name.to_string();
                true
            }
            _ => false,
        }
    }

    fn next_rank(&mut self) -> u64 {
        self.seq += 1;
        self.seq
    }

    /// A new default layout: every empty workspace takes it.
    pub fn set_default(&mut self, layout: Layout) {
        if self.default_layout == layout {
            return;
        }
        self.default_layout = layout;
        for w in self.list.iter_mut().filter(|w| w.is_empty()) {
            w.layout = layout;
        }
    }

    /// Puts a window on a workspace: master layout on top of the stack, a column right of the
    /// focused one, grid and dwindle at the end (dwindle halves the focused window).
    pub fn add(&mut self, ws: u32, win: u32) {
        self.remove(win);
        let rank = self.next_rank();
        let Some(w) = self.get_mut(ws) else { return };
        let at = w.insert_at();
        w.tiles.insert(at, Tile::new(win, rank));
        w.fix();
    }

    /// Takes a window off its workspace. Returns the workspace's id when that emptied it (it
    /// loses its name then).
    pub fn remove(&mut self, win: u32) -> Option<u32> {
        let w = self.list.iter_mut().find(|w| w.holds(win))?;
        w.tiles.retain(|t| t.win != win);
        w.floats.retain(|f| f.win != win);
        w.hidden.retain(|h| h.win != win);
        if w.last == Some(win) {
            w.last = None;
        }
        if w.is_empty() {
            w.name.clear();
            w.split = None;
            w.tree = None;
            w.scroll = 0.0;
            w.master = MASTER;
            w.layout = self.default_layout;
            return Some(w.id);
        }
        w.fix();
        None
    }

    /// The window focused on its workspace. Returns whether that scrolled the columns.
    pub fn set_last(&mut self, win: u32) -> bool {
        let Some(w) = self.list.iter_mut().find(|w| w.tiled(win) || w.float(win).is_some()) else { return false };
        w.last = Some(win);
        w.fix()
    }

    /// The strip a workspace lies on: its monitor's, else (a guest) the fallback.
    pub fn strip_of_ws(&self, w: &Workspace) -> Option<usize> {
        if self.strips.is_empty() {
            return None;
        }
        Some(self.strips.iter().position(|s| s.key == w.home).unwrap_or(self.fallback.min(self.strips.len() - 1)))
    }

    pub fn strip_of(&self, id: u32) -> Option<usize> {
        self.strip_of_ws(self.get(id)?)
    }

    pub fn strip_index(&self, key: &str) -> Option<usize> {
        self.strips.iter().position(|s| s.key == key)
    }

    /// Whether the workspace lies on another monitor's strip (its own is gone).
    pub fn is_guest(&self, w: &Workspace) -> bool {
        !self.strips.is_empty() && !self.strips.iter().any(|s| s.key == w.home)
    }

    /// Lays the workspaces out: every monitor's nine side by side on its strip (a work area's
    /// width of room between two), the strips one below the other; guests of a gone monitor
    /// (only those with windows) after the ninth of the fallback strip. Every monitor's nine
    /// exist after it.
    pub fn layout(&mut self, strips: Vec<Strip>) {
        if strips.is_empty() {
            return;
        }
        self.fallback = self.fallback.min(strips.len() - 1);
        let fb = self.fallback;
        for s in &strips {
            for slot in 1..=SLOTS {
                self.at(&s.key, slot);
            }
        }
        // A guest workspace that emptied goes (its monitor makes it again when it comes back).
        let keys: Vec<String> = strips.iter().map(|s| s.key.clone()).collect();
        self.list.retain(|w| keys.contains(&w.home) || !w.is_empty());
        let apart = strips.iter().map(|s| s.view.1 as f64).fold(0.0, f64::max) * 2.0;
        let mut strips = strips;
        for (k, s) in strips.iter_mut().enumerate() {
            s.y = k as f64 * apart;
        }
        let mut guests: Vec<usize> = (0..self.list.len()).filter(|&i| !keys.contains(&self.list[i].home)).collect();
        guests.sort_by_key(|&i| (self.list[i].home.clone(), self.list[i].slot));
        let (gaps, single) = (self.gaps, self.single);
        for (i, w) in self.list.iter_mut().enumerate() {
            let (k, pos) = match keys.iter().position(|key| *key == w.home) {
                Some(k) => (k, w.slot as usize - 1),
                None => (fb, SLOTS as usize + guests.iter().position(|g| *g == i).unwrap_or(0)),
            };
            let s = &strips[k];
            w.view = s.view;
            w.gaps = gaps;
            w.single = single;
            let pitch = s.view.0 as f64 * 2.0;
            w.origin = ((pos as f64 * pitch).round(), s.y.round());
            // Dividers made for another grid (a window more or less): equal tiles again.
            if let Some(sp) = &w.split {
                let n = w.tiles.len();
                let a = w.area();
                if !sp.fits(n, grid_shape(n, a.w, a.h)) {
                    w.split = None;
                }
            }
            // A work area of another size: the focused column whole again.
            w.fix();
        }
        self.strips = strips;
    }

    pub fn rect(&self, win: u32) -> Option<Rect> {
        self.of(win)?.rect(win)
    }

    pub fn max_rect(&self, win: u32) -> Option<Rect> {
        self.of(win)?.max_rect(win)
    }

    /// The nearest tiled window of the same workspace in direction `d`, by the windows' places.
    pub fn toward(&self, win: u32, d: (i32, i32)) -> Option<u32> {
        let ws = self.of(win)?;
        if ws.layout == Layout::Columns {
            // Columns out of sight lie on top of each other: by the order.
            let i = ws.index(win)?;
            let j = match d {
                (1, 0) => i + 1,
                (-1, 0) => i.checked_sub(1)?,
                _ => return None,
            };
            return ws.tiles.get(j).map(|t| t.win);
        }
        let (fx, fy) = ws.rect(win)?.center();
        let (dx, dy) = (d.0 as f64, d.1 as f64);
        let mut best = None;
        let mut bs = f64::INFINITY;
        for t in ws.tiles.iter().filter(|t| t.win != win) {
            let Some(r) = ws.rect(t.win) else { continue };
            let (vx, vy) = (r.center().0 - fx, r.center().1 - fy);
            let along = vx * dx + vy * dy;
            let across = (vx * dy - vy * dx).abs();
            if along > 1.0 && along + across * 2.0 < bs {
                best = Some(t.win);
                bs = along + across * 2.0;
            }
        }
        best
    }

    /// The window trades places with its neighbour in direction `d`.
    pub fn swap(&mut self, win: u32, d: (i32, i32)) {
        let Some(other) = self.toward(win, d) else { return };
        self.trade(win, other);
    }

    /// Two windows of one workspace trade places in the order.
    fn trade(&mut self, a: u32, b: u32) {
        let Some(w) = self.list.iter_mut().find(|w| w.tiled(a) && w.tiled(b)) else { return };
        let (i, j) = (w.index(a).expect("tile"), w.index(b).expect("tile"));
        w.tiles.swap(i, j);
        // A column keeps its width (it goes with its window); dwindle boxes stay, the windows trade.
        dwindle::swap(&mut w.tree, a, b);
        w.fix();
    }

    /// The window becomes the master (the master takes its place); the master itself trades
    /// with the top of the stack.
    pub fn swap_master(&mut self, win: u32) {
        let Some(w) = self.list.iter_mut().find(|w| w.tiled(win)) else { return };
        let i = w.index(win).expect("tile");
        let j = if i == 0 { 1 } else { 0 };
        if j < w.tiles.len() {
            let other = w.tiles[j].win;
            w.tiles.swap(i, j);
            dwindle::swap(&mut w.tree, win, other);
            w.fix();
        }
    }

    /// Puts a window down at world point `p` on workspace `ws`: over another tile it takes that
    /// one's place (on its own workspace the two trade places), else it goes where `add` puts it.
    pub fn drop_at(&mut self, win: u32, ws: u32, p: (f64, f64)) {
        let Some(target) = self.get(ws) else { return };
        let hit = target.tiles.iter().map(|t| t.win).find(|&o| o != win && target.rect(o).is_some_and(|r| r.contains(p)));
        if target.tiled(win) {
            if let Some(o) = hit {
                self.trade(win, o);
            }
            return;
        }
        let at = hit.and_then(|o| target.index(o));
        self.add(ws, win);
        if let (Some(at), Some(w)) = (at, self.get_mut(ws)) {
            let i = w.index(win).expect("tile");
            let t = w.tiles.remove(i);
            w.tiles.insert(at.min(w.tiles.len()), t);
            // Dwindle: the window under the point is halved for it.
            if let (Some(o), Layout::Dwindle) = (hit, w.layout) {
                let all: Vec<u32> = w.tiles.iter().map(|t| t.win).collect();
                let rest: Vec<u32> = all.iter().copied().filter(|x| *x != win).collect();
                let a = w.area();
                dwindle::sync(&mut w.tree, &rest, None, a);
                dwindle::sync(&mut w.tree, &all, Some(o), a);
            }
            w.fix();
        }
    }

    /// Takes a window out of the tiling to float at world point `at` (its top-left).
    pub fn float(&mut self, win: u32, at: (f64, f64)) {
        let Some(w) = self.list.iter_mut().find(|w| w.tiled(win)) else { return };
        let t = w.tiles.remove(w.index(win).expect("tile"));
        let at = (at.0 - w.origin.0, at.1 - w.origin.1);
        w.floats.push(Float { win, at, rank: t.rank });
        w.fix();
    }

    /// A floating window back into the tiling (where `add` puts a new one).
    pub fn unfloat(&mut self, win: u32) {
        let Some(w) = self.list.iter_mut().find(|w| w.float(win).is_some()) else { return };
        let f = w.floats.remove(w.floats.iter().position(|f| f.win == win).expect("float"));
        let at = w.insert_at();
        w.tiles.insert(at, Tile::new(win, f.rank));
        w.fix();
    }

    /// Minimizes a window (A-10). Returns whether it was on a workspace.
    pub fn hide(&mut self, win: u32) -> bool {
        let Some(w) = self.list.iter_mut().find(|w| w.tiled(win) || w.float(win).is_some()) else { return false };
        let h = match w.index(win) {
            Some(i) => {
                let t = w.tiles.remove(i);
                Hidden { win, index: Some(i), float_at: None, rank: t.rank, width: t.width }
            }
            None => {
                let f = w.floats.remove(w.floats.iter().position(|f| f.win == win).expect("float"));
                Hidden { win, index: None, float_at: Some(f.at), rank: f.rank, width: crate::columns::WIDTH }
            }
        };
        if w.last == Some(win) {
            w.last = None;
        }
        w.hidden.push(h);
        w.fix();
        true
    }

    /// A minimized window back: at its place in the order, or floating where it floated.
    pub fn unhide(&mut self, win: u32) {
        let Some(w) = self.list.iter_mut().find(|w| w.hidden(win).is_some()) else { return };
        let h = w.hidden.remove(w.hidden.iter().position(|h| h.win == win).expect("hidden"));
        match h.float_at {
            Some(at) => w.floats.push(Float { win, at, rank: h.rank }),
            None => {
                let i = h.index.unwrap_or(w.tiles.len()).min(w.tiles.len());
                w.tiles.insert(i, Tile { win, rank: h.rank, width: h.width });
            }
        }
        w.fix();
    }

    /// Where a floating window's top-left lies in the world.
    pub fn float_at(&self, win: u32) -> Option<(f64, f64)> {
        let w = self.of(win)?;
        let f = w.float(win)?;
        Some((w.origin.0 + f.at.0, w.origin.1 + f.at.1))
    }

    /// Moves a floating (or minimized floating) window's top-left to a world point.
    pub fn move_float(&mut self, win: u32, at: (f64, f64)) {
        let Some(w) = self.list.iter_mut().find(|w| w.float(win).is_some() || w.hidden(win).is_some()) else { return };
        let rel = (at.0 - w.origin.0, at.1 - w.origin.1);
        if let Some(f) = w.floats.iter_mut().find(|f| f.win == win) {
            f.at = rel;
        }
        if let Some(h) = w.hidden.iter_mut().find(|h| h.win == win && h.float_at.is_some()) {
            h.float_at = Some(rel);
        }
    }

    /// A workspace's layout. Returns whether it changed.
    pub fn set_layout(&mut self, ws: u32, layout: Layout) -> bool {
        let Some(w) = self.get_mut(ws) else { return false };
        let changed = w.layout != layout;
        w.layout = layout;
        w.fix();
        changed
    }

    /// The divider next to a tiled window moved by `d` px from where it was when the drag began
    /// (`start`): the master's width, or a grid's dividers.
    pub fn resize_tile(&mut self, win: u32, start: &Resize, edges: (i32, i32), d: (f64, f64), min: (f64, f64)) {
        let Some(w) = self.list.iter_mut().find(|w| w.tiled(win)) else { return };
        let (aw, ah) = w.area_size();
        match (w.layout, start) {
            (Layout::Master, Resize::Master(m, rows)) if w.tiles.len() > 1 => {
                // The divider between master and stack: the master's right edge, a stack
                // window's left edge.
                let i = w.index(win).expect("tile");
                let moves = (i == 0 && edges.0 == 1) || (i > 0 && edges.0 == -1);
                if moves {
                    let lo = (min.0 / aw.max(1.0)).max(MASTER_MIN);
                    w.master = (m + d.0 / aw.max(1.0)).clamp(lo, 1.0 - lo);
                }
                // A stack window's top or bottom edge: the divider to its neighbour in the stack.
                if i > 0 && edges.1 != 0 {
                    let k = w.tiles.len() - 1;
                    let mut v = if rows.len() == k { rows.clone() } else { vec![1.0 / k as f64; k] };
                    gridsplit::shift(&mut v, i - 1, edges.1, d.1 / ah.max(1.0), min.1 / ah.max(1.0));
                    w.stack = v;
                }
            }
            (Layout::Grid, Resize::Grid(s)) => {
                let Some(pos) = w.grid_pos(win) else { return };
                w.split = Some(s.moved(pos, edges, d, (aw, ah), min));
            }
            (Layout::Dwindle, Resize::Dwindle(t)) => {
                // Only the tree the drag began with (a window came or went: the drag does nothing).
                if w.tree.as_ref().is_some_and(|now| now.leaves() == t.leaves()) {
                    w.tree = Some(dwindle::resized(t, win, w.area(), edges, d, min));
                }
            }
            (Layout::Columns, Resize::Columns(c)) if edges.0 != 0 => {
                // Either side: the column grows the way the pointer pulls it.
                let lo = (min.0 / aw.max(1.0)).min(1.0);
                let i = w.index(win).expect("tile");
                w.tiles[i].width = (c + edges.0 as f64 * d.0 / aw.max(1.0)).clamp(lo, 1.0);
                w.fix();
            }
            _ => {}
        }
    }

    /// A tiled window's tile grows by `d` px (negative: shrinks) through the divider it has a
    /// neighbour at: its right or bottom edge, else its left or top one (luneo_wm_v1 grow_window,
    /// B-194). Each axis on its own; returns whether the window's rectangle changed.
    pub fn grow_tile(&mut self, win: u32, d: (f64, f64), min: (f64, f64)) -> bool {
        let Some(before) = self.rect(win) else { return false };
        for (axis, by) in [(0, d.0), (1, d.1)] {
            if by == 0.0 {
                continue;
            }
            for sign in [1, -1] {
                let Some(start) = self.resize_start(win) else { return false };
                let r0 = self.rect(win);
                let (edges, dd) = if axis == 0 { ((sign, 0), (sign as f64 * by, 0.0)) } else { ((0, sign), (0.0, sign as f64 * by)) };
                self.resize_tile(win, &start, edges, dd, min);
                if self.rect(win) != r0 {
                    break;
                }
            }
        }
        self.rect(win) != Some(before)
    }

    /// What a resize drag starts from (`resize_tile`).
    pub fn resize_start(&self, win: u32) -> Option<Resize> {
        let w = self.list.iter().find(|w| w.tiled(win))?;
        Some(match w.layout {
            Layout::Master => Resize::Master(w.master, w.stack_rows()),
            Layout::Grid => Resize::Grid(w.split_now().1),
            Layout::Dwindle => Resize::Dwindle(w.tree.clone()?),
            Layout::Columns => Resize::Columns(w.tiles[w.index(win)?].width),
        })
    }

    /// The workspace's dividers back to the default (master 55 %, equal grid tiles, dwindle
    /// halves, columns half wide). Returns whether anything changed.
    pub fn reset_split(&mut self, ws: u32) -> bool {
        let Some(w) = self.get_mut(ws) else { return false };
        let even = w.tree.as_ref().map(dwindle::halved);
        let changed = w.split.is_some()
            || (w.master - MASTER).abs() > 1e-9
            || !w.stack.is_empty()
            || even != w.tree
            || w.tiles.iter().any(|t| (t.width - crate::columns::WIDTH).abs() > 1e-9);
        w.split = None;
        w.master = MASTER;
        w.stack.clear();
        w.tree = even;
        for t in &mut w.tiles {
            t.width = crate::columns::WIDTH;
        }
        w.fix();
        changed
    }

    /// A monitor's workspaces in slot order (guests on the fallback strip after its own).
    pub fn row(&self, strip: usize) -> Vec<u32> {
        let mut v: Vec<&Workspace> = self.list.iter().filter(|w| self.strip_of_ws(w) == Some(strip)).collect();
        v.sort_by_key(|w| (self.is_guest(w), w.home.clone(), w.slot));
        v.into_iter().map(|w| w.id).collect()
    }

    /// Every workspace with windows, monitor by monitor in strip order (Super+Tab).
    pub fn occupied(&self) -> Vec<u32> {
        (0..self.strips.len()).flat_map(|k| self.row(k)).filter(|id| self.get(*id).is_some_and(|w| !w.is_empty())).collect()
    }
}

/// Where a resize drag of a tiled window starts from.
#[derive(Debug, Clone)]
pub enum Resize {
    /// The master's width, the stack's row shares.
    Master(f64, Vec<f64>),
    Grid(Split),
    Dwindle(Node),
    /// The column's width.
    Columns(f64),
}

#[cfg(test)]
mod tests {
    use super::*;

    const VIEW: (i32, i32) = (1600, 900);

    fn ws(n: u32) -> (Workspaces, u32) {
        let mut s = Workspaces { home_now: "A".into(), ..Default::default() };
        s.layout(vec![Strip { key: "A".into(), view: VIEW, y: 0.0 }]);
        let id = s.find("A", 1).unwrap();
        for w in 1..=n {
            s.add(id, w);
        }
        s.layout(vec![Strip { key: "A".into(), view: VIEW, y: 0.0 }]);
        (s, id)
    }

    fn apart(a: &Rect, b: &Rect) -> bool {
        a.x + a.w <= b.x || b.x + b.w <= a.x || a.y + a.h <= b.y || b.y + b.h <= a.y
    }

    #[test]
    fn nine_per_monitor_side_by_side() {
        let (s, _) = ws(0);
        assert_eq!(s.row(0).len(), 9);
        let o: Vec<(f64, f64)> = s.row(0).iter().map(|id| s.get(*id).unwrap().origin).collect();
        for k in 1..9 {
            assert!(o[k].0 - o[k - 1].0 >= VIEW.0 as f64, "{o:?}");
            assert_eq!(o[k].1, o[0].1);
        }
    }

    #[test]
    fn master_and_stack() {
        let (s, id) = ws(1);
        let w = s.get(id).unwrap();
        // One window fills the area.
        let r = s.rect(1).unwrap();
        assert_eq!((r.w, r.h), (VIEW.0 as f64, VIEW.1 as f64));
        assert_eq!((r.x, r.y), (w.origin.0 - 800.0, w.origin.1 - 450.0));
        let (s, _) = ws(3);
        // The newest window goes on top of the stack: 1 stays master, 3 above 2.
        let (m, a, b) = (s.rect(1).unwrap(), s.rect(3).unwrap(), s.rect(2).unwrap());
        assert!((m.w - 0.55 * 1600.0).abs() <= 1.0, "{m:?}");
        assert_eq!(m.h, 900.0);
        assert_eq!(a.x, m.x + m.w);
        assert!(a.y < b.y && a.w == b.w && a.h == 450.0, "{a:?} {b:?}");
        assert!(apart(&a, &b) && apart(&m, &a));
    }

    #[test]
    fn swap_with_master() {
        let (mut s, id) = ws(3);
        let order = |s: &Workspaces| s.get(id).unwrap().tiles.iter().map(|t| t.win).collect::<Vec<_>>();
        assert_eq!(order(&s), [1, 3, 2]);
        s.swap_master(2);
        assert_eq!(order(&s), [2, 3, 1]);
        s.swap_master(2);
        assert_eq!(order(&s), [3, 2, 1], "the master trades with the top of the stack");
        // Directions: the master's right neighbour is in the stack.
        assert!(matches!(s.toward(3, (1, 0)), Some(2 | 1)));
        assert_eq!(s.toward(3, (-1, 0)), None);
    }

    #[test]
    fn single_window_on_a_wide_screen() {
        let wide = |s: &mut Workspaces, view| s.layout(vec![Strip { key: "A".into(), view, y: 0.0 }]);
        let (mut s, id) = ws(1);
        s.single = Single { ratio: 1.6, min_aspect: 2.0, margin: 8.0 };
        // 16:9 (1.78 < 2): the full area as before.
        wide(&mut s, VIEW);
        assert_eq!(s.rect(1).unwrap().w, 1600.0);
        // 3440x1440 (2.39): centred 16:10 at full height less the margins.
        wide(&mut s, (3440, 1440));
        let (r, o) = (s.rect(1).unwrap(), s.get(id).unwrap().origin);
        assert_eq!((r.w, r.h), (2278.0, 1424.0));
        assert_eq!((r.x + r.w / 2.0, r.y + r.h / 2.0), o);
        // Every layout does it; a second window tiles as usual; off is off.
        for l in [Layout::Grid, Layout::Dwindle, Layout::Columns] {
            s.set_layout(id, l);
            assert_eq!(s.rect(1).unwrap().w, 2278.0, "{l:?}");
        }
        s.add(id, 2);
        wide(&mut s, (3440, 1440));
        assert!(s.rect(1).unwrap().w != 2278.0);
        s.remove(2);
        s.set_layout(id, Layout::Master);
        s.single.ratio = 0.0;
        wide(&mut s, (3440, 1440));
        assert_eq!(s.rect(1).unwrap().w, 3440.0);
    }

    #[test]
    fn gaps_follow_look() {
        let (mut s, _) = ws(2);
        s.gaps = Gaps { inner: 10.0, outer: 5.0 };
        s.layout(vec![Strip { key: "A".into(), view: VIEW, y: 0.0 }]);
        let (a, b) = (s.rect(1).unwrap(), s.rect(2).unwrap());
        let o = s.get(s.id_of(1).unwrap()).unwrap().origin;
        assert_eq!(a.x - (o.0 - 800.0), 5.0);
        assert_eq!(b.x - (a.x + a.w), 10.0);
        assert_eq!((o.0 + 800.0) - (b.x + b.w), 5.0);
    }

    #[test]
    fn grid_tiles_fill_without_overlap() {
        let (mut s, id) = ws(5);
        assert!(s.set_layout(id, Layout::Grid));
        let rects: Vec<Rect> = (1..=5).map(|w| s.rect(w).unwrap()).collect();
        let b = s.get(id).unwrap().bounds();
        for (i, r) in rects.iter().enumerate() {
            assert!(r.x >= b.x && r.x + r.w <= b.x + b.w && r.y >= b.y && r.y + r.h <= b.y + b.h, "{r:?}");
            for o in &rects[i + 1..] {
                assert!(apart(r, o), "{r:?} {o:?}");
            }
        }
    }

    #[test]
    fn huge_gaps_leave_tiles_positive() {
        let (mut s, id) = ws(3);
        s.gaps = Gaps { inner: 0.0, outer: 5000.0 };
        s.layout(vec![Strip { key: "A".into(), view: VIEW, y: 0.0 }]);
        for layout in [Layout::Master, Layout::Grid] {
            s.set_layout(id, layout);
            for w in 1..=3 {
                let r = s.rect(w).unwrap();
                assert!(r.w >= 1.0 && r.h >= 1.0, "{r:?}");
            }
        }
    }

    #[test]
    fn folders_take_the_lowest_free_workspace() {
        let (mut s, one) = ws(1);
        let a = s.named("~/a").unwrap();
        assert_eq!(s.get(a).unwrap().slot, 2, "1 holds a window");
        assert_eq!(s.named("~/a"), Some(a), "the same folder, the same workspace");
        // Named but still empty: the next folder takes another one.
        let b = s.named("~/b").unwrap();
        assert_eq!(s.get(b).unwrap().slot, 3);
        s.add(a, 7);
        assert_eq!(s.remove(7), Some(a));
        assert!(s.get(a).unwrap().name.is_empty(), "emptied: the name goes");
        assert_eq!(s.named("~/c").map(|id| s.get(id).unwrap().slot), Some(2));
        // All nine taken: no place.
        for slot in 1..=9 {
            let id = s.find("A", slot).unwrap();
            s.add(id, 100 + slot);
        }
        assert_eq!(s.named("~/d"), None);
        assert!(s.get(one).is_some());
    }

    #[test]
    fn rename_refuses_a_taken_name() {
        let (mut s, one) = ws(1);
        let a = s.named("~/a").unwrap();
        assert!(!s.rename(one, "~/a"));
        assert!(s.rename(one, "~/z"));
        assert!(s.rename(a, ""));
    }

    #[test]
    fn minimized_keeps_its_place() {
        let (mut s, id) = ws(3);
        assert!(s.hide(3));
        assert!(s.rect(3).is_none());
        assert_eq!(s.id_of(3), Some(id));
        s.unhide(3);
        assert_eq!(s.get(id).unwrap().index(3), Some(1));
        // Floating, minimized, moved, back floating there.
        let r = s.rect(2).unwrap();
        s.float(2, (r.x + 10.0, r.y));
        s.hide(2);
        s.move_float(2, (300.0, 60.0));
        s.unhide(2);
        assert_eq!(s.float_at(2), Some((300.0, 60.0)));
        s.unfloat(2);
        assert!(s.get(id).unwrap().tiled(2));
        assert!(!s.hide(99));
    }

    #[test]
    fn drop_takes_the_place_under_the_point() {
        let (mut s, one) = ws(3);
        let two = s.find("A", 2).unwrap();
        s.add(two, 10);
        s.add(two, 11);
        s.layout(vec![Strip { key: "A".into(), view: VIEW, y: 0.0 }]);
        // Window 2 onto workspace 2's master: it takes the master's place.
        let m = s.rect(10).unwrap();
        s.drop_at(2, two, m.center());
        assert_eq!(s.get(two).unwrap().tiles[0].win, 2);
        assert!(!s.get(one).unwrap().holds(2));
        // On its own workspace it trades places.
        let r11 = s.rect(11).unwrap();
        s.drop_at(2, two, r11.center());
        let order: Vec<u32> = s.get(two).unwrap().tiles.iter().map(|t| t.win).collect();
        assert_eq!(order, [11, 10, 2]);
    }

    #[test]
    fn master_divider_moves_and_resets() {
        let (mut s, id) = ws(2);
        let start = s.resize_start(1).unwrap();
        s.resize_tile(1, &start, (1, 1), (160.0, 0.0), (100.0, 100.0));
        assert!((s.get(id).unwrap().master - 0.65).abs() < 1e-9);
        // A stack window's left edge is the same divider.
        let start = s.resize_start(2).unwrap();
        s.resize_tile(2, &start, (-1, 1), (160.0, 0.0), (100.0, 100.0));
        assert!((s.get(id).unwrap().master - 0.75).abs() < 1e-9);
        assert!(s.reset_split(id));
        assert!(!s.reset_split(id));
    }

    #[test]
    fn grow_tile_uses_the_divider_with_a_neighbour() {
        let (mut s, id) = ws(3);
        // The master grows to the right, a stack window through its left edge (master shrinks).
        let w0 = s.rect(1).unwrap().w;
        assert!(s.grow_tile(1, (100.0, 0.0), (100.0, 100.0)));
        assert!((s.rect(1).unwrap().w - w0 - 100.0).abs() < 1.0);
        let m = s.get(id).unwrap().master;
        assert!(s.grow_tile(2, (50.0, 0.0), (100.0, 100.0)));
        assert!(s.get(id).unwrap().master < m);
        // The last stack window grows in height through its top edge, the first through its bottom.
        let h3 = s.rect(3).unwrap().h;
        assert!(s.grow_tile(3, (0.0, 80.0), (100.0, 100.0)));
        assert!((s.rect(3).unwrap().h - h3 - 80.0).abs() < 1.0);
        let h2 = s.rect(2).unwrap().h;
        assert!(s.grow_tile(2, (0.0, -40.0), (100.0, 100.0)));
        assert!((s.rect(2).unwrap().h - h2 + 40.0).abs() < 1.0);
        // The master has no neighbour above or below.
        assert!(!s.grow_tile(1, (0.0, 50.0), (100.0, 100.0)));
    }

    #[test]
    fn stack_windows_resize_in_height() {
        let (mut s, id) = ws(3);
        // The stack from top to bottom (where new windows go doesn't matter here).
        let order: Vec<u32> = s.get(id).unwrap().tiles.iter().map(|t| t.win).collect();
        let (a, b) = (order[1], order[2]);
        let (h2, h3) = (s.get(id).unwrap().rect(a).unwrap().h, s.get(id).unwrap().rect(b).unwrap().h);
        assert!((h2 - h3).abs() <= 1.0, "equal rows first");
        // The upper stack window's bottom edge down by 90 px: it grows, the one below shrinks.
        let start = s.resize_start(a).unwrap();
        s.resize_tile(a, &start, (-1, 1), (0.0, 90.0), (100.0, 100.0));
        let w = s.get(id).unwrap();
        assert!((w.rect(a).unwrap().h - h2 - 90.0).abs() <= 1.0, "{:?}", w.stack);
        assert!((h3 - w.rect(b).unwrap().h - 90.0).abs() <= 1.0);
        // The lower one's top edge is the same divider; the master stays as it was.
        let start = s.resize_start(b).unwrap();
        s.resize_tile(b, &start, (1, -1), (0.0, -45.0), (100.0, 100.0));
        let w = s.get(id).unwrap();
        assert!((w.rect(a).unwrap().h - h2 - 45.0).abs() <= 1.0);
        assert!((w.master - MASTER).abs() < 1e-9);
        // A window more in the stack: equal rows again.
        s.add(id, 4);
        let w = s.get(id).unwrap();
        assert!((w.rect(a).unwrap().h - w.rect(b).unwrap().h).abs() <= 1.0);
        assert!(s.reset_split(id));
    }

    #[test]
    fn layouts_step_round_and_an_empty_workspace_takes_the_default() {
        let (mut s, id) = ws(2);
        let mut seen = vec![s.get(id).unwrap().layout];
        for _ in 0..4 {
            let next = s.get(id).unwrap().layout.next();
            s.set_layout(id, next);
            seen.push(next);
        }
        assert_eq!(seen, [Layout::Master, Layout::Grid, Layout::Dwindle, Layout::Columns, Layout::Master]);
        s.set_layout(id, Layout::Dwindle);
        s.remove(1);
        assert_eq!(s.get(id).unwrap().layout, Layout::Dwindle, "still a window on it");
        s.remove(2);
        assert_eq!(s.get(id).unwrap().layout, Layout::Master);
        s.set_default(Layout::Columns);
        assert_eq!(s.get(id).unwrap().layout, Layout::Columns, "empty: the new default");
        s.add(id, 5);
        s.set_default(Layout::Grid);
        assert_eq!(s.get(id).unwrap().layout, Layout::Columns, "in use: kept");
    }

    #[test]
    fn dwindle_halves_the_focused_window() {
        let (mut s, id) = ws(1);
        s.set_layout(id, Layout::Dwindle);
        s.add(id, 2);
        s.set_last(1);
        s.add(id, 3);
        let (a, b, c) = (s.rect(1).unwrap(), s.rect(2).unwrap(), s.rect(3).unwrap());
        assert_eq!((a.w, a.h, c.w, c.h, b.h), (800.0, 450.0, 800.0, 450.0, 900.0));
        assert_eq!(c.y, a.y + a.h);
        // Swapping trades the boxes; closing gives the box back.
        s.swap_master(3);
        assert_eq!(s.rect(3).unwrap(), a);
        s.remove(1);
        assert_eq!(s.rect(3).unwrap().h, 900.0);
        // The dividers back: halves again.
        let start = s.resize_start(3).unwrap();
        s.resize_tile(3, &start, (1, 1), (160.0, 0.0), (100.0, 100.0));
        assert_eq!(s.rect(3).unwrap().w, 960.0);
        assert!(s.reset_split(id));
        assert_eq!(s.rect(3).unwrap().w, 800.0);
    }

    #[test]
    fn columns_scroll_to_the_focused_one_and_stay_off_the_neighbours() {
        let (mut s, id) = ws(0);
        s.set_layout(id, Layout::Columns);
        for w in 1..=4 {
            s.add(id, w);
            s.set_last(w);
        }
        let w = s.get(id).unwrap();
        let b = w.bounds();
        // Columns come right of the focused one: 1 2 3 4, scrolled to 4.
        assert_eq!(w.tiles.iter().map(|t| t.win).collect::<Vec<_>>(), [1, 2, 3, 4]);
        assert_eq!(s.rect(4).unwrap().x + 800.0, b.x + b.w);
        assert_eq!(s.toward(4, (-1, 0)), Some(3));
        assert_eq!(s.toward(4, (0, 1)), None);
        // Focus on 1: back to the start.
        assert!(s.set_last(1));
        assert_eq!(s.rect(1).unwrap().x, b.x);
        assert!(!s.set_last(2), "2 is whole already");
        // Nothing reaches the next workspace's view.
        let next = s.get(s.find("A", 2).unwrap()).unwrap().bounds();
        for win in 1..=4 {
            let r = s.rect(win).unwrap();
            assert!(r.x + r.w <= next.x && r.x >= b.x - b.w, "{r:?}");
        }
        // A column wider by a drag on its right edge.
        let start = s.resize_start(1).unwrap();
        s.resize_tile(1, &start, (1, 1), (400.0, 0.0), (100.0, 100.0));
        assert_eq!(s.rect(1).unwrap().w, 1200.0);
    }

    #[test]
    fn a_gone_monitors_workspaces_are_guests_and_go_home() {
        let mut s = Workspaces { home_now: "big".into(), ..Default::default() };
        let two = vec![
            Strip { key: "big".into(), view: (3440, 1400), y: 0.0 },
            Strip { key: "lap".into(), view: (1280, 780), y: 0.0 },
        ];
        s.layout(two.clone());
        let lap3 = s.find("lap", 3).unwrap();
        s.add(lap3, 1);
        let lap4 = s.find("lap", 4).unwrap();
        s.fallback = 0;
        s.layout(vec![two[0].clone()]);
        assert!(s.get(lap4).is_none(), "an empty guest goes");
        let g = s.get(lap3).unwrap();
        assert!(s.is_guest(g));
        assert_eq!(s.strip_of(lap3), Some(0));
        assert_eq!(s.row(0).last(), Some(&lap3), "after the nine of its host");
        assert_eq!(s.rect(1).map(|r| (r.w, r.h)), Some((3440.0, 1400.0)));
        assert_eq!(s.occupied(), vec![lap3]);
        s.layout(two);
        assert_eq!(s.strip_of(lap3), Some(1));
        assert_eq!(s.get(lap3).unwrap().slot, 3);
        assert_eq!(s.row(1).len(), 9);
    }
}
