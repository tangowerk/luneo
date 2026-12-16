//! The dwindle layout (R2, SPEC 2026-12-16 "Inseln verworfen"; as Hyprland's): a binary tree per
//! workspace. A new window halves the focused one: side by side when that one is wider than high,
//! else one above the other. A split keeps its direction afterwards (a drag that makes a box
//! wider doesn't turn the splits inside it). Super + right button drags the split next to the
//! corner (`resized`).

use crate::gridsplit::{self, Split};
use crate::wspaces::Rect;

#[derive(Debug, Clone, PartialEq)]
pub enum Node {
    Leaf(u32),
    /// `ratio`: the first child's share of the box; `across`: side by side (else one above the
    /// other).
    Split { across: bool, ratio: f64, a: Box<Node>, b: Box<Node> },
}

impl Node {
    /// The windows, first child first.
    pub fn leaves(&self) -> Vec<u32> {
        let mut v = Vec::new();
        self.walk(&mut v);
        v
    }

    fn walk(&self, v: &mut Vec<u32>) {
        match self {
            Node::Leaf(w) => v.push(*w),
            Node::Split { a, b, .. } => {
                a.walk(v);
                b.walk(v);
            }
        }
    }

    fn holds(&self, win: u32) -> bool {
        match self {
            Node::Leaf(w) => *w == win,
            Node::Split { a, b, .. } => a.holds(win) || b.holds(win),
        }
    }

    /// Halves leaf `at` (false: it isn't here) in box `r`: `win` second, right of it or below.
    fn split_leaf(&mut self, r: Rect, at: u32, win: u32) -> bool {
        match self {
            Node::Leaf(w) if *w == at => {
                let across = r.w > r.h;
                *self = Node::Split { across, ratio: 0.5, a: Box::new(Node::Leaf(at)), b: Box::new(Node::Leaf(win)) };
                true
            }
            Node::Leaf(_) => false,
            Node::Split { across, ratio, a, b } => {
                let (ra, rb) = halves(&r, *across, *ratio);
                a.split_leaf(ra, at, win) || b.split_leaf(rb, at, win)
            }
        }
    }

    /// Takes `win` out (its sibling takes its parent's box). None: the tree is empty now.
    fn without(self, win: u32) -> Option<Node> {
        match self {
            Node::Leaf(w) if w == win => None,
            Node::Leaf(_) => Some(self),
            Node::Split { across, ratio, a, b } => match (a.without(win), b.without(win)) {
                (Some(a), Some(b)) => Some(Node::Split { across, ratio, a: Box::new(a), b: Box::new(b) }),
                (Some(n), None) | (None, Some(n)) => Some(n),
                (None, None) => None,
            },
        }
    }

    fn swap(&mut self, x: u32, y: u32) {
        match self {
            Node::Leaf(w) if *w == x => *w = y,
            Node::Leaf(w) if *w == y => *w = x,
            Node::Leaf(_) => {}
            Node::Split { a, b, .. } => {
                a.swap(x, y);
                b.swap(x, y);
            }
        }
    }
}

/// The two boxes of a split box.
fn halves(r: &Rect, across: bool, ratio: f64) -> (Rect, Rect) {
    if across {
        let w = (r.w * ratio).round();
        (Rect { w, ..*r }, Rect { x: r.x + w, w: r.w - w, ..*r })
    } else {
        let h = (r.h * ratio).round();
        (Rect { h, ..*r }, Rect { y: r.y + h, h: r.h - h, ..*r })
    }
}

/// Brings the tree in line with the tiles (`tiles` in their order, `last` the focused one, `area`
/// the tiling area): gone windows leave, new ones halve the focused window (else the last leaf).
/// No tree yet: each tile halves the one before (a spiral).
pub fn sync(tree: &mut Option<Node>, tiles: &[u32], last: Option<u32>, area: Rect) {
    if let Some(t) = tree.take() {
        let gone: Vec<u32> = t.leaves().into_iter().filter(|w| !tiles.contains(w)).collect();
        *tree = gone.into_iter().try_fold(t, |t, w| t.without(w));
    }
    for &w in tiles {
        if tree.as_ref().is_some_and(|t| t.holds(w)) {
            continue;
        }
        match tree {
            None => *tree = Some(Node::Leaf(w)),
            Some(t) => {
                let at = last.filter(|l| *l != w && t.holds(*l)).or_else(|| t.leaves().last().copied());
                if let Some(at) = at {
                    t.split_leaf(area, at, w);
                }
            }
        }
    }
}

/// The same tree with every split in the middle again.
pub fn halved(n: &Node) -> Node {
    match n {
        Node::Leaf(_) => n.clone(),
        Node::Split { across, a, b, .. } => Node::Split { across: *across, ratio: 0.5, a: Box::new(halved(a)), b: Box::new(halved(b)) },
    }
}

/// Swaps two windows' places.
pub fn swap(tree: &mut Option<Node>, x: u32, y: u32) {
    if let Some(t) = tree {
        t.swap(x, y);
    }
}

/// Every window's tile in `area` (half the inner gap taken off each side, as gridsplit).
pub fn rects(tree: &Node, area: Rect, gap: f64) -> Vec<(u32, Rect)> {
    let mut v = Vec::new();
    lay(tree, area, gap, &mut v);
    v
}

fn lay(n: &Node, r: Rect, gap: f64, v: &mut Vec<(u32, Rect)>) {
    match n {
        Node::Leaf(w) => v.push((*w, gridsplit::tile(&Split::equal(1, (1, 1)), (0, 0), r, gap))),
        Node::Split { across, ratio, a, b } => {
            let (ra, rb) = halves(&r, *across, *ratio);
            lay(a, ra, gap, v);
            lay(b, rb, gap, v);
        }
    }
}

