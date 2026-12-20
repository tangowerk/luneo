//! Apps overview in the panel (M11b; B-199 stage): the dashboard's main area shows what each
//! monitor shows (one app, or two side by side), one box per monitor in its shape with the apps
//! as rectangles (a snapshot taken once when the panel opens, icon + title until it arrives), and
//! the hidden apps below. Terminals show what they work on (the directory, "Claude Code · dir";
//! B-012).
//!
//! Keys while the selection is in the overview: arrows move between apps, Enter shows it, Tab
//! opens its menu, Delete closes it, a digit gives it that place in the app list. An app can be
//! dragged onto another monitor's box.

use std::collections::HashMap;

use luneo_proto::Call;
use luneo_render::Canvas;
use serde_json::json;
use smithay_client_toolkit::seat::keyboard::Keysym;

use crate::app::{App, KeyIn, Role};
use crate::capture::wl::{self, Source};
use crate::palette::{self, Area};
use crate::panel::{self, Hit, Hits};
use crate::theme::Theme;

/// Longest side of a stored snapshot (the renderer resamples to the drawn size).
const SNAP_MAX: u32 = 480;

#[derive(Clone, Debug)]
pub struct Win {
    pub address: String,
    pub class: String,
    pub title: String,
    /// Terminal: the directory / Claude Code session it works on.
    pub ident: Option<String>,
    pub icon: Option<u64>,
    pub snap: Option<u64>,
    /// Position and size as fractions of the monitor (minimized: unused).
    pub rect: [f32; 4],
    pub floating: bool,
    pub focused: bool,
    /// Workspace it is on (minimized: where it came from, may be empty).
    pub ws: String,
}

