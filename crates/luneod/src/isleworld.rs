//! The island canvas on luneo-wm (W3, B-135): what islecanvas draws on Hyprland's layer, here as
//! world surfaces (luneo_world_surface_v1) that luneo-wm places in the world. They move with the
//! camera pixel-exact in flights and on the map; luneod draws each one only when what it shows
//! changes, never per frame.
//!
//! - a column right of each tiled window (crate::islecanvas::draw_column): an agent's state, then
//!   the island's name (a folder chip), git, "+ note", notes and list; anchored to the window, so
//!   it follows relayouts and drags. A grid island has one column right of its grid
//!   (its tiles fill the view: no room beside each); a floating window shows a column only for
//!   an agent, above the windows.
//! - an agent's halo: its own small surface (drawn at quarter resolution, luneo-wm scales it up);
//!   "needs you" breathes by the surface's alpha (8 steps a second, no repaint).
//! - the lines between windows of an island (origins, agents at work).
//! - the sky: three tiled star layers with parallax (the deepest one black) and a nebula per
//!   island (eighth resolution), placed around the island.
//!
//! Clicks on "+ note" or a note open the editor (crate::islenote) over it on the screen.

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::time::{Duration, Instant};

use calloop::RegistrationToken;
use calloop::timer::{TimeoutAction, Timer};
use luneo_render::{Canvas, Rgba};
use serde_json::{Value as Json, json};
use smithay_client_toolkit::dispatch2::Dispatch2;
use smithay_client_toolkit::shell::wlr_layer::{Anchor, KeyboardInteractivity, Layer};
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Connection, QueueHandle};

use crate::agents::Phase;
use crate::app::{App, GlobalData, Input, Role, Spec};
use crate::islecanvas::{GAP, HALO, INFO, Scene, Win};
use crate::panel::Hit;
use crate::wmc::proto::luneo_world_surface_v1::{self as ws, LuneoWorldSurfaceV1 as Obj};

/// z of each kind (luneo_world_surface_v1.set_z): sky ≤ -1000 lies under the map's cards.
const Z_STARS: i32 = -2000;
const Z_NEBULA: i32 = -1500;
const Z_LINES: i32 = -3;
const Z_HALO: i32 = -2;
const Z_COLUMN: i32 = -1;
const Z_FLOAT_COLUMN: i32 = 0;
/// Resolution of soft surfaces against the output's.
const RES_HALO: f32 = 0.25;
const RES_NEBULA: f32 = 0.125;
/// Breathing of a waiting agent's halo: a 2.4 s breath in 8 steps a second (KC 2026-12-13).
const BREATHE_STEP: Duration = Duration::from_millis(125);
/// Star layers: cell size, depth (parallax, thousandths), cells per tile side, radius range,
/// faintest alpha (as the shader's space()). Tiles of ~1.0–1.2k px: the brightest layer
/// repeating every 784 px showed on the map.
const STARS: [(f32, u32, u32, f32, f32, f32); 3] =
    [(74.0, 60, 14, 0.5, 1.1, 0.18), (112.0, 180, 10, 0.8, 1.7, 0.3), (196.0, 450, 6, 1.2, 2.6, 0.5)];

/// The role object of a world surface and its wl_surface (destroyed with it).
pub struct Shell {
    pub obj: Obj,
    pub surface: WlSurface,
}

impl Drop for Shell {
    fn drop(&mut self) {
        self.obj.destroy();
        self.surface.destroy();
    }
}

/// Gives a new wl_surface the world surface role (None: not on luneo-wm v3).
pub fn shell(app: &App, surface: WlSurface, qh: &QueueHandle<App>) -> Option<Shell> {
    let wm = app.core.wm.wm.as_ref().filter(|w| wayland_client::Proxy::version(*w) >= 3)?;
    let obj = wm.get_world_surface(&surface, qh, GlobalData);
    Some(Shell { obj, surface })
}