/// The tree with the splits next to `win`'s corner `edges` moved by `d` px (from the tree the drag
/// began with): across the nearest split whose divider is that side of it; no box narrower or
/// lower than `min`.
pub fn resized(start: &Node, win: u32, area: Rect, edges: (i32, i32), d: (f64, f64), min: (f64, f64)) -> Node {
    let mut t = start.clone();
    let mut done = (false, false);
    resize_in(&mut t, area, win, edges, d, min, &mut done);
    t
}

/// Walks down to `win`; on the way back up the first split per axis with the divider on the
/// dragged side moves. Returns whether `win` lies below.
fn resize_in(n: &mut Node, r: Rect, win: u32, edges: (i32, i32), d: (f64, f64), min: (f64, f64), done: &mut (bool, bool)) -> bool {
    let Node::Split { across, ratio, a, b } = n else { return matches!(n, Node::Leaf(w) if *w == win) };
    let horizontal = *across;
    let (ra, rb) = halves(&r, horizontal, *ratio);
    let in_a = resize_in(a, ra, win, edges, d, min, done);
    let in_b = !in_a && resize_in(b, rb, win, edges, d, min, done);
    if !in_a && !in_b {
        return false;
    }
    let (side, way, size, lo, seen) = if horizontal {
        (edges.0, d.0, r.w, min.0, &mut done.0)
    } else {
        (edges.1, d.1, r.h, min.1, &mut done.1)
    };
    // The divider is the first child's far side, the second's near side.
    if !*seen && ((in_a && side == 1) || (in_b && side == -1)) {
        *seen = true;
        let lo = (lo / size.max(1.0)).min(0.5);
        *ratio = (*ratio + way / size.max(1.0)).clamp(lo, 1.0 - lo);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    const AREA: Rect = Rect { x: 0.0, y: 0.0, w: 1600.0, h: 900.0 };

    fn sync_a(t: &mut Option<Node>, tiles: &[u32], last: Option<u32>) {
        sync(t, tiles, last, AREA);
    }

    fn rect_of(t: &Node, w: u32) -> Rect {
        rects(t, AREA, 0.0).into_iter().find(|(x, _)| *x == w).unwrap().1
    }

    #[test]
    fn a_new_window_halves_the_focused_one() {
        let mut t = None;
        sync_a(&mut t, &[1], None);
        sync_a(&mut t, &[1, 2], Some(1));
        let t2 = t.clone().unwrap();
        // Wide: side by side.
        assert_eq!(rect_of(&t2, 1), Rect { x: 0.0, y: 0.0, w: 800.0, h: 900.0 });
        assert_eq!(rect_of(&t2, 2), Rect { x: 800.0, y: 0.0, w: 800.0, h: 900.0 });
        // 1 is focused: 3 halves it (800 × 900 is high: one above the other).
        sync_a(&mut t, &[1, 2, 3], Some(1));
        let t3 = t.clone().unwrap();
        assert_eq!(rect_of(&t3, 1), Rect { x: 0.0, y: 0.0, w: 800.0, h: 450.0 });
        assert_eq!(rect_of(&t3, 3), Rect { x: 0.0, y: 450.0, w: 800.0, h: 450.0 });
        assert_eq!(rect_of(&t3, 2).h, 900.0);
        // 1 goes: 3 takes the whole left half again.
        sync_a(&mut t, &[2, 3], Some(3));
        assert_eq!(rect_of(t.as_ref().unwrap(), 3), Rect { x: 0.0, y: 0.0, w: 800.0, h: 900.0 });
        sync_a(&mut t, &[], None);
        assert!(t.is_none());
    }

    #[test]
    fn without_a_tree_the_windows_spiral() {
        let mut t = None;
        sync_a(&mut t, &[1, 2, 3, 4], None);
        let t = t.unwrap();
        assert_eq!(t.leaves(), [1, 2, 3, 4]);
        assert_eq!(rect_of(&t, 1).w, 800.0);
        assert_eq!(rect_of(&t, 2), Rect { x: 800.0, y: 0.0, w: 800.0, h: 450.0 });
        assert_eq!(rect_of(&t, 4), Rect { x: 1200.0, y: 450.0, w: 400.0, h: 450.0 });
    }

    #[test]
    fn a_drag_moves_the_split_next_to_the_corner() {
        let mut t = None;
        sync_a(&mut t, &[1, 2, 3], None);
        let t = t.unwrap();
        // 3 lies bottom right; its left edge is the first split (across), its top edge the second.
        let r = resized(&t, 3, AREA, (-1, -1), (-160.0, 90.0), (100.0, 100.0));
        assert_eq!(rect_of(&r, 1).w, 640.0);
        assert_eq!(rect_of(&r, 2).h, 540.0);
        assert_eq!(rect_of(&r, 3), Rect { x: 640.0, y: 540.0, w: 960.0, h: 360.0 });
        // Not below the smallest box; a side without a divider does nothing.
        let r = resized(&t, 1, AREA, (-1, 1), (-500.0, 0.0), (100.0, 100.0));
        assert_eq!(r, t);
        let r = resized(&t, 1, AREA, (1, 1), (5000.0, 0.0), (100.0, 100.0));
        assert_eq!(rect_of(&r, 2).w, 100.0);
    }

    #[test]
    fn swapped_windows_trade_boxes() {
        let mut t = None;
        sync_a(&mut t, &[1, 2, 3], None);
        let before = t.clone().unwrap();
        swap(&mut t, 1, 3);
        let after = t.unwrap();
        assert_eq!(rect_of(&after, 3), rect_of(&before, 1));
        assert_eq!(rect_of(&after, 1), rect_of(&before, 3));
    }
}
