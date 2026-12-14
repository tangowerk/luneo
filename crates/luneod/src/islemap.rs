//! Island map and flights (B-129, docs/b127-islands-spike.md). With `[desktop] islands` the
//! islands of a monitor lie side by side on a map drawn in luneo's own overlay (namespace
//! `luneo-isles`) with pictures of their windows over the wallpaper.
//!
//! - Super+^ (`island.map`) opens the map: the view starts exactly on the real screen, then zooms
//!   out. Wheel/touchpad zooms around the pointer, a drag pans, ←/→ (↑/↓) pick an island, Enter, a
//!   click or zooming all the way in lands there, a digit lands on that island, Esc goes back.
//! - Super+↑/↓ and Super+1…9 (`island.go`) fly: out so that both islands fit, across, in.
//!
//! The real workspace switch happens under the opaque overlay (dispatched on a thread, the
//! synchronous socket stalled frames in the spike). The last frame shows the target at 1:1 with
//! fresh full-size pictures, then the overlay fades into the real windows.

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use calloop::timer::{TimeoutAction, Timer};
use luneo_render::{Canvas, Rgba};
use serde_json::{Value as Json, json};
use smithay_client_toolkit::seat::keyboard::Keysym;
use smithay_client_toolkit::shell::wlr_layer::{Anchor, KeyboardInteractivity, Layer};

use crate::app::{App, Input, KeyIn, Role, Spec};
use crate::capture::wl::{self, Source};

/// Flight between two islands, map opening, landing from the map, short pans (s).
const FLY: f32 = 0.55;
const OPEN: f32 = 0.36;
const LAND: f32 = 0.42;
const PAN: f32 = 0.22;
/// Overlay fade at the ends (s).
const FADE: f32 = 0.08;
/// Gap between two islands, as a share of the monitor width.
const GAP: f32 = 0.16;
/// A window picture that doesn't come in this time is drawn as a placeholder (windows that
/// never drew answer no grab).
const GRAB_TIMEOUT: Duration = Duration::from_millis(250);
/// Longest side of pictures of windows not on the screen now (the map draws them small).
const SMALL: u32 = 720;
/// Zoom range of the map.
const S_MIN: f32 = 0.05;
const S_MAP_MAX: f32 = 0.5;

#[derive(Default)]
pub struct State {
    m: Option<Map>,
    /// The sky's camera (B-131): moved by every flight as far as the windows moved, so the stars
    /// behind the islands go on where the flight left them.
    sky: (f32, f32),
    last: Json,
    /// The last flights' measurements (perf check, newest last).
    history: VecDeque<Json>,
    /// Small picture per window address, taken when it gave up the focus (still on screen): the
    /// strip then parks it outside the monitor, where Hyprland draws it no more and answers no
    /// grab.
    cache: HashMap<String, (u64, (u32, u32))>,
    caching: Vec<(String, String)>,
    /// Places of isles moved on the map, by project (or `#<workspace>`), in monitor sizes (B-130).
    places: HashMap<String, [f32; 2]>,
    places_loaded: bool,
}

impl State {
    pub fn keys(&self) -> Vec<u64> {
        let mut k: Vec<u64> = self.m.as_ref().map(|m| m.pics.iter().filter_map(|p| p.key.map(|k| k.0)).collect()).unwrap_or_default();
        k.extend(self.cache.values().map(|v| v.0));
        k
    }
}

/// Longest side of a cached picture.
const CACHE_PX: u32 = 480;

#[derive(Clone, Copy, Debug, PartialEq)]
struct View {
    cx: f32,
    cy: f32,
    s: f32,
}

struct Anim {
    from: View,
    to: View,
    /// Starts with the first frame that has the pictures.
    t0: Option<Instant>,
    dur: f32,
    /// Log scale at the middle when the flight goes out to show both ends.
    dip: Option<f32>,
    /// Ease out only (map opening, pans) instead of in-out.
    out: bool,
}

/// What a press on the map holds.
#[derive(Clone, Copy, Debug)]
enum Grab {
    /// The sea: drags pan.
    Sea,
    /// An isle and where its box was: drags move it (B-130).
    Isle(usize, f32, f32),
    /// A window picture and the press point inside it (world): drags carry it to another isle.
    Win(usize, f32, f32),
}

/// What the map does when its animation ends.
#[derive(Clone, Copy, PartialEq, Debug)]
enum After {
    Stay,
    Close,
}

struct Isle {
    id: i64,
    key: String,
    name: String,
    /// World position of its monitor box; its windows reach from ox+lo to ox+hi and from oy+top
    /// to oy+bot (windows above and below the monitor too: the card holds all of them).
    ox: f32,
    oy: f32,
    lo: f32,
    hi: f32,
    top: f32,
    bot: f32,
}

impl Isle {
    /// Where its place is saved: its project, else its workspace.
    fn place_key(&self) -> String {
        if self.name.is_empty() { format!("#{}", self.id) } else { self.name.clone() }
    }
}

struct Pic {
    addr: String,
    stable: String,
    isle: usize,
    /// World box (logical px).
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    key: Option<(u64, (u32, u32))>,
    /// The picture before the newest grab: drawn until the new one is on the GPU (a grab arriving
    /// mid-flight showed the placeholder for one frame).
    prev: Option<(u64, (u32, u32))>,
    full: bool,
    /// Grabbed in this session.
    live: bool,
    /// The project of a terminal (names a new island it is dropped on).
    project: Option<String>,
    floating: bool,
    /// A coding agent works in this terminal: its state and session name.
    agent: Option<(crate::agents::Phase, String)>,
    icon: u64,
    title: String,
}

impl Pic {
    /// Has a picture from this map session (not just the cache).
    fn stale_ok(&self) -> bool {
        self.live
    }
}

struct Map {
    out: String,
    /// The monitor's layout position.
    mpos: (f32, f32),
    /// Sky camera minus the view centre: the sky at view v is sky_base + v.
    sky_base: (f32, f32),
    /// The canvas of the isle a flight lands on (another isle), painted under the overlay at
    /// the switch: the canvas pauses during flights and would show the old isle for a frame.
    land_scene: Option<crate::islecanvas::Scene>,
    mw: f32,
    mh: f32,
    isles: Vec<Isle>,
    pics: Vec<Pic>,
    /// Pictures to grab (index, full size); `need` of them before the overlay shows.
    queue: VecDeque<(usize, bool)>,
    need: usize,
    tok: u64,
    grabbing: bool,
    view: View,
    anim: Option<Anim>,
    after: After,
    /// The map (keyboard + pointer) rather than a flight.
    interactive: bool,
    /// A flight between windows of the home isle (B-131): the picture flown to, and where the
    /// view centre lies relative to the focused window's centre (the target ends up there).
    local: Option<usize>,
    local_off: (f32, f32),
    /// The island canvas of the home isle in world coordinates (local flights, B-131).
    scene: Option<crate::islecanvas::Scene>,
    /// Isle the user came from (Esc goes back) and the one landed on.
    home: usize,
    sel: usize,
    target: Option<(usize, Option<String>)>,
    /// Workspace switch still to send once the overlay is opaque.
    switch: Option<String>,
    /// Query window positions of the target isle again (a focused window re-centres its strip).
    requery: bool,
    grab: Option<Grab>,
    /// Wheel zoom under way: target scale and the screen point that stays put.
    zoom: Option<(f32, f32, f32)>,
    hover: Option<usize>,
    press: Option<(f32, f32, View, bool)>,
    pointer: (f32, f32),
    shown: bool,
    /// A frame callback is outstanding.
    cb: bool,
    /// The overlay's opaque region is set.
    opaque: bool,
    /// First frame on screen (fade-in).
    born: Option<Instant>,
    frames: u32,
    waiting: bool,
    dirty: bool,
    t_start: Instant,
    grab_ms: u128,
    gaps: Vec<u32>,
    /// CPU time of each paint (µs), build and canvas-scene time, first frame (perf check).
    paint_us: Vec<u32>,
    /// Flight progress (%) at each gap.
    gap_at: Vec<u8>,
    build_ms: u128,
    scene_ms: u128,
    first_ms: u128,
    last_frame: Option<Instant>,
}

/// Where `island.go` goes.
pub enum Go {
    Step(i32),
    Slot(String),
    /// A window (an agent's terminal): fly to its island, then focus it.
    Window(String),
    /// The nearest window of this island in a direction (l r u d), B-131.
    Dir(char),
}

fn ease(t: f32) -> f32 {
    if t < 0.5 { 4.0 * t * t * t } else { 1.0 - (-2.0 * t + 2.0).powi(3) / 2.0 }
}

