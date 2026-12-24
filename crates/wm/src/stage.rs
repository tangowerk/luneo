//! The stage (B-199 "luneo is the desktop", step 1b; SPEC B-199 Q1–Q18, T2–T7): no workspaces
//! any more. Every main window is an app; every monitor shows one app as a card (or two side by
//! side: the dual view), the others are hidden (not drawn, no input) until they are shown again.
//! No Wayland here: luneo-wm maps the result into its space (world.rs).
//!
//! - **Apps** form one list for all monitors, in fixed places (Super+1–9 = place n): an app takes
//!   the place its identity had before (luneod tells luneo-wm the key: program, website, kitty by
//!   project folder), else it goes to the end. The places are kept by key (`places`).
//! - **Views:** one per monitor (`View`), with its shown apps (`tiles`, at most two, left first),
//!   the ratio of a dual view and the app focused there last. An app is shown on at most one
//!   monitor; showing it on another moves it there.
//! - **Hidden:** an app no view shows. Closing or hiding the app a view shows brings the most
//!   recently used hidden app (Q18); a dual view that loses one half shows the other alone.
//! - **Floating** apps (Super+T, rules, fixed-size windows without a parent) lie above a view, at
//!   a place relative to it; they are shown or hidden like any app. Dialogs (windows with a
//!   parent) are no apps: world.rs keeps them over their parent.
//!
//! The world: every monitor's view lies in a strip of its own (one below the other, as before),
//! its middle at `View::origin`; a camera shows a monitor's view and never moves otherwise.

/// The left app's share of a dual view by default (Q13: 50:50).
pub const RATIO: f64 = 0.5;
/// A dual view's share never goes below or above this.
const RATIO_MIN: f64 = 0.2;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Rect {
    pub fn contains(&self, (x, y): (f64, f64)) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }
}

/// Gaps between the two apps of a dual view and between an app and the edge of the work area
/// (`[look]` gap and gap_out).
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct Gaps {
    pub inner: f64,
    pub outer: f64,
}

/// `[look] single`: an app alone on a very wide screen, centred in an aspect ratio.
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
pub struct App {
    pub win: u32,
    /// Its identity (luneod's `set_app_key`), empty until known.
    pub key: String,
    /// When it was focused last (`Stage::seq`): the most recent hidden app fills a view.
    pub used: u64,
    /// When it came (ties in places).
    pub arrived: u64,
    /// The monitor that showed it last (`Strip::key`).
    pub home: String,
    /// The view that shows it now (None: hidden).
    pub view: Option<u32>,
    /// Floating: its top-left relative to its view's origin.
    pub float: Option<(f64, f64)>,
    /// Its other tabs (B-217, a website app's tabs): hidden windows that take no place; `win` is
    /// the tab shown.
    pub tabs: Vec<u32>,
}

/// One monitor's view.
#[derive(Debug, Clone)]
pub struct View {
    pub id: u32,
    /// The monitor (`Strip::key`).
    pub home: String,
    /// Tiled apps shown, left first (0–2).
    pub tiles: Vec<u32>,
    /// The left app's share of the width in a dual view.
    pub ratio: f64,
    /// The app focused here last (a tile or a floating app).
    pub last: Option<u32>,
    /// World position of the middle of its work area.
    pub origin: (f64, f64),
    /// Its work area's size at the last layout.
    pub view: (i32, i32),
    pub gaps: Gaps,
    pub single: Single,
    /// The start page shows here (B-199 step 2): the apps it hid, to bring back when it closes.
    pub start: Option<Vec<u32>>,
    /// The app that ended the start page here and the apps the page had hid: when that app
    /// leaves the view alone (closed, hidden), the start page comes back (Take 10 #82).
    pub over_start: Option<(u32, Vec<u32>)>,
}

impl View {
    fn new(id: u32, home: &str) -> View {
        View {
            id,
            home: home.to_string(),
            tiles: Vec::new(),
            ratio: RATIO,
            last: None,
            origin: (0.0, 0.0),
            view: (0, 0),
            gaps: Gaps::default(),
            single: Single::default(),
            start: None,
            over_start: None,
        }
    }

    pub fn dual(&self) -> bool {
        self.tiles.len() == 2
    }

    /// The work area relative to the origin, less the outer gap, plus the half inner gap each
    /// tile gives up at its edges.
    fn area(&self) -> Rect {
        let (w, h) = (self.view.0 as f64, self.view.1 as f64);
        let g = (self.gaps.outer - self.gaps.inner / 2.0).min((w.min(h) - 1.0) / 2.0);
        Rect { x: -w / 2.0 + g, y: -h / 2.0 + g, w: w - 2.0 * g, h: h - 2.0 * g }
    }

    /// The width of the area the tiles share (a dual view's ratio is a share of it).
    pub fn area_w(&self) -> f64 {
        self.area().w
    }