impl Dispatch2<Obj, App> for GlobalData {
    fn event(&self, _: &mut App, _: &Obj, _: ws::Event, _: &Connection, _: &QueueHandle<App>) {}
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Pos {
    At(i32, i32),
    /// window, corner (0 tl, 1 tr), dx, dy
    Anchor(u32, u32, i32, i32),
}

/// What one world surface should be.
struct Want {
    size: (u32, u32),
    pos: Pos,
    z: i32,
    tile: u32,
    res: f32,
    input: bool,
    opaque: bool,
    sig: u64,
    paint: Paint,
}

enum Paint {
    Column { sc: Box<Scene>, win: Win, home: bool },
    Halo { win: Win },
    Lines { dots: Vec<(f32, f32, f32, Rgba)> },
    Nebula { hues: (Rgba, Rgba), cam: (f32, f32) },
    Stars { layer: usize },
}

/// What a world surface was given last (only changes go out).
struct Item {
    size: (u32, u32),
    pos: Pos,
    sig: u64,
    /// Breathing halo: its alpha (thousandths) sent last.
    alpha: u32,
    /// Column: the world point of its top-left and its island's key (note editor).
    origin: (i32, i32),
}

#[derive(Default)]
pub struct State {
    items: HashMap<String, Item>,
    soon: Option<RegistrationToken>,
    breathe: Option<RegistrationToken>,
    details: Option<RegistrationToken>,
    t0: Option<Instant>,
    /// Halos that breathe (keys).
    waiting: HashSet<String>,
    runs: u64,
    run_us: u64,
    commits: u64,
    moves: u64,
}

fn st(app: &mut App) -> &mut State {
    &mut app.ui.canvas.world
}

/// Window id → luneod's address of it.
pub fn addr(id: u32) -> String {
    format!("0x{id:x}")
}

fn id_of(addr: &str) -> u32 {
    u32::from_str_radix(addr.trim_start_matches("0x"), 16).unwrap_or(0)
}

/// luneo-wm's windows as Hyprland clients (place = island): islecanvas's scenes and
/// islelinks work on them unchanged. Minimized windows stay (island names, keys and links count
/// them) but are `hidden`: the scene leaves hidden windows out, so they get no column entry, halo
/// or line.
pub fn clients(app: &App) -> Vec<crate::wintypes::Client> {
    let st = &app.core.wm;
    st.windows
        .iter()
        .filter(|w| w.island != 0)
        .map(|w| crate::wintypes::Client {
            address: addr(w.id),
            class: w.app_id.clone(),
            title: w.title.clone(),
            workspace: crate::wintypes::WsRef::none(),
            mapped: w.place.2 > 0 && w.place.3 > 0,
            focus_history: if st.focus.0 == w.id { 0 } else { 1 },
            pid: w.pid as i64,
            at: (w.place.0 as i64, w.place.1 as i64),
            size: (w.place.2 as i64, w.place.3 as i64),
            floating: w.floating,
            pinned: false,
            hidden: w.minimized,
            fullscreen: w.fullscreen as i64,
            monitor: 0,
            stable_id: addr(w.id),
            output: String::new(),
            place: crate::wintypes::Place::of_island(w.island),
            full: crate::wmc::fullscreen_of(w),
        })
        .collect()
}

/// luneo-wm's windows as clients.
pub fn any_clients(app: &App) -> Option<Vec<crate::wintypes::Client>> {
    Some(clients(app))
}

/// The key of the island the camera is on (notes without an island): its folder (B-159).
pub fn focused_key(app: &App) -> Option<String> {
    let isl = app.core.wm.focus.1;
    (isl != 0).then(|| crate::islecanvas::isle_key(app, isl as i64))
}

/// A window settled on luneo-wm: where it came from (its origin line).
pub fn opened(app: &mut App, id: u32) {
    let cs = clients(app);
    if crate::islelinks::opened(app, &cs, &addr(id)).is_some() {
        changed(app);
    }
}

pub fn on(app: &App) -> bool {
    app.core.wm.wm.as_ref().is_some_and(|w| wayland_client::Proxy::version(w) >= 3)
}

/// Something shown changed: repaint soon (coalesced).
pub fn changed(app: &mut App) {
    changed_in(app, Duration::from_millis(40));
}

pub fn changed_in(app: &mut App, d: Duration) {
    if !on(app) {
        return;
    }
    let soon = d <= Duration::from_millis(40);
    if soon && st(app).soon.is_some() {
        return;
    }
    let tok = app.handle().insert_source(Timer::from_duration(d), move |_, _, app: &mut App| {
        if soon {
            st(app).soon = None;
        }
        paint_all(app);
        TimeoutAction::Drop
    });
    if soon {
        st(app).soon = tok.ok();
    }
}

/// A surface got its scale (or lost its frame): paint it again.
pub fn redraw(app: &mut App, role: &Role) {
    let Role::World(k) = role else { return };
    if let Some(i) = st(app).items.get_mut(k) {
        i.sig = 0;
    }
    changed(app);
}

fn hash<T: Hash>(v: &T) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    v.hash(&mut h);
    h.finish()
}