fn ease_out(t: f32) -> f32 {
    1.0 - (1.0 - t).powi(3)
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

impl Anim {
    fn new(from: View, to: View, dur: f32, (w, h): (f32, f32), out: bool) -> Anim {
        // Out far enough that both ends fit when the target isn't in sight (the larger of the two
        // distances, measured in monitor widths).
        let (l0, l1) = (from.s.ln(), to.s.ln());
        let d = (to.cx - from.cx).abs().max((to.cy - from.cy).abs() * w / h.max(1.0));
        let fit = (w * 0.92 / (d + w / from.s.max(to.s))).min(1.0);
        let unseen = (to.cx - from.cx).abs() > w / (2.0 * from.s) || (to.cy - from.cy).abs() > h / (2.0 * from.s);
        let dip = (unseen && fit.ln() < (l0 + l1) / 2.0 - 0.05).then_some(fit.ln());
        Anim { from, to, t0: None, dur, dip, out }
    }

    /// No zoom at all: a hop between islands only travels sideways through space (KC 2026-12-13:
    /// "nur noch XY-Bewegung").
    fn flat(mut self) -> Anim {
        self.dip = None;
        self
    }

    /// A flight between two windows of one island (B-131): sideways only, no zoom (KC 2026-12-13).
    fn local(from: View, to: View, speed: f32) -> Anim {
        let dist = ((to.cx - from.cx).powi(2) + (to.cy - from.cy).powi(2)).sqrt();
        let dur = (0.3 + dist * 0.00012).min(0.62) * speed;
        Anim { from, to, t0: None, dur, dip: None, out: false }
    }

    fn at(&self, t: f32) -> View {
        let e = if self.out { ease_out(t) } else { ease(t) };
        let (l0, l1) = (self.from.s.ln(), self.to.s.ln());
        let (ls, cc) = match self.dip {
            Some(lf) => {
                let c = 2.0 * lf - 0.5 * (l0 + l1);
                ((1.0 - e) * (1.0 - e) * l0 + 2.0 * e * (1.0 - e) * c + e * e * l1, ease(((e - 0.2) / 0.6).clamp(0.0, 1.0)))
            }
            None => (lerp(l0, l1, e), e),
        };
        View { cx: lerp(self.from.cx, self.to.cx, cc), cy: lerp(self.from.cy, self.to.cy, cc), s: ls.exp() }
    }

    fn t(&self, now: Instant) -> f32 {
        self.t0.map_or(0.0, |t0| (now.duration_since(t0).as_secs_f32() / self.dur).min(1.0))
    }
}

impl Map {
    fn home_view(&self, i: usize) -> View {
        View { cx: self.isles[i].ox + self.mw / 2.0, cy: self.isles[i].oy + self.mh / 2.0, s: 1.0 }
    }

    /// The world box all isles lie in.
    fn bounds(&self) -> (f32, f32, f32, f32) {
        let mut b = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
        for i in &self.isles {
            b = (b.0.min(i.ox + i.lo), b.1.min(i.oy + i.top), b.2.max(i.ox + i.hi), b.3.max(i.oy + i.bot));
        }
        if self.isles.is_empty() { (0.0, 0.0, self.mw, self.mh) } else { b }
    }

    /// The whole map in view (or as much as fits around the selected isle).
    fn overview(&self) -> View {
        let (x0, y0, x1, y1) = self.bounds();
        let pad = self.mw * 0.05;
        let s = (self.mw * 0.9 / (x1 - x0 + 2.0 * pad)).min(self.mh * 0.62 / (y1 - y0 + 2.0 * pad).max(self.mh)).min(S_MAP_MAX);
        if s >= 0.12 {
            // A little lower than the middle: the labels stand above the isles.
            return View { cx: (x0 + x1) / 2.0, cy: (y0 + y1) / 2.0 - 20.0 / s, s };
        }
        let i = &self.isles[self.sel];
        View { cx: i.ox + (i.lo + i.hi) / 2.0, cy: i.oy + (i.top + i.bot) / 2.0, s: 0.12 }
    }

    fn to_world(&self, sx: f32, sy: f32) -> (f32, f32) {
        ((sx - self.mw / 2.0) / self.view.s + self.view.cx, (sy - self.mh / 2.0) / self.view.s + self.view.cy)
    }

    fn pic_at(&self, sx: f32, sy: f32) -> Option<usize> {
        let (x, y) = self.to_world(sx, sy);
        self.pics.iter().rposition(|p| x >= p.x && x < p.x + p.w && y >= p.y && y < p.y + p.h)
    }

    fn isle_at(&self, sx: f32, sy: f32) -> Option<usize> {
        let (x, y) = self.to_world(sx, sy);
        let pad = self.mw * GAP / 2.0;
        let lab = 60.0 / self.view.s;
        self.isles.iter().position(|i| x >= i.ox + i.lo - pad && x < i.ox + i.hi + pad && y >= i.oy + i.top - pad - lab && y < i.oy + i.bot + pad)
    }

    fn clamp(&mut self) {
        let (x0, y0, x1, y1) = self.bounds();
        self.view.s = self.view.s.clamp(S_MIN, 1.0);
        self.view.cx = self.view.cx.clamp(x0, x1);
        self.view.cy = self.view.cy.clamp(y0 - self.mh * 0.5, y1 + self.mh * 0.5);
    }
}

/// The sky camera (B-131): where flights left it.
pub fn sky(app: &App) -> (f32, f32) {
    app.ui.isles.sky
}

pub fn running(app: &App) -> bool {
    app.ui.isles.m.is_some()
}

fn role(app: &App) -> Option<Role> {
    app.ui.isles.m.as_ref().map(|m| Role::Isles(m.out.clone()))
}

/// Isles with a saved place go there (in monitor widths / heights); the others line up in a row to
/// the right of everything placed.
fn place(isles: &mut [Isle], places: &HashMap<String, [f32; 2]>, mw: f32, mh: f32) {
    let mut right: Option<f32> = None;
    // Two isles of one project: only the first takes the saved place.
    let mut used: Vec<String> = Vec::new();
    let mut placed = vec![false; isles.len()];
    for (n, i) in isles.iter_mut().enumerate() {
        let k = i.place_key();
        if used.contains(&k) {
            continue;
        }
        if let Some(p) = places.get(&k) {
            used.push(k);
            placed[n] = true;
            i.ox = p[0] * mw;
            i.oy = p[1] * mh;
            right = Some(right.map_or(i.ox + i.hi, |r: f32| r.max(i.ox + i.hi)));
        }
    }
    let mut x = right.map_or(0.0, |r| r + mw * GAP);
    for (n, i) in isles.iter_mut().enumerate() {
        if !placed[n] {
            i.ox = x - i.lo;
            i.oy = 0.0;
            x = i.ox + i.hi + mw * GAP;
        }
    }
    separate(isles, mw, mh);
}

/// No two island cards overlap (a card grows with windows above or below its monitor box, and
/// saved places were made for smaller ones): a later isle moves down below the one it hits,
/// with room for its label.
fn separate(isles: &mut [Isle], mw: f32, mh: f32) {
    let gap = mw * GAP;
    let label = mh * 0.12;
    for _ in 0..isles.len() * isles.len() {
        let mut moved = false;
        for i in 1..isles.len() {
            for j in 0..i {
                let (a, b) = (&isles[j], &isles[i]);
                let x_hit = b.ox + b.lo < a.ox + a.hi + gap && a.ox + a.lo < b.ox + b.hi + gap;
                let y_hit = b.oy + b.top - label < a.oy + a.bot + gap && a.oy + a.top - label < b.oy + b.bot + gap;
                if x_hit && y_hit {
                    let below = a.oy + a.bot + gap + label - b.top;
                    isles[i].oy = below;
                    moved = true;
                }
            }
        }
        if !moved {
            break;
        }
    }
}

fn places_path() -> std::path::PathBuf {
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".local/state")))
        .unwrap_or_else(|| std::path::PathBuf::from("/tmp"));
    base.join("luneo/island-places.json")
}

fn load_places(app: &mut App) {
    if app.ui.isles.places_loaded {
        return;
    }
    app.ui.isles.places_loaded = true;
    if let Ok(t) = std::fs::read_to_string(places_path()) {
        app.ui.isles.places = serde_json::from_str(&t).unwrap_or_default();
    }
}

fn save_places(app: &App) {
    let p = places_path();
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    if let Ok(t) = serde_json::to_string_pretty(&app.ui.isles.places) {
        let _ = std::fs::write(&p, t);
    }
}

/// Every isle of the map keeps its place now (one was moved by hand).
fn freeze_places(app: &mut App) {
    let Some(m) = app.ui.isles.m.as_ref() else { return };
    // Empty isles go away with their workspace: no place for them.
    let ps: Vec<(String, [f32; 2])> = m
        .isles
        .iter()
        .enumerate()
        .filter(|(n, _)| m.pics.iter().any(|p| p.isle == *n))
        .map(|(_, i)| (i.place_key(), [i.ox / m.mw, i.oy / m.mh]))
        .collect();
    app.ui.isles.places.extend(ps);
    save_places(app);
}

/// Builds the map of the focused monitor (no surface yet).
fn build(app: &App, interactive: bool) -> Result<Map, String> {
    let h = app.core.hypr.as_ref().filter(|h| h.connected).ok_or("no Hyprland connection")?;
    let mon = h.model.monitors.iter().find(|m| m.focused).ok_or("no focused monitor")?.clone();
    let clients = h.clients()?;
    let s = if mon.scale > 0.0 { mon.scale as f32 } else { 1.0 };
    let (mw, mh) = (mon.width as f32 / s, mon.height as f32 / s);
    let mut ids: Vec<i64> = h
        .model
        .workspaces
        .iter()
        .filter(|w| w.monitor == mon.name && w.id > 0 && (w.windows > 0 || w.id == mon.active_workspace.id))
        .map(|w| w.id)
        .collect();
    if mon.active_workspace.id > 0 && !ids.contains(&mon.active_workspace.id) {
        ids.push(mon.active_workspace.id);
    }
    ids.sort();
    let kids = crate::launch::children();
    let rel = |c: &crate::wintypes::Client| ((c.at.0 - mon.x) as f32, (c.at.1 - mon.y) as f32);
    // First the isles with their extent and name, then their places, then the pictures.
    let mut isles = Vec::new();
    let mut members: Vec<Vec<&crate::wintypes::Client>> = Vec::new();
    for id in &ids {
        let wins: Vec<&crate::wintypes::Client> =
            clients.iter().filter(|c| c.mapped && !c.hidden && c.place.id() == Some(*id) && !c.stable_id.is_empty()).collect();
        let lo = wins.iter().map(|c| rel(c).0).fold(0f32, f32::min);
        let hi = wins.iter().map(|c| rel(c).0 + c.size.0 as f32).fold(mw, f32::max);
        let top = wins.iter().filter(|c| !c.floating).map(|c| rel(c).1).fold(0f32, f32::min);
        let bot = wins.iter().filter(|c| !c.floating).map(|c| rel(c).1 + c.size.1 as f32).fold(mh, f32::max);
        let idents: Vec<String> =
            wins.iter().filter(|c| c.pid > 0 && crate::launch::is_terminal(&c.class)).filter_map(|c| crate::launch::identity(&kids, c.pid)).collect();
        let name = crate::islands::name(idents.iter().map(String::as_str)).unwrap_or_default();
        isles.push(Isle { id: *id, key: crate::wsmap::key(app, *id), name, ox: 0.0, oy: 0.0, lo, hi, top, bot });
        members.push(wins);
    }
    place(&mut isles, &app.ui.isles.places, mw, mh);
    let mut pics = Vec::new();
    for (n, wins) in members.into_iter().enumerate() {
        let (ox, oy) = (isles[n].ox, isles[n].oy);
        // Tiled first, floating on top (stacking order within each).
        let mut ordered = wins.clone();
        ordered.sort_by_key(|c| c.floating);
        for c in ordered {
            let (rx, ry) = rel(c);
            let icon_name = app.ui.pal.apps.for_class(&c.class).map(|a| a.icon.clone()).filter(|i| !i.is_empty());
            let project = (c.pid > 0 && crate::launch::is_terminal(&c.class))
                .then(|| crate::launch::identity(&kids, c.pid))
                .flatten()
                .and_then(|i| crate::islands::project(&i));
            pics.push(Pic {
                addr: c.address.clone(),
                stable: c.stable_id.clone(),
                isle: n,
                x: ox + rx,
                y: oy + ry,
                w: c.size.0 as f32,
                h: c.size.1 as f32,
                key: app.ui.isles.cache.get(&c.address).copied(),
                prev: None,
                full: false,
                live: false,
                project,
                floating: c.floating,
                agent: app.core.agents.list.iter().find(|s| s.window.as_deref() == Some(c.address.as_str())).map(|s| (s.phase, s.name.clone())),
                icon: app.images.icon(icon_name.as_deref().unwrap_or(&c.class.to_lowercase())),
                title: c.title.clone(),
            });
        }
    }
    let home = ids.iter().position(|i| *i == mon.active_workspace.id).unwrap_or(0);
    let mut m = Map {
        out: mon.name.clone(),
        mpos: (mon.x as f32, mon.y as f32),
        sky_base: (0.0, 0.0),
        land_scene: None,
        mw,
        mh,
        isles,
        pics,
        queue: VecDeque::new(),
        need: 0,
        tok: 0,
        grabbing: false,
        view: View { cx: 0.0, cy: 0.0, s: 1.0 },
        anim: None,
        after: After::Stay,
        interactive,
        local: None,
        local_off: (0.0, 0.0),
        scene: None,
        home,
        sel: home,
        target: None,
        switch: None,
        requery: false,
        zoom: None,
        grab: None,
        hover: None,
        press: None,
        pointer: (-1.0, -1.0),
        shown: false,
        cb: false,
        opaque: false,
        born: None,
        frames: 0,
        waiting: false,
        dirty: true,
        t_start: Instant::now(),
        grab_ms: 0,
        gaps: Vec::new(),
        paint_us: Vec::new(),
        gap_at: Vec::new(),
        build_ms: 0,
        scene_ms: 0,
        first_ms: 0,
        last_frame: None,
    };
    m.view = m.home_view(home);
    m.sky_base = (app.ui.isles.sky.0 - m.view.cx, app.ui.isles.sky.1 - m.view.cy);
    Ok(m)
}