    /// A lone app on a very wide work area (`[look] single`): centred in its aspect ratio, as
    /// high as the area less the margins. None: not that case.
    fn single_rect(&self) -> Option<Rect> {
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

    /// Tile i relative to the origin: the whole area, or a dual view's half (edges rounded half
    /// up, so both share them; the inner gap between).
    fn tile(&self, i: usize) -> Rect {
        let a = self.area();
        let g = self.gaps.inner / 2.0;
        let r = |v: f64| (v + 0.5).floor();
        let (f0, f1) = match (self.tiles.len(), i) {
            (2, 0) => (0.0, self.ratio.clamp(RATIO_MIN, 1.0 - RATIO_MIN)),
            (2, _) => (self.ratio.clamp(RATIO_MIN, 1.0 - RATIO_MIN), 1.0),
            _ => (0.0, 1.0),
        };
        let (x0, x1) = (r(a.x + f0 * a.w + g), r(a.x + f1 * a.w - g));
        let (y0, y1) = (r(a.y + g), r(a.y + a.h - g));
        Rect { x: x0, y: y0, w: (x1 - x0).max(1.0), h: (y1 - y0).max(1.0) }
    }

    /// A tiled app's rectangle in the world.
    pub fn rect(&self, win: u32) -> Option<Rect> {
        let i = self.tiles.iter().position(|t| *t == win)?;
        let t = self.single_rect().unwrap_or_else(|| self.tile(i));
        Some(Rect { x: t.x + self.origin.0, y: t.y + self.origin.1, ..t })
    }

    /// The whole tiling area in the world (a maximized app in a dual view).
    pub fn max_rect(&self) -> Rect {
        let a = self.area();
        let g = self.gaps.inner / 2.0;
        Rect { x: a.x + g + self.origin.0, y: a.y + g + self.origin.1, w: (a.w - 2.0 * g).max(1.0), h: (a.h - 2.0 * g).max(1.0) }
    }

    /// The app that gets the keyboard when the view is focused: the one focused here last while
    /// it is still here, else the left tile.
    pub fn front(&self, apps: &[App]) -> Option<u32> {
        let here = |w: u32| apps.iter().any(|a| a.win == w && a.view == Some(self.id));
        self.last.filter(|w| here(*w)).or_else(|| self.tiles.first().copied())
    }
}

/// A monitor's strip of the world, as the last layout made it.
#[derive(Debug, Clone, PartialEq)]
pub struct Strip {
    /// The monitor: `desc:make model serial`, else its connector.
    pub key: String,
    /// Its work area.
    pub view: (i32, i32),
    /// The world y its view has its middle on (set by the layout).
    pub y: f64,
}

#[derive(Debug, Default)]
pub struct Stage {
    /// Every app, in place order (place 1 first).
    pub apps: Vec<App>,
    pub views: Vec<View>,
    /// The monitors' strips, top to bottom (desk order).
    pub strips: Vec<Strip>,
    /// Identities in place order (kept across restarts by world.rs): an app whose key is here
    /// takes that place among the open apps.
    pub places: Vec<String>,
    /// The places changed (world.rs saves them).
    pub places_dirty: bool,
    /// Each monitor's dual view split (`Strip::key` → left share), kept across restarts by
    /// world.rs: a monitor's view starts with it.
    pub ratios: std::collections::HashMap<String, f64>,
    /// A split changed (world.rs saves them).
    pub ratios_dirty: bool,
    next_id: u32,
    seq: u64,
    pub gaps: Gaps,
    pub single: Single,
}

impl Stage {
    fn tick(&mut self) -> u64 {
        self.seq += 1;
        self.seq
    }

    pub fn app(&self, win: u32) -> Option<&App> {
        self.apps.iter().find(|a| a.win == win)
    }

    fn app_mut(&mut self, win: u32) -> Option<&mut App> {
        self.apps.iter_mut().find(|a| a.win == win)
    }

    pub fn view(&self, id: u32) -> Option<&View> {
        self.views.iter().find(|v| v.id == id)
    }

    fn view_mut(&mut self, id: u32) -> Option<&mut View> {
        self.views.iter_mut().find(|v| v.id == id)
    }

    /// The view of monitor `home`.
    pub fn view_on(&self, home: &str) -> Option<&View> {
        self.views.iter().find(|v| v.home == home)
    }

    /// The view that shows `win` (tiled or floating above it).
    pub fn view_of(&self, win: u32) -> Option<&View> {
        self.view(self.app(win)?.view?)
    }

    pub fn id_of(&self, win: u32) -> Option<u32> {
        self.view_of(win).map(|v| v.id)
    }

    pub fn shown(&self, win: u32) -> bool {
        self.app(win).is_some_and(|a| a.view.is_some())
    }

    pub fn tiled(&self, win: u32) -> bool {
        self.view_of(win).is_some_and(|v| v.tiles.contains(&win))
    }

    pub fn floating(&self, win: u32) -> bool {
        self.app(win).is_some_and(|a| a.float.is_some())
    }

    /// The app in place n (1-based).
    pub fn at_place(&self, n: usize) -> Option<u32> {
        self.apps.get(n.checked_sub(1)?).map(|a| a.win)
    }

    /// Where a key's place lies among the remembered ones (unknown: after all).
    fn rank(&self, a: &App) -> (usize, u64) {
        let p = if a.key.is_empty() { None } else { self.places.iter().position(|k| *k == a.key) };
        (p.unwrap_or(usize::MAX), a.arrived)
    }

    fn sort(&mut self) {
        let mut apps = std::mem::take(&mut self.apps);
        apps.sort_by_key(|a| self.rank(a));
        self.apps = apps;
    }

    /// A new app (hidden until shown): at the end of the list, or at its identity's place.
    pub fn add(&mut self, win: u32, key: &str, home: &str) {
        if self.app(win).is_some() {
            return;
        }
        let t = self.tick();
        self.apps.push(App { win, key: String::new(), used: t, arrived: t, home: home.to_string(), view: None, float: None, tabs: Vec::new() });
        if !key.is_empty() {
            self.set_key(win, key);
        }
    }

    /// The app's identity is known: it takes that identity's place (a new identity's place is
    /// after every open app's).
    pub fn set_key(&mut self, win: u32, key: &str) {
        let Some(a) = self.app(win) else { return };
        if a.key == key {
            return;
        }
        let old = a.key.clone();
        if !key.is_empty() && !old.is_empty() {
            // A known app changes its identity (a terminal's project folder): it keeps its place in
            // the list, the new identity right after the old one (os-tester 0.7.0 F6: a `cd` moved
            // the terminal to the end, and Super+n aimed elsewhere).
            self.places.retain(|k| k != key);
            let at = self.places.iter().position(|k| *k == old).map_or(self.places.len(), |p| p + 1);
            self.places.insert(at, key.to_string());
            self.places_dirty = true;
        } else if !key.is_empty() && !self.places.iter().any(|k| k == key) {
            // After every open app's remembered place: a new app takes the end of the list, the
            // others keep theirs (2026-12-20, Take 10 #86).
            let at = self.apps.iter().filter(|a| a.win != win && !a.key.is_empty()).filter_map(|a| self.places.iter().position(|k| *k == a.key)).max().map_or(0, |p| p + 1);
            self.places.insert(at.min(self.places.len()), key.to_string());
            self.places_dirty = true;
        }
        if let Some(a) = self.app_mut(win) {
            a.key = key.to_string();
        }
        self.sort();
    }

