//! Island canvas (B-131, KC 2026-12-12, mockups/islands2): what lies on an island around its
//! windows, drawn on a layer between the wallpaper and the windows (namespace `luneo-canvas`) and
//! in the flight overlay, so it moves with the island:
//!
//! - a sign under each window: what it is and does (a coding agent's session, state, current
//!   tool and how long; a terminal's folder; an app's title), and the island's name with its git
//!   state above it;
//! - notes and a list pinned to the island (`island.note`, `island.list`; agents can write them
//!   through MCP), on the free spot nearest to the middle;
//! - a dotted path through the windows in the order they came;
//! - a glow under a working agent's window, breathing amber while it waits for the user.
//!
//! Painted only when something it shows changes (window places, focus, agents, notes, git), and
//! only when the picture differs (any commit on eDP-1 costs DP-2 a frame). The amber breathing is
//! the one animation; it runs only while an agent waits on a visible island.

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::time::{Duration, Instant};

use calloop::RegistrationToken;
use calloop::timer::{TimeoutAction, Timer};
use luneo_render::{Canvas, Rgba};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};
use smithay_client_toolkit::shell::wlr_layer::{Anchor, KeyboardInteractivity, Layer};

use crate::agents::Phase;
use crate::app::{App, Input, Role, Spec};

/// Room the layout leaves under each window for its sign (isle.lua SIGN) and its cell pitch.
const PITCH_X: f32 = 1.2;
const SIGN: f32 = 150.0;
/// How old git facts may be before a repaint asks again.
const GIT_AGE: Duration = Duration::from_secs(15);
const BLUE: Rgba = Rgba(106, 168, 232, 255);
const GREEN: Rgba = Rgba(120, 190, 120, 255);
const NOTE_YELLOW: Rgba = Rgba(241, 215, 122, 255);
const NOTE_TEAL: Rgba = Rgba(159, 211, 199, 255);

#[derive(Default)]
pub struct State {
    /// Picture hash per output (nothing new → no commit).
    sigs: HashMap<String, u64>,
    soon: Option<RegistrationToken>,
    breathe: Option<RegistrationToken>,
    details: Option<RegistrationToken>,
    notes: Option<HashMap<String, IsleNotes>>,
    git: HashMap<String, (Instant, Option<Git>)>,
    git_busy: HashSet<String>,
    t0: Option<Instant>,
    /// Horizon chips shown: text, colour kind and what a click does.
    chips: HashMap<Role, Chip>,
    /// Perf check: paint_all runs, their total time (µs), canvas commits.
    runs: u64,
    run_us: u64,
    commits: u64,
}

#[derive(Clone, Debug, PartialEq)]
struct Chip {
    text: String,
    /// Bold part (island or session name).
    name: String,
    wait: bool,
    go: String,
}

#[derive(Serialize, Deserialize, Default, Clone, Debug)]
pub struct IsleNotes {
    #[serde(default)]
    pub notes: Vec<Note>,
    #[serde(default)]
    pub list: Option<List>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Note {
    pub id: u64,
    pub text: String,
    #[serde(default)]
    pub by: String,
    /// Unix milliseconds.
    pub t: u64,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct List {
    pub title: String,
    pub items: Vec<String>,
    #[serde(default)]
    pub by: String,
    pub t: u64,
}

#[derive(Clone, Debug, PartialEq, Hash)]
struct Git {
    branch: String,
    changed: usize,
    head: String,
    ahead: i64,
}

/// One window on the island, in world (or screen) coordinates.
#[derive(Clone, Debug)]
pub struct Win {
    pub addr: String,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub floating: bool,
    /// Creation order (Hyprland's stable id).
    pub order: u64,
    pub title: String,
    pub detail: String,
    pub agent: Option<Phase>,
    pub since: String,
}

/// Everything drawn for one island.
#[derive(Clone, Debug, Default)]
pub struct Scene {
    pub name: String,
    /// The island's key (its project, else `#<workspace>`): picks its sky colours.
    pub key: String,
    pub git: String,
    pub wins: Vec<Win>,
    pub notes: Vec<Note>,
    pub list: Option<List>,
    /// World position of the board (notes and list) when there are any.
    pub board: Option<(f32, f32)>,
}

impl Scene {
    fn waiting(&self) -> bool {
        self.wins.iter().any(|w| w.agent == Some(Phase::NeedsYou))
    }

    fn hash(&self, breathe: u32) -> u64 {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        self.name.hash(&mut h);
        self.git.hash(&mut h);
        for w in &self.wins {
            (w.x as i32, w.y as i32, w.w as i32, w.h as i32, &w.title, &w.detail, &w.since, w.floating).hash(&mut h);
            w.agent.map(|p| p as u8).hash(&mut h);
        }
        for n in &self.notes {
            (n.id, &n.text).hash(&mut h);
        }
        if let Some(l) = &self.list {
            (&l.title, &l.items).hash(&mut h);
        }
        self.board.map(|(x, y)| (x as i32, y as i32)).hash(&mut h);
        breathe.hash(&mut h);
        h.finish()
    }
}

pub fn on(app: &App) -> bool {
    crate::islands::on(app)
}

// ---------------------------------------------------------------------------------------------
// Notes

fn notes_path() -> std::path::PathBuf {
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".local/state")))
        .unwrap_or_else(|| std::path::PathBuf::from("/tmp"));
    base.join("luneo/island-notes.json")
}

fn notes(app: &mut App) -> &mut HashMap<String, IsleNotes> {
    let st = &mut app.ui.canvas;
    st.notes.get_or_insert_with(|| std::fs::read_to_string(notes_path()).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default())
}

fn save_notes(app: &mut App) {
    let all = notes(app).clone();
    let path = notes_path();
    if let Some(d) = path.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    if let Ok(t) = serde_json::to_string_pretty(&all) {
        let tmp = path.with_extension("json.tmp");
        if std::fs::write(&tmp, t).is_ok() {
            let _ = std::fs::rename(&tmp, &path);
        }
    }
}