fn fnv(key: &str) -> u64 {
    key.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100_0000_01b3))
}

/// The output's logical size (the camera's view).
fn view(app: &App) -> (f32, f32) {
    let c = &app.core.wm.camera;
    if c.3 > 0 && c.4 > 0 { (c.3 as f32, c.4 as f32) } else { app.output_size(None).unwrap_or((1600.0, 900.0)) }
}

/// Everything the world should show now.
fn wants(app: &mut App) -> HashMap<String, Want> {
    let mut out: HashMap<String, Want> = HashMap::new();
    let cs = clients(app);
    let islands: Vec<(u32, String)> = app.core.wm.islands.iter().map(|i| (i.id, i.layout.clone())).collect();
    let sky = app.core.config.desktop.island_sky;
    let (vw, vh) = view(app);
    for (isl, layout) in islands {
        let sc = crate::islecanvas::scene(app, &cs, isl as i64, &|c| Some((c.at.0 as f32, c.at.1 as f32)));
        if sc.wins.is_empty() {
            continue;
        }
        let grid = layout == "grid";
        // Halos and columns.
        for w in &sc.wins {
            let id = id_of(&w.addr);
            if crate::islecanvas::halo_color(w, 0.0).is_some() {
                let m = HALO;
                let sig = hash(&(w.agent.map(|p| p as u8), w.w as i32, w.h as i32));
                out.insert(
                    format!("halo:{id}"),
                    Want {
                        size: ((w.w + 2.0 * m) as u32, (w.h + 2.0 * m) as u32),
                        pos: Pos::Anchor(id, 0, -m as i32, -m as i32),
                        z: Z_HALO,
                        tile: 0,
                        res: RES_HALO,
                        input: false,
                        opaque: false,
                        sig,
                        paint: Paint::Halo { win: w.clone() },
                    },
                );
            }
            // Every tiled window carries the island's full column (B-159: whichever window the
            // camera shows, its island is in view); a floating one only an agent's state.
            let column = if grid { false } else if w.floating { w.agent.is_some() } else { true };
            if column {
                out.insert(format!("col:{id}"), column_want(&sc, w, !w.floating, w.h, if w.floating { Z_FLOAT_COLUMN } else { Z_COLUMN }));
            }
        }
        // A grid island: one column right of its grid, beside the top row's last tile.
        if grid {
            let tiled: Vec<&Win> = sc.wins.iter().filter(|w| !w.floating).collect();
            let top = tiled.iter().map(|w| w.y).fold(f32::MAX, f32::min);
            let bottom = tiled.iter().map(|w| w.y + w.h).fold(f32::MIN, f32::max);
            if let Some(w) = tiled.iter().filter(|w| (w.y - top).abs() < 1.0).max_by(|a, b| (a.x + a.w).total_cmp(&(b.x + b.w))) {
                let mut w = (*w).clone();
                // The grid's facts, not this tile's agent.
                w.agent = None;
                out.insert(format!("col:{}", id_of(&w.addr)), column_want(&sc, &w, true, bottom - top, Z_COLUMN));
            }
        }
        // Lines among its windows.
        let dots: Vec<(f32, f32, f32, Rgba)> = sc
            .links
            .iter()
            .filter_map(|l| {
                let a = sc.wins.iter().find(|w| w.addr == l.from)?;
                let b = sc.wins.iter().find(|w| w.addr == l.to)?;
                Some(crate::islecanvas::link_dots(a, b, l.work))
            })
            .flatten()
            .collect();
        if !dots.is_empty() {
            let pad = 6.0;
            let x0 = dots.iter().map(|d| d.0 - d.2).fold(f32::MAX, f32::min) - pad;
            let y0 = dots.iter().map(|d| d.1 - d.2).fold(f32::MAX, f32::min) - pad;
            let x1 = dots.iter().map(|d| d.0 + d.2).fold(f32::MIN, f32::max) + pad;
            let y1 = dots.iter().map(|d| d.1 + d.2).fold(f32::MIN, f32::max) + pad;
            let (x0, y0) = (x0.floor(), y0.floor());
            let local: Vec<(f32, f32, f32, Rgba)> = dots.iter().map(|d| (d.0 - x0, d.1 - y0, d.2, d.3)).collect();
            let sig = hash(&local.iter().map(|d| ((d.0 * 4.0) as i32, (d.1 * 4.0) as i32, d.3.3)).collect::<Vec<_>>());
            out.insert(
                format!("lines:{isl}"),
                Want {
                    size: ((x1 - x0).ceil() as u32, (y1 - y0).ceil() as u32),
                    pos: Pos::At(x0 as i32, y0 as i32),
                    z: Z_LINES,
                    tile: 0,
                    res: 1.0,
                    input: false,
                    opaque: false,
                    sig,
                    paint: Paint::Lines { dots: local },
                },
            );
        }
        // Its nebula around the island (windows and columns).
        if sky {
            let x0 = sc.wins.iter().map(|w| w.x).fold(f32::MAX, f32::min);
            let y0 = sc.wins.iter().map(|w| w.y).fold(f32::MAX, f32::min);
            let x1 = sc.wins.iter().map(|w| w.x + w.w + GAP + INFO).fold(f32::MIN, f32::max);
            let y1 = sc.wins.iter().map(|w| w.y + w.h).fold(f32::MIN, f32::max);
            let (cx, cy) = ((x0 + x1) / 2.0, (y0 + y1) / 2.0);
            // About 1.9 × 2.8 screens around the island (the size the Hyprland canvas used).
            let (w, h) = ((vw * 1.9).round(), (vh * 2.8).round());
            let hues = crate::islecanvas::hues(&sc.key);
            let f = fnv(&sc.key);
            let cam = ((f % 20_000) as f32, ((f >> 20) % 20_000) as f32);
            out.insert(
                format!("neb:{isl}"),
                Want {
                    size: (w as u32, h as u32),
                    pos: Pos::At((cx - w / 2.0).round() as i32, (cy - h / 2.0).round() as i32),
                    z: Z_NEBULA,
                    tile: 0,
                    res: RES_NEBULA,
                    input: false,
                    opaque: false,
                    sig: hash(&(sc.key.as_str(), w as i32, h as i32)),
                    paint: Paint::Nebula { hues, cam },
                },
            );
        }
    }
    if sky {
        for (k, (cell, depth, n, ..)) in STARS.iter().enumerate() {
            let side = (cell * *n as f32) as u32;
            out.insert(
                format!("stars:{k}"),
                Want {
                    size: (side, side),
                    pos: Pos::At(0, 0),
                    z: Z_STARS + k as i32,
                    tile: *depth,
                    res: 1.0,
                    input: false,
                    opaque: k == 0,
                    sig: hash(&k),
                    paint: Paint::Stars { layer: k },
                },
            );
        }
    }
    out
}

