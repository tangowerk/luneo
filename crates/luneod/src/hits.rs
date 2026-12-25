//! What a click at a spot of one of luneod's surfaces means: the regions a paint leaves behind. Each surface has its own
//! meanings, so its handler names all of them and no other's.

/// The regions of the panel (and of the luneo apps, which run its code), and those of the other surfaces.
#[derive(Clone, Debug, PartialEq)]
pub enum Hit {
    /// Agents block: a Claude Code session (pid).
    Agent(i64),
    /// Inside the panel where nothing reacts (a click there doesn't close it).
    Open,
    /// The panel's System box: a power button (its action, B-199 step 2).
    Power(&'static str),
    /// The panel's "AI" button: its window.
    AskField,
    /// The panel's idle view: an often used app or a recent file.
    Idle(usize),
    /// An action of the selected hit, beside the hits.
    RowAction(usize),
    /// The panel's search field (a click puts the keyboard back into it).
    Search,
    /// The microphone at the end of the search field: dictation into the field on/off.
    Mic,
    /// Row of the panel's main list (index into the shown list).
    Row(usize),
    /// Quick setting tile of the panel (index into its tiles); QuickMenu: the ▾ part of a split
    /// button (opens the setting's view).
    Quick(usize),
    QuickMenu(usize),
    /// Volume bar of an audio row (row index, bar x, bar width): click or drag sets the level.
    Level(usize, f32, f32),
    Feed(FeedHit),
    Setup(SetupHit),
    /// The frame's column (B-199).
    Frame(crate::frame::FHit),
    /// A spot of the capture overlay's mode bar.
    CapBar(crate::capture::BarHit),
    /// Agent pill: show the hidden test monitor previews.
    Preview,
    Keep(KeepHit),
    Approve(ApproveHit),
    /// A row of the browser address popup (crate::browser::addr).
    AddrRow(usize),
}

/// Notifications, in the panel's feed and as they come.
#[derive(Clone, Debug, PartialEq)]
pub enum FeedHit {
    Item(String),
    Dismiss(String),
    ClearAll,
    /// "N quiet" line: folds / unfolds the quiet notifications (B-060).
    QuietFold,
    /// The header: AI summary of the feed (B-060).
    Summarize,
    /// A notification's button (item id, action key).
    Action(String, String),
    Reply(String),
    /// Hyperlink in a notification's text.
    Link(String),
    /// Entry of the open notification menu.
    Menu(usize),
}

#[derive(Clone, Debug, PartialEq)]
pub enum SetupHit {
    Nav(usize),
    /// Back to the list of pages (on a narrow screen).
    Back,
    Row(usize),
    Toggle(usize),
    /// An entry of the open choice list.
    Menu(usize),
    /// A monitor's rectangle in the arrangement (index into the monitor list).
    Mon(usize),
    /// A line of the open form (or its buttons).
    Field(usize),
}

/// "Keep this display setting?" (M12c).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum KeepHit {
    Yes,
    Revert,
}

/// The question of an agent or of luneo (B-215).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ApproveHit {
    Yes,
    No,
    Later,
    Scope,
    Remember,
    /// Another choice (-1 / 1).
    Pick(i64),
}

macro_rules! into_hit {
    ($($part:ty => $hit:ident),*) => {
        $(impl From<$part> for Hit {
            fn from(h: $part) -> Hit {
                Hit::$hit(h)
            }
        })*
    };
}
into_hit!(FeedHit => Feed, SetupHit => Setup, KeepHit => Keep, ApproveHit => Approve, crate::frame::FHit => Frame, crate::capture::BarHit => CapBar);

#[derive(Default, Clone, Debug)]
pub struct Hits(Vec<([f32; 4], Hit)>);

impl Hits {
    /// The regions pushed since `start` cut to the band top..bottom (painted partly out of view);
    /// those left empty go.
    pub fn clip_since(&mut self, start: usize, top: f32, bottom: f32) {
        let mut i = start;
        while i < self.0.len() {
            let r = &mut self.0[i].0;
            let (y0, y1) = (r[1].max(top), (r[1] + r[3]).min(bottom));
            if y1 <= y0 {
                self.0.remove(i);
                continue;
            }
            (r[1], r[3]) = (y0, y1 - y0);
            i += 1;
        }
    }
    pub fn push(&mut self, x: f32, y: f32, w: f32, h: f32, hit: impl Into<Hit>) {
        self.0.push(([x, y, w, h], hit.into()));
    }
    /// Region below all others (picked only where nothing else is).
    pub fn push_under(&mut self, x: f32, y: f32, w: f32, h: f32, hit: Hit) {
        self.0.insert(0, ([x, y, w, h], hit));
    }
    pub fn len(&self) -> usize {
        self.0.len()
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    pub fn truncate(&mut self, n: usize) {
        self.0.truncate(n);
    }
    /// Cuts the regions from index `start` on to `r` (x, y, w, h); those outside it go.
    pub fn clip_from(&mut self, start: usize, r: [f32; 4]) {
        let tail: Vec<_> = self.0.drain(start.min(self.0.len())..).collect();
        for (q, h) in tail {
            let (x0, y0) = (q[0].max(r[0]), q[1].max(r[1]));
            let (x1, y1) = ((q[0] + q[2]).min(r[0] + r[2]), (q[1] + q[3]).min(r[1] + r[3]));
            if x1 > x0 && y1 > y0 {
                self.0.push(([x0, y0, x1 - x0, y1 - y0], h));
            }
        }
    }
    pub fn regions(&self) -> &[([f32; 4], Hit)] {
        &self.0
    }
    pub fn extend(&mut self, other: Hits) {
        self.0.extend(other.0);
    }
    pub fn into_vec(self) -> Vec<([f32; 4], Hit)> {
        self.0
    }
    /// Last (topmost) region containing the point, with its rectangle.
    pub fn at_rect(&self, x: f32, y: f32) -> Option<([f32; 4], &Hit)> {
        self.0.iter().rev().find(|(r, _)| x >= r[0] && y >= r[1] && x < r[0] + r[2] && y < r[1] + r[3]).map(|(r, h)| (*r, h))
    }
    /// Last (topmost) region containing the point.
    pub fn at(&self, x: f32, y: f32) -> Option<&Hit> {
        self.0.iter().rev().find(|(r, _)| x >= r[0] && y >= r[1] && x < r[0] + r[2] && y < r[1] + r[3]).map(|(_, h)| h)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hits_pick_topmost() {
        let mut h = Hits::default();
        h.push(0.0, 0.0, 100.0, 50.0, FeedHit::Item("a".into()));
        h.push(80.0, 0.0, 20.0, 20.0, FeedHit::Dismiss("a".into()));
        assert_eq!(h.at(90.0, 10.0), Some(&FeedHit::Dismiss("a".into()).into()));
        assert_eq!(h.at(10.0, 10.0), Some(&FeedHit::Item("a".into()).into()));
        assert_eq!(h.at(200.0, 10.0), None);
    }
}
