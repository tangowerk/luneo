//! Workspaces + windows overview in the panel (M11b, SPEC 2026-12-05): the dashboard's main area
//! shows the workspaces that have windows plus the visible ones, grouped by monitor left to
//! right, each as a box in its monitor's shape with the windows as rectangles (a snapshot taken
//! once when the panel opens, icon + title until it arrives), and the minimized windows below.
//! Terminals show what they work on (the directory, "Claude Code · dir"; B-012).
//!
//! Keys while the selection is in the overview: arrows move between windows (and empty visible
//! workspaces), Enter switches to it, Tab opens its menu, Delete closes it, a digit moves it to
//! that workspace (0 = 10). A window can be dragged onto another workspace box.

use std::collections::HashMap;

use luneo_proto::Call;
use luneo_render::{Canvas, Rgba};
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
    /// The label is an island's project (B-128).
    pub island: bool,
    /// Visible on its monitor.
    pub active: bool,
    /// Visible on the focused monitor.
    pub focused: bool,
    pub wins: Vec<Win>,
}

#[derive(Clone, Debug)]
pub struct Group {
    pub monitor: String,
    /// The next workspace this monitor can open (drop target "new workspace").
    pub free: Option<i64>,
    /// Logical width / height.
    pub aspect: f32,
    pub ws: Vec<Ws>,
}

/// What the overview shows (copied into the card's view).
#[derive(Clone, Debug, Default)]
pub struct Ov {
    pub groups: Vec<Group>,
    pub min: Vec<Win>,
}

impl Ov {
    pub fn is_empty(&self) -> bool {
        self.groups.is_empty() && self.min.is_empty()
    }