    /// Moves an app to place n (1-based; drag in the list): its identity's remembered place moves
    /// along.
    pub fn move_place(&mut self, win: u32, n: usize) {
        let Some(i) = self.apps.iter().position(|a| a.win == win) else { return };
        let n = n.clamp(1, self.apps.len()) - 1;
        if i == n {
            return;
        }
        let a = self.apps.remove(i);
        self.apps.insert(n, a);
        // The remembered order follows the list: its keys in list order, then the rest.
        let mut keys: Vec<String> = Vec::new();
        for a in &self.apps {
            if !a.key.is_empty() && !keys.contains(&a.key) {
                keys.push(a.key.clone());
            }
        }
        let rest: Vec<String> = self.places.iter().filter(|k| !keys.contains(k)).cloned().collect();
        // Closed apps keep their places relative to the ones before them.
        let mut merged = keys;
        for k in rest {
            let pos = self.places.iter().position(|p| *p == k).unwrap_or(0);
            let after = self.places[..pos].iter().rev().find_map(|p| merged.iter().position(|m| m == p));
            merged.insert(after.map_or(0, |a| a + 1), k);
        }
        self.places = merged;
        self.places_dirty = true;
        // Unknown apps keep their arrival order after the known ones: fix their arrival so the
        // sort keeps the list as moved.
        let order: Vec<u32> = self.apps.iter().map(|a| a.win).collect();
        for (k, w) in order.iter().enumerate() {
            if let Some(a) = self.app_mut(*w) {
                a.arrived = k as u64;
            }
        }
        self.sort();
    }

    /// The app was focused: it is the most recently used one, its view's last.
    pub fn touch(&mut self, win: u32) {
        let t = self.tick();
        let Some(a) = self.app_mut(win) else { return };
        a.used = t;
        let Some(v) = a.view else { return };
        if let Some(v) = self.view_mut(v) {
            v.last = Some(win);
        }
    }

    /// The most recently used hidden app that isn't `but` (fills a view).
    fn recent_hidden(&self, but: Option<u32>, tiled: bool) -> Option<u32> {
        self.apps
            .iter()
            .filter(|a| a.view.is_none() && Some(a.win) != but && (!tiled || a.float.is_none()))
            .max_by_key(|a| a.used)
            .map(|a| a.win)
    }

    /// Apps by use, most recent first (Alt+Tab, Super+Tab).
    pub fn by_use(&self) -> Vec<u32> {
        let mut v: Vec<&App> = self.apps.iter().collect();
        v.sort_by_key(|a| std::cmp::Reverse(a.used));
        v.into_iter().map(|a| a.win).collect()
    }

    /// Takes `win` out of the view that shows it (it is hidden then). The view, emptied, shows
    /// the most recently used hidden app instead (`refill`: not for a move between views).
    fn take_out(&mut self, win: u32, refill: bool) {
        let Some(vid) = self.app(win).and_then(|a| a.view) else { return };
        if let Some(a) = self.app_mut(win) {
            a.view = None;
        }
        let Some(v) = self.view_mut(vid) else { return };
        let was = v.tiles.len();
        v.tiles.retain(|t| *t != win);
        if v.last == Some(win) {
            v.last = v.tiles.first().copied();
        }
        let back = v.over_start.take_if(|(w, _)| *w == win).map(|(_, hid)| hid);
        if refill && was == 1 && v.tiles.is_empty() {
            match back {
                Some(hid) => v.start = Some(hid.into_iter().filter(|h| *h != win).collect()),
                None => self.fill(vid, Some(win), false),
            }
        }
    }

    /// An empty view shows the most recently used hidden app that was shown on its monitor last
    /// (not `but`); with none such, any hidden app unless `own_only` (an app fetched to another
    /// monitor: 2026-12-19, nothing rotates through the monitors, the view stays empty and
    /// shows the start page). One with the start page stays empty.
    fn fill(&mut self, vid: u32, but: Option<u32>, own_only: bool) {
        let Some(v) = self.view(vid).filter(|v| v.tiles.is_empty() && v.start.is_none()) else { return };
        let home = v.home.clone();
        let own = self
            .apps
            .iter()
            .filter(|a| a.view.is_none() && Some(a.win) != but && a.float.is_none() && a.home == home)
            .max_by_key(|a| a.used)
            .map(|a| a.win);
        let next = if own_only { own } else { own.or_else(|| self.recent_hidden(but, true)) };
        if let Some(next) = next {
            self.put(next, vid, false);
        }
    }

    /// Puts a hidden app into view `vid`: as the only app, in place of the focused half of a
    /// dual view, or (`beside`) as the second app next to the focused one.
    fn put(&mut self, win: u32, vid: u32, beside: bool) {
        let float = self.app(win).and_then(|a| a.float);
        let Some(v) = self.view_mut(vid) else { return };
        // An app shown here ends the start page; the apps it hid stay hidden (until it goes).
        match v.start.take() {
            Some(hid) if float.is_none() => v.over_start = Some((win, hid)),
            Some(_) => {}
            None if !beside => v.over_start = None,
            None => {}
        }
        let home = v.home.clone();
        let mut out = Vec::new();
        if float.is_none() {
            let v = self.view_mut(vid).expect("view");
            let focus = v.last.filter(|l| v.tiles.contains(l)).or_else(|| v.tiles.first().copied());
            match (beside, focus) {
                (true, Some(f)) => {
                    out.extend(v.tiles.iter().copied().filter(|t| *t != f));
                    v.tiles = vec![f, win];
                }
                (_, None) => v.tiles = vec![win],
                (false, Some(f)) => {
                    let i = v.tiles.iter().position(|t| *t == f).unwrap_or(0);
                    out.push(v.tiles[i]);
                    v.tiles[i] = win;
                }
            }
        }
        if let Some(v) = self.view_mut(vid) {
            v.last = Some(win);
        }
        for o in out {
            if let Some(a) = self.app_mut(o) {
                a.view = None;
            }
        }
        if let Some(a) = self.app_mut(win) {
            a.view = Some(vid);
            a.home = home;
        }
    }