/// The key of the focused monitor's island: its project, else `#<workspace>`.
pub fn focused_key(app: &App) -> Option<String> {
    let h = app.core.hypr.as_ref()?;
    let mon = h.model.monitors.iter().find(|m| m.focused)?;
    let clients = h.clients().ok()?;
    Some(isle_key(&clients, mon.active_workspace.id))
}

/// A terminal's identity (its folder, or "Claude Code · folder"), cached a few seconds: walking
/// /proc for every repaint cost ~10 ms.
fn ident(pid: i64) -> Option<String> {
    use std::sync::Mutex;
    static CACHE: Mutex<Option<(Instant, HashMap<i64, Option<String>>, HashMap<i64, Vec<i64>>)>> = Mutex::new(None);
    let mut g = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if g.as_ref().is_none_or(|(t, ..)| t.elapsed() > Duration::from_secs(3)) {
        *g = Some((Instant::now(), HashMap::new(), crate::launch::children()));
    }
    let (_, ids, kids) = g.as_mut()?;
    ids.entry(pid).or_insert_with(|| crate::launch::identity(kids, pid)).clone()
}

fn isle_name(clients: &[crate::hypr::Client], ws: i64) -> String {
    let idents: Vec<String> = clients
        .iter()
        .filter(|c| c.workspace.id == ws && c.pid > 0 && crate::launch::is_terminal(&c.class))
        .filter_map(|c| ident(c.pid))
        .collect();
    crate::islands::name(idents.iter().map(String::as_str)).unwrap_or_default()
}

fn isle_key(clients: &[crate::hypr::Client], ws: i64) -> String {
    let n = isle_name(clients, ws);
    if n.is_empty() { format!("#{ws}") } else { n }
}

/// Adds a note to an island (default the focused one); returns its id.
pub fn add_note(app: &mut App, island: Option<String>, text: &str, by: &str) -> Result<(String, u64), String> {
    let key = island.or_else(|| focused_key(app)).ok_or("no island")?;
    let text = text.trim();
    if text.is_empty() {
        return Err("the note is empty".into());
    }
    let t = crate::journal::now_ms();
    let all = notes(app);
    let e = all.entry(key.clone()).or_default();
    let id = e.notes.iter().map(|n| n.id).max().unwrap_or(0) + 1;
    e.notes.push(Note { id, text: text.chars().take(400).collect(), by: by.to_string(), t });
    save_notes(app);
    changed(app);
    Ok((key, id))
}

/// Removes a note; returns it (for the undo).
pub fn remove_note(app: &mut App, island: Option<String>, id: u64) -> Result<(String, Note), String> {
    let key = island.or_else(|| focused_key(app)).ok_or("no island")?;
    let all = notes(app);
    let e = all.get_mut(&key).ok_or_else(|| format!("no notes on {key}"))?;
    let i = e.notes.iter().position(|n| n.id == id).ok_or_else(|| format!("no note {id} on {key}"))?;
    let n = e.notes.remove(i);
    save_notes(app);
    changed(app);
    Ok((key, n))
}

/// Puts a note back as it was (undo of a removal).
pub fn restore_note(app: &mut App, island: &str, n: Note) {
    let all = notes(app);
    let e = all.entry(island.to_string()).or_default();
    e.notes.retain(|o| o.id != n.id);
    e.notes.push(n);
    e.notes.sort_by_key(|n| n.id);
    save_notes(app);
    changed(app);
}

/// Sets (or with no items clears) an island's list; returns the previous one.
pub fn set_list(app: &mut App, island: Option<String>, title: &str, items: Vec<String>, by: &str) -> Result<(String, Option<List>), String> {
    let key = island.or_else(|| focused_key(app)).ok_or("no island")?;
    let t = crate::journal::now_ms();
    let all = notes(app);
    let e = all.entry(key.clone()).or_default();
    let old = e.list.take();
    if !items.is_empty() {
        let title = if title.trim().is_empty() { "List".to_string() } else { title.trim().to_string() };
        e.list = Some(List { title, items: items.into_iter().take(12).map(|i| i.chars().take(120).collect()).collect(), by: by.to_string(), t });
    }
    save_notes(app);
    changed(app);
    Ok((key, old))
}

pub fn notes_of(app: &mut App, key: &str) -> IsleNotes {
    notes(app).get(key).cloned().unwrap_or_default()
}

// ---------------------------------------------------------------------------------------------
// Git

fn git_text(g: &Git) -> String {
    let mut s = g.branch.clone();
    if g.changed > 0 {
        s.push_str(&format!(" · {} changed", g.changed));
    }
    if !g.head.is_empty() {
        s.push_str(&format!(" · {}", g.head));
    }
    s.push_str(&match g.ahead {
        0 => " · pushed".to_string(),
        n if n > 0 => format!(" · {n} to push"),
        _ => String::new(),
    });
    s
}

fn read_git(dir: &std::path::Path) -> Option<Git> {
    let o = std::process::Command::new("git").arg("-C").arg(dir).args(["status", "--porcelain=v2", "--branch"]).output().ok()?;
    if !o.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&o.stdout);
    let mut g = Git { branch: String::new(), changed: 0, head: String::new(), ahead: -1 };
    for l in text.lines() {
        if let Some(b) = l.strip_prefix("# branch.head ") {
            g.branch = b.to_string();
        } else if let Some(oid) = l.strip_prefix("# branch.oid ") {
            g.head = oid.chars().take(7).collect();
        } else if let Some(ab) = l.strip_prefix("# branch.ab ") {
            g.ahead = ab.split_whitespace().next().and_then(|a| a.trim_start_matches('+').parse().ok()).unwrap_or(-1);
        } else if !l.starts_with('#') && !l.is_empty() {
            g.changed += 1;
        }
    }
    Some(g)
}