fn column_want(sc: &Scene, w: &Win, home: bool, h: f32, z: i32) -> Want {
    let id = id_of(&w.addr);
    let mut hsh = std::collections::hash_map::DefaultHasher::new();
    (h as i32, home, &w.title, &w.detail, w.agent.map(|p| p as u8)).hash(&mut hsh);
    if home {
        (&sc.name, &sc.git, &sc.key).hash(&mut hsh);
        for n in &sc.notes {
            (n.id, &n.text, &n.by).hash(&mut hsh);
        }
        if let Some(l) = &sc.list {
            (&l.title, &l.items).hash(&mut hsh);
        }
    }
    Want {
        size: (INFO as u32, h.max(1.0) as u32),
        pos: Pos::Anchor(id, 1, GAP as i32, 0),
        z,
        tile: 0,
        res: 1.0,
        input: true,
        opaque: false,
        sig: hsh.finish(),
        paint: Paint::Column { sc: Box::new(sc.clone()), win: w.clone(), home },
    }
}

fn send_pos(obj: &Obj, p: Pos) {
    match p {
        Pos::At(x, y) => obj.place(x, y),
        Pos::Anchor(w, c, dx, dy) => {
            let corner = if c == 1 { ws::Corner::TopRight } else { ws::Corner::TopLeft };
            obj.anchor(w, corner, dx, dy);
        }
    }
}