    /// Shows `win` in view `vid` (in place of the focused half, or `beside` it). Shown on another
    /// monitor, it moves here; that view shows its most recent hidden app instead.
    pub fn show(&mut self, win: u32, vid: u32, beside: bool) {
        if self.app(win).is_none() || self.view(vid).is_none() {
            return;
        }
        let here = self.app(win).and_then(|a| a.view) == Some(vid);
        if here && !beside {
            if let Some(v) = self.view_mut(vid) {
                v.last = Some(win);
            }
            return;
        }
        let from = self.app(win).and_then(|a| a.view);
        self.take_out(win, false);
        self.put(win, vid, beside);
        if let Some(f) = from.filter(|f| *f != vid) {
            self.fill(f, Some(win), true);
        }
    }

    /// The start page on (`Some(true)`), off or toggled (`None`) in view `vid`. On, the view's
    /// apps (tiles and floating) are hidden and remembered; off, those still hidden come back
    /// (none left: the most recent hidden app). Returns whether anything changed.
    pub fn set_start(&mut self, vid: u32, on: Option<bool>) -> bool {
        let Some(v) = self.view(vid) else { return false };
        let on = on.unwrap_or(v.start.is_none());
        if on == v.start.is_some() {
            return false;
        }
        if on {
            let mut hid: Vec<u32> = v.tiles.clone();
            hid.extend(self.apps.iter().filter(|a| a.view == Some(vid) && a.float.is_some()).map(|a| a.win));
            let last = v.last;
            for w in &hid {
                if let Some(a) = self.app_mut(*w) {
                    a.view = None;
                }
            }
            let v = self.view_mut(vid).expect("view");
            v.tiles.clear();
            v.start = Some(hid);
            v.last = last;
            return true;
        }
        let v = self.view_mut(vid).expect("view");
        let saved = v.start.take().unwrap_or_default();
        let last = v.last;
        let back: Vec<u32> = saved.into_iter().filter(|w| self.app(*w).is_some_and(|a| a.view.is_none())).collect();
        let (tiles, floats): (Vec<u32>, Vec<u32>) =
            back.into_iter().partition(|w| self.app(*w).is_some_and(|a| a.float.is_none()));
        for (k, w) in tiles.iter().enumerate() {
            self.put(*w, vid, k > 0);
        }
        for w in floats {
            self.put(w, vid, false);
        }
        if let Some(v) = self.view_mut(vid) {
            if last.is_some_and(|l| v.tiles.contains(&l)) {
                v.last = last;
            }
        }
        self.fill(vid, None, false);
        true
    }

    /// Hides `win` (minimize, an app's own request); its view shows the most recent hidden app.
    pub fn hide(&mut self, win: u32) {
        self.take_out(win, true);
    }

    /// The app whose hidden tabs hold `win` (B-217).
    pub fn tab_owner(&self, win: u32) -> Option<u32> {
        self.apps.iter().find(|a| a.tabs.contains(&win)).map(|a| a.win)
    }

    /// `win` takes `old`'s spot in every view (its tiles, its last app, the start page's lists).
    fn replace(&mut self, old: u32, win: u32) {
        let swap = |t: &mut u32| {
            if *t == old {
                *t = win;
            }
        };
        for v in &mut self.views {
            v.tiles.iter_mut().for_each(swap);
            if v.last == Some(old) {
                v.last = Some(win);
            }
            if let Some(s) = &mut v.start {
                s.iter_mut().for_each(swap);
            }
            if let Some((w, hid)) = &mut v.over_start {
                swap(w);
                hid.iter_mut().for_each(swap);
            }
        }
    }

    /// The app with hidden tab `win` shows it in place of the tab it showed (B-217).
    pub fn show_tab(&mut self, win: u32) -> bool {
        let Some(i) = self.apps.iter().position(|a| a.tabs.contains(&win)) else { return false };
        let a = &mut self.apps[i];
        let old = a.win;
        let at = a.tabs.iter().position(|t| *t == win).unwrap_or(0);
        a.tabs[at] = old;
        a.win = win;
        self.replace(old, win);
        true
    }

    /// App `win` becomes a tab of the app that has `group` (the app or a tab of it); its own tabs
    /// come along. The app keeps its place; where `win` was shown, the app shows instead. `show`:
    /// `win` is the tab shown.
    pub fn set_tab(&mut self, win: u32, group: u32, show: bool) -> bool {
        let Some(owner) = self.app(group).map(|a| a.win).or_else(|| self.tab_owner(group)) else { return false };
        if owner == win || self.app(win).is_none() {
            return false;
        }
        let mine = self.app(win).and_then(|a| a.view);
        self.take_out(win, false);
        let Some(i) = self.apps.iter().position(|a| a.win == win) else { return false };
        let a = self.apps.remove(i);
        let shown = self.app(owner).and_then(|o| o.view);
        if let Some(o) = self.app_mut(owner) {
            o.tabs.push(win);
            o.tabs.extend(a.tabs);
            o.used = o.used.max(a.used);
        }
        if let Some(v) = mine {
            match shown {
                // Where the new tab showed, its app shows (beside the other half of a dual view).
                None => {
                    let beside = self.view(v).is_some_and(|v| !v.tiles.is_empty());
                    self.put(owner, v, beside);
                }
                Some(s) if s != v => self.fill(v, None, true),
                Some(_) => {}
            }
        }
        if show {
            self.show_tab(win);
        }
        true
    }

    /// Tab `win` leaves its app: an app of its own (hidden until shown), at the end of the list.
    pub fn untab(&mut self, win: u32, home: &str) -> bool {
        let Some(o) = self.tab_owner(win) else { return false };
        if let Some(a) = self.app_mut(o) {
            a.tabs.retain(|t| *t != win);
        }
        self.add(win, "", home);
        true
    }

    /// The app is gone. Returns the view that showed it. A hidden tab just leaves its app; the
    /// tab an app shows gives its place to the app's next tab.
    pub fn remove(&mut self, win: u32) -> Option<u32> {
        if let Some(o) = self.tab_owner(win) {
            if let Some(a) = self.app_mut(o) {
                a.tabs.retain(|t| *t != win);
            }
            return None;
        }
        if let Some(next) = self.app(win).and_then(|a| a.tabs.first().copied()) {
            let vid = self.app(win).and_then(|a| a.view);
            self.show_tab(next);
            if let Some(a) = self.app_mut(next) {
                a.tabs.retain(|t| *t != win);
            }
            return vid;
        }
        let vid = self.app(win).and_then(|a| a.view);
        self.take_out(win, true);
        self.apps.retain(|a| a.win != win);
        vid
    }