/// Git facts of a project, asking again in the background when they are old.
fn git_of(app: &mut App, project: &str) -> String {
    if project.is_empty() {
        return String::new();
    }
    let st = &mut app.ui.canvas;
    let fresh = st.git.get(project).is_some_and(|(t, _)| t.elapsed() < GIT_AGE);
    let known = st.git.get(project).and_then(|(_, g)| g.as_ref()).map(git_text).unwrap_or_default();
    if !fresh && !st.git_busy.contains(project) {
        st.git_busy.insert(project.to_string());
        let dir = std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join("projects").join(project);
        let p = project.to_string();
        crate::files::background(app, move || read_git(&dir), move |app, g| {
            let st = &mut app.ui.canvas;
            st.git_busy.remove(&p);
            let old = st.git.insert(p, (Instant::now(), g.clone()));
            if old.is_none_or(|(_, o)| o != g) {
                changed(app);
            }
        });
    }
    known
}

// ---------------------------------------------------------------------------------------------
// Scenes

fn ago(ms: u64) -> String {
    let now = crate::journal::now_ms();
    let s = now.saturating_sub(ms) / 1000;
    match s {
        0..60 => "just now".into(),
        60..3600 => format!("{} min", s / 60),
        _ => format!("{} h {} min", s / 3600, (s % 3600) / 60),
    }
}

/// Window facts for the signs.
fn win_of(app: &App, c: &crate::hypr::Client, x: f32, y: f32) -> Win {
    let order = u64::from_str_radix(c.stable_id.trim_start_matches("0x"), 16).unwrap_or(0);
    let agent = app.core.agents.list.iter().find(|s| s.window.as_deref() == Some(c.address.as_str()));
    let (title, detail, phase, since) = match agent {
        Some(s) => {
            // What it does now (or asks, or last said): the session's name is only its first
            // topic and goes stale (KC 2026-12-13).
            let what = match &s.detail.activity {
                Some((tool, target)) if !target.is_empty() => format!("{tool}: {target}"),
                Some((tool, _)) => tool.clone(),
                None => s.detail.last.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("").to_string(),
            };
            // The title line: how long in this state, and the context in use.
            let mut head = ago(s.since);
            if s.detail.window > 0 && s.detail.context > 0 {
                head = format!("{head} · context {} %", (s.detail.context * 100 / s.detail.window).min(100));
            }
            (head, what, Some(s.phase), String::new())
        }
        None => {
            let app_name = app.ui.pal.apps.for_class(&c.class).map(|a| a.name.clone()).unwrap_or_else(|| c.class.clone());
            let ident = (c.pid > 0 && crate::launch::is_terminal(&c.class)).then(|| ident(c.pid)).flatten();
            match ident {
                Some(i) => (i, c.title.clone(), None, String::new()),
                None => (app_name, c.title.clone(), None, String::new()),
            }
        }
    };
    Win { addr: c.address.clone(), x, y, w: c.size.0 as f32, h: c.size.1 as f32, floating: c.floating, order, title, detail, agent: phase, since }
}

/// The free spot nearest to the island's middle for the board, one window cell in size.
fn board_spot(wins: &[Win]) -> Option<(f32, f32)> {
    let tiled: Vec<&Win> = wins.iter().filter(|w| !w.floating).collect();
    let first = tiled.first()?;
    let (cw, ch) = (first.w * PITCH_X, first.h + SIGN);
    let (mx, my) = tiled.iter().fold((0.0, 0.0), |a, w| (a.0 + w.x + w.w / 2.0, a.1 + w.y + w.h / 2.0));
    let (mx, my) = (mx / tiled.len() as f32, my / tiled.len() as f32);
    let free = |x: f32, y: f32| tiled.iter().all(|w| x + first.w <= w.x - 40.0 || x >= w.x + w.w + 40.0 || y + first.h <= w.y - 40.0 || y >= w.y + w.h + SIGN);
    let mut best: Option<((f32, f32), f32)> = None;
    for w in &tiled {
        for (dx, dy) in [(-1.0, 0.0), (1.0, 0.0), (-0.5, 1.0), (0.5, 1.0), (-0.5, -1.0), (0.5, -1.0), (0.0, 1.0), (0.0, -1.0)] {
            let (x, y) = (w.x + dx * cw, w.y + dy * ch);
            if !free(x, y) {
                continue;
            }
            // Left of the middle first (the mockup's place), then nearest.
            let d = ((x + first.w / 2.0 - mx).powi(2) + (y + first.h / 2.0 - my).powi(2)).sqrt() + if dx < 0.0 { 0.0 } else { 120.0 };
            if best.is_none_or(|b| d < b.1) {
                best = Some(((x, y), d));
            }
        }
    }
    best.map(|b| b.0)
}

/// The scene of workspace `ws` with its windows' positions mapped by `pos` (screen or world).
pub fn scene(app: &mut App, clients: &[crate::hypr::Client], ws: i64, pos: &dyn Fn(&crate::hypr::Client) -> Option<(f32, f32)>) -> Scene {
    let wins: Vec<Win> = clients
        .iter()
        .filter(|c| c.workspace.id == ws && c.mapped && !c.hidden && c.fullscreen == 0)
        .filter_map(|c| pos(c).map(|(x, y)| win_of(app, c, x, y)))
        .collect();
    let name = isle_name(clients, ws);
    let key = if name.is_empty() { format!("#{ws}") } else { name.clone() };
    let git = git_of(app, &name);
    let n = notes_of(app, &key);
    let board = if n.notes.is_empty() && n.list.is_none() { None } else { board_spot(&wins) };
    let key = if name.is_empty() { format!("#{ws}") } else { name.clone() };
    Scene { name, key, git, wins, notes: n.notes, list: n.list, board }
}

// ---------------------------------------------------------------------------------------------
// Drawing

fn font(t: &crate::theme::Theme, px: f32, strong: bool) -> luneo_render::Font {
    crate::panel::ui(t, px.max(3.0), strong)
}