/// Queues the pictures of isle `i`: those on the monitor box at full size (first, `need`ed when
/// `need`), the rest small.
fn queue_isle(m: &mut Map, i: usize, need: bool) {
    let (ox, mw) = (m.isles[i].ox, m.mw);
    let mut full = Vec::new();
    let mut small = Vec::new();
    let visible = i == m.home;
    for (k, p) in m.pics.iter().enumerate().filter(|(_, p)| p.isle == i) {
        let on = p.x + p.w > ox && p.x < ox + mw;
        if on && !p.full {
            full.push(k);
        } else if !on && !visible && !p.live {
            // Parked outside the shown monitor, Hyprland doesn't draw it: the cache has to do.
            small.push(k);
        }
    }
    for k in full.into_iter().rev() {
        m.queue.retain(|(q, _)| *q != k);
        m.queue.push_front((k, true));
        if need {
            m.need += 1;
        }
    }
    for k in small {
        if !m.queue.iter().any(|(q, _)| *q == k) {
            m.queue.push_back((k, false));
        }
    }
}

/// The other isles, nearest to `from` first, small.
fn queue_rest(m: &mut Map, from: usize) {
    let mut order: Vec<usize> = (0..m.isles.len()).filter(|i| *i != from).collect();
    order.sort_by_key(|i| (*i as i64 - from as i64).abs());
    for i in order {
        for k in 0..m.pics.len() {
            if m.pics[k].isle == i && !m.pics[k].full && !m.pics[k].stale_ok() && !m.queue.iter().any(|(q, _)| *q == k) {
                m.queue.push_back((k, false));
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Picture cache

/// The focus moved from `addr`: picture both windows once the strip has settled (a window
/// changing size refuses the grab), the old one while it still peeks in at the edge.
pub fn focus_left(app: &mut App, addr: String) {
    if !crate::islands::on(app) {
        return;
    }
    let new = app.core.hypr.as_ref().and_then(|h| h.model.active_window.as_ref().map(|w| w.address.clone()));
    for (a, ms) in [(Some(addr), 450), (new, 650)] {
        let Some(a) = a else { continue };
        let _ = app.handle().insert_source(Timer::from_duration(Duration::from_millis(ms)), move |_, _, app: &mut App| {
            cache_window(app, a.clone());
            TimeoutAction::Drop
        });
    }
}

fn cache_window(app: &mut App, addr: String) {
    if app.ui.isles.m.is_some() || app.ui.isles.caching.iter().any(|(a, _)| *a == addr) {
        return;
    }
    let Some(h) = app.core.hypr.as_ref().filter(|h| h.connected) else { return };
    let Ok(clients) = h.clients() else { return };
    let Some(c) = clients.iter().find(|c| c.address == addr && c.mapped && !c.hidden && !c.stable_id.is_empty()) else { return };
    // Only while Hyprland draws it: on its monitor's shown workspace and on the monitor.
    let shown = h.model.monitors.iter().any(|m| {
        let s = if m.scale > 0.0 { m.scale } else { 1.0 };
        let w = (m.width as f64 / s) as i64;
        c.place.id() == Some(m.active_workspace.id) && c.at.0 + c.size.0 > m.x && c.at.0 < m.x + w
    });
    if !shown {
        return;
    }
    app.ui.isles.caching.push((addr, c.stable_id.clone()));
    if app.ui.isles.caching.len() == 1 {
        cache_next(app);
    }
}

fn cache_next(app: &mut App) {
    let Some((addr, stable)) = app.ui.isles.caching.first().cloned() else { return };
    let done = std::rc::Rc::new(std::cell::Cell::new(false));
    let d2 = done.clone();
    let a2 = addr.clone();
    // A window that answers no grab must not hold up the others.
    let _ = app.handle().insert_source(Timer::from_duration(GRAB_TIMEOUT), move |_, _, app: &mut App| {
        if !d2.get() {
            d2.set(true);
            if std::env::var_os("LUNEO_ISLES_DEBUG").is_some() {
                eprintln!("isles: cache grab timed out");
            }
            app.ui.isles.caching.retain(|(a, _)| *a != a2);
            cache_next(app);
        }
        TimeoutAction::Drop
    });
    wl::grab(
        app,
        Source::Window(stable),
        false,
        Box::new(move |app: &mut App, r| {
            if done.get() {
                return;
            }
            done.set(true);
            if std::env::var_os("LUNEO_ISLES_DEBUG").is_some() {
                eprintln!("isles: cache grab {:?}", r.as_ref().map(|s| (s.w, s.h)));
            }
            if let Ok(shot) = r {
                put_cache(app, &addr, &shot);
            }
            app.ui.isles.caching.retain(|(a, _)| *a != addr);
            cache_next(app);
        }),
    );
}

fn put_cache(app: &mut App, addr: &str, shot: &wl::Shot) {
    if shot.w == 0 || shot.h == 0 {
        return;
    }
    let long = shot.w.max(shot.h);
    let f = (CACHE_PX as f32 / long as f32).min(1.0);
    let small = crate::capture::agent::resample(shot, ((shot.w as f32 * f) as u32).max(1), ((shot.h as f32 * f) as u32).max(1));
    let px = (small.w, small.h);
    let key = app.images.raw(crate::images::Raw { w: small.w, h: small.h, px: small.px });
    if app.ui.isles.cache.insert(addr.to_string(), (key, px)).is_some() && app.ui.isles.m.is_none() {
        app.gc_raw_images();
    }
}

pub fn window_closed(app: &mut App, addr: &str) {
    if app.ui.isles.cache.remove(addr).is_some() && app.ui.isles.m.is_none() {
        app.gc_raw_images();
    }
}

// ---------------------------------------------------------------------------------------------
// Entry points

/// Super+^: opens the map, or goes back when it is open.
pub fn toggle_map(app: &mut App) -> Result<String, String> {
    if let Some(m) = app.ui.isles.m.as_ref() {
        if m.interactive && m.after == After::Stay {
            let home = m.home;
            land(app, home, None);
            return Ok("back".into());
        }
        return Ok("busy".into());
    }
    if crate::card::is_open(app) {
        crate::card::close(app);
    }
    crate::agents::scan(app, false);
    load_places(app);
    let mut m = build(app, true)?;
    let home = m.home;
    queue_isle(&mut m, home, true);
    queue_rest(&mut m, home);
    let to = m.overview();
    m.anim = Some(Anim::new(m.view, to, OPEN, (m.mw, m.mh), true));
    let n = m.isles.len();
    app.ui.isles.m = Some(m);
    next_grab(app);
    Ok(format!("map of {n} islands"))
}

/// Super+↑/↓, Super+1…9 with islands on: fly to that island.
pub fn go(app: &mut App, to: Go) -> Result<String, String> {
    if let Go::Dir(d) = to {
        return local(app, Pick::Dir(d));
    }
    if let Go::Window(a) = &to
        && app.ui.isles.m.as_ref().is_none_or(|m| m.local.is_some())
        && same_isle(app, a)
    {
        return local(app, Pick::Addr(a.clone()));
    }
    // A flight under way changes its target; the open map picks.
    if let Some(m) = app.ui.isles.m.as_mut() {
        let cur = m.target.as_ref().map(|t| t.0).unwrap_or(m.sel);
        let (i, addr) = match &to {
            Go::Step(d) => (Some((cur as i64 + *d as i64).rem_euclid(m.isles.len() as i64) as usize), None),
            Go::Slot(k) => (m.isles.iter().position(|i| &i.key == k), None),
            Go::Window(a) => (m.pics.iter().find(|p| &p.addr == a).map(|p| p.isle), Some(a.clone())),
            Go::Dir(_) => return Ok("busy".into()),
        };
        let Some(i) = i else { return Ok("no such island".into()) };
        land(app, i, addr);
        return Ok("retargeted".into());
    }
    let flights = app.core.config.desktop.island_flights;
    if matches!(to, Go::Window(_)) {
        crate::agents::scan(app, false);
    }
    load_places(app);
    let mut m = build(app, false)?;
    let n = m.isles.len() as i64;
    let target = match &to {
        Go::Step(d) if n > 1 => Some((m.home as i64 + *d as i64).rem_euclid(n) as usize),
        Go::Step(_) => None,
        Go::Slot(k) => m.isles.iter().position(|i| &i.key == k),
        Go::Window(a) => m.pics.iter().find(|p| &p.addr == a).map(|p| p.isle),
        Go::Dir(_) => None,
    };
    let window = if let Go::Window(a) = &to { Some(a.clone()) } else { None };
    // A window on this island or on another monitor: just focus it (the strip glides there).
    if window.is_some() && target.is_none_or(|t| t == m.home) {
        let a = window.unwrap_or_default();
        let h = app.core.hypr.as_ref().ok_or("no Hyprland connection")?;
        h.dispatch(&format!("hl.dsp.focus({{ window = \"address:{a}\" }})"))?;
        return Ok(format!("focused {a}"));
    }
    let Some(t) = target else {
        // An empty slot: a new island there (no flight).
        if let Go::Slot(k) = to
            && let Some(h) = app.core.hypr.as_ref()
        {
            let slot: i64 = k.parse().map(|v: i64| if v == 0 { 10 } else { v }).unwrap_or(1);
            h.dispatch(&format!("hl.dsp.luneo_workspace({{ slot = {slot} }})"))?;
            return Ok(format!("island {k}"));
        }
        return Ok("no other island".into());
    };
    if t == m.home {
        return Ok("already there".into());
    }
    let id = m.isles[t].id;
    let switch = match &window {
        Some(a) => format!("hl.dsp.focus({{ window = \"address:{a}\" }})"),
        None => format!("hl.dsp.focus({{ workspace = \"{id}\" }})"),
    };
    if !flights {
        let h = app.core.hypr.as_ref().ok_or("no Hyprland connection")?;
        h.dispatch(&switch)?;
        return Ok(format!("island {id}"));
    }
    let home = m.home;
    queue_isle(&mut m, home, true);
    queue_isle(&mut m, t, true);
    // Isles flown over.
    let (a, b) = (home.min(t), home.max(t));
    for i in a + 1..b {
        queue_isle(&mut m, i, false);
    }
    let to_view = m.home_view(t);
    m.anim = Some(Anim::new(m.view, to_view, FLY, (m.mw, m.mh), false).flat());
    m.after = After::Close;
    m.sel = t;
    // Another isle is laid out anew when it is shown: read where its windows stand then.
    m.requery = window.is_some() || t != home;
    m.target = Some((t, window));
    m.switch = Some(switch);
    let out = m.out.clone();
    m.land_scene = land_scene(app, &out, id);
    app.ui.isles.m = Some(m);
    next_grab(app);
    Ok(format!("flying to island {id}"))
}

enum Pick {
    Dir(char),
    Addr(String),
}

/// The window `a` is on the focused monitor's active workspace.
fn same_isle(app: &App, a: &str) -> bool {
    let Some(h) = app.core.hypr.as_ref() else { return false };
    let Some(mon) = h.model.monitors.iter().find(|m| m.focused) else { return false };
    h.clients().unwrap_or_default().iter().any(|c| c.address == a && c.place.id() == Some(mon.active_workspace.id))
}

/// The tiled picture of the home isle nearest to picture `from` in direction `d`.
fn toward(m: &Map, from: usize, d: char) -> Option<usize> {
    let (dx, dy) = match d {
        'l' => (-1.0, 0.0),
        'r' => (1.0, 0.0),
        'u' => (0.0, -1.0),
        _ => (0.0, 1.0),
    };
    let f = &m.pics[from];
    let (fx, fy) = (f.x + f.w / 2.0, f.y + f.h / 2.0);
    let mut best: Option<(usize, f32)> = None;
    for (k, p) in m.pics.iter().enumerate() {
        if k == from || p.isle != f.isle || p.floating {
            continue;
        }
        let (vx, vy) = (p.x + p.w / 2.0 - fx, p.y + p.h / 2.0 - fy);
        let along = vx * dx + vy * dy;
        if along <= 1.0 {
            continue;
        }
        let s = along + (vx * dy - vy * dx).abs() * 2.0;
        if best.is_none_or(|b| s < b.1) {
            best = Some((k, s));
        }
    }
    best.map(|b| b.0)
}

/// Focuses a window of the island under the opaque overlay without Hyprland's animation: the
/// layout re-centres at once, so the overlay fades into windows that are already in place.
fn local_switch(addr: &str) -> String {
    format!(
        "function() local an = hl.get_config(\"animations.enabled\"); hl.config({{ animations = {{ enabled = false }} }}); \
         hl.dispatch(hl.dsp.focus({{ window = \"address:{addr}\" }})); if LUNEO_ISLE and LUNEO_ISLE.center then LUNEO_ISLE.center() end; \
         hl.config({{ animations = {{ enabled = an }} }}) end"
    )
}

/// Flies to another window of the focused island (B-131).
fn local(app: &mut App, pick: Pick) -> Result<String, String> {
    if !app.core.config.desktop.island_flights {
        let h = app.core.hypr.as_ref().ok_or("no Hyprland connection")?;
        let lua = match &pick {
            Pick::Dir(d) => format!("hl.dsp.luneo_isle({{ dir = \"{d}\" }})"),
            Pick::Addr(a) => format!("hl.dsp.focus({{ window = \"address:{a}\" }})"),
        };
        h.dispatch(&lua)?;
        return Ok("moved".into());
    }
    // A flight under way: on from its target.
    if let Some(m) = app.ui.isles.m.as_mut() {
        let Some(from) = m.local else { return Ok("busy".into()) };
        let k = match &pick {
            Pick::Dir(d) => toward(m, from, *d),
            Pick::Addr(a) => m.pics.iter().position(|p| &p.addr == a),
        };
        let Some(k) = k else { return Ok("no window there".into()) };
        let p = &m.pics[k];
        let to = View { cx: p.x + p.w / 2.0 + m.local_off.0, cy: p.y + p.h / 2.0 + m.local_off.1, s: 1.0 };
        let addr = p.addr.clone();
        m.anim = Some(Anim::local(m.view, to, 1.0));
        if m.shown {
            m.anim.as_mut().unwrap().t0 = Some(Instant::now());
        }
        m.local = Some(k);
        m.switch = Some(local_switch(&addr));
        m.dirty = true;
        kick(app);
        return Ok(format!("flying to {addr}"));
    }
    let t0 = Instant::now();
    crate::islands::send_size(app, false);
    let mut m = build(app, false)?;
    m.t_start = t0;
    m.build_ms = t0.elapsed().as_millis();
    let active = app.core.hypr.as_ref().and_then(|h| h.model.active_window.as_ref().map(|w| w.address.clone()));
    let from = m.pics.iter().position(|p| Some(&p.addr) == active.as_ref() && p.isle == m.home);
    let k = match (&pick, from) {
        (Pick::Dir(d), Some(f)) => toward(&m, f, *d),
        (Pick::Dir(_), None) => None,
        (Pick::Addr(a), _) => m.pics.iter().position(|p| &p.addr == a),
    };
    let Some(k) = k else { return Ok("no window there".into()) };
    if Some(k) == from {
        return Ok("already there".into());
    }
    let p = &m.pics[k];
    let addr = p.addr.clone();
    // No flight to a floating window or from outside the island: just focus.
    let Some(f) = from.filter(|_| !p.floating) else {
        let h = app.core.hypr.as_ref().ok_or("no Hyprland connection")?;
        h.dispatch(&format!("hl.dsp.focus({{ window = \"address:{addr}\" }})"))?;
        return Ok(format!("focused {addr}"));
    };
    // The target takes the place the focused window has now.
    let fp = &m.pics[f];
    m.local_off = (m.view.cx - (fp.x + fp.w / 2.0), m.view.cy - (fp.y + fp.h / 2.0));
    let to = View { cx: p.x + p.w / 2.0 + m.local_off.0, cy: p.y + p.h / 2.0 + m.local_off.1, s: 1.0 };
    m.anim = Some(Anim::local(m.view, to, 1.0));
    m.after = After::Close;
    m.local = Some(k);
    m.switch = Some(local_switch(&addr));
    // The canvas flies along.
    if let Some(h) = app.core.hypr.as_ref()
        && let Some(mon) = h.model.monitors.iter().find(|mo| mo.name == m.out).cloned()
        && let Ok(clients) = h.clients()
    {
        let (ox, oy) = (m.isles[m.home].ox, m.isles[m.home].oy);
        let ws = m.isles[m.home].id;
        m.scene = Some(crate::islecanvas::scene(app, &clients, ws, &|c| Some((ox + (c.at.0 - mon.x) as f32, oy + (c.at.1 - mon.y) as f32))));
    }
    m.scene_ms = t0.elapsed().as_millis() - m.build_ms;
    // Only the focused window fresh before the first frame; the others come from the cache
    // (pictured when they lost the focus), uncached ones on screen behind it.
    m.queue.push_back((f, true));
    m.need = 1;
    for (i, p) in m.pics.iter().enumerate() {
        let on = p.x + p.w > m.isles[p.isle].ox && p.x < m.isles[p.isle].ox + m.mw && p.y + p.h > 0.0 && p.y < m.mh;
        if i != f && p.isle == m.home && p.key.is_none() && on {
            m.queue.push_back((i, false));
        }
    }
    app.ui.isles.m = Some(m);
    next_grab(app);
    Ok(format!("flying to {addr}"))
}

/// Lands on isle `i` (a window of it when `addr`): flies there and hands over.
/// The canvas scene of workspace `ws` on output `out`, where its windows stand (B-131): painted
/// under the overlay when a flight switches there.
fn land_scene(app: &mut App, out: &str, ws: i64) -> Option<crate::islecanvas::Scene> {
    let (clients, mx, my) = app.core.hypr.as_ref().and_then(|h| {
        let mon = h.model.monitors.iter().find(|o| o.name == out)?;
        Some((h.clients().ok()?, mon.x as f32, mon.y as f32))
    })?;
    Some(crate::islecanvas::scene(app, &clients, ws, &|c| Some((c.at.0 as f32 - mx, c.at.1 as f32 - my))))
}

fn land(app: &mut App, i: usize, addr: Option<String>) {
    let Some(m) = app.ui.isles.m.as_mut() else { return };
    let to = m.home_view(i);
    let dur = if m.interactive { LAND } else { FLY };
    let a = Anim::new(m.view, to, dur, (m.mw, m.mh), false);
    m.anim = Some(if m.interactive { a } else { a.flat() });
    if m.shown {
        m.anim.as_mut().unwrap().t0 = Some(Instant::now());
    }
    m.after = After::Close;
    m.sel = i;
    m.target = Some((i, addr.clone()));
    m.press = None;
    m.zoom = None;
    let id = m.isles[i].id;
    let lua = match &addr {
        Some(a) => {
            m.requery = true;
            format!("hl.dsp.focus({{ window = \"address:{a}\" }})")
        }
        None => format!("hl.dsp.focus({{ workspace = \"{id}\" }})"),
    };
    // Back home without a window: nothing to switch.
    let same = i == m.home && addr.is_none();
    m.switch = (!same).then_some(lua);
    // Another isle is laid out anew when it is shown: read where its windows stand then.
    m.requery |= i != m.home;
    queue_isle(m, i, false);
    m.dirty = true;
    let other = (i != m.home).then(|| (m.out.clone(), id));
    if let Some((out, ws)) = other {
        let sc = land_scene(app, &out, ws);
        if let Some(m) = app.ui.isles.m.as_mut() {
            m.land_scene = sc;
        }
    }
    let Some(m) = app.ui.isles.m.as_mut() else { return };
    if !m.grabbing {
        next_grab(app);
    }
    kick(app);
}

// ---------------------------------------------------------------------------------------------
// Grabs

fn next_grab(app: &mut App) {
    let Some(m) = app.ui.isles.m.as_mut() else { return };
    let Some((i, full)) = m.queue.pop_front() else {
        m.grabbing = false;
        if !m.shown {
            m.grab_ms = m.t_start.elapsed().as_millis();
            show(app);
        }
        return;
    };
    if !m.shown && m.need == 0 {
        // The pictures the first frame needs are in: show, keep grabbing behind it.
        m.queue.push_front((i, full));
        m.grab_ms = m.t_start.elapsed().as_millis();
        show(app);
        let Some(m) = app.ui.isles.m.as_mut() else { return };
        m.queue.pop_front();
    }
    let Some(m) = app.ui.isles.m.as_mut() else { return };
    m.grabbing = true;
    m.tok += 1;
    let tok = m.tok;
    let stable = m.pics[i].stable.clone();
    let _ = app.handle().insert_source(Timer::from_duration(GRAB_TIMEOUT), move |_, _, app: &mut App| {
        if let Some(m) = app.ui.isles.m.as_mut()
            && m.tok == tok
            && m.grabbing
        {
            if full {
                m.need = m.need.saturating_sub(1);
            }
            next_grab(app);
        }
        TimeoutAction::Drop
    });
    wl::grab(
        app,
        Source::Window(stable),
        false,
        Box::new(move |app: &mut App, r| {
            let Some(m) = app.ui.isles.m.as_mut() else { return };
            if m.tok != tok {
                return;
            }
            if let Ok(shot) = r
                && shot.w > 0
                && shot.h > 0
            {
                let addr = m.pics[i].addr.clone();
                put_cache(app, &addr, &shot);
                let long = shot.w.max(shot.h);
                let shot = if !full && long > SMALL {
                    let f = SMALL as f32 / long as f32;
                    crate::capture::agent::resample(&shot, (shot.w as f32 * f) as u32, (shot.h as f32 * f) as u32)
                } else {
                    shot
                };
                let px = (shot.w, shot.h);
                let key = app.images.raw(crate::images::Raw { w: shot.w, h: shot.h, px: shot.px });
                let Some(m) = app.ui.isles.m.as_mut() else { return };
                let old = m.pics[i].key.replace((key, px));
                m.pics[i].prev = old.or(m.pics[i].prev);
                m.pics[i].full = full;
                m.pics[i].live = true;
                m.dirty = true;
            }
            let Some(m) = app.ui.isles.m.as_mut() else { return };
            if full {
                m.need = m.need.saturating_sub(1);
            }
            next_grab(app);
            kick(app);
        }),
    );
}

fn show(app: &mut App) {
    let Some(m) = app.ui.isles.m.as_mut() else { return };
    if m.shown {
        return;
    }
    m.shown = true;
    let interactive = m.interactive;
    let spec = Spec {
        layer: Layer::Overlay,
        anchor: Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT,
        size: (0, 0),
        margin: [0; 4],
        keyboard: if interactive { KeyboardInteractivity::Exclusive } else { KeyboardInteractivity::None },
        input: interactive,
        namespace: "luneo-isles",
        output: Some(m.out.clone()),
        tiny: false,
    };
    let r = Role::Isles(m.out.clone());
    app.place(r, spec);
}

// ---------------------------------------------------------------------------------------------
// Frames

/// The overlay got its size.
pub fn configured(app: &mut App) {
    paint(app);
}

pub fn frame_done(app: &mut App) {
    let Some(m) = app.ui.isles.m.as_mut() else { return };
    m.waiting = false;
    m.cb = false;
    if m.anim.is_some() || m.zoom.is_some() || m.dirty || m.frames < 3 {
        paint(app);
    }
}

/// Something changed while no frame is pending: paint now.
fn kick(app: &mut App) {
    if app.ui.isles.m.as_ref().is_some_and(|m| m.shown && !m.waiting) {
        paint(app);
    }
}

fn m_cb(app: &App) -> bool {
    app.ui.isles.m.as_ref().is_some_and(|m| m.cb)
}

fn dispatch_bg(app: &App, lua: String) {
    if let Some(h) = app.core.hypr.as_ref() {
        h.dispatch_bg(lua);
    }
}

/// After a drop: once Hyprland laid the windows out again, every picture where its window stands
/// (and its island's picture refreshed).
fn requery_soon(app: &mut App) {
    let t = Timer::from_duration(Duration::from_millis(150));
    let _ = app.handle().insert_source(t, |_, _, app: &mut App| {
        let Some(h) = app.core.hypr.as_ref() else { return TimeoutAction::Drop };
        let Ok(clients) = h.clients() else { return TimeoutAction::Drop };
        let Some(mon) = h.model.monitors.iter().find(|mo| app.ui.isles.m.as_ref().is_some_and(|m| m.out == mo.name)).cloned() else {
            return TimeoutAction::Drop;
        };
        let Some(m) = app.ui.isles.m.as_mut() else { return TimeoutAction::Drop };
        let mut touched = Vec::new();
        for p in m.pics.iter_mut() {
            if let Some(c) = clients.iter().find(|c| c.address == p.addr) {
                let (ox, oy) = (m.isles[p.isle].ox, m.isles[p.isle].oy);
                let (x, y) = (ox + (c.at.0 - mon.x) as f32, oy + (c.at.1 - mon.y) as f32);
                if (x - p.x).abs() > 0.5 || (y - p.y).abs() > 0.5 {
                    touched.push(p.isle);
                }
                (p.x, p.y, p.w, p.h) = (x, y, c.size.0 as f32, c.size.1 as f32);
            }
        }
        touched.sort();
        touched.dedup();
        // Each card around its windows again (a moved window can make one smaller).
        let (mw, mh) = (m.mw, m.mh);
        for (n, isle) in m.isles.iter_mut().enumerate() {
            let (mut lo, mut hi, mut top, mut bot) = (0f32, mw, 0f32, mh);
            for p in m.pics.iter().filter(|p| p.isle == n) {
                lo = lo.min(p.x - isle.ox);
                hi = hi.max(p.x + p.w - isle.ox);
                if !p.floating {
                    top = top.min(p.y - isle.oy);
                    bot = bot.max(p.y + p.h - isle.oy);
                }
            }
            (isle.lo, isle.hi, isle.top, isle.bot) = (lo, hi, top, bot);
        }
        for i in touched {
            queue_isle(m, i, false);
        }
        m.dirty = true;
        kick(app);
        TimeoutAction::Drop
    });
}

/// Window positions of the target isle again (focusing a window re-centres its strip).
fn requery(app: &mut App) {
    let Some(h) = app.core.hypr.as_ref() else { return };
    let Ok(clients) = h.clients() else { return };
    let Some(mon) = h.model.monitors.iter().find(|mo| app.ui.isles.m.as_ref().is_some_and(|m| m.out == mo.name)).cloned() else { return };
    let Some(m) = app.ui.isles.m.as_mut() else { return };
    let Some(i) = m.target.as_ref().map(|t| t.0) else { return };
    let (ox, oy) = (m.isles[i].ox, m.isles[i].oy);
    for p in m.pics.iter_mut().filter(|p| p.isle == i) {
        if let Some(c) = clients.iter().find(|c| c.address == p.addr) {
            p.x = ox + (c.at.0 - mon.x) as f32;
            p.y = oy + (c.at.1 - mon.y) as f32;
            p.w = c.size.0 as f32;
            p.h = c.size.1 as f32;
        }
    }
    queue_isle(m, i, false);
    m.dirty = true;
    // The canvas under the overlay too, where the windows stand now.
    let other = (i != m.home).then(|| (m.out.clone(), m.isles[i].id));
    // The sky where the flight lands, not where the view is now (that drew another nebula
    // under the overlay, replaced once more at the end: KC 2026-12-13).
    let land_sky = m.anim.as_ref().map(|a| (m.sky_base.0 + a.to.cx, m.sky_base.1 + a.to.cy));
    if let Some((out, ws)) = other
        && let Some(sc) = land_scene(app, &out, ws)
    {
        let now = app.ui.isles.sky;
        if let Some(s) = land_sky {
            app.ui.isles.sky = s;
        }
        crate::islecanvas::paint_shifted(app, &out, &sc, 0.0, 0.0);
        app.ui.isles.sky = now;
    }
    let Some(m) = app.ui.isles.m.as_mut() else { return };
    if !m.grabbing {
        next_grab(app);
    }
}

fn paint(app: &mut App) {
    let Some(m) = app.ui.isles.m.as_mut() else { return };
    if m.waiting || !m.shown {
        return;
    }
    let now = Instant::now();
    // Two frames to load the pictures, then the clock starts.
    if m.frames >= 2
        && let Some(a) = m.anim.as_mut()
        && a.t0.is_none()
    {
        a.t0 = Some(now);
    }
    let dt = m.last_frame.map_or(0.016, |l| now.duration_since(l).as_secs_f32().min(0.05));
    if m.anim.is_none() && zoom_step(m, dt) {
        m.zoom = None;
        let i = m.isle_at(m.mw / 2.0, m.mh / 2.0).unwrap_or(m.sel);
        land(app, i, None);
        return;
    }
    let Some(m) = app.ui.isles.m.as_mut() else { return };
    let mut t = 1.0;
    let mut end = false;
    if let Some(a) = &m.anim {
        t = a.t(now);
        m.view = a.at(t);
        end = t >= 1.0 && a.t0.is_some();
    }
    let sky_now = (m.sky_base.0 + m.view.cx, m.sky_base.1 + m.view.cy);
    app.ui.isles.sky = sky_now;
    let Some(m) = app.ui.isles.m.as_mut() else { return };
    let started = m.anim.as_ref().is_none_or(|a| a.t0.is_some());
    if started && m.born.is_none() {
        m.born = Some(now);
    }
    // Fade in when the overlay appears, out into the real windows at the end.
    let mut alpha = m.born.map_or(0.0, |b| now.duration_since(b).as_secs_f32() / FADE);
    if m.after == After::Close
        && let Some(a) = &m.anim
    {
        alpha = alpha.min((1.0 - t) * a.dur / FADE);
    }
    let alpha = alpha.clamp(0.0, 1.0);
    // The switch goes out once the overlay covers the screen.
    if alpha >= 1.0
        && let Some(lua) = m.switch.take()
    {
        dispatch_bg(app, lua);
        // The canvas under the overlay follows the windows' new places before the fade: drawn
        // from the flight's scene, shifted like the layout shifts the windows (no queries).
        if let Some(m) = app.ui.isles.m.as_mut()
            && let Some(sc) = m.land_scene.take()
            && let Some(a) = m.anim.as_ref()
        {
            // Another isle: its own canvas, where its windows stand.
            let out = m.out.clone();
            app.ui.isles.sky = (m.sky_base.0 + a.to.cx, m.sky_base.1 + a.to.cy);
            crate::islecanvas::paint_shifted(app, &out, &sc, 0.0, 0.0);
        } else if let Some(m) = app.ui.isles.m.as_ref()
            && m.local.is_some()
            && let (Some(sc), Some(a)) = (m.scene.clone(), m.anim.as_ref())
        {
            let (dx, dy) = (a.to.cx - m.mw / 2.0, a.to.cy - m.mh / 2.0);
            let out = m.out.clone();
            // The sky where the flight lands.
            app.ui.isles.sky = (m.sky_base.0 + a.to.cx, m.sky_base.1 + a.to.cy);
            crate::islecanvas::paint_shifted(app, &out, &sc, dx, dy);
        }
        let Some(m) = app.ui.isles.m.as_mut() else { return };
        if m.requery {
            m.requery = false;
            // Hyprland has the new layout a moment after the focus change.
            let _ = app.handle().insert_source(Timer::from_duration(Duration::from_millis(60)), |_, _, app: &mut App| {
                requery(app);
                TimeoutAction::Drop
            });
        }
    }
    let Some(m) = app.ui.isles.m.as_mut() else { return };
    if let Some(l) = m.last_frame {
        m.gaps.push(now.duration_since(l).as_millis() as u32);
        m.gap_at.push((t * 100.0) as u8);
        if std::env::var_os("LUNEO_ISLES_DEBUG").is_some() {
            eprintln!("isles: +{} ms gap {} switch_pending={} t={t:.2}", m.t_start.elapsed().as_millis(), now.duration_since(l).as_millis(), m.switch.is_some());
        }
    }
    m.last_frame = Some(now);
    let animating = m.anim.is_some() && !end;
    m.dirty = false;
    let Some(r) = role(app) else { return };
    // Fully covering: Hyprland may skip the windows, canvas and wallpaper under the overlay.
    let opaque = alpha >= 1.0;
    if let Some(m) = app.ui.isles.m.as_mut()
        && m.opaque != opaque
    {
        m.opaque = opaque;
        app.set_opaque(&r, opaque);
    }
    // The callback must be asked for before the commit it belongs to, and only one at a time
    // (several outstanding ones would each paint and fill the image pool).
    if !m_cb(app) {
        app.request_frame(&r);
        if let Some(m) = app.ui.isles.m.as_mut() {
            m.cb = true;
        }
    }
    let missing = std::cell::Cell::new(false);
    let tp = Instant::now();
    let drew = app.present(&r, |app, c, w, h| {
        missing.set(draw(app, c, w, h, alpha));
        Default::default()
    });
    let Some(m) = app.ui.isles.m.as_mut() else { return };
    if drew {
        m.frames += 1;
        m.paint_us.push(tp.elapsed().as_micros() as u32);
        if m.frames == 1 {
            m.first_ms = m.t_start.elapsed().as_millis();
        }
    }
    // Pictures still uploading: paint again with the next frame.
    if missing.get() {
        m.dirty = true;
    }
    if end {
        m.anim = None;
        if m.after == After::Close {
            finish(app);
            return;
        }
    }
    let Some(m) = app.ui.isles.m.as_mut() else { return };
    // The callback comes anyway; it paints again only when something moves.
    m.waiting = drew;
    let _ = animating;
}

/// Draws the map; true when a picture wasn't uploaded yet.
fn draw(app: &App, c: &mut Canvas, w: f32, h: f32, alpha: f32) -> bool {
    let Some(m) = app.ui.isles.m.as_ref() else { return false };
    let mut missing = false;
    let t = &app.theme;
    let v = m.view;
    c.set_alpha(alpha);
    let far = ((1.0 - v.s) / 0.6).clamp(0.0, 1.0);
    if crate::islecanvas::sky_on(app) {
        // Space: the stars move by their depth, the nebula takes the colours of the isles near
        // the view's centre.
        let at = (m.sky_base.0 + v.cx + m.mpos.0, m.sky_base.1 + v.cy + m.mpos.1);
        let key = |i: usize| m.scene.as_ref().filter(|_| i == m.home).map(|s| s.key.clone()).unwrap_or_else(|| m.isles[i].place_key());
        let sky = crate::islecanvas::Sky { at, zoom: v.s, hues: crate::islecanvas::hues("") };
        sky.stars(c, w, h);
        // Each isle's nebula hangs on it: hops show the old one leave and the new one come, the
        // map shows every isle in its colours. In a flight inside the isle it stays put, as the
        // canvas at rest draws it.
        for (i, isle) in m.isles.iter().enumerate() {
            let at = if m.local.is_some() {
                if i != m.home {
                    continue;
                }
                (w / 2.0, h / 2.0)
            } else {
                ((isle.ox + m.mw / 2.0 - v.cx) * v.s + w / 2.0, (isle.oy + m.mh / 2.0 - v.cy) * v.s + h / 2.0)
            };
            let scale = if m.local.is_some() { 1.0 } else { v.s };
            // At rest the canvas shows only the island's own cloud: a neighbour's fades out as
            // the view comes home (gone when its centre is a screen width or height away, the
            // nearest a neighbour can be), and in as the map zooms out, so the colours don't
            // jump when the overlay hands over (KC 2026-12-13).
            let d = ((at.0 - w / 2.0).abs() / w).max((at.1 - h / 2.0).abs() / h);
            let near = 1.0 - ((d - 0.3) / 0.65).clamp(0.0, 1.0);
            let strength = near.max(far);
            sky.nebula(c, w, h, at, scale, crate::islecanvas::hues(&key(i)), strength);
        }
    } else {
        // The wallpaper stays where it is (the sea under the islands), darker the farther out.
        if !crate::background::paint_backdrop(app, c, w, h) {
            c.rect(0.0, 0.0, w, h, Rgba(11, 12, 16, 255));
        }
        c.rect(0.0, 0.0, w, h, Rgba(4, 5, 8, (far * 150.0) as u8));
    }
    let map = |x: f32, y: f32| ((x - v.cx) * v.s + w / 2.0, (y - v.cy) * v.s + h / 2.0);
    let label = ((0.8 - v.s) / 0.3).clamp(0.0, 1.0);
    if let Some(sc) = &m.scene {
        let _ = crate::islecanvas::draw(c, t, sc, &map, v.s, 0.5, (w, h));
    }
    for (n, isle) in m.isles.iter().enumerate().filter(|_| m.local.is_none()) {
        let pad = 18.0 / v.s.max(0.2);
        let (x0, y0) = map(isle.ox + isle.lo - pad, isle.oy + isle.top - pad);
        let (x1, y1) = map(isle.ox + isle.hi + pad, isle.oy + isle.bot + pad);
        if x1 < 0.0 || x0 > w || y1 < -60.0 || y0 > h + 40.0 {
            continue;
        }
        c.set_alpha(alpha * far);
        // One quiet card per island (KC: no second frame for the monitor's part); the selected one
        // a little lighter instead of another frame.
        let sel = m.interactive && n == m.sel && m.after == After::Stay;
        c.rrect(x0, y0, x1 - x0, y1 - y0, 22.0 * v.s.max(0.3), Rgba(255, 255, 255, if sel { 26 } else { 12 }));
        if label > 0.0 {
            c.set_alpha(alpha * label);
            let fk = crate::panel::ui(t, 22.0, true);
            let fname = crate::panel::ui(t, 26.0, true);
            let ly = y0 - 26.0;
            let kw = c.text(x0 + 4.0, ly, &isle.key, fk, t.muted);
            let name = if isle.name.is_empty() { "island".to_string() } else { isle.name.clone() };
            let room = (x1 - x0 - kw - 16.0).max(40.0);
            let fitted = crate::panel::fit(c, &name, fname, room);
            let nw = c.text(x0 + 4.0 + kw + 12.0, ly, &fitted, fname, if isle.name.is_empty() { t.muted } else { t.accent });
            // Agents waiting on this island.
            let waiting = m.pics.iter().filter(|p| p.isle == n && matches!(p.agent, Some((crate::agents::Phase::NeedsYou, _)))).count();
            if waiting > 0 {
                let ax = x0 + 4.0 + kw + 12.0 + nw + 18.0;
                c.rrect(ax, ly - 5.0, 10.0, 10.0, 5.0, t.warn);
                let txt = if waiting == 1 { "1 agent needs you".to_string() } else { format!("{waiting} agents need you") };
                c.text(ax + 18.0, ly, &txt, crate::panel::ui(t, 18.0, true), t.warn);
            }
        }
    }
    c.set_alpha(alpha);
    let dragging = match (m.grab, m.press) {
        (Some(Grab::Win(k, gx, gy)), Some((.., true))) => Some((k, gx, gy)),
        _ => None,
    };
    for (k, p) in m.pics.iter().enumerate() {
        if dragging.is_some_and(|d| d.0 == k) {
            continue;
        }
        let (sx, sy) = map(p.x, p.y);
        let (sw, sh) = (p.w * v.s, p.h * v.s);
        if sx + sw < 0.0 || sx > w || sy + sh < 0.0 || sy > h {
            continue;
        }
        let r = 8.0 * v.s;
        let pic = |c: &mut Canvas, (key, px): (u64, (u32, u32)), live: bool| {
            // A cached picture from when the window had another width: fit it, don't stretch.
            let (ia, ba) = (px.0 as f32 / px.1.max(1) as f32, sw / sh.max(1.0));
            if !live && (ia / ba - 1.0).abs() > 0.03 {
                c.rrect(sx, sy, sw, sh, r, Rgba(16, 17, 22, 255));
                let (fw, fh) = if ia > ba { (sw, sw / ia) } else { (sh * ia, sh) };
                c.image_scaled(sx + (sw - fw) / 2.0, sy + (sh - fh) / 2.0, fw, fh, r, key, px)
            } else {
                c.image_scaled(sx, sy, sw, sh, r, key, px)
            }
        };
        let fresh = p.key.is_some_and(|k| pic(c, k, p.live));
        missing |= p.key.is_some() && !fresh;
        let drawn = fresh || p.prev.is_some_and(|k| pic(c, k, false));
        if !drawn {
            c.rrect(sx, sy, sw, sh, r, Rgba(28, 30, 38, 255));
            let isz = (sh * 0.3).clamp(12.0, 64.0);
            if sw > isz * 1.5 {
                c.image(sx + (sw - isz) / 2.0, sy + (sh - isz) / 2.0 - 8.0, isz, isz, 0.0, p.icon);
                if sw > 120.0 {
                    let f = crate::panel::ui(t, t.fs_small, false);
                    let title = crate::panel::fit(c, &p.title, f, sw - 16.0);
                    let tw = c.text(-1000.0, 0.0, &title, f, t.muted);
                    c.text(sx + (sw - tw) / 2.0, sy + (sh + isz) / 2.0 + 6.0, &title, f, t.muted);
                }
            }
        }
        if let Some((phase, name)) = &p.agent {
            agent_badge(c, t, *phase, name, sx, sy, sw, sh, r);
        }
        if m.interactive && m.hover == Some(k) && m.after == After::Stay {
            c.border(sx - 2.0, sy - 2.0, sw + 4.0, sh + 4.0, r + 2.0, 2.0, t.accent);
        }
    }
    // A window being carried: under the pointer; over the sea the new isle it would start.
    if let Some((k, gx, gy)) = dragging {
        let p = &m.pics[k];
        let (px, py) = m.pointer;
        let (sw, sh) = (p.w * v.s, p.h * v.s);
        let (sx, sy) = (px - gx * v.s, py - gy * v.s);
        if m.isle_at(px, py).is_none() {
            let (nw, nh) = (m.mw * v.s, m.mh * v.s);
            c.border(sx - (nw - sw) / 2.0, sy - (nh - sh) / 2.0, nw, nh, 22.0 * v.s.max(0.3), 2.0, t.accent);
            c.text(sx - (nw - sw) / 2.0 + 4.0, sy - (nh - sh) / 2.0 - 22.0, "new island", crate::panel::ui(t, 20.0, true), t.accent);
        }
        c.set_alpha(alpha * 0.85);
        c.shadow(sx, sy, sw, sh, 8.0, 18.0, Rgba(0, 0, 0, 160));
        let drawn = p.key.is_some_and(|(key, px)| c.image_scaled(sx, sy, sw, sh, 8.0 * v.s, key, px));
        if !drawn {
            c.rrect(sx, sy, sw, sh, 8.0 * v.s, Rgba(28, 30, 38, 255));
        }
        c.border(sx, sy, sw, sh, 8.0 * v.s, 2.0, t.accent);
    }
    c.set_alpha(1.0);
    missing
}

/// An agent's state on its terminal's picture: a chip with a dot and the session name at the top
/// left (screen size, whatever the zoom); a waiting agent also rings the picture.
#[allow(clippy::too_many_arguments)]
fn agent_badge(c: &mut Canvas, t: &crate::theme::Theme, phase: crate::agents::Phase, name: &str, sx: f32, sy: f32, sw: f32, sh: f32, r: f32) {
    use crate::agents::Phase;
    let col = match phase {
        Phase::NeedsYou => t.warn,
        Phase::Working => t.accent,
        Phase::Done => Rgba(120, 190, 120, 255),
        Phase::Other => t.muted,
    };
    if phase == Phase::NeedsYou {
        c.border(sx - 3.0, sy - 3.0, sw + 6.0, sh + 6.0, r + 3.0, 3.0, col);
    }
    if sw < 60.0 || sh < 30.0 {
        c.rrect(sx + 6.0, sy + 6.0, 10.0, 10.0, 5.0, col);
        return;
    }
    let f = crate::panel::ui(t, 15.0, true);
    let label = format!("{name} · {}", phase.label());
    let label = crate::panel::fit(c, &label, f, sw - 46.0);
    let tw = c.text(-10000.0, 0.0, &label, f, t.text);
    let (bx, by, bh) = (sx + 8.0, sy + 8.0, 26.0);
    c.rrect(bx, by, tw + 34.0, bh, bh / 2.0, Rgba(10, 11, 15, 225));
    c.rrect(bx + 10.0, by + bh / 2.0 - 5.0, 10.0, 10.0, 5.0, col);
    c.text(bx + 26.0, by + bh / 2.0, &label, f, t.text);
}

fn finish(app: &mut App) {
    let Some(m) = app.ui.isles.m.take() else { return };
    // What the canvas skipped during the flight.
    crate::islecanvas::changed(app);
    app.destroy(&Role::Isles(m.out.clone()));
    let mut gaps = m.gaps.clone();
    gaps.sort_unstable();
    let p = |q: f32| gaps.get(((gaps.len() as f32 - 1.0) * q).round() as usize).copied().unwrap_or(0);
    let mut pu = m.paint_us.clone();
    pu.sort_unstable();
    let pp = |q: f32| pu.get(((pu.len() as f32 - 1.0) * q).round() as usize).copied().unwrap_or(0) as f32 / 1000.0;
    app.ui.isles.last = json!({
        "map": m.interactive,
        "to": m.target.as_ref().map(|t| m.isles[t.0].id),
        "windows": m.pics.len(),
        "pictures": m.pics.iter().filter(|p| p.key.is_some()).count(),
        "grab_ms": m.grab_ms,
        "build_ms": m.build_ms,
        "scene_ms": m.scene_ms,
        "first_ms": m.first_ms,
        "paint_ms": { "p50": pp(0.5), "p90": pp(0.9), "max": pp(1.0) },
        "local": m.local.is_some(),
        "out": m.out,
        // Gaps over 1.5 frames and where in the flight (%) they fell.
        "slow": m.gaps.iter().zip(&m.gap_at).filter(|(g, _)| **g as f32 > 1.5 * p(0.5) as f32).map(|(g, a)| json!([g, a])).collect::<Vec<_>>(),
        "frames": m.frames,
        "gap_ms": { "p50": p(0.5), "p90": p(0.9), "max": p(1.0) },
    });
    let last = app.ui.isles.last.clone();
    app.ui.isles.history.push_back(last);
    while app.ui.isles.history.len() > 20 {
        app.ui.isles.history.pop_front();
    }
    app.gc_raw_images();
}

/// The overlay was closed under us (output gone).
pub fn closed(app: &mut App) {
    if let Some(m) = app.ui.isles.m.take()
        && let Some(lua) = m.switch
    {
        dispatch_bg(app, lua);
    }
    app.gc_raw_images();
}

// ---------------------------------------------------------------------------------------------
// Input

pub fn input(app: &mut App, ev: &Input) -> bool {
    let Some(m) = app.ui.isles.m.as_ref() else { return false };
    let ours = |r: &Role| matches!(r, Role::Isles(_));
    match ev {
        Input::Key(k) if matches!(app.kb_role, Some(Role::Isles(_))) => key(app, k),
        Input::Motion(r, x, y) if ours(r) => motion(app, *x, *y),
        Input::Click(r, x, y) if ours(r) => {
            if m.after == After::Stay {
                let v = m.view;
                let (wx, wy) = m.to_world(*x, *y);
                let grab = match (m.pic_at(*x, *y), m.isle_at(*x, *y)) {
                    (Some(k), _) => Grab::Win(k, wx - m.pics[k].x, wy - m.pics[k].y),
                    (None, Some(i)) => Grab::Isle(i, m.isles[i].ox, m.isles[i].oy),
                    (None, None) => Grab::Sea,
                };
                if let Some(m) = app.ui.isles.m.as_mut() {
                    m.press = Some((*x, *y, v, false));
                    m.grab = Some(grab);
                }
            }
        }
        Input::Release(r, x, y) if ours(r) => release(app, *x, *y),
        Input::Scroll(r, dy) if ours(r) => scroll(app, *dy),
        Input::Enter(r) | Input::Leave(r) | Input::RightClick(r, ..) if ours(r) => {}
        _ => return false,
    }
    true
}

fn key(app: &mut App, k: &KeyIn) {
    let Some(m) = app.ui.isles.m.as_mut() else { return };
    if m.after != After::Stay {
        return;
    }
    let n = m.isles.len();
    let step = |m: &mut Map, d: i64| {
        m.sel = (m.sel as i64 + d).clamp(0, n as i64 - 1) as usize;
        follow_sel(m);
    };
    match k.sym {
        Keysym::Escape => {
            let home = m.home;
            land(app, home, None);
        }
        // Super+^ again (when the bind doesn't take it first).
        _ if k.code == 41 && k.logo => {
            let home = m.home;
            land(app, home, None);
        }
        Keysym::Return | Keysym::KP_Enter | Keysym::space => {
            let sel = m.sel;
            land(app, sel, None);
        }
        Keysym::Left | Keysym::Up | Keysym::h | Keysym::k => step(m, -1),
        Keysym::Right | Keysym::Down | Keysym::l | Keysym::j | Keysym::Tab => step(m, 1),
        Keysym::Home => step(m, -(n as i64)),
        Keysym::End => step(m, n as i64),
        Keysym::Delete | Keysym::BackSpace => {
            // Forget where the selected isle was put: it lines up again from the next map on.
            let k = m.isles[m.sel].place_key();
            if app.ui.isles.places.remove(&k).is_some() {
                save_places(app);
            }
        }
        Keysym::plus | Keysym::KP_Add => zoom_by(app, 1.25, None),
        Keysym::minus | Keysym::KP_Subtract => zoom_by(app, 0.8, None),
        _ => {
            if let Some(d) = k.text.as_deref().filter(|t| t.len() == 1 && t.chars().all(|c| c.is_ascii_digit()))
                && let Some(i) = m.isles.iter().position(|i| i.key == d)
            {
                land(app, i, None);
            }
        }
    }
    kick(app);
}

/// Pans so the selected isle is in sight.
fn follow_sel(m: &mut Map) {
    let isle = &m.isles[m.sel];
    let (lo, hi) = (isle.ox + isle.lo, isle.ox + isle.hi);
    let (top, bot) = (isle.oy + isle.top, isle.oy + isle.bot);
    let (half, halfy) = (m.mw / 2.0 / m.view.s, m.mh / 2.0 / m.view.s);
    let (vl, vr) = (m.view.cx - half, m.view.cx + half);
    let (vt, vb) = (m.view.cy - halfy, m.view.cy + halfy);
    if lo >= vl && hi <= vr && top >= vt && bot <= vb {
        m.dirty = true;
        return;
    }
    let mut to = m.view;
    to.cx = if hi - lo > 2.0 * half { lo + half } else if lo < vl { lo + half - m.mw * 0.04 / m.view.s } else if hi > vr { hi - half + m.mw * 0.04 / m.view.s } else { m.view.cx };
    if top < vt || bot > vb {
        to.cy = (top + bot) / 2.0;
    }
    let mut a = Anim::new(m.view, to, PAN, (m.mw, m.mh), true);
    a.dip = None;
    a.t0 = Some(Instant::now());
    m.anim = Some(a);
}

fn motion(app: &mut App, x: f32, y: f32) {
    let Some(m) = app.ui.isles.m.as_mut() else { return };
    m.pointer = (x, y);
    if let Some((px, py, v, moved)) = m.press {
        if moved || (x - px).abs() + (y - py).abs() > 6.0 {
            m.press = Some((px, py, v, true));
            m.anim = None;
            m.zoom = None;
            match m.grab.unwrap_or(Grab::Sea) {
                Grab::Sea => {
                    m.view.cx = v.cx - (x - px) / v.s;
                    m.view.cy = v.cy - (y - py) / v.s;
                    m.clamp();
                }
                Grab::Isle(i, ox0, oy0) => {
                    let (nx, ny) = (ox0 + (x - px) / v.s, oy0 + (y - py) / v.s);
                    let (dx, dy) = (nx - m.isles[i].ox, ny - m.isles[i].oy);
                    m.isles[i].ox = nx;
                    m.isles[i].oy = ny;
                    for p in m.pics.iter_mut().filter(|p| p.isle == i) {
                        p.x += dx;
                        p.y += dy;
                    }
                    m.sel = i;
                }
                Grab::Win(..) => {
                    if let Some(i) = m.isle_at(x, y) {
                        m.sel = i;
                    }
                }
            }
            m.dirty = true;
        }
    } else {
        let hov = m.pic_at(x, y);
        let isle = m.isle_at(x, y);
        if hov != m.hover {
            m.hover = hov;
            m.dirty = true;
        }
        if let Some(i) = isle
            && i != m.sel
        {
            m.sel = i;
            m.dirty = true;
        }
    }
    kick(app);
}

fn release(app: &mut App, x: f32, y: f32) {
    let Some(m) = app.ui.isles.m.as_mut() else { return };
    let Some((_, _, _, moved)) = m.press.take() else { return };
    let grab = m.grab.take();
    if moved {
        match grab {
            Some(Grab::Isle(..)) => freeze_places(app),
            Some(Grab::Win(k, gx, gy)) => drop_window(app, k, x, y, gx, gy),
            _ => {}
        }
        kick(app);
        return;
    }
    if let Some(k) = m.pic_at(x, y) {
        let (i, a) = (m.pics[k].isle, m.pics[k].addr.clone());
        land(app, i, Some(a));
    } else if let Some(i) = m.isle_at(x, y) {
        land(app, i, None);
    }
}

/// A window picture let go at (x, y): it takes the island cell nearest to that place (on its own
/// island it trades places with a window there; on another one it moves over), onto the sea it
/// starts a new isle in that place. Hyprland lays it out (LUNEO_ISLE.drop), the map follows.
fn drop_window(app: &mut App, k: usize, x: f32, y: f32, gx: f32, gy: f32) {
    let Some(m) = app.ui.isles.m.as_ref() else { return };
    let from = m.pics[k].isle;
    let (wx, wy) = m.to_world(x, y);
    let target = m.isle_at(x, y);
    // Where its top-left landed, in monitor coordinates of the target island.
    let spot = target.map(|t| (m.isles[t].id, wx - gx - m.isles[t].ox, wy - gy - m.isles[t].oy));
    if let Some((id, lx, ly)) = spot
        && let Some(h) = app.core.hypr.as_ref()
    {
        let addr = &m.pics[k].addr;
        let _ = h.request(&format!("eval if LUNEO_ISLE and LUNEO_ISLE.drop then LUNEO_ISLE.drop(\"{addr}\", {id}, {lx:.0}, {ly:.0}) end"));
    }
    if target == Some(from) {
        // Same island: the layout re-places it (and a window it traded with); the map re-reads.
        if let Some(h) = app.core.hypr.as_ref() {
            let _ = h.request("eval if LUNEO_ISLE and LUNEO_ISLE.center then LUNEO_ISLE.center() end");
        }
        requery_soon(app);
        return;
    }
    let out = m.out.clone();
    let id = match target {
        Some(t) => m.isles[t].id,
        None => match crate::wsmap::free_id(app, &out) {
            Some(id) => id,
            None => return,
        },
    };
    let addr = m.pics[k].addr.clone();
    let project = m.pics[k].project.clone();
    if let Some(h) = app.core.hypr.as_ref()
        && let Err(e) = h.dispatch(&format!("hl.dsp.window.move({{ workspace = \"{id}\", follow = false, window = \"address:{addr}\" }})"))
    {
        eprintln!("luneod: islands: {e}");
        return;
    }
    let key = crate::wsmap::key(app, id);
    let Some(m) = app.ui.isles.m.as_mut() else { return };
    let t = match target {
        Some(t) => t,
        None => {
            // A new isle where it was dropped, its monitor box around the window.
            let (mw, mh) = (m.mw, m.mh);
            m.isles.push(Isle {
                id,
                key,
                name: project.unwrap_or_default(),
                ox: wx - gx - (mw - m.pics[k].w) / 2.0,
                oy: wy - gy - (mh - m.pics[k].h) / 2.0,
                lo: 0.0,
                hi: mw,
                top: 0.0,
                bot: mh,
            });
            m.isles.len() - 1
        }
    };
    let (tox, toy, thi) = (m.isles[t].ox, m.isles[t].oy, m.isles[t].hi);
    let last = m.pics.iter().filter(|p| p.isle == t).map(|p| p.x + p.w).fold(f32::MIN, f32::max);
    let p = &mut m.pics[k];
    p.isle = t;
    if target.is_some() {
        // Where it was let go; the re-read moves it onto its cell.
        let _ = (last, toy);
        p.x = wx - gx;
        p.y = wy - gy;
        let (end, y0, y1) = (p.x + p.w - tox, p.y - m.isles[t].oy, p.y + p.h - m.isles[t].oy);
        if end > thi {
            m.isles[t].hi = end;
        }
        m.isles[t].lo = m.isles[t].lo.min(p.x - tox);
        m.isles[t].top = m.isles[t].top.min(y0);
        m.isles[t].bot = m.isles[t].bot.max(y1);
    } else {
        p.x = m.isles[t].ox + (m.mw - p.w) / 2.0;
        p.y = m.isles[t].oy;
    }
    if !m.pics.iter().any(|p| p.isle == from) {
        m.isles[from].name.clear();
    }
    m.sel = t;
    m.dirty = true;
    if target.is_some() {
        requery_soon(app);
    }
    if target.is_none() {
        // The new isle keeps the place it was given.
        freeze_places(app);
    }
}

fn scroll(app: &mut App, dy: f32) {
    let p = app.ui.isles.m.as_ref().map(|m| m.pointer);
    zoom_by(app, (-dy * 0.012).exp(), p);
}

/// Zooms around the pointer (or the middle); all the way in lands on the isle in the middle.
fn zoom_by(app: &mut App, f: f32, at: Option<(f32, f32)>) {
    let Some(m) = app.ui.isles.m.as_mut() else { return };
    if m.after != After::Stay {
        return;
    }
    if m.anim.is_some() {
        // Take over from the opening zoom where it is.
        m.anim = None;
    }
    let (sx, sy) = at.filter(|p| p.0 >= 0.0).unwrap_or((m.mw / 2.0, m.mh / 2.0));
    let base = m.zoom.map_or(m.view.s, |z| z.0);
    m.zoom = Some(((base * f).clamp(S_MIN, 1.0), sx, sy));
    m.dirty = true;
    kick(app);
}

/// One step of a wheel zoom toward its target (frame-rate independent), around its point.
/// Returns true when it reached the target all the way in (land there).
fn zoom_step(m: &mut Map, dt: f32) -> bool {
    let Some((target, sx, sy)) = m.zoom else { return false };
    let (wx, wy) = m.to_world(sx, sy);
    let k = 1.0 - (-dt / 0.07).exp();
    let ls = lerp(m.view.s.ln(), target.ln(), k);
    let mut s = ls.exp();
    let close = (ls - target.ln()).abs() < 0.004;
    if close {
        s = target;
        m.zoom = None;
    }
    m.view.s = s;
    m.view.cx = wx - (sx - m.mw / 2.0) / s;
    m.view.cy = wy - (sy - m.mh / 2.0) / s;
    m.clamp();
    m.dirty = true;
    s >= 0.92 && target >= 0.92
}

pub fn state(app: &App) -> Json {
    let m = app.ui.isles.m.as_ref();
    json!({
        "open": m.is_some(),
        "map": m.map(|m| m.interactive),
        "shown": m.map(|m| m.shown),
        "isles": m.map(|m| m.isles.iter().map(|i| json!({ "id": i.id, "key": i.key, "name": i.name })).collect::<Vec<_>>()),
        "sel": m.map(|m| m.sel),
        "view": m.map(|m| json!({ "cx": m.view.cx, "cy": m.view.cy, "s": m.view.s })),
        "pictures": m.map(|m| m.pics.iter().filter(|p| p.key.is_some()).count()),
        "queue": m.map(|m| m.queue.len()),
        "frames": m.map(|m| m.frames),
        "last": app.ui.isles.last,
        "cached": app.ui.isles.cache.len(),
        "history": app.ui.isles.history,
        "caching": app.ui.isles.caching.len(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_places_and_the_rest_in_a_row() {
        let isle = |id: i64, name: &str| Isle { id, key: id.to_string(), name: name.into(), ox: 0.0, oy: 0.0, lo: 0.0, hi: 100.0, top: 0.0, bot: 100.0 };
        let mut v = vec![isle(1, "a"), isle(2, "b"), isle(3, "a"), isle(4, "")];
        let places: HashMap<String, [f32; 2]> = [("b".to_string(), [2.0, 1.5])].into();
        place(&mut v, &places, 100.0, 50.0);
        assert_eq!((v[1].ox, v[1].oy), (200.0, 75.0), "b at its place");
        // The others line up right of it, one gap apart, on the first row.
        assert_eq!((v[0].ox, v[0].oy), (300.0 + 16.0, 0.0));
        assert!(v[2].ox > v[0].ox && v[3].ox > v[2].ox);
        // A second isle of a placed project doesn't take the same place.
        let places: HashMap<String, [f32; 2]> = [("a".to_string(), [0.0, 0.0])].into();
        let mut v = vec![isle(1, "a"), isle(3, "a")];
        place(&mut v, &places, 100.0, 50.0);
        assert!(v[1].ox >= 100.0);
    }

    #[test]
    fn flight_goes_out_and_lands_exactly() {
        let a = View { cx: 1720.0, cy: 720.0, s: 1.0 };
        let b = View { cx: 1720.0 + 3 as f32 * 4000.0, cy: 720.0, s: 1.0 };
        let an = Anim::new(a, b, FLY, (3440.0, 1440.0), false);
        assert!(an.dip.is_some(), "far target: out first");
        assert_eq!(an.at(0.0), a);
        let end = an.at(1.0);
        assert!((end.cx - b.cx).abs() < 0.01 && (end.s - 1.0).abs() < 1e-4);
        let mid = an.at(0.5);
        assert!(mid.s < 0.4, "both ends fit in the middle: {}", mid.s);
        // A short pan inside the map stays at its scale.
        let p = Anim::new(View { s: 0.2, ..a }, View { cx: a.cx + 500.0, s: 0.2, ..a }, PAN, (3440.0, 1440.0), true);
        assert!(p.dip.is_none());
    }
}