    /// Dual view on (1), off (0) or toggled (2): on, the most recent hidden app comes beside the
    /// focused one; off, the focused one stays alone. Returns whether the view changed.
    pub fn set_dual(&mut self, vid: u32, state: u32) -> bool {
        let Some(v) = self.view(vid) else { return false };
        let on = match state {
            0 => false,
            1 => true,
            _ => !v.dual(),
        };
        if on == v.dual() {
            return false;
        }
        if on {
            let Some(next) = self.recent_hidden(None, true) else { return false };
            if v.tiles.is_empty() {
                return false;
            }
            self.put(next, vid, true);
        } else {
            let keep = v.last.filter(|l| v.tiles.contains(l)).unwrap_or(v.tiles[0]);
            let other = v.tiles.iter().copied().find(|t| *t != keep);
            if let Some(o) = other {
                self.take_out(o, false);
            }
        }
        true
    }

    /// A dual view ends with `keep` alone (the divider's ×, the divider pushed to an edge): the
    /// other half is hidden, it stays in the list. Returns whether the view changed.
    pub fn keep_alone(&mut self, vid: u32, keep: u32) -> bool {
        let Some(v) = self.view(vid).filter(|v| v.dual() && v.tiles.contains(&keep)) else { return false };
        let Some(other) = v.tiles.iter().copied().find(|t| *t != keep) else { return false };
        self.take_out(other, false);
        if let Some(v) = self.view_mut(vid) {
            v.last = Some(keep);
        }
        true
    }

    /// A dual view's halves change sides.
    pub fn swap(&mut self, vid: u32) -> bool {
        let Some(v) = self.view_mut(vid).filter(|v| v.dual()) else { return false };
        v.tiles.reverse();
        true
    }

    /// The left half's share of a dual view.
    pub fn set_ratio(&mut self, vid: u32, r: f64) -> bool {
        let Some(v) = self.view_mut(vid) else { return false };
        let r = r.clamp(RATIO_MIN, 1.0 - RATIO_MIN);
        if (v.ratio - r).abs() < 1e-9 {
            return false;
        }
        v.ratio = r;
        let home = v.home.clone();
        self.ratios.insert(home, r);
        self.ratios_dirty = true;
        true
    }

    /// `win`'s half of a dual view grows by `dx` px (Super+−/+, grow_window): the divider moves.
    pub fn grow(&mut self, win: u32, dx: f64) -> bool {
        let Some(v) = self.view_of(win).filter(|v| v.dual()) else { return false };
        let (vid, left, w, r) = (v.id, v.tiles[0] == win, v.area_w().max(1.0), v.ratio);
        let r = if left { r + dx / w } else { r - dx / w };
        self.set_ratio(vid, r)
    }

    /// Floats an app above its view, top-left at world point `at` (a tiled app leaves its tile:
    /// the view shows the most recent hidden app there).
    pub fn float(&mut self, win: u32, at: (f64, f64)) {
        let Some(vid) = self.app(win).and_then(|a| a.view) else { return };
        let o = self.view(vid).map_or((0.0, 0.0), |v| v.origin);
        let was_tiled = self.tiled(win);
        if was_tiled {
            let v = self.view_mut(vid).expect("view");
            let was = v.tiles.len();
            v.tiles.retain(|t| *t != win);
            if was == 1 {
                self.fill(vid, Some(win), false);
            }
        }
        if let Some(v) = self.view_mut(vid) {
            v.last = Some(win);
        }
        if let Some(a) = self.app_mut(win) {
            a.float = Some((at.0 - o.0, at.1 - o.1));
        }
    }

    /// A new app that floats at `at` (world) in view `vid`: above the apps shown, none of them gives way (a dual view
    /// stays one). An empty view and the start page go the usual way.
    pub fn show_floating(&mut self, win: u32, vid: u32, at: (f64, f64)) {
        let Some(v) = self.view(vid) else { return };
        let (o, above) = (v.origin, v.start.is_none() && !v.tiles.is_empty());
        if above && let Some(a) = self.app_mut(win).filter(|a| a.view.is_none()) {
            a.float = Some((at.0 - o.0, at.1 - o.1));
        }
        self.show(win, vid, false);
        self.float(win, at);
    }

    /// A floating app goes back into its view's tiles (in place of the focused half).
    pub fn unfloat(&mut self, win: u32) {
        let Some(a) = self.app_mut(win) else { return };
        if a.float.take().is_none() {
            return;
        }
        let Some(vid) = a.view.take() else { return };
        self.put(win, vid, false);
    }

    /// A floating app's top-left in the world (above its view).
    pub fn float_at(&self, win: u32) -> Option<(f64, f64)> {
        let a = self.app(win)?;
        let (x, y) = a.float?;
        let o = self.view(a.view?)?.origin;
        Some((x + o.0, y + o.1))
    }

    pub fn move_float(&mut self, win: u32, at: (f64, f64)) {
        let Some(o) = self.view_of(win).map(|v| v.origin) else { return };
        if let Some(a) = self.app_mut(win).filter(|a| a.float.is_some()) {
            a.float = Some((at.0 - o.0, at.1 - o.1));
        }
    }

    pub fn rect(&self, win: u32) -> Option<Rect> {
        self.view_of(win)?.rect(win)
    }

    pub fn max_rect(&self, win: u32) -> Option<Rect> {
        Some(self.view_of(win)?.max_rect())
    }

    /// The other half of `win`'s dual view in direction dx (-1 left, 1 right).
    pub fn toward(&self, win: u32, dx: i32) -> Option<u32> {
        let v = self.view_of(win).filter(|v| v.dual())?;
        let i = v.tiles.iter().position(|t| *t == win)?;
        match (i, dx) {
            (0, 1) => Some(v.tiles[1]),
            (1, -1) => Some(v.tiles[0]),
            _ => None,
        }
    }