/// Brings the world surfaces up to date: creates, moves, repaints and removes only what changed.
pub fn paint_all(app: &mut App) {
    let t0 = Instant::now();
    if !on(app) {
        return;
    }
    if st(app).t0.is_none() {
        st(app).t0 = Some(Instant::now());
    }
    let wants = wants(app);
    let gone: Vec<String> = st(app).items.keys().filter(|k| !wants.contains_key(*k)).cloned().collect();
    for k in gone {
        st(app).items.remove(&k);
        app.destroy(&Role::World(k));
    }
    let mut waiting = HashSet::new();
    let mut working = false;
    for (k, w) in wants {
        let role = Role::World(k.clone());
        if let Paint::Halo { win } = &w.paint {
            if win.agent == Some(Phase::NeedsYou) {
                waiting.insert(k.clone());
            } else {
                working = true;
            }
        }
        if let Paint::Column { win, .. } = &w.paint {
            working |= win.agent == Some(Phase::Working);
        }
        let fresh = app.world_shell(&role).is_none();
        if fresh {
            st(app).items.remove(&k);
            app.place(
                role.clone(),
                Spec {
                    layer: Layer::Bottom,
                    anchor: Anchor::empty(),
                    size: w.size,
                    margin: [0; 4],
                    keyboard: KeyboardInteractivity::None,
                    input: w.input,
                    namespace: "luneo-world",
                    output: None,
                    tiny: false,
                },
            );
            app.set_resolution(&role, w.res);
            app.set_opaque(&role, w.opaque);
            let Some(sh) = app.world_shell(&role) else { continue };
            sh.obj.set_z(w.z);
            if w.tile > 0 {
                sh.obj.set_tile(w.tile);
            }
        }
        let item = st(app).items.get(&k).map(|i| (i.size, i.pos, i.sig));
        if item.is_none_or(|i| i.0 != w.size) && !fresh {
            app.place(
                role.clone(),
                Spec {
                    layer: Layer::Bottom,
                    anchor: Anchor::empty(),
                    size: w.size,
                    margin: [0; 4],
                    keyboard: KeyboardInteractivity::None,
                    input: w.input,
                    namespace: "luneo-world",
                    output: None,
                    tiny: false,
                },
            );
        }
        if item.is_none_or(|i| i.1 != w.pos)
            && let Some(sh) = app.world_shell(&role)
        {
            send_pos(&sh.obj, w.pos);
            st(app).moves += 1;
        }
        let origin = match (&w.paint, w.pos) {
            (Paint::Column { win, .. }, _) => ((win.x + win.w + GAP) as i32, win.y as i32),
            (_, Pos::At(x, y)) => (x, y),
            _ => (0, 0),
        };
        let dirty = item.is_none_or(|i| i.0 != w.size || i.2 != w.sig);
        let drew = !dirty || paint(app, &role, &w);
        let alpha = st(app).items.get(&k).map_or(1000, |i| i.alpha);
        st(app).items.insert(k, Item { size: w.size, pos: w.pos, sig: if drew { w.sig } else { 0 }, alpha, origin });
    }
    timers(app, waiting, working);
    let s = st(app);
    s.runs += 1;
    s.run_us += t0.elapsed().as_micros() as u64;
}

/// Draws one surface; false when it couldn't yet (no scale).
fn paint(app: &mut App, role: &Role, w: &Want) -> bool {
    let t = app.theme;
    let drew = match &w.paint {
        Paint::Column { sc, win, home } => {
            let (sc, win, home) = (sc.clone(), win.clone(), *home);
            let ok = app.present(role, |_, c, cw, ch| {
                let mut hits = crate::panel::Hits::default();
                crate::islecanvas::draw_column(c, &t, &sc, &win, home, (0.0, 0.0, ch, cw), 1.0, &mut hits);
                hits
            });
            if ok {
                let rects: Vec<[f32; 4]> = app.hits(role).map(|h| h.regions().iter().map(|(r, _)| *r).collect()).unwrap_or_default();
                app.set_input_rects(role, &rects);
            }
            ok
        }
        Paint::Halo { win } => {
            let mut win = win.clone();
            win.x = HALO;
            win.y = HALO;
            app.present(role, |_, c, _, _| {
                // Full strength: a breathing halo fades by its alpha (luneo-wm).
                crate::islecanvas::draw_halo(c, &win, &|x, y| (x, y), 1.0, 1.0);
                Default::default()
            })
        }
        Paint::Lines { dots } => {
            let dots = dots.clone();
            app.present(role, |_, c, _, _| {
                for (x, y, r, col) in &dots {
                    let r = r.max(1.0);
                    c.rrect(x - r, y - r, 2.0 * r, 2.0 * r, r, *col);
                }
                Default::default()
            })
        }
        Paint::Nebula { hues, cam } => {
            let (hues, cam) = (*hues, *cam);
            app.present(role, |_, c, w, h| {
                c.nebula(0.0, 0.0, w, h, cam, 1.0, hues.0, hues.1, 1.0);
                Default::default()
            })
        }
        Paint::Stars { layer } => {
            let layer = *layer;
            app.present(role, |_, c, w, h| {
                stars(c, layer, w, h);
                Default::default()
            })
        }
    };
    if drew {
        st(app).commits += 1;
    }
    drew
}