impl Win {
    /// What the window shows in its title bar: the identity of a terminal, else its title.
    pub fn caption(&self) -> &str {
        match &self.ident {
            Some(i) => i,
            None if self.title.is_empty() => &self.class,
            None => &self.title,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Ws {
    pub id: i64,
    /// Its key: "3", "0" for the tenth (per-monitor mode: the slot on its monitor).
    pub key: String,
    /// Name when it differs from the number.
    pub label: String,
    /// The label is the workspace's folder (B-128).
    pub named: bool,
    /// Visible on its monitor.
    pub active: bool,
    /// Visible on the focused monitor.
    pub focused: bool,
    /// The monitor's lowest free workspace, offered as "new": a drop moves a window there.
    pub new: bool,
    pub wins: Vec<Win>,
}

#[derive(Clone, Debug)]
pub struct Group {
    pub monitor: String,
    /// Logical width / height.
    pub aspect: f32,
    pub ws: Vec<Ws>,
}

/// An app as the start page's "Running" grid shows it (B-199 step 2), in place order.
#[derive(Clone, Debug)]
pub struct Run {
    pub address: String,
    /// Name, title / folder and glyph as the app list shows them.
    pub name: String,
    pub sub: String,
    pub glyph: Option<String>,
    /// Its place (1-based).
    pub place: usize,
    /// The monitor showing it (empty: hidden).
    pub monitor: String,
    pub focused: bool,
    pub snap: Option<u64>,
}

/// What the overview shows (copied into the card's view).
#[derive(Clone, Debug, Default)]
pub struct Ov {
    pub groups: Vec<Group>,
    pub min: Vec<Win>,
    pub run: Vec<Run>,
}

impl Ov {
    pub fn is_empty(&self) -> bool {
        self.groups.is_empty() && self.min.is_empty()
    }

    fn win(&self, addr: &str) -> Option<&Win> {
        self.groups.iter().flat_map(|g| g.ws.iter()).flat_map(|w| w.wins.iter()).chain(self.min.iter()).find(|w| w.address == addr)
    }

    fn has(&self, addr: &str) -> bool {
        self.win(addr).is_some() || self.run.iter().any(|r| r.address == addr)
    }

    /// Workspace boxes without windows (selectable as such).
    fn empty_ws(&self, id: i64) -> bool {
        self.groups.iter().flat_map(|g| g.ws.iter()).any(|w| w.id == id && w.wins.is_empty())
    }
}

/// What the keyboard selection is on.
#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    Win(String),
    Ws(i64),
    Min(String),
}

/// A window being dragged: (address, press x, y, pointer x, y) in card coordinates.
type Drag = (String, f32, f32, f32, f32);

#[derive(Default)]
pub struct State {
    pub ov: Ov,
    pub sel: Option<Target>,
    pub drag: Option<Drag>,
    /// Snapshot key per window address (taken on open, dropped a minute after close: the start
    /// page opened again soon shows the last pictures at once, Take 9 V5).
    snaps: HashMap<String, u64>,
    /// Drops `snaps` a while after the close.
    snaps_drop: Option<calloop::RegistrationToken>,
    /// Terminal identity per address (read on open and for new windows).
    idents: HashMap<String, Option<String>>,
    /// Windows still to snapshot: (address, stable id). One grab at a time keeps the peak low.
    queue: Vec<(String, String)>,
    grabbing: bool,
    open: bool,
    /// Delete pressed once on this window: the next Delete closes it (unsaved work).
    pub armed: Option<String>,
}

impl State {
    pub fn snap_keys(&self) -> impl Iterator<Item = u64> + '_ {
        self.snaps.values().copied()
    }

    /// Terminal identity of a window, if known (read while the panel is open).
    pub fn ident(&self, addr: &str) -> Option<&str> {
        self.idents.get(addr).and_then(|i| i.as_deref())
    }
}

// ---------------------------------------------------------------------------------------------
// Model

/// The panel opened: read everything, snapshot the windows.
pub fn opened(app: &mut App) {
    let st = &mut app.ui.ov;
    st.open = true;
    st.idents.clear();
    st.sel = None;
    st.drag = None;
    st.queue.clear();
    // The last pictures stay until new ones replace them (windows that went drop theirs).
    if let Some(t) = st.snaps_drop.take() {
        app.handle().remove(t);
    }
    let live: std::collections::HashSet<String> = crate::capture::wmlayout::wm_clients(app).into_iter().map(|c| c.address).collect();
    let n = app.ui.ov.snaps.len();
    app.ui.ov.snaps.retain(|a, _| live.contains(a));
    if app.ui.ov.snaps.len() != n {
        app.gc_raw_images();
    }
    refresh(app);
    // The list view shows icons only: no window grabs (cheaper, nothing to wait for); the start
    // page's tiles always show pictures (B-199 step 2).
    if !app.ui.card.start {
        return;
    }
    // Every window (luneo-wm renders hidden ones too, from their surfaces).
    let clients = crate::capture::wmlayout::wm_clients(app);
    // The most recently focused first: they are what the user looks at.
    let mut order: Vec<(i64, String, String)> = clients
        .into_iter()
        // A hidden app is grabbed too: luneo-wm draws its last frame from its surface (B-199
        // step 2: the start page hides the apps it covers and shows them as tiles).
        .filter(|c| !c.stable_id.is_empty())
        .map(|c| (c.focus_history.max(0), c.address, c.stable_id))
        .collect();
    order.sort();
    app.ui.ov.queue = order.into_iter().rev().map(|(_, a, s)| (a, s)).collect();
    next_grab(app);
}

/// The panel closes: no more grabs or updates (the fade still paints what is there).
pub fn closed(app: &mut App) {
    let st = &mut app.ui.ov;
    st.open = false;
    st.queue.clear();
    st.drag = None;
    st.sel = None;
}

/// A still start page (crate::card::shadow) paints while the card is closed: the apps for one
/// paint (no window grabs). True when it built them (`still_done` drops them again).
pub fn still_paint(app: &mut App) -> bool {
    if app.ui.ov.open {
        return false;
    }
    app.ui.ov.open = true;
    refresh_wm(app);
    true
}

pub fn still_done(app: &mut App) {
    app.ui.ov.open = false;
    release(app);
}

/// The card is gone: drop the snapshots (memory goes back to the closed budget).
pub fn release(app: &mut App) {
    let st = &mut app.ui.ov;
    if st.open {
        return;
    }
    st.ov = Ov::default();
    if st.snaps.is_empty() || st.snaps_drop.is_some() {
        return;
    }
    let t = calloop::timer::Timer::from_duration(SNAPS_KEPT);
    app.ui.ov.snaps_drop = app
        .handle()
        .insert_source(t, |_, _, app: &mut App| {
            app.ui.ov.snaps_drop = None;
            if !app.ui.ov.open {
                app.ui.ov.snaps.clear();
                app.gc_raw_images();
            }
            calloop::timer::TimeoutAction::Drop
        })
        .ok();
}

/// How long the start page's pictures outlive its close.
const SNAPS_KEPT: std::time::Duration = std::time::Duration::from_secs(60);

fn next_grab(app: &mut App) {
    if app.ui.ov.grabbing || !app.ui.ov.open {
        return;
    }
    let Some((addr, stable)) = app.ui.ov.queue.pop() else { return };
    app.ui.ov.grabbing = true;
    wl::grab(
        app,
        Source::Window(stable),
        false,
        Box::new(move |app: &mut App, r| {
            app.ui.ov.grabbing = false;
            if app.ui.ov.open
                && let Ok(shot) = r
            {
                let (w, h) = (shot.w.max(1), shot.h.max(1));
                let k = (SNAP_MAX as f32 / w.max(h) as f32).min(1.0);
                let (sw, sh) = (((w as f32 * k).round() as u32).max(1), ((h as f32 * k).round() as u32).max(1));
                let small = if (sw, sh) != (w, h) { crate::capture::agent::resample(&shot, sw, sh) } else { shot };
                let key = app.images.raw(crate::images::Raw { w: small.w, h: small.h, px: small.px });
                if let Some(old) = app.ui.ov.snaps.insert(addr.clone(), key) {
                    let _ = old;
                    app.gc_raw_images();
                }
                refresh(app);
                crate::card::refresh_soon(app);
            }
            next_grab(app);
        }),
    );
}

/// Re-reads windows and workspaces (panel open, luneo-wm changed).
pub fn refresh(app: &mut App) {
    if !app.ui.ov.open {
        return;
    }
    refresh_wm(app);
}

/// On luneo-wm (B-133): a group per monitor, a box per workspace with windows (and the shown
/// one), windows placed as they lie there.
fn refresh_wm(app: &mut App) {
    let wins: Vec<crate::wmc::Window> = app
        .core
        .wm
        .apps
        .iter()
        .filter_map(|id| app.core.wm.windows.iter().find(|w| w.id == *id && crate::pages::is_app_window(w)))
        .cloned()
        .collect();
    let mut run = Vec::new();
    for (i, w) in wins.iter().enumerate() {
        let (name, sub, glyph) = crate::frame::identity(app, w);
        let st = &app.core.wm;
        let view = st.workspaces.iter().find(|s| s.id == w.workspace && s.shown);
        let monitor = match view {
            Some(v) if !w.hidden && w.workspace != 0 => v.output.clone(),
            _ => String::new(),
        };
        let address = crate::wmc::addr(w.id);
        run.push(Run {
            snap: app.ui.ov.snaps.get(&address).copied(),
            address,
            name,
            sub,
            glyph,
            place: i + 1,
            monitor,
            focused: st.focus.0 == w.id && !w.hidden,
        });
    }
    let st = &app.core.wm;
    let new_terms: Vec<(String, i64)> = st
        .windows
        .iter()
        .map(|w| (format!("0x{:x}", w.id), w.pid as i64))
        .filter(|(a, pid)| *pid > 0 && !app.ui.ov.idents.contains_key(a))
        .collect();
    if !new_terms.is_empty() {
        let kids = crate::launch::children();
        for (a, pid) in new_terms {
            let is_term = app.core.wm.windows.iter().any(|w| format!("0x{:x}", w.id) == a && crate::launch::is_terminal(&w.app_id));
            let id = if is_term { crate::launch::identity(&kids, pid) } else { None };
            app.ui.ov.idents.insert(a, id);
        }
    }
    let st = &app.core.wm;
    let ov = &app.ui.ov;
    let icon = |class: &str| {
        let name = app.ui.pal.apps.for_class(class).map(|a| a.icon.clone()).filter(|i| !i.is_empty());
        Some(app.images.icon(name.as_deref().unwrap_or(&class.to_lowercase())))
    };
    // A browser app by its site (browser.rs), else by its app id.
    let class = |w: &crate::wmc::Window| crate::browser::site(app, w).unwrap_or_else(|| w.app_id.clone());
    let output = app.output.clone().unwrap_or_default();
    // Every monitor has its workspaces 1–9 (SPEC 2026-12-16): one group per monitor, in the
    // order their strips lie (top to bottom).
    let group_of = |isl: &crate::wmc::Workspace| if isl.output.is_empty() { output.clone() } else { isl.output.clone() };
    let mut outs: Vec<String> = Vec::new();
    for isl in &st.workspaces {
        let o = group_of(isl);
        if !outs.contains(&o) {
            outs.push(o);
        }
    }
    let cam_y = |o: &str| st.cameras.iter().find(|c| c.0 == o).map_or(i32::MAX, |c| c.2);
    outs.sort_by_key(|o| cam_y(o));
    let mut groups = Vec::new();
    for out in outs {
        let (ow, oh) = app.output_size(Some(&out)).or_else(|| app.output_size(None)).unwrap_or((16.0, 9.0));
        let mut ws = Vec::new();
        // A monitor's view (B-199: one per monitor).
        let mut mine_isl: Vec<&crate::wmc::Workspace> = st.workspaces.iter().filter(|i| group_of(i) == out && i.shown).collect();
        mine_isl.sort_by_key(|i| i.slot);
        for isl in mine_isl {
            let mine: Vec<&crate::wmc::Window> = st.windows.iter().filter(|w| w.workspace == isl.id && !w.hidden).collect();
            // The workspace's extent: its windows' rectangles.
            let (mut x0, mut y0, mut x1, mut y1) = (i32::MAX, i32::MAX, i32::MIN, i32::MIN);
            for w in &mine {
                x0 = x0.min(w.place.0);
                y0 = y0.min(w.place.1);
                x1 = x1.max(w.place.0 + w.place.2);
                y1 = y1.max(w.place.1 + w.place.3);
            }
            let (bw, bh) = ((x1 - x0).max(1) as f32, (y1 - y0).max(1) as f32);
            // Fit the workspace into the monitor's aspect, centred.
            let s = (ow / bw).min(oh / bh);
            let (ox, oy) = ((ow - bw * s) / 2.0 / ow, (oh - bh * s) / 2.0 / oh);
            let mut wins: Vec<Win> = mine
                .iter()
                .map(|w| {
                    let addr = format!("0x{:x}", w.id);
                    let rect = [
                        ox + (w.place.0 - x0) as f32 * s / ow,
                        oy + (w.place.1 - y0) as f32 * s / oh,
                        w.place.2 as f32 * s / ow,
                        w.place.3 as f32 * s / oh,
                    ];
                    Win {
                        ident: ov.idents.get(&addr).cloned().flatten(),
                        snap: ov.snaps.get(&addr).copied(),
                        address: addr,
                        class: class(w),
                        title: w.title.clone(),
                        icon: icon(&w.app_id),
                        rect,
                        floating: false,
                        focused: st.focus.0 == w.id,
                        ws: isl.id.to_string(),
                    }
                })
                .collect();
            wins.sort_by(|a, b| (a.rect[1], a.rect[0]).partial_cmp(&(b.rect[1], b.rect[0])).unwrap_or(std::cmp::Ordering::Equal));
            let active = st.focus.1 == isl.id;
            ws.push(Ws { id: isl.id as i64, key: String::new(), named: false, label: String::new(), active, focused: active, new: false, wins });
        }
        if !ws.is_empty() {
            groups.push(Group { monitor: out, aspect: ow / oh.max(1.0), ws });
        }
    }
    // Hidden apps (no monitor shows them), in place order.
    let min: Vec<Win> = st
        .apps
        .iter()
        .filter_map(|id| st.windows.iter().find(|w| w.id == *id && w.hidden))
        .map(|w| {
            let address = crate::wmc::addr(w.id);
            Win {
                ident: ov.idents.get(&address).cloned().flatten(),
                snap: ov.snaps.get(&address).copied(),
                address,
                class: class(w),
                title: w.title.clone(),
                icon: icon(&w.app_id),
                rect: [0.0, 0.0, 1.0, 1.0],
                floating: w.floating,
                focused: false,
                ws: String::new(),
            }
        })
        .collect();
    let ov = Ov { groups, min, run };
    let st = &mut app.ui.ov;
    if let Some(Target::Win(a) | Target::Min(a)) = &st.sel
        && !ov.has(a)
    {
        st.sel = None;
    }
    st.ov = ov;
}

/// Where the keyboard selection starts: the focused window, else the focused workspace.
pub fn first_target(app: &App) -> Option<Target> {
    let ov = &app.ui.ov.ov;
    let all = || ov.groups.iter().flat_map(|g| g.ws.iter());
    if let Some(w) = all().flat_map(|w| w.wins.iter()).find(|w| w.focused) {
        return Some(Target::Win(w.address.clone()));
    }
    if let Some(w) = all().find(|w| w.focused) {
        return Some(match w.wins.first() {
            Some(x) => Target::Win(x.address.clone()),
            None => Target::Ws(w.id),
        });
    }
    all().find_map(|w| w.wins.first()).map(|x| Target::Win(x.address.clone())).or_else(|| ov.min.first().map(|w| Target::Min(w.address.clone())))
}

// ---------------------------------------------------------------------------------------------
// Paint

const GAP: f32 = 12.0;

/// A tile of the start page's "Running" grid: picture area over a line with glyph, name, place.
const RUN_META: f32 = 44.0;
const RUN_MIN_W: f32 = 230.0;

/// The start page's "Running" grid (B-199 step 2): every app in place order as a tile with its
/// last picture (snapshot), glyph, name, what it shows and its place. Shown apps are `OvWin`,
/// hidden ones `OvMin` (both bring the app here). Returns the height used.
#[allow(clippy::too_many_arguments)]
pub fn paint_grid(app: &App, c: &mut Canvas, t: &Theme, ov: &Ov, sel: Option<&Target>, x: f32, y: f32, w: f32, max_h: f32, hits: &mut Hits) -> f32 {
    if ov.run.is_empty() {
        let f = panel::ui(t, t.fs_small, false);
        c.text(x, y + 14.0, "Nothing running · type to start something", f, t.faint);
        return 28.0;
    }
    let cols = ((w + GAP) / (RUN_MIN_W + GAP)).floor().clamp(1.0, 4.0);
    let tw = ((w - (cols - 1.0) * GAP) / cols).floor();
    let pic_h = (tw * 0.56).round();
    let th = pic_h + RUN_META;
    let rows_fit = ((max_h + GAP) / (th + GAP)).floor().max(1.0) as usize;
    let per = cols as usize;
    let room = rows_fit * per;
    let shown = if ov.run.len() > room { room.saturating_sub(1) } else { ov.run.len() };
    let r = (t.radius * 0.8).clamp(4.0, 12.0);
    let nf = panel::ui(t, t.fs_body, true);
    let sf = panel::ui(t, t.fs_small, false);
    let pf = panel::num(t, t.fs_small, false);
    let mut bottom = y;
    for (i, a) in ov.run.iter().take(shown).enumerate() {
        let (cx, cy) = (x + (i % per) as f32 * (tw + GAP), y + (i / per) as f32 * (th + GAP));
        let target = if a.monitor.is_empty() { Target::Min(a.address.clone()) } else { Target::Win(a.address.clone()) };
        let is_sel = sel == Some(&target);
        c.rrect(cx, cy, tw, th, r, t.surface_2);
        let edge = if is_sel { t.accent } else if a.focused { t.line_strong } else { t.line };
        c.border(cx, cy, tw, th, r, if is_sel { 2.0 } else { t.border.max(1.0) }, edge);
        // Picture: the snapshot, else the glyph large on a calm field.
        let (px, py, pw, ph) = (cx + 4.0, cy + 4.0, tw - 8.0, pic_h - 4.0);
        c.rrect(px, py, pw, ph, (r - 3.0).max(2.0), t.surface_hi);
        if !a.snap.is_some_and(|k| c.image(px, py, pw, ph, (r - 3.0).max(2.0), k)) {
            let g = (ph * 0.36).clamp(24.0, 64.0);
            crate::frame::tile(app, c, t, px + (pw - g) / 2.0, py + (ph - g) / 2.0, g, a.glyph.as_deref(), &a.name);
        }
        // Meta line: glyph, name over what it shows / where, the place.
        let my = cy + pic_h + RUN_META / 2.0;
        crate::frame::tile(app, c, t, cx + 10.0, my - 12.0, 24.0, a.glyph.as_deref(), &a.name);
        let place = if a.place <= 9 { a.place.to_string() } else { String::new() };
        let plw = if place.is_empty() { 0.0 } else { c.measure(&place, pf) + 14.0 };
        let tx = cx + 44.0;
        let tmax = (tw - 44.0 - plw - 8.0).max(20.0);
        let name = panel::fit(c, &a.name, nf, tmax);
        c.text(tx, my - 8.0, &name, nf, t.text);
        let sub = if a.monitor.is_empty() { a.sub.clone() } else if a.sub.is_empty() { format!("on {}", a.monitor) } else { format!("on {} · {}", a.monitor, a.sub) };
        let sub = panel::fit(c, &sub, sf, tmax);
        c.text(tx, my + 9.0, &sub, sf, t.muted);
        if !place.is_empty() {
            c.text(cx + tw - plw + 2.0, my, &place, pf, t.faint);
        }
        hits.push(cx, cy, tw, th, if a.monitor.is_empty() { Hit::OvMin(a.address.clone()) } else { Hit::OvWin(a.address.clone()) });
        bottom = cy + th;
    }
    if shown < ov.run.len() {
        let i = shown;
        let (cx, cy) = (x + (i % per) as f32 * (tw + GAP), y + (i / per) as f32 * (th + GAP));
        c.border(cx, cy, tw, th, r, t.border.max(1.0), t.line);
        let more = format!("+ {} more · type to find", ov.run.len() - shown);
        let mw = c.measure(&more, sf);
        c.text(cx + (tw - mw) / 2.0, cy + th / 2.0, &more, sf, t.muted);
        bottom = cy + th;
    }
    bottom - y
}


// ---------------------------------------------------------------------------------------------
// Input

fn run(app: &mut App, name: &str, params: serde_json::Value) -> Result<String, String> {
    crate::actions::run(app, Call { name: name.into(), params }, false, true, true).map(|r| r.effect).map_err(|e| e.message)
}

fn note(app: &mut App, r: Result<String, String>) {
    match r {
        Ok(s) => palette::set_note(app, s, false),
        Err(e) => palette::set_note(app, e, true),
    }
}

/// Switches to an app (a hidden one comes onto the active monitor) and closes the panel.
fn activate(app: &mut App, t: &Target) {
    // Focusing needs the keyboard back from the card first.
    let (name, params) = match t {
        Target::Win(a) => ("window.focus", json!({ "address": a })),
        Target::Min(a) => ("app.show", json!({ "address": a })),
        Target::Ws(id) => {
            let st = &app.core.wm;
            let Some(w) = st.apps.iter().copied().find(|a| st.windows.iter().any(|w| w.id == *a && w.workspace as i64 == *id)) else { return };
            ("window.focus", json!({ "address": crate::wmc::addr(w) }))
        }
    };
    // A dry run first: a window that is gone keeps the panel open with the reason.
    if let Err(e) = crate::actions::run(app, Call { name: name.into(), params: params.clone() }, true, false, false) {
        note(app, Err(e.message));
        return;
    }
    crate::card::close_then(app, Call { name: name.into(), params });
}

/// Moves an app onto the monitor whose view is `target` (an id; stays in the panel).
fn move_to(app: &mut App, addr: &str, target: String) {
    let same = app.ui.ov.ov.win(addr).is_some_and(|w| w.ws == target);
    let Some(out) = app.core.wm.workspaces.iter().find(|v| v.id.to_string() == target).map(|v| v.output.clone()) else { return };
    if same {
        return;
    }
    let r = run(app, "app.monitor", json!({ "address": addr, "monitor": out }));
    note(app, r.map(|_| format!("moved to {out}")));
    refresh(app);
}

/// A digit: the app takes that place in the list.
fn to_place(app: &mut App, addr: &str, n: u32) {
    let r = run(app, "app.place", json!({ "address": addr, "place": n }));
    note(app, r.map(|_| format!("place {n}")));
    refresh(app);
}

fn close_window(app: &mut App, addr: &str) {
    let r = run(app, "window.close", json!({ "address": addr }));
    note(app, r.map(|_| "closed".to_string()));
}

/// Tab: the window's menu in the main area.
fn menu(app: &mut App, addr: &str, minimized: bool) {
    let Some(w) = app.ui.ov.ov.win(addr).cloned() else { return };
    let mut items: Vec<(String, Call)> = Vec::new();
    let call = |n: &str, p: serde_json::Value| Call { name: n.into(), params: p };
    if minimized {
        items.push(("Show here".into(), call("app.show", json!({ "address": addr }))));
    } else {
        items.push(("Switch to it".into(), call("window.focus", json!({ "address": addr }))));
    }
    items.push(("Beside the focused app".into(), call("app.show", json!({ "address": addr, "beside": true }))));
    // The other monitors.
    for g in &app.ui.ov.ov.groups {
        if let Some(v) = g.ws.iter().find(|x| x.active || !x.wins.is_empty())
            && v.id.to_string() != w.ws
        {
            items.push((format!("Show on {}", g.monitor), call("app.monitor", json!({ "address": addr, "monitor": g.monitor }))));
        }
    }
    items.push(("Close".into(), call("window.close", json!({ "address": addr }))));
    palette::open_sub(app, w.caption(), items);
}

/// Keys while the selection is in the overview. True: handled.
pub fn key(app: &mut App, k: &KeyIn) -> bool {
    if k.sym != Keysym::Delete && app.ui.ov.armed.take().is_some() {
        crate::card::refresh(app);
    }
    let cur = app.ui.ov.sel.clone().or_else(|| first_target(app));
    let set_area = |app: &mut App, a: Area| {
        if let Some(p) = app.ui.pal.open.as_mut() {
            p.area = a;
        }
    };
    let Some(cur) = cur else {
        // Nothing to select: back to the list.
        set_area(app, Area::Main);
        return k.sym == Keysym::Up;
    };
    app.ui.ov.sel = Some(cur.clone());
    let digit = k.text.as_deref().and_then(|s| s.chars().next()).and_then(|ch| ch.to_digit(10)).filter(|_| !k.ctrl && !k.alt);
    if let Some(d) = digit {
        if let Target::Win(a) | Target::Min(a) = &cur
            && d > 0
        {
            let a = a.clone();
            to_place(app, &a, d);
        }
        return true;
    }
    match k.sym {
        Keysym::Left | Keysym::Right | Keysym::Up | Keysym::Down => {
            if let Some(n) = neighbour(app, &cur, k.sym) {
                app.ui.ov.sel = Some(n);
            } else {
                match k.sym {
                    // Below the workspaces: the notifications (else back to the search).
                    Keysym::Down
                        if crate::ui::feed_len(app) > 0
                            && !app.ui.pal.open.as_deref().is_some_and(|p| crate::palette::chat_page(app, p)) =>
                    {
                        set_area(app, Area::Right);
                        app.ui.ov.sel = None;
                        app.ui.agent_sel = None;
                        app.ui.sel = Some(0);
                    }
                    Keysym::Down | Keysym::Up => {
                        set_area(app, Area::Main);
                        app.ui.ov.sel = None;
                    }
                    Keysym::Right => {
                        set_area(app, Area::Right);
                        app.ui.ov.sel = None;
                        crate::card::first_feed(app);
                    }
                    _ => {}
                }
            }
        }
        Keysym::Return | Keysym::KP_Enter => activate(app, &cur),
        Keysym::Tab => match &cur {
            Target::Win(a) => menu(app, &a.clone(), false),
            Target::Min(a) => menu(app, &a.clone(), true),
            Target::Ws(_) => {}
        },
        Keysym::Delete => {
            if let Target::Win(a) | Target::Min(a) = &cur {
                let a = a.clone();
                if app.ui.ov.armed.as_deref() == Some(a.as_str()) {
                    app.ui.ov.armed = None;
                    close_window(app, &a);
                } else {
                    app.ui.ov.armed = Some(a);
                    crate::card::refresh(app);
                }
                return true;
            }
        }
        Keysym::Escape => crate::card::close(app),
        _ => return false,
    }
    true
}

/// The selectable target nearest to `cur` in direction `dir`, from the last paint's regions.
fn neighbour(app: &App, cur: &Target, dir: Keysym) -> Option<Target> {
    let hits = app.hits(&Role::Card)?;
    let ov = &app.ui.ov.ov;
    let targets: Vec<(Target, [f32; 4])> = hits
        .regions()
        .iter()
        .filter_map(|(r, h)| match h {
            Hit::OvWin(a) => Some((Target::Win(a.clone()), *r)),
            Hit::OvMin(a) => Some((Target::Min(a.clone()), *r)),
            Hit::Workspace(id) if ov.empty_ws(*id) => Some((Target::Ws(*id), *r)),
            _ => None,
        })
        .collect();
    let (_, r0) = targets.iter().find(|(t, _)| t == cur)?;
    let c0 = (r0[0] + r0[2] / 2.0, r0[1] + r0[3] / 2.0);
    targets
        .iter()
        .filter(|(t, _)| t != cur)
        .filter_map(|(t, r)| {
            let c = (r[0] + r[2] / 2.0, r[1] + r[3] / 2.0);
            let (dx, dy) = (c.0 - c0.0, c.1 - c0.1);
            let (along, across) = match dir {
                Keysym::Right => (dx, dy),
                Keysym::Left => (-dx, dy),
                Keysym::Down => (dy, dx),
                _ => (-dy, dx),
            };
            (along > 1.0).then_some((along + 2.0 * across.abs(), t.clone()))
        })
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, t)| t)
}