    /// Lays the views out: one per monitor, its strip below the one before. A monitor's new view
    /// shows the app that was shown there last (its monitor came back), else the most recent
    /// hidden app; a gone monitor's apps are hidden (they keep it as their home).
    pub fn layout(&mut self, strips: Vec<Strip>) {
        if strips.is_empty() {
            return;
        }
        let keys: Vec<String> = strips.iter().map(|s| s.key.clone()).collect();
        let gone: Vec<u32> = self.views.iter().filter(|v| !keys.contains(&v.home)).map(|v| v.id).collect();
        for a in self.apps.iter_mut().filter(|a| a.view.is_some_and(|v| gone.contains(&v))) {
            a.view = None;
        }
        self.views.retain(|v| keys.contains(&v.home));
        let mut new = Vec::new();
        for k in &keys {
            if self.view_on(k).is_none() {
                self.next_id += 1;
                let mut v = View::new(self.next_id, k);
                if let Some(r) = self.ratios.get(k) {
                    v.ratio = r.clamp(RATIO_MIN, 1.0 - RATIO_MIN);
                }
                self.views.push(v);
                new.push(self.next_id);
            }
        }
        let apart = strips.iter().map(|s| s.view.1 as f64).fold(0.0, f64::max) * 2.0;
        let mut strips = strips;
        for (k, s) in strips.iter_mut().enumerate() {
            s.y = k as f64 * apart;
        }
        let (gaps, single) = (self.gaps, self.single);
        for v in self.views.iter_mut() {
            let Some(s) = strips.iter().find(|s| s.key == v.home) else { continue };
            v.view = s.view;
            v.gaps = gaps;
            v.single = single;
            v.origin = (0.0, s.y.round());
        }
        self.views.sort_by_key(|v| keys.iter().position(|k| *k == v.home));
        self.strips = strips;
        for vid in new {
            let home = self.view(vid).map(|v| v.home.clone()).unwrap_or_default();
            // Its own apps first: the most recent one that was shown there.
            let own = self
                .apps
                .iter()
                .filter(|a| a.view.is_none() && a.float.is_none() && a.home == home)
                .max_by_key(|a| a.used)
                .map(|a| a.win);
            match own {
                Some(w) => self.put(w, vid, false),
                None => self.fill(vid, None, false),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stage(monitors: &[(&str, i32, i32)]) -> Stage {
        let mut s = Stage { gaps: Gaps { inner: 10.0, outer: 10.0 }, ..Default::default() };
        s.layout(monitors.iter().map(|(k, w, h)| Strip { key: k.to_string(), view: (*w, *h), y: 0.0 }).collect());
        s
    }

    fn vid(s: &Stage, k: &str) -> u32 {
        s.view_on(k).unwrap().id
    }

    #[test]
    fn one_app_fills_the_view_two_share_it() {
        let mut s = stage(&[("A", 1000, 600)]);
        let a = vid(&s, "A");
        s.add(1, "", "A");
        s.show(1, a, false);
        let r = s.rect(1).unwrap();
        assert_eq!((r.x, r.y, r.w, r.h), (-490.0, -290.0, 980.0, 580.0));
        s.add(2, "", "A");
        s.show(2, a, true);
        let (l, rr) = (s.rect(1).unwrap(), s.rect(2).unwrap());
        assert_eq!((l.x, l.w), (-490.0, 485.0));
        assert_eq!((rr.x, rr.w), (5.0, 485.0));
        assert!(s.view(a).unwrap().dual());
        assert!(s.grow(1, 99.0));
        assert!((s.view(a).unwrap().ratio - 0.6).abs() < 1e-9);
        assert!(s.swap(a));
        assert_eq!(s.view(a).unwrap().tiles, vec![2, 1]);
    }

    #[test]
    fn showing_replaces_the_focused_half_and_hides_the_app_before() {
        let mut s = stage(&[("A", 1000, 600)]);
        let a = vid(&s, "A");
        for w in 1..=3 {
            s.add(w, "", "A");
        }
        s.show(1, a, false);
        s.show(2, a, true);
        s.touch(1);
        s.show(3, a, false);
        assert_eq!(s.view(a).unwrap().tiles, vec![3, 2]);
        assert!(!s.shown(1));
    }

    #[test]
    fn the_start_page_hides_the_view_and_brings_it_back() {
        let mut s = stage(&[("A", 1000, 600)]);
        let a = vid(&s, "A");
        for w in 1..=3 {
            s.add(w, "", "A");
        }
        s.show(1, a, false);
        s.show(2, a, true);
        assert!(s.set_start(a, Some(true)));
        assert!(!s.set_start(a, Some(true)));
        assert!(s.view(a).unwrap().tiles.is_empty());
        assert!(!s.shown(1) && !s.shown(2));
        // An app closing elsewhere does not refill a view with the start page.
        s.remove(3);
        assert!(s.view(a).unwrap().tiles.is_empty());
        assert!(s.set_start(a, None));
        assert_eq!(s.view(a).unwrap().tiles, vec![1, 2]);
        assert!(s.view(a).unwrap().start.is_none());
    }

    #[test]
    fn showing_an_app_ends_the_start_page() {
        let mut s = stage(&[("A", 1000, 600)]);
        let a = vid(&s, "A");
        for w in 1..=2 {
            s.add(w, "", "A");
        }
        s.show(1, a, false);
        s.set_start(a, Some(true));
        s.show(2, a, false);
        assert!(s.view(a).unwrap().start.is_none());
        assert_eq!(s.view(a).unwrap().tiles, vec![2]);
        assert!(!s.shown(1));
        // Nothing to bring back: off with no saved apps changes nothing.
        assert!(!s.set_start(a, Some(false)));
    }

    #[test]
    fn an_app_over_the_start_page_gives_it_back_when_it_goes() {
        let mut s = stage(&[("A", 1000, 600)]);
        let a = vid(&s, "A");
        for w in 1..=3 {
            s.add(w, "", "A");
        }
        s.show(1, a, false);
        s.set_start(a, Some(true));
        // Take 10 #82: the app opened over the start page closes: the start page, not app 1.
        s.show(2, a, false);
        s.remove(2);
        assert!(s.view(a).unwrap().tiles.is_empty());
        assert_eq!(s.view(a).unwrap().start, Some(vec![1]));
        // Hidden instead of closed: the same.
        s.show(3, a, false);
        s.hide(3);
        assert!(s.view(a).unwrap().start.is_some());
        // Another app shown in its place ends that: closing it then shows the next hidden app.
        s.show(3, a, false);
        s.show(1, a, false);
        s.remove(1);
        assert!(s.view(a).unwrap().start.is_none());
        assert_eq!(s.view(a).unwrap().tiles, vec![3]);
    }

    #[test]
    fn closing_brings_the_most_recent_hidden_app() {
        let mut s = stage(&[("A", 1000, 600)]);
        let a = vid(&s, "A");
        for w in 1..=3 {
            s.add(w, "", "A");
            s.show(w, a, false);
            s.touch(w);
        }
        s.touch(1);
        s.show(3, a, false);
        s.touch(3);
        // 3 shown; hidden: 1 (used after 2), 2.
        assert_eq!(s.remove(3), Some(a));
        assert_eq!(s.view(a).unwrap().tiles, vec![1]);
        s.hide(1);
        assert_eq!(s.view(a).unwrap().tiles, vec![2]);
        s.remove(2);
        assert_eq!(s.view(a).unwrap().tiles, vec![1]);
        s.remove(1);
        assert!(s.view(a).unwrap().tiles.is_empty());
    }

    #[test]
    fn a_dual_view_losing_a_half_shows_the_other_alone() {
        let mut s = stage(&[("A", 1000, 600)]);
        let a = vid(&s, "A");
        for w in 1..=3 {
            s.add(w, "", "A");
        }
        s.show(1, a, false);
        s.show(2, a, true);
        s.remove(2);
        assert_eq!(s.view(a).unwrap().tiles, vec![1]);
        assert!(!s.shown(3));
        assert!(s.set_dual(a, 2));
        assert_eq!(s.view(a).unwrap().tiles, vec![1, 3]);
        s.touch(3);
        assert!(s.set_dual(a, 0));
        assert_eq!(s.view(a).unwrap().tiles, vec![3]);
    }

    #[test]
    fn keep_alone_hides_the_other_half() {
        let mut s = stage(&[("A", 1000, 600)]);
        let a = vid(&s, "A");
        for w in 1..=2 {
            s.add(w, "", "A");
        }
        s.show(1, a, false);
        s.show(2, a, true);
        s.touch(2);
        assert!(!s.keep_alone(a, 3));
        assert!(s.keep_alone(a, 1));
        assert_eq!(s.view(a).unwrap().tiles, vec![1]);
        assert_eq!(s.view(a).unwrap().last, Some(1));
        assert!(!s.shown(2) && s.app(2).is_some());
        assert!(!s.keep_alone(a, 1));
    }

    #[test]
    fn an_app_is_shown_on_one_monitor_only() {
        let mut s = stage(&[("A", 1000, 600), ("B", 800, 600)]);
        let (a, b) = (vid(&s, "A"), vid(&s, "B"));
        s.add(1, "", "A");
        s.add(2, "", "A");
        s.show(1, a, false);
        s.touch(1);
        s.show(2, b, false);
        s.touch(2);
        s.show(1, b, false);
        assert_eq!(s.view(b).unwrap().tiles, vec![1]);
        // Nothing rotates: 2, just replaced on B, does not go to A; A had no other app.
        assert!(s.view(a).unwrap().tiles.is_empty());
        assert!(!s.shown(2));
        assert_eq!(s.app(1).unwrap().home, "B");
    }

    #[test]
    fn fetching_an_app_leaves_its_monitor_with_its_own_last_app() {
        let mut s = stage(&[("A", 1000, 600), ("B", 800, 600)]);
        let (a, b) = (vid(&s, "A"), vid(&s, "B"));
        for w in 1..=4 {
            s.add(w, "", "A");
        }
        // A showed 3, then 1; B shows 2, 4 was there before.
        s.show(3, a, false);
        s.touch(3);
        s.show(1, a, false);
        s.touch(1);
        s.show(4, b, false);
        s.touch(4);
        s.show(2, b, false);
        s.touch(2);
        // 1 comes to B: A shows 3 (its own last app), not 2 (just hidden on B) nor 4.
        s.show(1, b, false);
        assert_eq!(s.view(b).unwrap().tiles, vec![1]);
        assert_eq!(s.view(a).unwrap().tiles, vec![3]);
        assert!(!s.shown(2) && !s.shown(4));
    }

    #[test]
    fn a_monitor_coming_back_shows_its_app_again() {
        let mut s = stage(&[("A", 1000, 600), ("B", 800, 600)]);
        let b = vid(&s, "B");
        s.add(1, "", "B");
        s.show(1, b, false);
        s.layout(vec![Strip { key: "A".into(), view: (1000, 600), y: 0.0 }]);
        assert!(!s.shown(1));
        s.layout(vec![Strip { key: "A".into(), view: (1000, 600), y: 0.0 }, Strip { key: "B".into(), view: (800, 600), y: 0.0 }]);
        assert_eq!(s.view_on("B").unwrap().tiles, vec![1]);
        assert!(s.view_on("B").unwrap().origin.1 > 0.0, "strips lie one below the other");
    }

    #[test]
    fn places_follow_identities() {
        let mut s = stage(&[("A", 1000, 600)]);
        s.add(1, "kitty:luneo", "A");
        s.add(2, "web:mail", "A");
        s.add(3, "", "A");
        assert_eq!(s.places, vec!["kitty:luneo", "web:mail"]);
        s.move_place(2, 1);
        assert_eq!(s.places, vec!["web:mail", "kitty:luneo"]);
        s.remove(1);
        // kitty comes back: its place is after mail again, before the unknown app.
        s.add(4, "", "A");
        s.set_key(4, "kitty:luneo");
        assert_eq!(s.apps.iter().map(|a| a.win).collect::<Vec<_>>(), vec![2, 4, 3]);
        assert_eq!(s.at_place(2), Some(4));
        // A new identity after an unknown app: at the end of the remembered ones.
        s.add(5, "", "A");
        s.set_key(5, "x");
        assert_eq!(s.places.last().map(String::as_str), Some("x"));
    }

    #[test]
    fn a_changed_identity_keeps_the_place() {
        let mut s = stage(&[("A", 1000, 600)]);
        s.add(1, "dir:/p1", "A");
        s.add(2, "dir:/p2", "A");
        s.add(3, "dir:/p3", "A");
        // A `cd` in the first terminal: it stays first.
        s.set_key(1, "dir:/other");
        assert_eq!(s.apps.iter().map(|a| a.win).collect::<Vec<_>>(), vec![1, 2, 3]);
        // Into a folder another place remembers: it still stays where it is.
        s.set_key(3, "dir:/p1");
        assert_eq!(s.apps.iter().map(|a| a.win).collect::<Vec<_>>(), vec![1, 2, 3]);
    }

    #[test]
    fn a_new_identity_takes_the_end_of_the_list() {
        let mut s = stage(&[("A", 1000, 600)]);
        // Remembered: a, then gone ones, then b (Take 10: a new page landed between a and b).
        s.places = vec!["a".into(), "gone1".into(), "b".into(), "gone2".into()];
        s.add(1, "a", "A");
        s.add(2, "b", "A");
        s.add(3, "", "A");
        s.set_key(3, "new");
        assert_eq!(s.apps.iter().map(|a| a.win).collect::<Vec<_>>(), vec![1, 2, 3]);
        assert_eq!(s.places, vec!["a", "gone1", "b", "new", "gone2"]);
    }

    #[test]
    fn floating_apps_lie_above_their_view() {
        let mut s = stage(&[("A", 1000, 600)]);
        let a = vid(&s, "A");
        s.add(1, "", "A");
        s.add(2, "", "A");
        s.show(1, a, false);
        s.touch(1);
        s.show(2, a, false);
        s.float(2, (10.0, 20.0));
        // Its tile went to the most recent hidden app.
        assert_eq!(s.view(a).unwrap().tiles, vec![1]);
        assert_eq!(s.float_at(2), Some((10.0, 20.0)));
        assert!(s.shown(2) && s.floating(2));
        s.unfloat(2);
        assert_eq!(s.view(a).unwrap().tiles, vec![2]);
    }

    #[test]
    fn a_new_floating_app_leaves_the_tiles_alone() {
        let mut s = stage(&[("A", 1000, 600)]);
        let a = vid(&s, "A");
        for w in 1..=4 {
            s.add(w, "", "A");
        }
        s.show(1, a, false);
        s.show(2, a, true);
        s.show_floating(3, a, (10.0, 20.0));
        assert_eq!(s.view(a).unwrap().tiles, vec![1, 2]);
        assert_eq!((s.float_at(3), s.view(a).unwrap().last), (Some((10.0, 20.0)), Some(3)));
        assert!(s.shown(1) && s.shown(2) && s.floating(3));
        // It becomes a dialog of an app shown: still both.
        s.show(1, a, false);
        s.remove(3);
        assert_eq!(s.view(a).unwrap().tiles, vec![1, 2]);
        // Alone in the view as before: the hidden app comes back below it.
        let mut s = stage(&[("A", 1000, 600)]);
        let a = vid(&s, "A");
        s.add(1, "", "A");
        s.add(2, "", "A");
        s.show_floating(2, a, (0.0, 0.0));
        assert_eq!(s.view(a).unwrap().tiles, vec![1]);
    }

    #[test]
    fn tabs_share_one_place_and_one_spot() {
        let mut s = stage(&[("A", 1000, 800)]);
        let a = vid(&s, "A");
        s.add(1, "web:x", "A");
        s.show(1, a, false);
        s.add(2, "", "A");
        s.add(3, "", "A");
        // A link tab opened: Chrome's new window showed in place of its app first.
        s.show(2, a, false);
        assert!(s.set_tab(2, 1, true));
        assert_eq!(s.apps.iter().map(|a| a.win).collect::<Vec<_>>(), vec![2, 3]);
        assert_eq!(s.view(a).unwrap().tiles, vec![2]);
        assert_eq!(s.tab_owner(1), Some(2));
        // A tab opened in the background: the shown one stays.
        s.show(3, a, false);
        assert!(s.set_tab(3, 2, false));
        assert_eq!(s.view(a).unwrap().tiles, vec![2]);
        assert_eq!(s.apps.len(), 1);
        assert!(s.show_tab(3));
        assert_eq!(s.view(a).unwrap().tiles, vec![3]);
        assert_eq!(s.apps[0].key, "web:x");
        // Closing the shown tab shows another; a hidden one just goes.
        assert_eq!(s.remove(3), Some(a));
        assert_eq!(s.view(a).unwrap().tiles.len(), 1);
        let shown = s.view(a).unwrap().tiles[0];
        let other = if shown == 1 { 2 } else { 1 };
        assert_eq!(s.remove(other), None);
        assert_eq!(s.apps.iter().map(|a| a.win).collect::<Vec<_>>(), vec![shown]);
        assert!(s.apps[0].tabs.is_empty());
        // A tab leaves as an app of its own.
        s.add(4, "", "A");
        s.set_tab(4, shown, false);
        assert!(s.untab(4, "A"));
        assert_eq!(s.apps.len(), 2);
        assert!(!s.shown(4));
    }

    #[test]
    fn single_app_on_a_wide_screen() {
        let mut s = stage(&[("A", 3440, 1440)]);
        s.single = Single { ratio: 1.6, min_aspect: 2.0, margin: 0.0 };
        s.layout(vec![Strip { key: "A".into(), view: (3440, 1440), y: 0.0 }]);
        let a = vid(&s, "A");
        s.add(1, "", "A");
        s.show(1, a, false);
        let r = s.rect(1).unwrap();
        assert!(r.w < 3000.0 && (r.w / r.h - 1.6).abs() < 0.01);
        s.add(2, "", "A");
        s.show(2, a, true);
        assert!(s.rect(1).unwrap().w > 1600.0, "two apps share the whole width");
    }
}