/// A hash 0..1 of a cell (as the shader's h21, any stable one will do).
fn h21(x: f32, y: f32) -> f32 {
    let (mut px, mut py) = ((x * 123.34).fract(), (y * 456.21).fract());
    let d = px * (px + 45.32) + py * (py + 45.32);
    px += d;
    py += d;
    (px * py).fract().abs()
}

/// One star layer's tile: at most one star per cell, about one cell in five (as the shader's
/// space(), but periodic over the tile so its copies join without a seam).
fn stars(c: &mut Canvas, layer: usize, w: f32, h: f32) {
    let (cell, _, n, rmin, rmax, faint) = STARS[layer];
    if layer == 0 {
        // True black behind everything (KC 2026-12-13).
        c.rect(0.0, 0.0, w, h, Rgba(0, 0, 0, 255));
    }
    let k = layer as f32;
    for j in 0..n {
        for i in 0..n {
            let (ix, iy) = (i as f32 + k * 31.0, j as f32 + k * 17.0);
            if h21(ix + k * 17.31, iy + k * 17.31) > 0.2 {
                continue;
            }
            let ax = (0.15 + 0.7 * h21(ix * 1.37 + 3.1, iy * 1.37 + 3.1)) * cell;
            let ay = (0.15 + 0.7 * h21(ix * 0.71 + 8.4, iy * 0.71 + 8.4)) * cell;
            let (x, y) = (i as f32 * cell + ax, j as f32 * cell + ay);
            let r = rmin + (rmax - rmin) * h21(ix + 5.7, iy + 5.7);
            let a = faint + (1.0 - faint) * h21(ix + 2.9, iy + 2.9);
            let t = h21(ix + 11.3, iy + 11.3);
            let tint = if t < 0.08 { (171, 199, 255) } else if t < 0.13 { (255, 214, 171) } else { (255, 255, 255) };
            let col = Rgba(tint.0, tint.1, tint.2, (a * 255.0) as u8);
            if r > 1.8 {
                c.shadow(x - r, y - r, 2.0 * r, 2.0 * r, r, r * 3.0, Rgba(tint.0, tint.1, tint.2, (a * 46.0) as u8));
            }
            c.rrect(x - r, y - r, 2.0 * r, 2.0 * r, r, col);
        }
    }
}

/// The breathing (alpha only) while an agent waits; working agents' details every 2 s.
fn timers(app: &mut App, waiting: HashSet<String>, working: bool) {
    let any = !waiting.is_empty();
    // Halos that stopped waiting: full alpha again.
    let stopped: Vec<String> = st(app).waiting.difference(&waiting).cloned().collect();
    for k in stopped {
        set_alpha(app, &k, 1000);
    }
    st(app).waiting = waiting;
    breathe(app);
    if any && st(app).breathe.is_none() {
        let tok = app
            .handle()
            .insert_source(Timer::from_duration(BREATHE_STEP), |_, _, app: &mut App| {
                breathe(app);
                if st(app).breathe.is_some() { TimeoutAction::ToDuration(BREATHE_STEP) } else { TimeoutAction::Drop }
            })
            .ok();
        st(app).breathe = tok;
    } else if !any && let Some(t) = st(app).breathe.take() {
        app.handle().remove(t);
    }
    if working && st(app).details.is_none() {
        let tok = app
            .handle()
            .insert_source(Timer::from_duration(Duration::from_secs(2)), |_, _, app: &mut App| {
                if crate::agents::refresh_details(app) {
                    paint_all(app);
                }
                if st(app).details.is_some() { TimeoutAction::ToDuration(Duration::from_secs(2)) } else { TimeoutAction::Drop }
            })
            .ok();
        st(app).details = tok;
    } else if !working && let Some(t) = st(app).details.take() {
        app.handle().remove(t);
    }
}