/// A click on a window: starts a possible drag (a click without moving switches to it).
pub fn press(app: &mut App, addr: String, x: f32, y: f32) {
    // No keyboard selection: the pointer is the marker (two outlines looked like two picks).
    app.ui.ov.drag = Some((addr, x, y, x, y));
}

pub fn click_min(app: &mut App, addr: String) {
    activate(app, &Target::Min(addr));
}

pub fn dragging(app: &App) -> bool {
    app.ui.ov.drag.is_some()
}

pub fn drag_motion(app: &mut App, x: f32, y: f32) {
    if let Some(d) = app.ui.ov.drag.as_mut() {
        d.3 = x;
        d.4 = y;
    }
}

/// Release: a click switches to the window, a drop onto a workspace box moves it there.
pub fn drag_end(app: &mut App, x: f32, y: f32) {
    let Some((addr, px, py, _, _)) = app.ui.ov.drag.take() else { return };
    if (x - px).abs() < 4.0 && (y - py).abs() < 4.0 {
        activate(app, &Target::Win(addr));
        return;
    }
    let target = app.hits(&Role::Card).and_then(|h| {
        h.regions().iter().rev().find_map(|(r, hit)| match hit {
            Hit::Workspace(id) if x >= r[0] && y >= r[1] && x < r[0] + r[2] && y < r[1] + r[3] => Some(*id),
            _ => None,
        })
    });
    if let Some(id) = target {
        move_to(app, &addr, id.to_string());
    }
}

