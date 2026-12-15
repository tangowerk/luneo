//! Island canvas (B-131, KC 2026-12-12, mockups/islands2): what lies on an island around its
//! windows. This module keeps the island's facts and draws its pieces; crate::isleworld puts them
//! on luneo-wm's world surfaces, so they move with the island:
//!
//! - a column beside each window: what it is and does (a coding agent's session, state, current
//!   tool and how long; a terminal's folder; an app's title), and the island's name with its git
//!   state beside every tiled window (B-159);
//! - notes and a list pinned to the island (`island.note`, `island.list`; agents can write them
//!   through MCP);
//! - lines between windows: where one came from, which window an agent works in;
//! - a glow under a working agent's window, breathing amber while it waits for the user.

use std::collections::{HashMap, HashSet};
use std::hash::Hash;
use std::time::{Duration, Instant};

use luneo_render::{Canvas, Rgba};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

use crate::agents::Phase;
use crate::app::{App, Input};
use crate::panel::{Hit, Hits};

/// The column right of each window (isle.lua INFO, GAP): screens are wider than high, so the
/// island's facts stand beside the windows, not under them (KC 2026-12-13).
pub const INFO: f32 = 340.0;
pub const GAP: f32 = 24.0;
/// How old git facts may be before a repaint asks again.
const GIT_AGE: Duration = Duration::from_secs(15);
const BLUE: Rgba = Rgba(106, 168, 232, 255);
const GREEN: Rgba = Rgba(120, 190, 120, 255);

#[derive(Default)]
pub struct State {
    notes: Option<HashMap<String, IsleNotes>>,
    git: HashMap<String, (Instant, Option<Git>)>,
    git_busy: HashSet<String>,
    /// Lines between windows: origins and agents at work (crate::islelinks).
    pub links: crate::islelinks::Links,
    /// The note being written in place (crate::islenote).
    pub edit: Option<crate::islenote::Edit>,
    /// The folder picker at a name card (crate::islepick).
    pub pick: crate::islepick::State,
    /// The canvas as world surfaces on luneo-wm (crate::isleworld).
    pub world: crate::isleworld::State,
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
    /// The app's name, and whether an `[[island.rule]]` places its new windows (window card).
    pub app: String,
    pub pinned: bool,
}

/// Everything drawn for one island.
#[derive(Clone, Debug, Default)]
pub struct Scene {
    pub name: String,
    /// The island's key (its folder, else `#<id>`): its notes, and its sky colours.
    pub key: String,
    pub git: String,
    pub wins: Vec<Win>,
    pub notes: Vec<Note>,
    pub list: Option<List>,
    pub links: Vec<crate::islelinks::Link>,
    /// Another monitor to move the island to (SPEC 2026-12-15): the ISLAND section's second button.
    pub monitors: bool,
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
    st.notes.get_or_insert_with(load_notes)
}

/// The notes file; notes kept under a project name by an older luneod move to that project's
/// folder once (B-159; the file as it was stays as island-notes.json.pre-dirs).
fn load_notes() -> HashMap<String, IsleNotes> {
    let path = notes_path();
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    let mut all: HashMap<String, IsleNotes> = serde_json::from_str(&text).unwrap_or_default();
    if migrate_notes(&mut all, crate::islandir::migrated_key) {
        let bak = path.with_extension("json.pre-dirs");
        if !bak.exists() {
            let _ = std::fs::write(&bak, &text);
        }
        if let Ok(t) = serde_json::to_string_pretty(&all) {
            let tmp = path.with_extension("json.tmp");
            if std::fs::write(&tmp, t).is_ok() {
                let _ = std::fs::rename(&tmp, &path);
            }
        }
    }
    all
}

/// Moves notes from old keys to the ones `to` gives (joined with notes already there, numbered
/// after them); true when something moved.
fn migrate_notes(all: &mut HashMap<String, IsleNotes>, to: impl Fn(&str) -> Option<String>) -> bool {
    let moves: Vec<(String, String)> = all.keys().filter_map(|k| to(k).map(|t| (k.clone(), t))).collect();
    for (from, key) in &moves {
        let Some(old) = all.remove(from) else { continue };
        merge_notes(all, key, old);
    }
    !moves.is_empty()
}