/// Draws a scene; `map` turns world into surface coordinates at scale `s`. `breathe` 0…1.
/// `screen` is the surface's size: signs stay inside it.
pub fn draw(c: &mut Canvas, t: &crate::theme::Theme, sc: &Scene, map: &dyn Fn(f32, f32) -> (f32, f32), s: f32, breathe: f32, screen: (f32, f32)) {
    let tiled: Vec<&Win> = sc.wins.iter().filter(|w| !w.floating).collect();
    // Path through the windows in the order they came.
    let mut ordered = tiled.clone();
    ordered.sort_by_key(|w| w.order);
    for pair in ordered.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        let (ax, ay) = (a.x + a.w / 2.0, a.y + a.h / 2.0);
        let (bx, by) = (b.x + b.w / 2.0, b.y + b.h / 2.0);
        let (qx, qy) = ((ax + bx) / 2.0, (ay + by) / 2.0 - 220.0);
        let len = ((bx - ax).powi(2) + (by - ay).powi(2)).sqrt() * 1.1;
        let n = (len / 26.0).ceil().max(2.0) as usize;
        for i in 0..=n {
            let u = i as f32 / n as f32;
            let x = (1.0 - u).powi(2) * ax + 2.0 * u * (1.0 - u) * qx + u * u * bx;
            let y = (1.0 - u).powi(2) * ay + 2.0 * u * (1.0 - u) * qy + u * u * by;
            let (sx, sy) = map(x, y);
            let r = (2.6 * s).max(1.0);
            c.rrect(sx - r, sy - r, 2.0 * r, 2.0 * r, r, Rgba(230, 142, 13, 80));
        }
    }
    // Glow under agents' windows.
    for w in &tiled {
        let col = match w.agent {
            Some(Phase::Working) => Some(Rgba(BLUE.0, BLUE.1, BLUE.2, 150)),
            Some(Phase::NeedsYou) => Some(Rgba(230, 142, 13, (110.0 + 130.0 * breathe) as u8)),
            _ => None,
        };
        if let Some(col) = col {
            // A pool of light under and around the window's lower half.
            let (sx, sy) = map(w.x - 70.0, w.y + w.h * 0.45);
            c.shadow(sx, sy, (w.w + 140.0) * s, (w.h * 0.55 + 150.0) * s, 120.0 * s, 90.0 * s, col);
        }
    }
    // The island's name and git state above its topmost window.
    if let Some(top) = tiled.iter().min_by(|a, b| a.y.total_cmp(&b.y)) {
        let left = tiled.iter().map(|w| w.x).fold(f32::MAX, f32::min);
        let left = if (top.x - left).abs() < top.w * 1.5 { left } else { top.x };
        if !sc.name.is_empty() {
            let (sx, sy) = map(left, top.y - 90.0);
            let nw = c.text(sx, sy, &sc.name, font(t, 60.0 * s, true), t.accent);
            if !sc.git.is_empty() {
                c.text(sx + nw + 24.0 * s, sy + 6.0 * s, &sc.git, font(t, 24.0 * s, false), t.muted);
            }
        }
    }
    // Signs: only under agents (other windows carry their pill), below the window, above it
    // when the screen ends there, never outside the screen.
    for w in &tiled {
        let (dot, state) = match w.agent {
            Some(Phase::NeedsYou) => (t.accent, "needs you"),
            Some(Phase::Working) => (BLUE, "working"),
            Some(Phase::Done) => (GREEN, "done"),
            Some(Phase::Other) => (t.muted, "running"),
            None => continue,
        };
        let f1 = font(t, 22.0 * s, true);
        let f2 = font(t, 17.0 * s, false);
        let pad = 12.0 * s;
        let room = ((w.w - 12.0) * s).min(screen.0 - 4.0 * pad);
        if room < 120.0 * s {
            continue;
        }
        let head = format!(" · {}", w.title);
        let tw = c.text(-10000.0, 0.0, state, f1, dot) + c.text(-10000.0, 0.0, &head, f2, t.muted);
        let lw = if w.detail.is_empty() { 0.0 } else { c.text(-10000.0, 0.0, &w.detail, f2, t.text) };
        let bw = (22.0 * s + tw).max(lw).min(room) + 2.0 * pad;
        let bh = if w.detail.is_empty() { 44.0 } else { 74.0 } * s;
        let (wx, wy0) = map(w.x + 6.0, w.y);
        let (_, wy1) = map(w.x, w.y + w.h);
        // The box's top edge: under the window, else over it.
        let top = if wy1 + 12.0 * s + bh <= screen.1 {
            wy1 + 12.0 * s
        } else if wy0 - 12.0 * s - bh >= 0.0 {
            wy0 - 12.0 * s - bh
        } else {
            continue;
        };
        let left = wx.clamp(pad, (screen.0 - bw - pad).max(pad));
        // A dark backing: readable on stars, nebula and glow alike.
        c.rrect(left, top, bw, bh, 12.0 * s, Rgba(10, 11, 15, 190));
        let (sx, sy) = (left + pad, top + 28.0 * s);
        let r = 6.0 * s;
        c.rrect(sx, sy - r - 1.0 * s, 2.0 * r, 2.0 * r, r, dot);
        let x = c.text(sx + 22.0 * s, sy, state, f1, dot);
        let hl = crate::panel::fit(c, &head, f2, (room - 22.0 * s - x).max(0.0));
        c.text(sx + 22.0 * s + x, sy, &hl, f2, t.muted);
        if !w.detail.is_empty() {
            let l = crate::panel::fit(c, &w.detail, f2, room);
            c.text(sx, sy + 30.0 * s, &l, f2, t.text);
        }
    }
    // The board: notes, then the list under them.
    if let Some((bx, by)) = sc.board {
        let w0 = tiled.first().map(|w| w.w).unwrap_or(1100.0);
        let mut y = by;
        let nw = 380.0;
        let cols = ((w0 / (nw + 30.0)).floor() as usize).max(1);
        let mut row_h: f32 = 0.0;
        for (i, n) in sc.notes.iter().enumerate() {
            let col = i % cols;
            if col == 0 && i > 0 {
                y += row_h + 30.0;
                row_h = 0.0;
            }
            let x = bx + col as f32 * (nw + 30.0);
            let f = font(t, 21.0 * s, false);
            let lines = crate::chats::wrap_text(c, &n.text, f, (nw - 52.0) * s);
            let lines: Vec<String> = lines.into_iter().take(8).collect();
            let h = 44.0 + lines.len() as f32 * 30.0 + 34.0;
            row_h = row_h.max(h);
            let (sx, sy) = map(x, y);
            c.shadow(sx, sy, nw * s, h * s, 6.0 * s, 24.0 * s, Rgba(0, 0, 0, 110));
            c.rrect(sx, sy, nw * s, h * s, 6.0 * s, if i % 2 == 0 { NOTE_YELLOW } else { NOTE_TEAL });
            for (k, l) in lines.iter().enumerate() {
                c.text(sx + 26.0 * s, sy + (36.0 + k as f32 * 30.0) * s, l, f, Rgba(43, 36, 16, 255));
            }
            let by_line = if n.by.is_empty() { ago(n.t) } else { format!("{} · {}", n.by, ago(n.t)) };
            c.text(sx + 26.0 * s, sy + (h - 24.0) * s, &by_line, font(t, 15.0 * s, false), Rgba(43, 36, 16, 160));
        }
        if !sc.notes.is_empty() {
            y += row_h + 40.0;
        }
        if let Some(l) = &sc.list {
            let lw = 560.0_f32.min(w0);
            let h = 70.0 + l.items.len() as f32 * 40.0 + 10.0;
            let (sx, sy) = map(bx, y);
            c.rrect(sx, sy, lw * s, h * s, 16.0 * s, Rgba(21, 23, 29, 215));
            c.border(sx, sy, lw * s, h * s, 16.0 * s, 1.0, t.line);
            c.text(sx + 30.0 * s, sy + 36.0 * s, &l.title.to_uppercase(), font(t, 17.0 * s, true), t.faint);
            let f = font(t, 20.0 * s, false);
            for (k, it) in l.items.iter().enumerate() {
                let iy = sy + (78.0 + k as f32 * 40.0) * s;
                c.rect(sx + 30.0 * s, iy - 20.0 * s, (lw - 60.0) * s, 1.0, Rgba(255, 255, 255, 14));
                let it = crate::panel::fit(c, it, f, (lw - 60.0) * s);
                c.text(sx + 30.0 * s, iy, &it, f, t.text);
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// The layer

fn breathe_now(app: &App) -> f32 {
    let t = app.ui.canvas.t0.map_or(0.0, |t0| t0.elapsed().as_secs_f32());
    0.5 - 0.5 * (t * std::f32::consts::TAU / 1.1).cos()
}

/// Something on an island changed: repaint soon (coalesced).
pub fn changed(app: &mut App) {
    changed_in(app, Duration::from_millis(40));
}

pub fn changed_in(app: &mut App, d: Duration) {
    if !on(app) && app.ui.canvas.sigs.is_empty() {
        return;
    }
    if d <= Duration::from_millis(40) && app.ui.canvas.soon.is_some() {
        return;
    }
    let tok = app.handle().insert_source(Timer::from_duration(d), |_, _, app: &mut App| {
        app.ui.canvas.soon = None;
        paint_all(app);
        TimeoutAction::Drop
    });
    if d <= Duration::from_millis(40) {
        app.ui.canvas.soon = tok.ok();
    }
}

/// The focus moved: Hyprland may still animate the windows to their new places.
pub fn focus_changed(app: &mut App) {
    changed(app);
    changed_in(app, Duration::from_millis(480));
}

/// Paints (or removes) the canvas of every output.
pub fn paint_all(app: &mut App) {
    let t0 = Instant::now();
    paint_all_inner(app);
    app.ui.canvas.runs += 1;
    app.ui.canvas.run_us += t0.elapsed().as_micros() as u64;
}

fn paint_all_inner(app: &mut App) {
    // A flight runs: its overlay covers the canvas; finish() asks again.
    if crate::islemap::running(app) && on(app) {
        return;
    }
    let outs: Vec<crate::hypr::Monitor> = app.core.hypr.as_ref().map(|h| h.model.monitors.clone()).unwrap_or_default();
    if !on(app) {
        for o in &outs {
            app.destroy(&Role::Canvas(o.name.clone()));
        }
        app.ui.canvas.sigs.clear();
        let chips: Vec<Role> = app.ui.canvas.chips.drain().map(|(r, _)| r).collect();
        for r in chips {
            app.destroy(&r);
        }
        stop_timers(app);
        return;
    }
    if app.ui.canvas.t0.is_none() {
        app.ui.canvas.t0 = Some(Instant::now());
    }
    let Some(h) = app.core.hypr.as_ref() else { return };
    let Ok(clients) = h.clients() else { return };
    let mut waiting = false;
    let mut working = false;
    for o in outs.iter().filter(|o| o.mirror_of.is_empty() || o.mirror_of == "none") {
        let role = Role::Canvas(o.name.clone());
        let (ox, oy) = (o.x as f32, o.y as f32);
        let sc = scene(app, &clients, o.active_workspace.id, &|c| Some((c.at.0 as f32 - ox, c.at.1 as f32 - oy)));
        waiting |= sc.waiting();
        working |= sc.wins.iter().any(|w| w.agent == Some(Phase::Working));
        if !app.roles().contains(&role) {
            app.place(
                role.clone(),
                Spec {
                    layer: Layer::Bottom,
                    anchor: Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT,
                    size: (0, 0),
                    margin: [0; 4],
                    keyboard: KeyboardInteractivity::None,
                    input: false,
                    namespace: "luneo-canvas",
                    output: Some(o.name.clone()),
                    tiny: false,
                },
            );
        }
        if app.surface_logical(&role).is_none() {
            app.ui.canvas.sigs.remove(&o.name);
            continue;
        }
        let breathe = if sc.waiting() { breathe_now(app) } else { 0.0 };
        let sky = sky_of(app, (ox, oy), &sc.key);
        let sig = sc.hash((breathe * 20.0) as u32) ^ sky_hash(&sky);
        if app.ui.canvas.sigs.get(&o.name) == Some(&sig) {
            continue;
        }
        app.ui.canvas.sigs.insert(o.name.clone(), sig);
        app.ui.canvas.commits += 1;
        let t = app.theme;
        app.set_opaque(&role, sky.is_some());
        app.present(&role, |_, c, w, h| {
            if let Some(k) = &sky {
                k.paint(c, w, h);
            }
            draw(c, &t, &sc, &|x, y| (x, y), 1.0, breathe, (w, h));
            Default::default()
        });
    }
    chips(app, &outs, &clients);
    // The breathing of a waiting agent, ~12 frames a second.
    if waiting && app.ui.canvas.breathe.is_none() {
        app.ui.canvas.breathe = app
            .handle()
            .insert_source(Timer::from_duration(Duration::from_millis(80)), |_, _, app: &mut App| {
                paint_all(app);
                if app.ui.canvas.breathe.is_some() { TimeoutAction::ToDuration(Duration::from_millis(80)) } else { TimeoutAction::Drop }
            })
            .ok();
    } else if !waiting && let Some(t) = app.ui.canvas.breathe.take() {
        app.handle().remove(t);
    }
    // Working agents: their current tool, every two seconds.
    if working && app.ui.canvas.details.is_none() {
        app.ui.canvas.details = app
            .handle()
            .insert_source(Timer::from_duration(Duration::from_secs(2)), |_, _, app: &mut App| {
                if crate::agents::refresh_details(app) {
                    paint_all(app);
                }
                if app.ui.canvas.details.is_some() { TimeoutAction::ToDuration(Duration::from_secs(2)) } else { TimeoutAction::Drop }
            })
            .ok();
    } else if !working && let Some(t) = app.ui.canvas.details.take() {
        app.handle().remove(t);
    }
}

// ---------------------------------------------------------------------------------------------
// Horizon chips

const CHIP_H: u32 = 40;

/// The neighbouring islands at the left and right edge, and agents waiting out of view.
fn chips(app: &mut App, outs: &[crate::hypr::Monitor], clients: &[crate::hypr::Client]) {
    let mut want: Vec<(Role, Chip, Anchor, [i32; 4])> = Vec::new();
    let waiting: Vec<&crate::agents::Session> = app.core.agents.list.iter().filter(|s| s.phase == Phase::NeedsYou && s.window.is_some()).collect();
    for o in outs.iter().filter(|o| o.mirror_of.is_empty() || o.mirror_of == "none") {
        let cur = o.active_workspace.id;
        let mut ids: Vec<i64> = app
            .core
            .hypr
            .as_ref()
            .map(|h| h.model.workspaces.iter().filter(|w| w.monitor == o.name && w.id > 0 && w.windows > 0).map(|w| w.id).collect())
            .unwrap_or_default();
        if !ids.contains(&cur) {
            ids.push(cur);
        }
        ids.sort();
        let Some(i) = ids.iter().position(|w| *w == cur) else { continue };
        if ids.len() > 1 {
            for (slot, j, go) in [(0u8, (i + ids.len() - 1) % ids.len(), "prev"), (1u8, (i + 1) % ids.len(), "next")] {
                if slot == 1 && ids.len() == 2 && j == (i + ids.len() - 1) % ids.len() {
                    continue;
                }
                let ws = ids[j];
                let name = isle_name(clients, ws);
                let name = if name.is_empty() { format!("island {ws}") } else { name };
                let n = clients.iter().filter(|c| c.workspace.id == ws && c.mapped).count();
                let waits = clients
                    .iter()
                    .filter(|c| c.workspace.id == ws)
                    .filter(|c| waiting.iter().any(|s| s.window.as_deref() == Some(c.address.as_str())))
                    .count();
                let mut text = format!(" · {n}");
                if waits > 0 {
                    text.push_str(&format!(" · {waits} waits"));
                }
                let anchor = if slot == 0 { Anchor::LEFT } else { Anchor::RIGHT };
                let margin = if slot == 0 { [0, 0, 0, 18] } else { [0, 18, 0, 0] };
                want.push((Role::Horizon(o.name.clone(), slot), Chip { text, name, wait: waits > 0, go: go.into() }, anchor, margin));
            }
        }
        // Agents on this island but out of view.
        let (mw, mh) = (o.width as f32 / o.scale.max(0.1) as f32, o.height as f32 / o.scale.max(0.1) as f32);
        let mut slot = 2u8;
        for s in &waiting {
            let Some(c) = clients.iter().find(|c| Some(c.address.as_str()) == s.window.as_deref() && c.workspace.id == cur) else { continue };
            let (x, y) = ((c.at.0 - o.x) as f32, (c.at.1 - o.y) as f32);
            let (w, h) = (c.size.0 as f32, c.size.1 as f32);
            if x + w > 40.0 && x < mw - 40.0 && y + h > 40.0 && y < mh - 40.0 {
                continue;
            }
            let (cx, cy) = (x + w / 2.0 - mw / 2.0, y + h / 2.0 - mh / 2.0);
            let ang = cy.atan2(cx).to_degrees();
            let arrow = ["→", "↘", "↓", "↙", "←", "↖", "↑", "↗"][(((ang / 45.0).round() as i32 % 8) + 8) as usize % 8];
            let est = (s.name.chars().count() as f32 * 10.0 + 120.0) as i32;
            let px = (mw / 2.0 + cx).clamp(24.0, mw - est as f32 - 24.0) as i32;
            let py = (mh / 2.0 + cy).clamp(24.0, mh - CHIP_H as f32 - 24.0) as i32;
            want.push((
                Role::Horizon(o.name.clone(), slot),
                Chip { text: format!(" waits {arrow}"), name: s.name.clone(), wait: true, go: c.address.clone() },
                Anchor::TOP | Anchor::LEFT,
                [py, 0, 0, px],
            ));
            slot += 1;
            if slot > 4 {
                break;
            }
        }
    }
    let keep: Vec<Role> = want.iter().map(|w| w.0.clone()).collect();
    let gone: Vec<Role> = app.ui.canvas.chips.keys().filter(|r| !keep.contains(r)).cloned().collect();
    for r in gone {
        app.ui.canvas.chips.remove(&r);
        app.destroy(&r);
    }
    for (role, chip, anchor, margin) in want {
        let Role::Horizon(out, _) = &role else { continue };
        let w = ((chip.name.chars().count() + chip.text.chars().count()) as f32 * 9.6 + 40.0) as u32;
        let spec = Spec {
            layer: Layer::Top,
            anchor,
            size: (w, CHIP_H),
            margin,
            keyboard: KeyboardInteractivity::None,
            input: true,
            namespace: "luneo-horizon",
            output: Some(out.clone()),
            tiny: false,
        };
        let same = app.ui.canvas.chips.get(&role) == Some(&chip);
        app.ui.canvas.chips.insert(role.clone(), chip);
        app.place(role.clone(), spec);
        if !same && app.surface_logical(&role).is_some() {
            draw_chip(app, &role);
        }
    }
}

fn draw_chip(app: &mut App, role: &Role) {
    let Some(chip) = app.ui.canvas.chips.get(role).cloned() else { return };
    let t = app.theme;
    app.present(role, |_, c, w, h| {
        let col = if chip.wait { t.accent } else { t.line };
        c.rrect(0.5, 0.5, w - 1.0, h - 1.0, 12.0, Rgba(12, 13, 17, 215));
        c.border(0.5, 0.5, w - 1.0, h - 1.0, 12.0, 1.0, col);
        let fb = font(&t, 16.0, true);
        let fr = font(&t, 16.0, false);
        let (arrow_l, text) = if chip.go == "prev" { ("← ", chip.text.clone()) } else { ("", chip.text.clone()) };
        let tail = if chip.go == "next" { " →" } else { "" };
        let full = c.text(-10000.0, 0.0, &format!("{arrow_l}{}{text}{tail}", chip.name), fb, t.text);
        let mut x = ((w - full) / 2.0).max(10.0);
        let fg = if chip.wait { t.accent } else { t.muted };
        if !arrow_l.is_empty() {
            x += c.text(x, h / 2.0, arrow_l, fr, fg);
        }
        x += c.text(x, h / 2.0, &chip.name, fb, if chip.wait { t.accent } else { t.text });
        x += c.text(x, h / 2.0, &text, fr, fg);
        if !tail.is_empty() {
            c.text(x, h / 2.0, tail, fr, fg);
        }
        Default::default()
    });
}

pub fn chip_configured(app: &mut App, role: &Role) {
    draw_chip(app, role);
}

/// A click on a horizon chip flies there.
pub fn input(app: &mut App, ev: &Input) -> bool {
    let Input::Click(role @ Role::Horizon(..), ..) = ev else { return false };
    let Some(chip) = app.ui.canvas.chips.get(role).cloned() else { return true };
    let to = match chip.go.as_str() {
        "prev" => crate::islemap::Go::Step(-1),
        "next" => crate::islemap::Go::Step(1),
        a => crate::islemap::Go::Window(a.to_string()),
    };
    if let Err(e) = crate::islemap::go(app, to) {
        eprintln!("luneod: horizon: {e}");
    }
    true
}

fn stop_timers(app: &mut App) {
    for t in [app.ui.canvas.breathe.take(), app.ui.canvas.details.take()].into_iter().flatten() {
        app.handle().remove(t);
    }
}

/// Paints `out`'s canvas from a scene in world coordinates shifted by (dx, dy): the flight's
/// scene at its landing place, without asking Hyprland or /proc anything (B-131 perf).
pub fn paint_shifted(app: &mut App, out: &str, sc: &Scene, dx: f32, dy: f32) {
    let role = Role::Canvas(out.to_string());
    if app.surface_logical(&role).is_none() {
        return;
    }
    let mut moved = sc.clone();
    for w in &mut moved.wins {
        w.x -= dx;
        w.y -= dy;
    }
    moved.board = moved.board.map(|(x, y)| (x - dx, y - dy));
    let breathe = if moved.waiting() { breathe_now(app) } else { 0.0 };
    let opos = app.core.hypr.as_ref().and_then(|h| h.model.monitors.iter().find(|m| m.name == out).map(|m| (m.x as f32, m.y as f32)));
    let sky = opos.and_then(|p| sky_of(app, p, &moved.key));
    app.ui.canvas.sigs.insert(out.to_string(), moved.hash((breathe * 20.0) as u32) ^ sky_hash(&sky));
    app.ui.canvas.commits += 1;
    let t = app.theme;
    app.set_opaque(&role, sky.is_some());
    app.present(&role, |_, c, w, h| {
        if let Some(k) = &sky {
            k.paint(c, w, h);
        }
        draw(c, &t, &moved, &|x, y| (x, y), 1.0, breathe, (w, h));
        Default::default()
    });
}

// ---------------------------------------------------------------------------------------------
// Sky (B-131): space behind the islands. One sky over all monitors: its point at a monitor's top
// left is the camera (`islemap::sky`, moved by every flight) plus the monitor's layout position.

/// Two hues per island, picked by its key.
const HUES: [(Rgba, Rgba); 8] = [
    (Rgba(230, 142, 13, 255), Rgba(122, 47, 208, 255)),
    (Rgba(24, 182, 160, 255), Rgba(42, 91, 216, 255)),
    (Rgba(208, 48, 122, 255), Rgba(58, 47, 160, 255)),
    (Rgba(32, 168, 216, 255), Rgba(138, 58, 208, 255)),
    (Rgba(216, 160, 32, 255), Rgba(26, 138, 144, 255)),
    (Rgba(224, 90, 106, 255), Rgba(48, 80, 192, 255)),
    (Rgba(60, 184, 120, 255), Rgba(42, 96, 176, 255)),
    (Rgba(216, 74, 48, 255), Rgba(106, 48, 176, 255)),
];

pub fn hues(key: &str) -> (Rgba, Rgba) {
    // FNV-1a: stable across runs (DefaultHasher is not promised to be).
    let h = key.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100_0000_01b3));
    HUES[(h % HUES.len() as u64) as usize]
}

/// Mixes two colours, `t` 0..1 towards `b`.
pub fn mix(a: Rgba, b: Rgba, t: f32) -> Rgba {
    let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Rgba(l(a.0, b.0), l(a.1, b.1), l(a.2, b.2), 255)
}

/// What the sky shows over one surface.
#[derive(Clone, Copy, Debug)]
pub struct Sky {
    /// Sky point at the surface's top left (logical px).
    pub at: (f32, f32),
    pub zoom: f32,
    pub hues: (Rgba, Rgba),
}

/// Depth of the nebula's texture (as in the shader).
const NEB_D: f32 = 0.06;

impl Sky {
    /// The stars over the whole surface.
    pub fn stars(&self, c: &mut Canvas, w: f32, h: f32) {
        let cam = (self.at.0 + w / 2.0, self.at.1 + h / 2.0);
        c.space(0.0, 0.0, w, h, cam, self.zoom, self.hues.0, self.hues.1, 0.0);
    }

    /// An island's nebula around (cx, cy) on the surface, `scale` its size (1 at rest): its
    /// texture is the one sky's, only its cloud moves with the island.
    #[allow(clippy::too_many_arguments)]
    pub fn nebula(&self, c: &mut Canvas, w: f32, h: f32, (cx, cy): (f32, f32), scale: f32, hues: (Rgba, Rgba), strength: f32) {
        if strength <= 0.001 {
            return;
        }
        let (hw, hh) = (w * 0.95 * scale, h * 1.4 * scale);
        if cx + hw < 0.0 || cx - hw > w || cy + hh < 0.0 || cy - hh > h {
            return;
        }
        let ln = 1.0 - (1.0 - self.zoom) * NEB_D * 3.0;
        let k = 1.0 / (ln * NEB_D);
        let cam = (self.at.0 + w / 2.0 + (cx - w / 2.0) * k, self.at.1 + h / 2.0 + (cy - h / 2.0) * k);
        c.nebula(cx - hw, cy - hh, 2.0 * hw, 2.0 * hh, cam, self.zoom, hues.0, hues.1, strength.min(1.0));
    }

    /// At rest: the stars and the island's nebula.
    pub fn paint(&self, c: &mut Canvas, w: f32, h: f32) {
        self.stars(c, w, h);
        self.nebula(c, w, h, (w / 2.0, h / 2.0), 1.0, self.hues, 1.0);
    }
}

pub fn sky_on(app: &App) -> bool {
    app.core.config.desktop.island_sky && on(app)
}

/// The resting sky over a monitor at layout position `pos` showing island `key`.
fn sky_of(app: &App, pos: (f32, f32), key: &str) -> Option<Sky> {
    let cam = crate::islemap::sky(app);
    sky_on(app).then(|| Sky { at: (cam.0 + pos.0, cam.1 + pos.1), zoom: 1.0, hues: hues(key) })
}

fn sky_hash(s: &Option<Sky>) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    s.map(|s| (s.at.0 as i32, s.at.1 as i32, (s.zoom * 1000.0) as i32, s.hues.0.0, s.hues.0.1, s.hues.0.2)).hash(&mut h);
    h.finish()
}