/// State for `introspect`.
pub fn state(app: &App) -> serde_json::Value {
    let st = &app.ui.ov;
    let win = |w: &Win| json!({ "address": w.address, "class": w.class, "caption": w.caption(), "snapshot": w.snap.is_some(), "ws": w.ws });
    json!({
        "open": st.open,
        "groups": st.ov.groups.iter().map(|g| json!({
            "monitor": g.monitor,
            "workspaces": g.ws.iter().map(|w| json!({ "id": w.id, "active": w.active, "windows": w.wins.iter().map(win).collect::<Vec<_>>() })).collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
        "minimized": st.ov.min.iter().map(win).collect::<Vec<_>>(),
        "selected": format!("{:?}", st.sel),
        "pending_snapshots": st.queue.len(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ws(id: i64, n: usize) -> Ws {
        let w = Win {
            address: format!("0x{id}{n}"),
            class: "kitty".into(),
            title: "t".into(),
            ident: None,
            icon: None,
            snap: None,
            rect: [0.0, 0.0, 1.0, 1.0],
            floating: false,
            focused: false,
            ws: id.to_string(),
        };
        Ws { id, key: id.to_string(), label: String::new(), named: false, active: false, focused: false, new: false, wins: vec![w; n] }
    }

    #[test]
    fn caption_prefers_identity() {
        let mut w = ws(1, 1).wins.remove(0);
        assert_eq!(w.caption(), "t");
        w.ident = Some("Claude Code · ~/p".into());
        assert_eq!(w.caption(), "Claude Code · ~/p");
    }
}