/// An island got a folder: notes it had without one (under `#<id>` or a name given by hand) go
/// with it. Notes of a folder stay with that folder.
pub fn island_renamed(app: &mut App, id: u32, old: &str, new: &str) {
    let from = if old.starts_with('#') || old.is_empty() { format!("#{id}") } else { old.to_string() };
    if crate::islandir::is_dir(&from) || from == new || new.starts_with('#') {
        return;
    }
    let all = notes(app);
    let Some(n) = all.remove(&from) else { return };
    merge_notes(all, new, n);
    save_notes(app);
    changed(app);
}

/// Adds `old`'s notes (and its list, when `key` has none) to the notes of `key`.
pub(crate) fn merge_notes(all: &mut HashMap<String, IsleNotes>, key: &str, old: IsleNotes) {
    let e = all.entry(key.to_string()).or_default();
    let mut next = e.notes.iter().map(|n| n.id).max().unwrap_or(0);
    for mut n in old.notes {
        next += 1;
        n.id = next;
        e.notes.push(n);
    }
    if e.list.is_none() {
        e.list = old.list;
    }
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

/// The key of the island the camera is on: its folder, else `#<id>`.
pub fn focused_key(app: &App) -> Option<String> {
    crate::isleworld::focused_key(app)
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

/// luneo-wm's name of island `id`: its folder (B-159), a name given by hand, or empty.
fn isle_name(app: &App, id: i64) -> String {
    app.core.wm.islands.iter().find(|i| i.id as i64 == id).map(|i| i.name.clone()).filter(|n| !n.starts_with('#')).unwrap_or_default()
}

/// The key an island's notes are kept under: its name (its folder), else `#<id>`.
pub(crate) fn isle_key(app: &App, id: i64) -> String {
    let n = isle_name(app, id);
    if n.is_empty() { format!("#{id}") } else { n }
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

/// Replaces a note's text; returns the old text (for the undo).
pub fn edit_note(app: &mut App, island: Option<String>, id: u64, text: &str) -> Result<(String, String), String> {
    let key = island.or_else(|| focused_key(app)).ok_or("no island")?;
    let text = text.trim();
    if text.is_empty() {
        return Err("the note is empty (island.unnote removes it)".into());
    }
    let all = notes(app);
    let n = all.get_mut(&key).and_then(|e| e.notes.iter_mut().find(|n| n.id == id)).ok_or_else(|| format!("no note {id} on {key}"))?;
    let old = std::mem::replace(&mut n.text, text.chars().take(400).collect());
    save_notes(app);
    changed(app);
    Ok((key, old))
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
    let o = crate::spawn::command("git").arg("-C").arg(dir).args(["status", "--porcelain=v2", "--branch"]).output().ok()?;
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

/// Git facts of an island's folder (`~` form), asking again in the background when they are old.
fn git_of(app: &mut App, project: &str) -> String {
    if project.is_empty() {
        return String::new();
    }
    let st = &mut app.ui.canvas;
    let fresh = st.git.get(project).is_some_and(|(t, _)| t.elapsed() < GIT_AGE);
    let known = st.git.get(project).and_then(|(_, g)| g.as_ref()).map(git_text).unwrap_or_default();
    if !fresh && !st.git_busy.contains(project) {
        st.git_busy.insert(project.to_string());
        let dir = crate::islandir::expand(project);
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
fn win_of(app: &App, c: &crate::wintypes::Client, x: f32, y: f32) -> Win {
    let order = u64::from_str_radix(c.stable_id.trim_start_matches("0x"), 16).unwrap_or(0);
    let agent = app.core.agents.list.iter().find(|s| s.window.as_deref() == Some(c.address.as_str()));
    let app_name = app.ui.pal.apps.for_class(&c.class).map(|a| a.name.clone()).unwrap_or_else(|| c.class.clone());
    let pinned = crate::islandir::app_rule(&app.core.config.island.rule, &c.class).is_some();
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
            let ident = (c.pid > 0 && crate::launch::is_terminal(&c.class)).then(|| ident(c.pid)).flatten();
            match ident {
                Some(i) => (i, c.title.clone(), None, String::new()),
                None => (app_name.clone(), c.title.clone(), None, String::new()),
            }
        }
    };
    Win { addr: c.address.clone(), x, y, w: c.size.0 as f32, h: c.size.1 as f32, floating: c.floating, order, title, detail, agent: phase, since, app: app_name, pinned }
}

/// The scene of workspace `ws` with its windows' positions mapped by `pos` (screen or world).
pub fn scene(app: &mut App, clients: &[crate::wintypes::Client], ws: i64, pos: &dyn Fn(&crate::wintypes::Client) -> Option<(f32, f32)>) -> Scene {
    let wins: Vec<Win> = clients
        .iter()
        .filter(|c| c.place.id() == Some(ws) && c.mapped && !c.hidden && !c.full.on())
        .filter_map(|c| pos(c).map(|(x, y)| win_of(app, c, x, y)))
        .collect();
    let key = isle_key(app, ws);
    let dir = isle_name(app, ws);
    let git = if crate::islandir::is_dir(&dir) { git_of(app, &dir) } else { String::new() };
    let n = notes_of(app, &key);
    let name = crate::islandir::label(&dir);
    let addrs: Vec<&str> = wins.iter().map(|w| w.addr.as_str()).collect();
    let links = crate::islelinks::among(app, clients, &addrs);
    let st = &app.core.wm;
    let monitors = st.islands.iter().any(|i| i.slot > 0) && st.outputs.iter().filter(|o| o.enabled).count() > 1;
    Scene { name, key, git, wins, notes: n.notes, list: n.list, links, monitors }
}

// ---------------------------------------------------------------------------------------------
// Drawing

pub(crate) fn font(t: &crate::theme::Theme, px: f32, strong: bool) -> luneo_render::Font {
    crate::panel::ui(t, px.max(3.0), strong)
}

/// The dots of a line from window `a` to `b` in world coordinates: (x, y, radius, colour).
pub fn link_dots(a: &Win, b: &Win, work: bool) -> Vec<(f32, f32, f32, Rgba)> {
    let (ax, ay) = (a.x + a.w / 2.0, a.y + a.h / 2.0);
    let (bx, by) = (b.x + b.w / 2.0, b.y + b.h / 2.0);
    let (qx, qy) = ((ax + bx) / 2.0, (ay + by) / 2.0 - 160.0);
    let len = ((bx - ax).powi(2) + (by - ay).powi(2)).sqrt() * 1.1;
    let (step, r, col) = if work { (14.0, 3.2, Rgba(BLUE.0, BLUE.1, BLUE.2, 220)) } else { (26.0, 2.6, Rgba(230, 142, 13, 90)) };
    let n = (len / step).ceil().max(2.0) as usize;
    (0..=n)
        .map(|i| {
            let u = i as f32 / n as f32;
            let x = (1.0 - u).powi(2) * ax + 2.0 * u * (1.0 - u) * qx + u * u * bx;
            let y = (1.0 - u).powi(2) * ay + 2.0 * u * (1.0 - u) * qy + u * u * by;
            (x, y, r, col)
        })
        .collect()
}

/// The halo's colour of an agent's window (None: no agent at work or waiting).
pub fn halo_color(w: &Win, breathe: f32) -> Option<Rgba> {
    match w.agent {
        Some(Phase::Working) => Some(Rgba(BLUE.0, BLUE.1, BLUE.2, 170)),
        Some(Phase::NeedsYou) => Some(Rgba(230, 142, 13, (130.0 + 100.0 * breathe) as u8)),
        _ => None,
    }
}

/// How far the halo reaches beyond the window (logical px at scale 1).
pub const HALO: f32 = 4.0 + GLOW + 6.0;
const GLOW: f32 = 136.0;

/// The glow around an agent's window: a mist that fades out and frays into the nebula's noise
/// (KC 2026-12-14: more diffuse than the old double halo), the same for a window every paint.
pub fn draw_halo(c: &mut Canvas, w: &Win, map: &dyn Fn(f32, f32) -> (f32, f32), s: f32, breathe: f32) {
    if let Some(col) = halo_color(w, breathe) {
        let (sx, sy) = map(w.x - 4.0, w.y - 4.0);
        let (ww, wh) = ((w.w + 8.0) * s, (w.h + 8.0) * s);
        c.glow(sx, sy, ww, wh, 14.0 * s, GLOW * s, (w.order % 97) as f32 * 1.7, col);
    }
}

/// The column's look (KC 2026-12-14, B-158: calmer): cards of one width, one corner radius and
/// one inset; one text size and a small one, plus the island's name.
pub(crate) const RADIUS: f32 = 10.0;
const INSET: f32 = 18.0;
const SPACE: f32 = 14.0;
pub(crate) const BODY: f32 = 18.0;
const SMALL: f32 = 15.0;
const NAME: f32 = 26.0;
/// Section headings of the column's panel.
const LABEL: f32 = 12.0;
const CARD: Rgba = Rgba(13, 14, 19, 200);

/// A line of an agent's text without markdown marks ("**Stand:**", "# x", "- y", `code`).
fn plain(s: &str) -> String {
    let t = s.trim_start_matches(['#', '>', ' ']);
    let t = t.strip_prefix("- ").or_else(|| t.strip_prefix("* ")).unwrap_or(t);
    t.replace("**", "").replace("__", "").replace('`', "")
}

/// One window's column at (x0, top) down to `bottom`, `cw` wide: the island's facts when `home`,
/// an agent's state, notes and list (their click regions go into `hits`).
#[allow(clippy::too_many_arguments)]
pub fn draw_column(c: &mut Canvas, t: &crate::theme::Theme, sc: &Scene, w: &Win, home: bool, (x0, top, bottom, cw): (f32, f32, f32, f32), s: f32, hits: &mut Hits) {
    let (pad, gap, inner) = (INSET * s, SPACE * s, cw - 2.0 * INSET * s);
    let (body, small) = (font(t, BODY * s, false), font(t, SMALL * s, false));
    let mut y = top;
    // One dark panel with sections (KC 2026-12-15, mockups/islands4 A): Island, Window, Notes.
    // Each has a small heading and at most one button on its right; a click anywhere in a
    // section does what its button says.
    let label = font(t, LABEL * s, true);
    let head = pad + 20.0 * s;
    let mut secs: Vec<(Sec, f32)> = Vec::new();
    let island = home && !sc.name.is_empty();
    let fname = font(t, NAME * s, true);
    let git = if island && !sc.git.is_empty() { git_lines(c, &sc.git, small, inner) } else { Vec::new() };
    if island {
        secs.push((Sec::Island, head + 38.0 * s + git.len() as f32 * 22.0 * s + pad));
    }
    // The window: its app, an agent's state and what it does, else the window's title.
    let lines: Vec<String> = match w.agent {
        Some(_) if !w.detail.is_empty() => crate::chats::wrap_text(c, &plain(&w.detail), small, inner).into_iter().take(3).collect(),
        Some(_) => Vec::new(),
        None => (!w.detail.is_empty() && w.detail != w.app).then(|| crate::panel::fit(c, &w.detail, small, inner)).into_iter().collect(),
    };
    if !w.app.is_empty() {
        secs.push((Sec::Window, head + 32.0 * s + lines.len() as f32 * 22.0 * s + pad));
    }
    // Notes, the newest first (a new one is always seen), as rows of the Notes section.
    let mut notes: Vec<(u64, Vec<String>, String, f32)> = Vec::new();
    if home && !sc.key.is_empty() {
        for n in sc.notes.iter().rev() {
            let ls: Vec<String> = crate::chats::wrap_text(c, &n.text, body, inner).into_iter().take(6).collect();
            let by = if n.by.is_empty() { ago(n.t) } else { format!("{} · {}", n.by, ago(n.t)) };
            let h = (ls.len() as f32 * 24.0 + 22.0 + 18.0) * s;
            notes.push((n.id, ls, by, h));
        }
        // As many as fit under the sections above.
        let above: f32 = secs.iter().map(|x| x.1).sum();
        let mut room = bottom - y - above - head - 12.0 * s;
        let fit = notes.iter().take_while(|n| {
            room -= n.3;
            room >= 0.0
        }).count();
        notes.truncate(fit);
        secs.push((Sec::Notes, head + 12.0 * s + notes.iter().map(|n| n.3).sum::<f32>()));
    }
    // Only the sections that fit.
    let mut total = 0.0;
    secs.retain(|(_, h)| {
        let fits = y + total + h <= bottom;
        if fits {
            total += h;
        }
        fits
    });
    if !secs.is_empty() {
        // A dark backing: readable on stars, nebula and glow alike.
        c.rrect(x0, y, cw, total, RADIUS * s, CARD);
    }
    for (k, (sec, h)) in secs.iter().enumerate() {
        if k > 0 {
            c.rect(x0 + pad, y, inner, 1.0, Rgba(255, 255, 255, 22));
        }
        let hy = y + pad + 4.0 * s;
        let (title, button, hit) = match sec {
            Sec::Island => ("ISLAND".to_string(), "Folder ›", Hit::IsleDir(w.addr.clone())),
            Sec::Window => (if w.pinned { "WINDOW · ALWAYS HERE".into() } else { "WINDOW".into() }, "Move ›", Hit::IsleWin(w.addr.clone())),
            Sec::Notes => (format!("NOTES · {}", sc.notes.len()), "+ Note", Hit::IsleNoteAdd(sc.key.clone())),
        };
        c.text(x0 + pad, hy, &title, label, t.faint);
        // The one button: quiet text in a hairline frame.
        let bw = c.measure(button, small) + 18.0 * s;
        let bx = x0 + cw - pad - bw;
        c.border(bx, hy - 12.0 * s, bw, 24.0 * s, 6.0 * s, 1.0, Rgba(255, 255, 255, 30));
        c.text(bx + 9.0 * s, hy, button, small, t.faint);
        // The Notes section's rows are notes of their own: only its heading adds one.
        let hit_h = if matches!(sec, Sec::Notes) { head + 12.0 * s } else { *h };
        hits.push(x0, y, cw, hit_h, hit);
        // The island to the next monitor: a second button left of Folder, its own hit.
        if matches!(sec, Sec::Island) && sc.monitors {
            let mb = "Monitor ›";
            let mw = c.measure(mb, small) + 18.0 * s;
            let mx = bx - 8.0 * s - mw;
            c.border(mx, hy - 12.0 * s, mw, 24.0 * s, 6.0 * s, 1.0, Rgba(255, 255, 255, 30));
            c.text(mx + 9.0 * s, hy, mb, small, t.faint);
            hits.push(mx - 4.0 * s, hy - 16.0 * s, mw + 8.0 * s, 32.0 * s, Hit::IsleMon(w.addr.clone()));
        }
        let cy = y + head + 14.0 * s;
        match sec {
            Sec::Island => {
                let name = crate::panel::fit(c, &sc.name, fname, inner - 18.0 * s);
                let r = 4.0 * s;
                c.rrect(x0 + pad, cy + 2.0 * s - r, 2.0 * r, 2.0 * r, r, t.accent);
                c.text(x0 + pad + 18.0 * s, cy + 2.0 * s, &name, fname, t.text);
                for (k, l) in git.iter().enumerate() {
                    c.text(x0 + pad, cy + (30.0 + k as f32 * 22.0) * s, l, small, t.muted);
                }
            }
            Sec::Window => {
                // The app left, an agent's state right.
                let mut right = 0.0;
                if let Some(phase) = w.agent {
                    let (dot, state) = match phase {
                        Phase::NeedsYou => (t.accent, "needs you"),
                        Phase::Working => (BLUE, "working"),
                        Phase::Done => (GREEN, "done"),
                        Phase::Other => (t.muted, "running"),
                    };
                    let st = crate::panel::fit(c, &format!("{state} · {}", w.title), small, inner * 0.6);
                    let sw = c.measure(&st, small);
                    c.text(x0 + cw - pad - sw, cy, &st, small, t.muted);
                    let r = 4.0 * s;
                    c.rrect(x0 + cw - pad - sw - 14.0 * s, cy - r, 2.0 * r, 2.0 * r, r, dot);
                    right = sw + 24.0 * s;
                }
                let app_name = crate::panel::fit(c, &w.app, body, inner - right);
                c.text(x0 + pad, cy, &app_name, body, t.text);
                for (k, l) in lines.iter().enumerate() {
                    c.text(x0 + pad, cy + (28.0 + k as f32 * 22.0) * s, l, small, t.muted);
                }
            }
            Sec::Notes => {
                let mut ny = y + head + 12.0 * s;
                for (id, ls, by, nh) in &notes {
                    c.rect(x0 + pad, ny, inner, 1.0, Rgba(255, 255, 255, 14));
                    for (k, l) in ls.iter().enumerate() {
                        c.text(x0 + pad, ny + (20.0 + k as f32 * 24.0) * s, l, body, t.text);
                    }
                    c.text(x0 + pad, ny + (20.0 + ls.len() as f32 * 24.0) * s, by, small, t.faint);
                    hits.push(x0, ny, cw, *nh, Hit::IsleNote(sc.key.clone(), *id));
                    ny += nh;
                }
            }
        }
        y += h;
    }
    if !secs.is_empty() {
        y += gap;
    }
    if !home {
        return;
    }
    // Then the list.
    if let Some(l) = &sc.list {
        let room = ((bottom - y) / s - 2.0 * INSET - 26.0) / 32.0;
        let shown = (room.max(0.0) as usize).min(l.items.len());
        if shown > 0 {
            let h = 2.0 * pad + (26.0 + shown as f32 * 32.0) * s;
            c.rrect(x0, y, cw, h, RADIUS * s, CARD);
            let ly = y + pad + 10.0 * s;
            c.text(x0 + pad, ly, &l.title.to_uppercase(), font(t, SMALL * s, true), t.faint);
            for (k, it) in l.items.iter().take(shown).enumerate() {
                let iy = ly + (36.0 + k as f32 * 32.0) * s;
                c.rect(x0 + pad, iy - 16.0 * s, inner, 1.0, Rgba(255, 255, 255, 14));
                let it = if k + 1 == shown && shown < l.items.len() {
                    format!("+ {} more", l.items.len() - k)
                } else {
                    crate::panel::fit(c, it, body, inner)
                };
                c.text(x0 + pad, iy, &it, body, t.text);
            }
        }
    }
}

/// The sections of a column's panel.
enum Sec {
    Island,
    Window,
    Notes,
}

/// The git line in lines that fit `w`, broken between its " · " parts (a part too long on its
/// own is shortened).
fn git_lines(c: &mut Canvas, git: &str, f: luneo_render::Font, w: f32) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for part in git.split(" · ") {
        let joined = out.last().map(|l| format!("{l} · {part}"));
        match joined {
            Some(j) if c.measure(&j, f) <= w => *out.last_mut().unwrap() = j,
            _ => out.push(crate::panel::fit(c, part, f, w)),
        }
    }
    out
}

// ---------------------------------------------------------------------------------------------
// Repaints: the canvas lives in luneo-wm's world surfaces (crate::isleworld).

/// Something on an island changed: repaint soon (coalesced).
pub fn changed(app: &mut App) {
    changed_in(app, Duration::from_millis(40));
}

pub fn changed_in(app: &mut App, d: Duration) {
    crate::isleworld::changed_in(app, d);
}

/// A click on a note or "+ note" writes in place.
pub fn input(app: &mut App, ev: &Input) -> bool {
    crate::islenote::input(app, ev) || crate::islepick::input(app, ev) || crate::isleworld::input(app, ev)
}

// ---------------------------------------------------------------------------------------------
// Colours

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

pub fn state(app: &App) -> Json {
    json!({
        "links": app.ui.canvas.links.state(),
        "git": app.ui.canvas.git.iter().map(|(k, (_, g))| (k.clone(), json!(g.as_ref().map(git_text)))).collect::<serde_json::Map<_, _>>(),
        "notes": app.ui.canvas.notes.as_ref().map(|n| n.iter().map(|(k, v)| (k.clone(), json!({ "notes": v.notes.len(), "list": v.list.as_ref().map(|l| l.items.len()) }))).collect::<serde_json::Map<_, _>>()),
    })
}

#[cfg(test)]
mod tests {

    #[test]
    fn notes_move_to_their_folder() {
        let note = |id, t: &str| Note { id, text: t.into(), by: String::new(), t: 0 };
        let mut all: HashMap<String, IsleNotes> = HashMap::new();
        all.insert("luneo".into(), IsleNotes { notes: vec![note(1, "a"), note(2, "b")], list: None });
        all.insert("~/projects/luneo".into(), IsleNotes { notes: vec![note(1, "c")], list: None });
        all.insert("gone".into(), IsleNotes { notes: vec![note(1, "d")], list: None });
        let to = |k: &str| (k == "luneo").then(|| "~/projects/luneo".to_string());
        assert!(migrate_notes(&mut all, to));
        let l = &all["~/projects/luneo"].notes;
        assert_eq!(l.iter().map(|n| (n.id, n.text.as_str())).collect::<Vec<_>>(), vec![(1, "c"), (2, "a"), (3, "b")]);
        assert!(!all.contains_key("luneo"));
        assert!(all.contains_key("gone"), "a name without a folder keeps its notes");
        assert!(!migrate_notes(&mut all, to));
    }
    use super::*;

    #[test]
    fn plain_drops_markdown_marks() {
        assert_eq!(plain("**Stand:** Du arbeitest in `luneo`"), "Stand: Du arbeitest in luneo");
        assert_eq!(plain("## Next steps"), "Next steps");
        assert_eq!(plain("- item one"), "item one");
        assert_eq!(plain("a - b"), "a - b");
    }

    #[test]
    fn git_line() {
        assert_eq!(git_text(&Git { branch: "main".into(), changed: 2, head: "7e44243".into(), ahead: 0 }), "main · 2 changed · 7e44243 · pushed");
    }
}