/// The layer got its size: paint it.
pub fn configured(app: &mut App, out: &str) {
    app.ui.canvas.sigs.remove(out);
    paint_all(app);
}

pub fn state(app: &App) -> Json {
    json!({
        "outputs": app.ui.canvas.sigs.keys().collect::<Vec<_>>(),
        "breathing": app.ui.canvas.breathe.is_some(),
        "runs": app.ui.canvas.runs,
        "run_ms": app.ui.canvas.run_us / 1000,
        "commits": app.ui.canvas.commits,
        "details": app.ui.canvas.details.is_some(),
        "git": app.ui.canvas.git.iter().map(|(k, (_, g))| (k.clone(), json!(g.as_ref().map(git_text)))).collect::<serde_json::Map<_, _>>(),
        "notes": app.ui.canvas.notes.as_ref().map(|n| n.iter().map(|(k, v)| (k.clone(), json!({ "notes": v.notes.len(), "list": v.list.as_ref().map(|l| l.items.len()) }))).collect::<serde_json::Map<_, _>>()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn win(x: f32, y: f32) -> Win {
        Win { addr: String::new(), x, y, w: 1000.0, h: 900.0, floating: false, order: 0, title: String::new(), detail: String::new(), agent: None, since: String::new() }
    }

    #[test]
    fn board_takes_a_free_spot() {
        let wins = vec![win(0.0, 0.0), win(1200.0, 0.0)];
        let (x, y) = board_spot(&wins).unwrap();
        // Not on a window.
        assert!(wins.iter().all(|w| x + 1000.0 <= w.x || x >= w.x + w.w || y + 900.0 <= w.y || y >= w.y + w.h));
        assert_eq!(git_text(&Git { branch: "main".into(), changed: 2, head: "7e44243".into(), ahead: 0 }), "main · 2 changed · 7e44243 · pushed");
    }
}