    fn win(&self, addr: &str) -> Option<&Win> {
        self.groups.iter().flat_map(|g| g.ws.iter()).flat_map(|w| w.wins.iter()).chain(self.min.iter()).find(|w| w.address == addr)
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
    /// Snapshot key per window address (taken on open, dropped on close).
    snaps: HashMap<String, u64>,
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
    if !st.snaps.is_empty() {
        st.snaps.clear();
        app.gc_raw_images();
    }
    refresh(app);
    // The list view shows icons only: no window grabs (cheaper, nothing to wait for).
    if !app.core.config.panel.window_previews {
        return;
    }
    // luneo-wm: every window (luneo-wm renders hidden ones too, from their surfaces).
    let on_wm = crate::wmc::on(app);
    let clients = if on_wm {
        crate::capture::wmlayout::wm_clients(app)
    } else {
        let Some(h) = app.core.hypr.as_ref().filter(|h| h.connected) else { return };
        let Ok(clients) = h.clients() else { return };
        clients
    };
    // Windows on the focused monitor's visible workspace first: they are what the user looks at.
    let mut order: Vec<(i64, String, String)> = clients
        .into_iter()
        .filter(|c| on_wm || (c.mapped && !c.hidden))
        // A minimized window on luneo-wm isn't in the space: no grab (its snapshot is the one
        // taken when it was minimized).
        .filter(|c| !on_wm || !crate::wmc::minimized(&app.core.wm, &c.address))
        .filter(|c| !c.stable_id.is_empty() && (on_wm || c.workspace.id > 0 || c.workspace.name == crate::minimize::WS))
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

/// The card is gone: drop the snapshots (memory goes back to the closed budget).
pub fn release(app: &mut App) {
    let st = &mut app.ui.ov;
    if st.open {
        return;
    }
    st.snaps.clear();
    st.ov = Ov::default();
    app.gc_raw_images();
}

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

/// Re-reads windows and workspaces (panel open, Hyprland changed).
pub fn refresh(app: &mut App) {
    if !app.ui.ov.open {
        return;
    }
    if crate::wmc::on(app) {
        refresh_wm(app);
        return;
    }
    let Some(h) = app.core.hypr.as_ref().filter(|h| h.connected) else { return };
    let Ok(clients) = h.clients() else { return };
    let m = &h.model;
    let active_addr = m.active_window.as_ref().map(|w| w.address.clone());
    // Terminal identities for windows not seen yet (the process tree is read once for all).
    let new_terms: Vec<(String, i64)> = clients
        .iter()
        .filter(|c| c.pid > 0 && crate::launch::is_terminal(&c.class) && !app.ui.ov.idents.contains_key(&c.address))
        .map(|c| (c.address.clone(), c.pid))
        .collect();
    if !new_terms.is_empty() {
        let kids = crate::launch::children();
        for (a, pid) in new_terms {
            let id = crate::launch::identity(&kids, pid);
            app.ui.ov.idents.insert(a, id);
        }
    }
    let st = &app.ui.ov;
    let icon = |class: &str| {
        let name = app.ui.pal.apps.for_class(class).map(|a| a.icon.clone()).filter(|i| !i.is_empty());
        Some(app.images.icon(name.as_deref().unwrap_or(&class.to_lowercase())))
    };
    let make = |c: &crate::wintypes::Client, mon: Option<&crate::wintypes::Monitor>| {
        let rect = match mon {
            Some(mo) => {
                let s = if mo.scale > 0.0 { mo.scale } else { 1.0 };
                let (lw, lh) = ((mo.width as f64 / s).max(1.0), (mo.height as f64 / s).max(1.0));
                let fx = |v: i64, o: i64, l: f64| (((v - o) as f64) / l).clamp(0.0, 1.0) as f32;
                let x = fx(c.at.0, mo.x, lw);
                let y = fx(c.at.1, mo.y, lh);
                [x, y, ((c.size.0 as f64 / lw) as f32).min(1.0 - x), ((c.size.1 as f64 / lh) as f32).min(1.0 - y)]
            }
            None => [0.0, 0.0, 1.0, 1.0],
        };
        Win {
            address: c.address.clone(),
            class: c.class.clone(),
            title: c.title.clone(),
            ident: st.idents.get(&c.address).cloned().flatten(),
            icon: icon(&c.class),
            snap: st.snaps.get(&c.address).copied(),
            rect,
            floating: c.floating,
            focused: active_addr.as_deref() == Some(c.address.as_str()),
            ws: if c.workspace.id > 0 { c.workspace.id.to_string() } else { c.workspace.name.clone() },
        }
    };
    let mut mons: Vec<&crate::wintypes::Monitor> = m.monitors.iter().filter(|mo| !crate::capture::testmon::is_test(&mo.name)).collect();
    mons.sort_by_key(|mo| (mo.x, mo.y));
    let mut groups = Vec::new();
    for mo in mons {
        let focused_mon = m.focused_monitor.as_deref() == Some(mo.name.as_str());
        let s = if mo.scale > 0.0 { mo.scale } else { 1.0 };
        let aspect = ((mo.width as f64 / s) / (mo.height as f64 / s).max(1.0)) as f32;
        let mut ids: Vec<(i64, String)> = m
            .workspaces
            .iter()
            .filter(|w| w.monitor == mo.name && w.id > 0)
            .filter(|w| w.windows > 0 || w.id == mo.active_workspace.id)
            .map(|w| (w.id, w.name.clone()))
            .collect();
        if mo.active_workspace.id > 0 && !ids.iter().any(|(i, _)| *i == mo.active_workspace.id) {
            // A new, empty workspace may not be in j/workspaces yet.
            ids.push((mo.active_workspace.id, mo.active_workspace.id.to_string()));
        }
        ids.sort();
        let ws: Vec<Ws> = ids
            .into_iter()
            .map(|(id, name)| {
                let mut wins: Vec<Win> =
                    clients.iter().filter(|c| c.mapped && !c.hidden && c.workspace.id == id).map(|c| make(c, Some(mo))).collect();
                // Tiled first, floating on top; within each top to bottom, left to right.
                wins.sort_by(|a, b| (a.floating, a.rect[1], a.rect[0]).partial_cmp(&(b.floating, b.rect[1], b.rect[0])).unwrap_or(std::cmp::Ordering::Equal));
                let active = id == mo.active_workspace.id;
                let mut label = if name == id.to_string() { String::new() } else { name };
                let mut island = false;
                if label.is_empty() && crate::islands::on(app) {
                    label = crate::islands::name(wins.iter().filter_map(|w| w.ident.as_deref())).unwrap_or_default();
                    island = !label.is_empty();
                }
                Ws { id, key: crate::wsmap::key(app, id), label, island, active, focused: active && focused_mon, wins }
            })
            .collect();
        if !ws.is_empty() {
            groups.push(Group { monitor: mo.name.clone(), free: crate::wsmap::free_id(app, &mo.name), aspect, ws });
        }
    }
    let mut min: Vec<Win> = Vec::new();
    for mm in &app.ui.min.list {
        if let Some(c) = clients.iter().find(|c| c.address == mm.address) {
            let mut w = make(c, None);
            w.ws = mm.from.clone();
            w.snap = w.snap.or(mm.snap);
            min.push(w);
        }
    }
    let ov = Ov { groups, min };
    // A selection whose window went away falls back to the focused window.
    let st = &mut app.ui.ov;
    if let Some(Target::Win(a) | Target::Min(a)) = &st.sel
        && ov.win(a).is_none()
    {
        st.sel = None;
    }
    st.ov = ov;
}

/// On luneo-wm (B-133): one group, a box per island, windows placed as they lie on the island.
fn refresh_wm(app: &mut App) {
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
    let output = app.output.clone().unwrap_or_default();
    let (ow, oh) = app.output_size(None).unwrap_or((16.0, 9.0));
    let mut ws = Vec::new();
    for isl in &st.islands {
        let mine: Vec<&crate::wmc::Window> = st.windows.iter().filter(|w| w.island == isl.id && !w.minimized).collect();
        // The island's extent: its windows' rectangles.
        let (mut x0, mut y0, mut x1, mut y1) = (i32::MAX, i32::MAX, i32::MIN, i32::MIN);
        for w in &mine {
            x0 = x0.min(w.place.0);
            y0 = y0.min(w.place.1);
            x1 = x1.max(w.place.0 + w.place.2);
            y1 = y1.max(w.place.1 + w.place.3);
        }
        let (bw, bh) = ((x1 - x0).max(1) as f32, (y1 - y0).max(1) as f32);
        // Fit the island into the monitor's aspect, centred.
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
                    class: w.app_id.clone(),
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
        let label = if isl.name.starts_with('#') { String::new() } else { isl.name.clone() };
        ws.push(Ws { id: isl.id as i64, key: isl.index.to_string(), island: !label.is_empty(), label, active, focused: active, wins });
    }
    let groups = if ws.is_empty() { Vec::new() } else { vec![Group { monitor: output, free: None, aspect: ow / oh.max(1.0), ws }] };
    // Minimized windows: the side column, newest first (crate::minimize keeps the order).
    let min: Vec<Win> = app
        .ui
        .min
        .list
        .iter()
        .filter_map(|m| {
            let w = st.windows.iter().find(|w| crate::isleworld::addr(w.id) == m.address)?;
            Some(Win {
                ident: ov.idents.get(&m.address).cloned().flatten(),
                snap: m.snap.or_else(|| ov.snaps.get(&m.address).copied()),
                address: m.address.clone(),
                class: w.app_id.clone(),
                title: w.title.clone(),
                icon: icon(&w.app_id),
                rect: [0.0, 0.0, 1.0, 1.0],
                floating: w.floating,
                focused: false,
                ws: m.from.clone(),
            })
        })
        .collect();
    let ov = Ov { groups, min };
    let st = &mut app.ui.ov;
    if let Some(Target::Win(a) | Target::Min(a)) = &st.sel
        && ov.win(a).is_none()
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

const HD: f32 = 20.0;
const GAP: f32 = 12.0;
const MON: f32 = 22.0;
const MIN_H: f32 = 46.0;
const BH_MAX: f32 = 260.0;

fn per_row(w: f32, bw: f32) -> usize {
    (((w + GAP) / (bw + GAP)).floor() as usize).max(1)
}

fn box_w(g: &Group, w: f32, bh: f32) -> f32 {
    (bh * g.aspect).min(w)
}

/// Where everything goes: box height, monitor labels (x, y, w) and boxes (group, workspace,
/// x, y, w); the y below.
struct Place {
    bh: f32,
    labels: Vec<(f32, f32, f32)>,
    boxes: Vec<(usize, usize, f32, f32, f32)>,
    end: f32,
}

/// Monitors side by side when every monitor's boxes fit one row, else stacked; the larger boxes
/// win. Box height is capped so everything fits `max_h`.
fn place(ov: &Ov, x: f32, y: f32, w: f32, max_h: f32) -> Place {
    let min_h = if ov.min.is_empty() { 0.0 } else { MON + MIN_H + GAP };
    let ng = ov.groups.len();
    // Side by side: width is linear in the box height.
    let units: f32 = ov.groups.iter().map(|g| g.ws.len() as f32 * g.aspect).sum();
    let gaps: f32 = ov.groups.iter().map(|g| g.ws.len().saturating_sub(1) as f32 * GAP).sum::<f32>() + ng.saturating_sub(1) as f32 * 2.0 * GAP;
    let row_bh = ((w - gaps) / units.max(0.01)).min(BH_MAX).min(max_h - min_h - MON - HD - GAP);
    let stack_h = |bh: f32| -> f32 {
        ov.groups
            .iter()
            .map(|g| {
                let rows = g.ws.len().div_ceil(per_row(w, box_w(g, w, bh)));
                MON + rows as f32 * (HD + bh) + rows.saturating_sub(1) as f32 * GAP + GAP
            })
            .sum::<f32>()
            + min_h
    };
    let mut stack_bh = BH_MAX;
    while stack_bh > 36.0 && stack_h(stack_bh) > max_h {
        stack_bh -= 4.0;
    }
    let mut p = Place { bh: 0.0, labels: Vec::new(), boxes: Vec::new(), end: y };
    if ng > 0 && row_bh >= stack_bh && row_bh >= 36.0 {
        p.bh = row_bh.floor();
        let mut gx = x;
        for (gi, g) in ov.groups.iter().enumerate() {
            let bw = box_w(g, w, p.bh);
            let gw = g.ws.len() as f32 * (bw + GAP) - GAP;
            p.labels.push((gx, y, gw));
            for wi in 0..g.ws.len() {
                p.boxes.push((gi, wi, gx + wi as f32 * (bw + GAP), y + MON, bw));
            }
            gx += gw + 2.0 * GAP;
        }
        p.end = y + MON + HD + p.bh + GAP;
    } else {
        p.bh = stack_bh;
        let mut cy = y;
        for (gi, g) in ov.groups.iter().enumerate() {
            p.labels.push((x, cy, w));
            cy += MON;
            let bw = box_w(g, w, p.bh);
            let n = per_row(w, bw);
            for wi in 0..g.ws.len() {
                p.boxes.push((gi, wi, x + (wi % n) as f32 * (bw + GAP), cy + (wi / n) as f32 * (HD + p.bh + GAP), bw));
            }
            let rows = g.ws.len().div_ceil(n);
            cy += rows as f32 * (HD + p.bh) + rows.saturating_sub(1) as f32 * GAP + GAP;
        }
        p.end = cy;
    }
    p
}

/// Paints the overview into (x, y, w) using at most `max_h`; returns the height used.
#[allow(clippy::too_many_arguments)]
pub fn paint(c: &mut Canvas, t: &Theme, ov: &Ov, sel: Option<&Target>, drag: Option<&Drag>, x: f32, y: f32, w: f32, max_h: f32, hits: &mut Hits) -> f32 {
    if ov.is_empty() {
        return 0.0;
    }
    let pl = place(ov, x, y, w, max_h);
    let bh = pl.bh;
    let mf = panel::ui(t, t.fs_label, false);
    let nf = panel::num(t, t.fs_small, false);
    let mon_line = |c: &mut Canvas, lx: f32, ly: f32, lw: f32, s: &str| {
        let l = panel::label(t, s);
        let tw = c.text(lx, ly + MON / 2.0 - 2.0, &l, mf, t.faint);
        c.rect(lx + tw + 8.0, ly + MON / 2.0 - 2.0, (lw - tw - 8.0).max(0.0), t.border.max(1.0), t.line);
    };
    let dragged = drag.filter(|d| (d.3 - d.1).abs() >= 4.0 || (d.4 - d.2).abs() >= 4.0).map(|d| d.0.as_str());
    for (g, &(lx, ly, lw)) in ov.groups.iter().zip(&pl.labels) {
        mon_line(c, lx, ly, lw, &g.monitor);
    }
    // Where the dragged window sits in its box (the miniature keeps the grab offset).
    let mut ghost: Option<(f32, f32, f32, f32)> = None;
    for &(gi, wi, bx, by, bw) in &pl.boxes {
        let ws = &ov.groups[gi].ws[wi];
        {
            // Header: number (name), window count.
            let id = ws.key.clone();
            let idf = panel::num(t, t.fs_body, ws.active);
            let col_id = if ws.focused { t.active } else if ws.active { t.text } else { t.muted };
            let mut hx = bx + 2.0;
            hx += c.text(hx, by + HD / 2.0 - 2.0, &id, idf, col_id);
            if !ws.label.is_empty() {
                let l = panel::fit(c, &ws.label, panel::ui(t, t.fs_small, false), bw * 0.5);
                hx += 6.0 + c.text(hx + 6.0, by + HD / 2.0 - 2.0, &l, panel::ui(t, t.fs_small, false), t.text);
            }
            let cnt = match ws.wins.len() {
                0 => "empty".to_string(),
                1 => "1 window".to_string(),
                k => format!("{k} windows"),
            };
            c.text(hx + 8.0, by + HD / 2.0 - 2.0, &cnt, nf, t.faint);
            if ws.focused && t.ws_underline {
                let iw = c.measure(&id, idf);
                c.rect(bx + 1.0, by + HD - 4.0, iw + 2.0, 2.0, t.active);
            }
            let (ty, r) = (by + HD, (t.radius * 0.5).clamp(2.0, 8.0));
            c.rrect(bx, ty, bw, bh, r, Rgba(255, 255, 255, 8));
            let edge = if dragged.is_some() && drag.is_some_and(|d| d.3 >= bx && d.3 < bx + bw && d.4 >= ty && d.4 < ty + bh) {
                t.accent
            } else if ws.active {
                t.line_strong
            } else {
                t.line
            };
            c.border(bx, ty, bw, bh, r, t.border.max(1.0), edge);
            hits.push(bx, by, bw, HD + bh, Hit::Workspace(ws.id));
            if sel == Some(&Target::Ws(ws.id)) {
                c.border(bx - 3.0, ty - 3.0, bw + 6.0, bh + 6.0, r + 2.0, 2.0, t.accent);
            }
            for win in &ws.wins {
                let (wx, wy) = (bx + 2.0 + win.rect[0] * (bw - 4.0), ty + 2.0 + win.rect[1] * (bh - 4.0));
                let (ww, wh) = ((win.rect[2] * (bw - 4.0) - 2.0).max(6.0), (win.rect[3] * (bh - 4.0) - 2.0).max(6.0));
                let faded = dragged == Some(win.address.as_str());
                if faded {
                    ghost = Some((wx, wy, ww, wh));
                    c.set_alpha(c.alpha() * 0.4);
                }
                window(c, t, win, wx, wy, ww, wh, sel == Some(&Target::Win(win.address.clone())));
                if faded {
                    c.set_alpha(c.alpha() / 0.4);
                }
                hits.push(wx, wy, ww, wh, Hit::OvWin(win.address.clone()));
            }
        }
    }
    let mut cy = pl.end;
    if !ov.min.is_empty() {
        mon_line(c, x, cy, w, "Minimized");
        cy += MON;
        let mut mx = x;
        let tf = panel::ui(t, t.fs_small, false);
        for win in &ov.min {
            let tw = MIN_H * 1.6;
            let label = panel::fit(c, win.caption(), tf, 200.0);
            let from = if win.ws.is_empty() { String::new() } else { format!("from ws {}", win.ws) };
            let cw = tw + 16.0 + c.measure(&label, tf).max(c.measure(&from, nf)) + 10.0;
            if mx + cw > x + w && mx > x {
                break;
            }
            let r = (t.radius * 0.6).min(10.0);
            c.border(mx, cy, cw, MIN_H, r, t.border.max(1.0), t.line);
            if sel == Some(&Target::Min(win.address.clone())) {
                c.border(mx - 3.0, cy - 3.0, cw + 6.0, MIN_H + 6.0, r + 2.0, 2.0, t.accent);
            }
            let (ix, iy, ih) = (mx + 4.0, cy + 4.0, MIN_H - 8.0);
            c.rrect(ix, iy, tw, ih, 3.0, t.surface_hi);
            if !win.snap.is_some_and(|k| c.image(ix, iy, tw, ih, 3.0, k)) {
                panel::app_icon(c, t, ix + (tw - 20.0) / 2.0, iy + (ih - 20.0) / 2.0, 20.0, win.icon, &win.class);
            }
            c.text(ix + tw + 8.0, cy + MIN_H / 2.0 - 8.0, &label, tf, t.text);
            c.text(ix + tw + 8.0, cy + MIN_H / 2.0 + 8.0, &from, nf, t.muted);
            hits.push(mx, cy, cw, MIN_H, Hit::OvMin(win.address.clone()));
            mx += cw + 10.0;
        }
        cy += MIN_H + GAP;
    }
    // The dragged window follows the pointer as a miniature of itself (snapshot, title bar),
    // enlarged when it is tiny, lifted by a shadow.
    if let (Some(d), Some(a), Some((wx, wy, ww, wh))) = (drag, dragged, ghost)
        && let Some(win) = ov.win(a)
    {
        let k = (140.0 / ww).clamp(1.0, 1.8);
        let (gw, gh) = (ww * k, wh * k);
        // Keep the point that was grabbed under the pointer.
        let (ox, oy) = ((d.1 - wx).clamp(0.0, ww) * k, (d.2 - wy).clamp(0.0, wh) * k);
        let (gx, gy) = (d.3 - ox, d.4 - oy);
        c.shadow(gx, gy + 6.0, gw, gh, 4.0, 18.0, Rgba(0, 0, 0, 150));
        c.set_alpha(c.alpha() * 0.92);
        window(c, t, win, gx, gy, gw, gh, false);
        c.set_alpha(c.alpha() / 0.92);
        c.border(gx, gy, gw, gh, 3.0, 2.0, t.accent);
    }
    cy - y
}

// ---------------------------------------------------------------------------------------------
// List view (default since 2026-12-11): one line per workspace, its windows as icon + title chips

const LIST_ROW: f32 = 32.0;
const CHIP_H: f32 = 26.0;
const CHIP_MAX: f32 = 240.0;

/// The key shown for workspace `id` without the app at hand (per monitor: the slot in its block).
fn ws_key(id: i64) -> String {
    let n = (id - 1).rem_euclid(crate::wsmap::STRIDE) + 1;
    if n == 10 { "0".into() } else { n.to_string() }
}

/// A Claude Code session's terminal (its identity names it).
fn is_agent(w: &Win) -> bool {
    w.ident.as_deref().is_some_and(|i| i.starts_with("Claude Code"))
}

/// A chip's caption: a directory shortened to its last part ("Claude Code · ~/projects/luneo"
/// → "Claude Code · luneo"), so what tells two terminals apart survives the width.
fn short_caption(cap: &str) -> String {
    let (head, path) = match cap.rsplit_once(" · ") {
        Some((h, p)) => (Some(h), p),
        None => (None, cap),
    };
    let last = if path.starts_with('/') || path.starts_with("~/") {
        path.trim_end_matches('/').rsplit('/').next().filter(|s| !s.is_empty()).unwrap_or(path)
    } else {
        path
    };
    match head {
        Some(h) => format!("{h} · {last}"),
        None => last.to_string(),
    }
}

/// Width of a window chip: icon, optional agent dot, the caption fitted to `max`.
fn chip_w(c: &mut Canvas, t: &Theme, w: &Win, max: f32) -> (f32, String) {
    let f = panel::ui(t, t.fs_small, false);
    let lead = 8.0 + 16.0 + 6.0 + if is_agent(w) { 12.0 } else { 0.0 };
    let cap = panel::fit(c, &short_caption(w.caption()), f, (max - lead - 9.0).max(24.0));
    (lead + c.measure(&cap, f) + 9.0, cap)
}

fn chip(c: &mut Canvas, t: &Theme, w: &Win, cap: &str, x: f32, y: f32, cw: f32, sel: bool) {
    let r = (t.radius * 0.5).clamp(2.0, 6.0);
    c.rrect(x, y, cw, CHIP_H, r, t.surface);
    c.border(x, y, cw, CHIP_H, r, t.border.max(1.0), if w.focused { t.line_strong } else { t.line });
    if sel {
        c.border(x - 3.0, y - 3.0, cw + 6.0, CHIP_H + 6.0, r + 2.0, 2.0, t.accent);
    }
    let mid = y + CHIP_H / 2.0;
    let mut tx = x + 8.0;
    if is_agent(w) {
        c.rrect(tx, mid - 3.5, 7.0, 7.0, 3.5, t.accent);
        tx += 12.0;
    }
    panel::app_icon(c, t, tx, mid - 8.0, 16.0, w.icon, &w.class);
    tx += 22.0;
    c.text(tx, mid, cap, panel::ui(t, t.fs_small, false), if w.focused { t.text } else { t.muted });
}

/// Column widths of the list view.
const COL_MIN: f32 = 84.0;
const COL_MAX: f32 = 230.0;
const COL_GAP: f32 = 8.0;
/// Header line of a column (its key, name or "empty").
const COL_HD: f32 = 24.0;
/// Window chips shown per column before "+N".
const COL_ROWS: usize = 6;

/// Paints the list view into (x, y, w) using at most `max_h`; returns the height used. Each
/// monitor gets a line of workspace columns (KC 2026-12-12), its windows as chips under the
/// workspace's key, and a "new" column (a click opens it, a drop moves the window there). Hits
/// match the picture view (workspaces, window chips, minimized), so keys, clicks and drags work
/// the same.
#[allow(clippy::too_many_arguments)]
pub fn paint_list(c: &mut Canvas, t: &Theme, ov: &Ov, sel: Option<&Target>, drag: Option<&Drag>, x: f32, y: f32, w: f32, max_h: f32, hits: &mut Hits) -> f32 {
    if ov.is_empty() {
        return 0.0;
    }
    let mf = panel::ui(t, t.fs_label, false);
    let nf = panel::num(t, t.fs_body, false);
    let ef = panel::ui(t, t.fs_small, false);
    let dragged = drag.filter(|d| (d.3 - d.1).abs() >= 4.0 || (d.4 - d.2).abs() >= 4.0).map(|d| d.0.as_str());
    let over = |cx: f32, cy: f32, cw: f32, ch: f32| dragged.is_some() && drag.is_some_and(|d| d.3 >= cx && d.3 < cx + cw && d.4 >= cy && d.4 < cy + ch);
    let r = (t.radius * 0.5).clamp(2.0, 6.0);
    let bottom = y + max_h;
    let mut cy = y;
    let mut ghost: Option<(String, f32)> = None;
    for g in &ov.groups {
        let cols = g.ws.len() + usize::from(g.free.is_some());
        let per_line = (((w + COL_GAP) / (COL_MIN + COL_GAP)).floor() as usize).clamp(1, cols.max(1));
        let col_w = ((w - (per_line as f32 - 1.0) * COL_GAP) / per_line as f32).min(COL_MAX).floor();
        // Rows of chips: the fullest workspace (at least one line, at most COL_ROWS + "+N").
        let most = g.ws.iter().map(|ws| ws.wins.len()).max().unwrap_or(0).clamp(1, COL_ROWS + 1);
        let col_h = COL_HD + most as f32 * (CHIP_H + 4.0) + 4.0;
        let lines = cols.div_ceil(per_line);
        if cy + MON + col_h > bottom {
            break;
        }
        c.text(x, cy + MON / 2.0, &panel::label(t, &g.monitor), mf, t.faint);
        cy += MON;
        for k in 0..cols {
            let (line, pos) = (k / per_line, k % per_line);
            let (bx, by) = (x + pos as f32 * (col_w + COL_GAP), cy + line as f32 * (col_h + COL_GAP));
            if by + col_h > bottom {
                break;
            }
            let Some(ws) = g.ws.get(k) else {
                // The "new workspace" column.
                let Some(id) = g.free else { continue };
                let hot = over(bx, by, col_w, col_h);
                let col = if hot { t.accent } else { t.faint };
                if hot {
                    c.rrect(bx, by, col_w, col_h, r, t.accent.with_alpha(0.12));
                }
                c.border(bx, by, col_w, col_h, r, t.border.max(1.0), if hot { t.accent } else { t.line });
                let s = if dragged.is_some() { format!("+ {}", ws_key(id)) } else { "+ new".to_string() };
                let sw = c.measure(&s, ef);
                c.text(bx + (col_w - sw) / 2.0, by + col_h / 2.0, &s, ef, col);
                hits.push(bx, by, col_w, col_h, Hit::Workspace(id));
                continue;
            };
            let hot = over(bx, by, col_w, col_h);
            if hot {
                c.rrect(bx, by, col_w, col_h, r, t.accent.with_alpha(0.12));
            }
            let edge = if hot { t.accent } else if ws.active { t.line_strong } else { t.line };
            c.border(bx, by, col_w, col_h, r, t.border.max(1.0), edge);
            hits.push(bx, by, col_w, col_h, Hit::Workspace(ws.id));
            // Header: the key (cyan on the focused monitor's visible one), its name or "empty".
            let hy = by + COL_HD / 2.0 + 1.0;
            let kc = if ws.focused { t.active } else if ws.active { t.text } else { t.muted };
            let kw = c.text(bx + 8.0, hy, &ws.key, nf, kc);
            if ws.active && t.ws_underline {
                c.rect(bx + 7.0, hy + 9.0, kw + 2.0, 2.0, if ws.focused { t.active } else { t.line_strong });
            }
            let note = if !ws.label.is_empty() { ws.label.clone() } else if ws.wins.is_empty() { "empty".into() } else { String::new() };
            if !note.is_empty() {
                // An island's project stands out like the agents' (B-128); a plain name stays quiet.
                let (f, col) = if ws.island { (panel::ui(t, t.fs_body, true), t.accent) } else { (ef, t.faint) };
                let l = panel::fit(c, &note, f, col_w - kw - 24.0);
                c.text(bx + 8.0 + kw + 8.0, hy, &l, f, col);
            }
            if sel == Some(&Target::Ws(ws.id)) {
                c.border(bx - 3.0, by - 3.0, col_w + 6.0, col_h + 6.0, r + 2.0, 2.0, t.accent);
            }
            let chip_w_max = col_w - 8.0;
            let mut wy = by + COL_HD;
            for (i, win) in ws.wins.iter().enumerate() {
                if i == COL_ROWS && ws.wins.len() > COL_ROWS + 1 {
                    c.text(bx + 8.0, wy + CHIP_H / 2.0, &format!("+{} more", ws.wins.len() - COL_ROWS), ef, t.muted);
                    break;
                }
                let (_, cap) = chip_w(c, t, win, chip_w_max);
                let faded = dragged == Some(win.address.as_str());
                if faded {
                    ghost = Some((cap.clone(), chip_w_max));
                    c.set_alpha(c.alpha() * 0.4);
                }
                chip(c, t, win, &cap, bx + 4.0, wy, chip_w_max, sel == Some(&Target::Win(win.address.clone())));
                if faded {
                    c.set_alpha(c.alpha() / 0.4);
                }
                hits.push(bx + 4.0, wy, chip_w_max, CHIP_H, Hit::OvWin(win.address.clone()));
                wy += CHIP_H + 4.0;
            }
        }
        cy += lines as f32 * (col_h + COL_GAP) - COL_GAP + 8.0;
    }
    if !ov.min.is_empty() && cy + MON + LIST_ROW <= bottom {
        c.text(x, cy + MON / 2.0, &panel::label(t, "Minimized"), mf, t.faint);
        cy += MON;
        let mid = cy + LIST_ROW / 2.0;
        let mut cx = x;
        for win in &ov.min {
            let (cw, cap) = chip_w(c, t, win, CHIP_MAX);
            if cx + cw > x + w {
                break;
            }
            chip(c, t, win, &cap, cx, mid - CHIP_H / 2.0, cw, sel == Some(&Target::Min(win.address.clone())));
            hits.push(cx, mid - CHIP_H / 2.0, cw, CHIP_H, Hit::OvMin(win.address.clone()));
            cx += cw + 6.0;
        }
        cy += LIST_ROW;
    }
    // The dragged window follows the pointer as its chip.
    if let (Some(d), Some(a), Some((cap, cw))) = (drag, dragged, ghost)
        && let Some(win) = ov.win(a)
    {
        let (gx, gy) = (d.3 - cw / 2.0, d.4 - CHIP_H / 2.0);
        c.shadow(gx, gy + 4.0, cw, CHIP_H, 4.0, 12.0, Rgba(0, 0, 0, 150));
        chip(c, t, win, &cap, gx, gy, cw, false);
        c.border(gx, gy, cw, CHIP_H, 4.0, 2.0, t.accent);
    }
    cy - y
}

/// One window rectangle: snapshot (or icon), a title bar with icon and caption.
#[allow(clippy::too_many_arguments)]
fn window(c: &mut Canvas, t: &Theme, win: &Win, x: f32, y: f32, w: f32, h: f32, sel: bool) {
    let r = 3.0;
    c.rrect(x, y, w, h, r, Rgba(18, 20, 24, 255));
    let shown = win.snap.is_some_and(|k| c.image(x, y, w, h, r, k));
    if !shown {
        let s = (h * 0.4).clamp(10.0, 28.0).min(w * 0.6);
        panel::app_icon(c, t, x + (w - s) / 2.0, y + (h - s) / 2.0 + if h > 40.0 { 6.0 } else { 0.0 }, s, win.icon, &win.class);
    }
    if h >= 30.0 && w >= 48.0 {
        let bar = 16.0_f32.min(h * 0.4);
        c.rrect(x, y, w, bar, r, Rgba(0, 0, 0, 150));
        let mut tx = x + 3.0;
        if w >= 70.0 {
            panel::app_icon(c, t, tx, y + (bar - 11.0) / 2.0, 11.0, win.icon, &win.class);
            tx += 14.0;
        }
        let f = panel::ui(t, 10.5, false);
        let s = panel::fit(c, win.caption(), f, x + w - tx - 3.0);
        c.text(tx, y + bar / 2.0, &s, f, Rgba(216, 216, 216, 255));
    }
    // The active window: a quiet light edge; the accent is the keyboard selection only.
    let edge = if win.focused { Rgba(150, 156, 168, 255) } else { Rgba(44, 48, 57, 255) };
    c.border(x, y, w, h, r, 1.0, edge);
    if sel {
        c.border(x - 3.0, y - 3.0, w + 6.0, h + 6.0, r + 2.0, 2.0, t.accent);
    }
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

/// Switches to a window (or restores a minimized one) and closes the panel.
fn activate(app: &mut App, t: &Target) {
    // Focusing needs the keyboard back from the card first (Hyprland refuses it before).
    let (name, params) = match t {
        Target::Win(a) => ("window.focus", json!({ "address": a })),
        Target::Min(a) => ("window.restore", json!({ "address": a })),
        Target::Ws(id) => ("workspace.focus", json!({ "id": id })),
    };
    // A dry run first: a window that is gone keeps the panel open with the reason.
    if let Err(e) = crate::actions::run(app, Call { name: name.into(), params: params.clone() }, true, false, false) {
        note(app, Err(e.message));
        return;
    }
    crate::card::close_then(app, Call { name: name.into(), params });
}

/// The monitor a window is on (minimized: the focused one), for the keys 1…0 in per-monitor mode.
fn win_monitor(app: &App, addr: &str) -> String {
    let on = app.ui.ov.ov.groups.iter().find(|g| g.ws.iter().any(|w| w.wins.iter().any(|x| x.address == addr)));
    on.map(|g| g.monitor.clone())
        .or_else(|| crate::wmc::active_output(app))
        .unwrap_or_default()
}

/// Moves a window to workspace `id` (stays in the panel).
fn move_to(app: &mut App, addr: &str, id: i64) {
    let same = app.ui.ov.ov.win(addr).is_some_and(|w| w.ws == id.to_string());
    if same {
        return;
    }
    let r = run(app, "window.move", json!({ "address": addr, "workspace": id.to_string() }));
    let k = crate::wsmap::key(app, id);
    note(app, r.map(|_| format!("moved to workspace {k}")));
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
        items.push(("Restore here".into(), call("window.restore", json!({ "address": addr }))));
    } else {
        items.push(("Switch to it".into(), call("window.focus", json!({ "address": addr }))));
        items.push(("Minimize".into(), call("window.minimize", json!({ "address": addr }))));
    }
    // Visible workspaces of the other monitors first, then the numbers.
    for g in &app.ui.ov.ov.groups {
        if let Some(v) = g.ws.iter().find(|x| x.active)
            && v.id.to_string() != w.ws
        {
            items.push((format!("Move to {} (workspace {})", g.monitor, v.key), call("window.move", json!({ "address": addr, "workspace": v.id.to_string() }))));
        }
    }
    let mon = win_monitor(app, addr);
    for slot in 1..=10 {
        let id = crate::wsmap::slot_id(app, &mon, slot);
        if id.to_string() != w.ws {
            let k = crate::wsmap::key(app, id);
            items.push((format!("Move to workspace {k}"), call("window.move", json!({ "address": addr, "workspace": id.to_string() }))));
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
        if let Target::Win(a) | Target::Min(a) = &cur {
            let a = a.clone();
            let id = crate::wsmap::slot_id(app, &win_monitor(app, &a), if d == 0 { 10 } else { d as i64 });
            move_to(app, &a, id);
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
                    Keysym::Down if crate::ui::feed_len(app) > 0 => {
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
        move_to(app, &addr, id);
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
        Ws { id, key: id.to_string(), label: String::new(), island: false, active: false, focused: false, wins: vec![w; n] }
    }

    #[test]
    fn chip_captions_keep_the_last_directory() {
        assert_eq!(short_caption("Claude Code · ~/projects/luneo"), "Claude Code · luneo");
        assert_eq!(short_caption("~/projects/vidlib"), "vidlib");
        assert_eq!(short_caption("~"), "~");
        assert_eq!(short_caption("GTA 6 auf dem PC? Die wilden Port-Projekte"), "GTA 6 auf dem PC? Die wilden Port-Projekte");
        assert_eq!(short_caption("/"), "/");
    }

    #[test]
    fn side_by_side_when_it_fits() {
        let ov = Ov {
            groups: vec![Group { monitor: "DP-2".into(), free: None, aspect: 2.39, ws: vec![ws(6, 3)] }, Group { monitor: "eDP-1".into(), free: None, aspect: 1.6, ws: vec![ws(1, 2)] }],
            min: Vec::new(),
        };
        let p = place(&ov, 0.0, 0.0, 970.0, 500.0);
        assert_eq!(p.labels.len(), 2);
        assert_eq!(p.labels[0].1, p.labels[1].1, "one row");
        assert!(p.bh > 200.0);
        let last = p.boxes.last().unwrap();
        assert!(last.2 + last.4 <= 970.0);
        // Many workspaces: stacked, everything inside the height.
        let many = Ov { groups: vec![Group { monitor: "DP-2".into(), free: None, aspect: 2.39, ws: (6..=10).map(|i| ws(i, 1)).collect() }, Group { monitor: "eDP-1".into(), free: None, aspect: 1.6, ws: (1..=5).map(|i| ws(i, 1)).collect() }], min: Vec::new() };
        let p = place(&many, 0.0, 0.0, 970.0, 500.0);
        assert!(p.labels[1].1 > p.labels[0].1, "stacked");
        assert!(p.end <= 500.0 + 1.0, "{}", p.end);
    }

    #[test]
    fn caption_prefers_identity() {
        let mut w = ws(1, 1).wins.remove(0);
        assert_eq!(w.caption(), "t");
        w.ident = Some("Claude Code · ~/p".into());
        assert_eq!(w.caption(), "Claude Code · ~/p");
    }
}