fn set_alpha(app: &mut App, k: &str, alpha: u32) {
    let role = Role::World(k.to_string());
    if st(app).items.get(k).is_some_and(|i| i.alpha == alpha) {
        return;
    }
    if let Some(sh) = app.world_shell(&role) {
        sh.obj.set_alpha(alpha);
    }
    if let Some(i) = st(app).items.get_mut(k) {
        i.alpha = alpha;
    }
}

/// One step of the breath: 150…255 of 255 as islecanvas's glow, by alpha alone.
fn breathe(app: &mut App) {
    let t = st(app).t0.map_or(0.0, |t0| t0.elapsed().as_secs_f32());
    let b = 0.5 - 0.5 * (t * std::f32::consts::TAU / 2.4).cos();
    let alpha = ((150.0 + 105.0 * b) / 255.0 * 1000.0).round() as u32;
    let keys: Vec<String> = st(app).waiting.iter().cloned().collect();
    for k in keys {
        set_alpha(app, &k, alpha);
    }
}

/// Clicks on a column's "+ note" or a note open the editor over it on the screen; on its name
/// card, the folder picker below it.
pub fn input(app: &mut App, ev: &Input) -> bool {
    match ev {
        Input::Click(role @ Role::World(k), x, y) => {
            let hit = app.hits(role).and_then(|h| h.at_rect(*x, *y)).map(|(r, h)| (r, h.clone()));
            let origin = st(app).items.get(k).map(|i| i.origin);
            let cam = app.core.wm.camera.clone();
            if let (Some((r, h)), Some((ox, oy))) = (hit, origin) {
                // World → screen: the camera at rest shows the world from (cam.1, cam.2).
                let rect = [ox as f32 + r[0] - cam.1 as f32, oy as f32 + r[1] - cam.2 as f32, r[2], r[3]];
                match h {
                    Hit::IsleNote(key, id) => crate::islenote::open(app, &cam.0, &key, Some(id), rect),
                    Hit::IsleNoteAdd(key) => crate::islenote::open(app, &cam.0, &key, None, rect),
                    Hit::IsleDir(addr) => {
                        let isl = app.core.wm.windows.iter().find(|w| w.id == id_of(&addr)).map(|w| w.island).unwrap_or(0);
                        if isl != 0 {
                            crate::islepick::toggle(app, &cam.0, crate::palette::DirFor::Island(isl), rect);
                        }
                    }
                    Hit::IsleMon(addr) => {
                        let isl = app.core.wm.windows.iter().find(|w| w.id == id_of(&addr)).map(|w| w.island).unwrap_or(0);
                        if isl != 0 {
                            let c = luneo_proto::Call { name: "island.monitor".into(), params: serde_json::json!({ "island": isl, "monitor": "next" }) };
                            if let Err(e) = crate::actions::run(app, c, false, false, true) {
                                eprintln!("luneod: island.monitor: {}", e.message);
                            }
                        }
                    }
                    Hit::IsleWin(addr) => {
                        let id = id_of(&addr);
                        if app.core.wm.windows.iter().any(|w| w.id == id) {
                            crate::islepick::toggle(app, &cam.0, crate::palette::DirFor::Window(id), rect);
                        }
                    }
                    _ => {}
                }
            }
            true
        }
        Input::Enter(Role::World(_))
        | Input::Leave(Role::World(_))
        | Input::Motion(Role::World(_), ..)
        | Input::Release(Role::World(_), ..)
        | Input::RightClick(Role::World(_), ..)
        | Input::Scroll(Role::World(_), _) => true,
        _ => false,
    }
}

pub fn state(app: &App) -> Json {
    let s = &app.ui.canvas.world;
    let mut keys: Vec<&String> = s.items.keys().collect();
    keys.sort();
    json!({
        "on": on(app),
        "surfaces": keys,
        "breathing": s.breathe.is_some(),
        "details": s.details.is_some(),
        "runs": s.runs,
        "run_ms": s.run_us / 1000,
        "commits": s.commits,
        "moves": s.moves,
        // Every surface commit of luneod (idle checks: must not grow).
        "luneod_commits": app.metrics.commits,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn star_tiles_join() {
        // Stars keep inside their cell (15 %…85 %) with room for their glow: copies of a tile
        // join without a seam.
        for (cell, _, _, _, rmax, _) in STARS {
            assert!(0.15 * cell > rmax * 4.0);
        }
    }

    #[test]
    fn addresses_round_trip() {
        assert_eq!(id_of(&addr(0x2a)), 0x2a);
    }
}
