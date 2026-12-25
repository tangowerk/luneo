//! What luneo's own apps share: a window on luneo's renderer with keyboard, pointer, clipboard and
//! drag and drop ([`window`]), images ([`images`]), videos ([`clip`]), text fields ([`textedit`], [`input`]), questions to
//! luneod and what it tells ([`desk`]), the line to a service ([`link`]).
//!
//! An app is one struct that implements [`App`]; [`run`] owns the window and the event loop and
//! calls it. Nothing runs while nothing changes: a frame is drawn only after [`Cx::redraw`].

pub mod clip;
pub mod desk;
pub mod draw;
pub mod emoji;
pub mod images;
pub mod input;
pub mod link;
pub mod textedit;
pub mod window;

pub use window::{App, Cx, Job, Options, Paste, Pointer, ThemeArgs, run, run_over, snapshot};

/// Hit regions of a frame, the last pushed on top.
pub struct Hits<T>(Vec<([f32; 4], T)>);

impl<T> Default for Hits<T> {
    fn default() -> Self {
        Hits(Vec::new())
    }
}

impl<T> Hits<T> {
    pub fn push(&mut self, r: [f32; 4], hit: T) {
        self.0.push((r, hit));
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Cuts the regions pushed since `start` to `r` (a scrolled list's viewport).
    pub fn clip_since(&mut self, start: usize, r: [f32; 4]) {
        let tail = self.0.split_off(start.min(self.0.len()));
        self.0.extend(tail.into_iter().filter_map(|(q, h)| {
            let (x0, y0) = (q[0].max(r[0]), q[1].max(r[1]));
            let (x1, y1) = ((q[0] + q[2]).min(r[0] + r[2]), (q[1] + q[3]).min(r[1] + r[3]));
            (x1 > x0 && y1 > y0).then_some(([x0, y0, x1 - x0, y1 - y0], h))
        }));
    }

    pub fn at(&self, x: f32, y: f32) -> Option<&([f32; 4], T)> {
        self.0.iter().rev().find(|(r, _)| inside(*r, x, y))
    }

    pub fn iter(&self) -> impl Iterator<Item = &([f32; 4], T)> {
        self.0.iter()
    }
}

pub fn inside(r: [f32; 4], x: f32, y: f32) -> bool {
    x >= r[0] && x < r[0] + r[2] && y >= r[1] && y < r[1] + r[3]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hits_topmost_and_clipped() {
        let mut h = Hits::default();
        h.push([0.0, 0.0, 100.0, 100.0], 1);
        let n = h.len();
        h.push([10.0, -20.0, 50.0, 40.0], 2);
        h.push([10.0, 200.0, 50.0, 40.0], 3);
        h.clip_since(n, [0.0, 0.0, 100.0, 100.0]);
        assert_eq!(h.len(), 2);
        assert_eq!(h.at(20.0, 10.0).unwrap().1, 2);
        assert_eq!(h.at(20.0, 30.0).unwrap().1, 1);
        assert!(h.at(20.0, 210.0).is_none());
    }
}
