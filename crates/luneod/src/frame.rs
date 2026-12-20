//! luneo's frame (B-199 step 1a, mockups/b199-frame D): on every monitor a status line on top
//! (clock and date, agent sessions, music, status chips) and the app list on the left (search, every
//! open app with its identity). Both are layer surfaces with an exclusive zone, so windows keep
//! out of them; the status line is created first and spans the whole width (the compositor
//! arranges zones in creation order), the list starts below it.
//!
//! Drawn only when what they show changes: the modules that own the data call [`touch`], which
//! compares each surface's view with the one drawn last at the next idle moment. The clock ticks
//! once a minute.
//!
//! Step 1b (the stage): the list is luneo-wm's app list in place order (v28 apps); a click shows
//! the app on the monitor whose list was clicked (fetched from another one, or brought back when
//! hidden). luneod tells luneo-wm each app's identity (`key_of`), by which it keeps the places.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::time::Duration;

use calloop::RegistrationToken;
use calloop::timer::{TimeoutAction, Timer};
use luneo_render::{Canvas, Rgba};
use smithay_client_toolkit::shell::wlr_layer::{Anchor, KeyboardInteractivity, Layer};

use crate::app::{App, Input, Role, Spec};
use crate::palette::Mode;
use crate::theme::Theme;
use crate::panel::{self, Hit, Hits};

/// Height of the status line (logical px).
pub const TOP_H: u32 = 40;
/// Width of the app list; on monitors narrower than [`SMALL_BELOW`] the small one.
const LIST_W: u32 = 244;
const LIST_W_SMALL: u32 = 170;
const SMALL_BELOW: f32 = 1600.0;
/// App list geometry.
const PAD: f32 = 10.0;
const SEARCH_H: f32 = 34.0;
const ROW_H: f32 = 42.0;
const ROW_GAP: f32 = 2.0;
const TILE: f32 = 30.0;
/// Status line chips.
const CHIP_H: f32 = 26.0;
const MUSIC_W: f32 = 260.0;

const I_SEARCH: &str = "\u{f002}";
const I_PLAY: &str = "\u{f04b}";
const I_PAUSE: &str = "\u{f04c}";
const I_BELL: &str = "\u{f009a}";
const I_NOTE: &str = "\u{f039e}";
/// A note or checklist line under the focused app (B-199 S4).
const NOTE_H: f32 = 20.0;
/// Notes and checklist items shown under the focused app (the rest: count, search).
const NOTES_MAX: usize = 3;
const ITEMS_MAX: usize = 5;

/// Monogram colours for apps without an icon (picked by the name's hash).
const MONO: [u32; 8] = [0xe68e0d, 0x7fb069, 0x6fa8dc, 0xc678dd, 0xe06c75, 0x56b6c2, 0xd19a66, 0x98c379];

#[derive(Default)]
pub struct State {
    /// The identity luneo-wm was told per app (set_app_key).
    keys: HashMap<u32, String>,
    /// When luneod first saw each app (a terminal's folder settles only after its shell started).
    born: HashMap<u32, std::time::Instant>,
    /// A later look at identities is due (send_keys).
    keys_due: bool,
    /// Fingerprint of the view each surface showed last.
    drawn: HashMap<Role, u64>,
    /// A comparison waits for the next idle moment.
    due: bool,
    clock: Option<RegistrationToken>,
    /// App list scroll per output (logical px).
    scroll: HashMap<String, f32>,
    /// Height the unfolded notes add to each output's list (scroll range).
    extra: HashMap<String, f32>,
    /// The coding agent running in each terminal window, looked up at most every few seconds.
    agent_in: HashMap<u32, (std::time::Instant, Option<crate::agents::Agent>)>,
}

/// What a click on the frame means.
#[derive(Clone, Debug, PartialEq)]
pub enum FHit {
    Clock,
    /// A status chip: audio, network, bluetooth, battery, notify.
    Chip(&'static str),
    Music,
    MusicPlay,
    /// The agent sessions' dots: the Agents app.
    Agents,
    Search,
    /// An app (window id).
    App(u32),
    /// A note under the focused app (window id, note id; None: a new one).
    Note(u32, Option<u64>),
    /// The browser controls in the status line (B-199 step 4b) for this browser app.
    WebBack(u32),
    WebForward(u32),
    WebReload(u32),
    WebAddress(u32),
    WebStar(u32),
}

/// Whether an app shows, and where.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Seen {
    Hidden,
    /// On a shown workspace of another monitor.
    Elsewhere,
    Here,
    /// Here, with the keyboard.
    Focused,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct AppView {
    id: u32,
    name: String,
    sub: String,
    icon: Option<String>,
    seen: Seen,
    /// Its agent asks something.
    needs: bool,
    /// Its notes (id, text) and checklist (title, items), by its identity (B-199 S4).
    notes: Vec<(u64, String)>,
    list: Option<(String, Vec<String>)>,
}

impl AppView {
    /// Lines unfolded under the entry: the focused app's notes and checklist, "+ note".
    fn unfolded(&self) -> usize {
        if self.seen != Seen::Focused || self.notes.is_empty() && self.list.is_none() {
            return 0;
        }
        let list = self.list.as_ref().map_or(0, |(_, i)| 1 + i.len().min(ITEMS_MAX));
        self.notes.len().min(NOTES_MAX) + list + 1
    }

    fn height(&self) -> f32 {
        ROW_H + self.unfolded() as f32 * NOTE_H + if self.unfolded() > 0 { 6.0 } else { 0.0 }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct ChipView {
    key: &'static str,
    glyph: String,
    text: String,
    off: bool,
    bad: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct MusicView {
    title: String,
    artist: String,
    playing: bool,
    cover: Option<u64>,
}

/// One agent session's dot in the status line (B-189).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Dot {
    Waits,
    Works,
    Done,
    Other,
}

/// The browser app a monitor shows in front: its controls and address in the status line.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct WebView {
    win: u32,
    host: String,
    /// The rest of the address after the host (path, query).
    rest: String,
    /// https (Some(true)), http (Some(false)), else no lock.
    secure: Option<bool>,
    loading: bool,
    /// The page is bookmarked (the star is filled).
    marked: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct TopView {
    time: String,
    date: String,
    web: Option<WebView>,
    chips: Vec<ChipView>,
    music: Option<MusicView>,
    /// Agent sessions, waiting ones first.
    agents: Vec<Dot>,
    small: bool,
}

/// Outputs that get a frame: KC's monitors (no agent test monitors) without a fullscreen window
/// (a real fullscreen app gets the whole monitor, Q7).
fn outputs(app: &App) -> Vec<String> {
    app.user_output_names().into_iter().filter(|o| !crate::wmc::fullscreen_on(&app.core.wm, o)).collect()
}

fn small(app: &App, output: &str) -> bool {
    app.output_size(Some(output)).is_some_and(|(w, _)| w < SMALL_BELOW)
}

/// Creates / removes the frame's surfaces to match monitors, config and fullscreen windows.
pub fn sync(app: &mut App) {
    let outs = outputs(app);
    for r in app.roles() {
        if let Role::FrameTop(o) | Role::FrameList(o) = &r
            && !outs.contains(o)
        {
            app.destroy(&r);
            app.ui.frame.drawn.remove(&r);
        }
    }
    for o in &outs {
        let (top, list) = (Role::FrameTop(o.clone()), Role::FrameList(o.clone()));
        let lw = if small(app, o) { LIST_W_SMALL } else { LIST_W };
        let spec = |anchor, size| Spec {
            layer: Layer::Top,
            anchor,
            size,
            margin: [0; 4],
            keyboard: KeyboardInteractivity::None,
            input: true,
            namespace: "luneo-frame",
            output: Some(o.clone()),
            tiny: false,
        };
        app.place(top.clone(), spec(Anchor::TOP | Anchor::LEFT | Anchor::RIGHT, (0, TOP_H)));
        app.set_exclusive_zone(&top, TOP_H as i32);
        // The status line must be older than the list to span the whole width: a list made
        // before it (or before it was made again, e.g. once its output got known) is made anew.
        let roles = app.roles();
        let at = |r: &Role| roles.iter().position(|x| x == r);
        if let (Some(t), Some(l)) = (at(&top), at(&list))
            && l < t
        {
            app.destroy(&list);
            app.ui.frame.drawn.remove(&list);
        }
        app.place(list.clone(), spec(Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT, (lw, 0)));
        app.set_exclusive_zone(&list, lw as i32);
    }
    clock_timer(app, !outs.is_empty());
    touch(app);
}

/// The window model changed: fullscreen windows take the frame away, and the list follows.
pub fn wm_changed(app: &mut App) {
    send_keys(app);
    let want = outputs(app);
    let have: Vec<String> = app.roles().into_iter().filter_map(|r| if let Role::FrameTop(o) = r { Some(o) } else { None }).collect();
    if want.len() != have.len() || want.iter().any(|o| !have.contains(o)) {
        sync(app);
    } else {
        touch(app);
    }
}

/// Something the frame shows may have changed: compared and drawn at the next idle moment.
pub fn touch(app: &mut App) {
    if app.ui.frame.due || !app.roles().iter().any(|r| matches!(r, Role::FrameTop(_) | Role::FrameList(_))) {
        return;
    }
    app.ui.frame.due = true;
    app.handle().insert_idle(|app| {
        app.ui.frame.due = false;
        refresh(app);
    });
}

/// Images arrived (app glyphs drawn as monograms meanwhile): everything again.
pub fn images_loaded(app: &mut App) {
    theme_changed(app);
}

/// Theme switched: everything again.
pub fn theme_changed(app: &mut App) {
    app.ui.frame.drawn.clear();
    touch(app);
}

/// Repaint after configure / scale change.
pub fn redraw(app: &mut App, role: &Role) {
    app.ui.frame.drawn.remove(role);
    draw(app, role);
}

fn refresh(app: &mut App) {
    for r in app.roles() {
        if matches!(r, Role::FrameTop(_) | Role::FrameList(_)) {
            draw(app, &r);
        }
    }
}

fn clock_timer(app: &mut App, on: bool) {
    if !on {
        if let Some(t) = app.ui.frame.clock.take() {
            app.handle().remove(t);
        }
        return;
    }
    if app.ui.frame.clock.is_some() {
        return;
    }
    let next = || Duration::from_secs((60 - crate::status::clock().1.min(59)) as u64) + Duration::from_millis(50);
    app.ui.frame.clock = app
        .handle()
        .insert_source(Timer::from_duration(next()), move |_, _, app: &mut App| {
            touch(app);
            TimeoutAction::ToDuration(next())
        })
        .ok();
}

fn fingerprint(v: &impl Hash, t: &Theme, size: Option<(u32, u32)>, extra: u32) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    v.hash(&mut h);
    format!("{:?}", t.name).hash(&mut h);
    size.hash(&mut h);
    extra.hash(&mut h);
    h.finish()
}

fn draw(app: &mut App, role: &Role) {
    if !app.is_mapped(role) && app.surface_size(role).is_none_or(|s| s.0 == 0) {
        return;
    }
    let t = app.theme;
    match role {
        Role::FrameTop(o) => {
            let v = top_view(app, o);
            let fp = fingerprint(&v, &t, app.surface_size(role), 0);
            if app.ui.frame.drawn.get(role) == Some(&fp) {
                return;
            }
            if app.present(role, move |_, c, w, h| paint_top(c, &t, &v, w, h)) {
                app.ui.frame.drawn.insert(role.clone(), fp);
            }
        }
        Role::FrameList(o) => {
            let v = list_view(app, o);
            let extra: f32 = v.iter().map(|a| a.height() - ROW_H).sum();
            app.ui.frame.extra.insert(o.clone(), extra);
            let scroll = app.ui.frame.scroll.get(o).copied().unwrap_or(0.0);
            let fp = fingerprint(&v, &t, app.surface_size(role), scroll.to_bits());
            if app.ui.frame.drawn.get(role) == Some(&fp) {
                return;
            }
            let compact = small(app, o);
            if app.present(role, move |app, c, w, h| paint_list(app, c, &t, &v, compact, scroll, w, h)) {
                app.ui.frame.drawn.insert(role.clone(), fp);
            }
        }
        _ => {}
    }
}

// ---------------------------------------------------------------------------------------------
// Views

fn top_view(app: &App, output: &str) -> TopView {
    let (s, _) = crate::status::clock();
    let (date, time) = s.rsplit_once("  ").map_or((String::new(), s.clone()), |(d, t)| (d.to_string(), t.to_string()));
    let small = small(app, output);
    let mut chips = Vec::new();
    let chip = |key, glyph: &str, text: String, off, bad| ChipView { key, glyph: glyph.to_string(), text, off, bad };
    if let Some(l) = app.core.audio.as_ref().and_then(|a| a.level(crate::audio::Target::Output)) {
        chips.push(if l.muted { chip("audio", "\u{f0581}", "muted".into(), true, false) } else { chip("audio", "\u{f057e}", format!("{} %", l.percent), false, false) });
    }
    if !small {
        let wifi_off = app.core.network.as_ref().is_some_and(|n| n.radio.iface.is_some() && !n.radio.enabled);
        let (g, text, bad, _vpn) = panel::net_chip(app.core.sysbus.as_ref().map(|s| &s.state), wifi_off);
        chips.push(chip("network", g, text, false, bad));
        if let Some(b) = app.core.bluetooth.as_ref() {
            let powered = b.adapter.as_ref().is_some_and(|a| a.powered);
            match (powered, b.devices.iter().find(|d| d.connected)) {
                (true, Some(d)) => chips.push(chip("bluetooth", "\u{f00b1}", d.name.clone(), false, false)),
                (true, None) => chips.push(chip("bluetooth", "\u{f00af}", "on".into(), false, false)),
                (false, _) => chips.push(chip("bluetooth", "\u{f00b2}", "off".into(), true, false)),
            }
        }
    }
    if let Some(b) = app.core.sysbus.as_ref().and_then(|s| s.state.battery.as_ref()) {
        let low = !b.plugged && b.percent <= 15;
        chips.push(chip("battery", &panel::battery_icon(b.percent, b.charging), format!("{} %", b.percent), false, low));
    }
    // Browser downloads: running ones with their progress, a finished one for a minute.
    let ds = crate::browser::pages::shown_downloads(app);
    if !ds.is_empty() {
        let running: Vec<_> = ds.iter().filter(|d| d.running()).collect();
        let bad = ds.iter().any(|d| d.state == "interrupted");
        let ch = if running.is_empty() {
            let last = ds.iter().max_by_key(|d| d.id).expect("one");
            let g = if bad { "\u{f071}" } else { "\u{f00c}" };
            chip("download", g, panel_short(last.name(), 22), false, bad)
        } else {
            let (got, all): (u64, u64) = running.iter().fold((0, 0), |a, d| (a.0 + d.received, a.1 + d.total));
            let pct = if all > 0 { format!(" {} %", got * 100 / all) } else { String::new() };
            let what = if running.len() == 1 { panel_short(running[0].name(), 22) } else { format!("{} downloads", running.len()) };
            chip("download", "\u{f019}", format!("{what}{pct}"), false, false)
        };
        chips.push(ch);
    }
    let n = crate::ui::feed(app).len();
    if n > 0 {
        chips.push(chip("notify", I_BELL, n.to_string(), false, false));
    }
    let music = crate::media::view(app).map(|m| MusicView { title: m.title, artist: m.artist, playing: m.playing, cover: m.cover });
    use crate::agents::Phase;
    let mut agents: Vec<Dot> = app
        .core
        .agents
        .list
        .iter()
        .map(|s| match s.phase {
            Phase::NeedsYou => Dot::Waits,
            Phase::Working => Dot::Works,
            Phase::Done => Dot::Done,
            Phase::Other => Dot::Other,
        })
        .collect();
    agents.sort_by_key(|d| *d as u8);
    TopView { time, date, web: web_view(app, output), chips, music, agents, small }
}

/// `s` cut to `n` characters with an ellipsis.
fn panel_short(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        return s.to_string();
    }
    let mut out: String = s.chars().take(n - 1).collect();
    out.push('…');
    out
}

/// The app a monitor shows in front: the focused one when it is there, else its first tile.
fn front_app(app: &App, output: &str) -> Option<u32> {
    let st = &app.core.wm;
    let tiles = crate::wmc::tiles(st, output);
    let f = st.focus.0;
    if tiles.contains(&f) {
        return Some(f);
    }
    tiles.first().copied()
}

fn web_view(app: &App, output: &str) -> Option<WebView> {
    let id = front_app(app, output)?;
    let w = crate::wmc::window(&app.core.wm, id)?;
    if !crate::browser::is_browser(app, w) {
        return None;
    }
    let (_, t) = crate::browser::tab_of(app, id)?;
    let (scheme, rest) = t.url.split_once("://").unwrap_or(("", t.url.as_str()));
    let (host, path) = rest.find(['/', '?', '#']).map_or((rest, ""), |i| rest.split_at(i));
    let secure = match scheme {
        "https" => Some(true),
        "http" => Some(false),
        _ => None,
    };
    let host = if scheme == "file" { "file".to_string() } else { host.strip_prefix("www.").unwrap_or(host).to_string() };
    let rest = if path == "/" { String::new() } else { path.to_string() };
    let marked = crate::browser::pages::marked(app, &t.url);
    Some(WebView { win: id, host, rest, secure, loading: t.loading, marked })
}

/// A window's name in the list (its identity, Q22): a terminal by the project it works in, else
/// the app's own name; the title goes small below.
pub(crate) fn identity(app: &mut App, w: &crate::wmc::Window) -> (String, String, Option<String>) {
    if let Some(id) = crate::pages::identity(w) {
        return id;
    }
    // A test monitor's mirror: named by its monitor.
    if w.app_id == crate::capture::preview::MIRROR_ID {
        return ("Test monitor".to_string(), format!("mirror of {}", w.title), Some("\u{f06a9}".into()));
    }
    if let Some(id) = crate::browser::identity(app, w) {
        return id;
    }
    let entry = app.ui.pal.apps.for_class(&w.app_id).map(|e| (e.name.clone(), e.icon.clone()));
    let icon = entry.as_ref().map(|e| e.1.clone()).filter(|i| !i.is_empty()).or_else(|| (!w.app_id.is_empty()).then(|| w.app_id.to_lowercase()));
    let program = entry.map(|e| e.0).filter(|n| !n.is_empty()).unwrap_or_else(|| if w.app_id.is_empty() { w.title.clone() } else { w.app_id.clone() });
    // A coding agent's terminal wears the agent's mark (B-189; drawn by luneo, see agent_mark).
    let addr = crate::wmc::addr(w.id);
    let agent = app.core.agents.list.iter().find(|s| s.window.as_deref() == Some(addr.as_str())).map(|s| s.agent).or_else(|| {
        // Agents luneo doesn't follow yet: the program running in the terminal.
        if !TERMINALS.contains(&w.app_id.to_lowercase().as_str()) || w.pid <= 0 {
            return None;
        }
        let now = std::time::Instant::now();
        match app.ui.frame.agent_in.get(&w.id) {
            Some((at, a)) if now.duration_since(*at) < std::time::Duration::from_secs(3) => *a,
            _ => {
                let a = crate::agents::in_terminal(w.pid as i64);
                let alive: Vec<u32> = app.core.wm.windows.iter().map(|x| x.id).collect();
                app.ui.frame.agent_in.retain(|id, _| alive.contains(id));
                app.ui.frame.agent_in.insert(w.id, (now, a));
                a
            }
        }
    });
    let icon = agent.map(|a| format!("agent:{}", a.command())).or(icon);
    let terminal = TERMINALS.contains(&w.app_id.to_lowercase().as_str());
    if terminal && let (Some(dir), _) = crate::appinfo::folder::of(app, w) {
        let name = dir.trim_end_matches('/').rsplit('/').next().unwrap_or(&dir).to_string();
        return (name, w.title.clone(), icon);
    }
    let sub = if w.title == program { String::new() } else { w.title.clone() };
    (program, sub, icon)
}

/// The identity luneo-wm was told for app `id` (None: not yet, e.g. a terminal still settling).
pub fn key(app: &mut App, id: u32) -> Option<String> {
    if let Some(k) = app.ui.frame.keys.get(&id) {
        return Some(k.clone());
    }
    let w = app.core.wm.windows.iter().find(|w| w.id == id)?.clone();
    Some(key_of(app, &w)).filter(|k| !k.is_empty())
}

/// The identity luneo-wm was told for app `id`, without looking again.
pub fn told_key(app: &App, id: u32) -> Option<&str> {
    app.ui.frame.keys.get(&id).map(String::as_str)
}

/// An app's name as the list shows it (a terminal by its project).
pub fn name_of(app: &mut App, w: &crate::wmc::Window) -> String {
    identity(app, w).0
}

/// An app's identity for its place (B-199 S3): a terminal by its project folder, else the
/// program (its app id).
fn key_of(app: &mut App, w: &crate::wmc::Window) -> String {
    if let Some(k) = crate::browser::place_key(app, w) {
        return k;
    }
    let id = w.app_id.to_lowercase();
    if TERMINALS.contains(&id.as_str())
        && let (Some(dir), _) = crate::appinfo::folder::of(app, w)
    {
        return format!("dir:{}", dir.trim_end_matches('/'));
    }
    if id.is_empty() { String::new() } else { format!("app:{id}") }
}

/// Terminals: named by the folder they work in.
const TERMINALS: [&str; 7] = ["kitty", "foot", "alacritty", "ghostty", "wezterm", "org.wezfurlong.wezterm", "com.mitchellh.ghostty"];

/// How long a new terminal's folder may still be its launcher's (no shell yet), and how often
/// identities are looked at again while one changes (folder::of looks at most every 2 s).
const SETTLE: Duration = Duration::from_millis(2500);

/// luneo-wm hears every app's identity once (again when it changes: a terminal's cd). A new
/// terminal's identity waits until its shell had time to start, so no passing folder takes a
/// place.
fn send_keys(app: &mut App) {
    let wins: Vec<crate::wmc::Window> =
        app.core.wm.apps.iter().filter_map(|id| app.core.wm.windows.iter().find(|w| w.id == *id)).cloned().collect();
    let live: Vec<u32> = wins.iter().map(|w| w.id).collect();
    app.ui.frame.keys.retain(|id, _| live.contains(id));
    app.ui.frame.born.retain(|id, _| live.contains(id));
    let now = std::time::Instant::now();
    let mut again = false;
    for w in &wins {
        let born = *app.ui.frame.born.entry(w.id).or_insert(now);
        if TERMINALS.contains(&w.app_id.to_lowercase().as_str()) {
            let (_, late) = crate::appinfo::folder::of(app, w);
            if late || now.duration_since(born) < SETTLE {
                again = true;
                if now.duration_since(born) < SETTLE {
                    continue;
                }
            }
        }
        let key = key_of(app, w);
        if key.is_empty() || app.ui.frame.keys.get(&w.id) == Some(&key) {
            continue;
        }
        crate::wmc::set_app_key(app, w.id, &key);
        app.ui.frame.keys.insert(w.id, key);
    }
    if again && !app.ui.frame.keys_due {
        app.ui.frame.keys_due = true;
        let _ = app.handle().insert_source(Timer::from_duration(SETTLE), |_, _, app: &mut App| {
            app.ui.frame.keys_due = false;
            send_keys(app);
            touch(app);
            TimeoutAction::Drop
        });
    }
}

fn list_view(app: &mut App, output: &str) -> Vec<AppView> {
    // luneo-wm's order (places); windows it lists that luneod hasn't heard of yet wait.
    let order = app.core.wm.apps.clone();
    let wins: Vec<crate::wmc::Window> =
        order.iter().filter_map(|id| app.core.wm.windows.iter().find(|w| w.id == *id && crate::pages::is_app_window(w))).cloned().collect();
    let focused = app.core.wm.focus.0;
    let mut out = Vec::new();
    for w in &wins {
        let ws = app.core.wm.workspaces.iter().find(|s| s.id == w.workspace);
        let shown = ws.is_some_and(|s| s.shown) && !w.hidden && w.workspace != 0;
        let seen = match ws {
            Some(s) if shown && s.output == output => {
                if w.id == focused { Seen::Focused } else { Seen::Here }
            }
            Some(_) if shown => Seen::Elsewhere,
            _ => Seen::Hidden,
        };
        let addr = crate::wmc::addr(w.id);
        let needs = app.core.agents.list.iter().any(|s| s.window.as_deref() == Some(addr.as_str()) && s.phase == crate::agents::Phase::NeedsYou);
        let (name, sub, icon) = identity(app, w);
        let key = crate::appinfo::notes::app_key(app, w.id);
        let n = crate::appinfo::notes::notes_of(app, &key);
        let notes = n.notes.iter().map(|n| (n.id, n.text.lines().next().unwrap_or_default().to_string())).collect();
        let list = n.list.map(|l| (l.title, l.items));
        out.push(AppView { id: w.id, name, sub, icon, seen, needs, notes, list });
    }
    out
}

// ---------------------------------------------------------------------------------------------
// Painting

/// Text cut to `max` with an ellipsis; returns its width.
fn fitted(c: &mut Canvas, x: f32, cy: f32, s: &str, f: luneo_render::Font, max: f32, col: Rgba) -> f32 {
    let s = panel::fit(c, s, f, max);
    c.text(x, cy, &s, f, col)
}

fn mix(c: Rgba, k: f32) -> Rgba {
    Rgba((c.0 as f32 * k) as u8, (c.1 as f32 * k) as u8, (c.2 as f32 * k) as u8, 255)
}

fn mono_colour(name: &str) -> Rgba {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    name.hash(&mut h);
    Rgba::hex(MONO[(h.finish() % MONO.len() as u64) as usize])
}

/// An app's tile: its glyph image, or a monogram in the same style while it is missing.
#[allow(clippy::too_many_arguments)]
pub(crate) fn tile(app: &App, c: &mut Canvas, t: &Theme, x: f32, y: f32, size: f32, icon: Option<&str>, name: &str) {
    let r = (size * 0.27).round();
    if let Some(a) = icon.and_then(|i| i.strip_prefix("agent:")).and_then(crate::agents::Agent::parse) {
        // The icon the agent installed on the system, else luneo's own mark.
        if !a.icon_names().iter().any(|n| c.image(x, y, size, size, r, app.images.glyph(n))) {
            agent_mark(c, t, x, y, size, r, a);
        }
        return;
    }
    if let Some(i) = icon
        && c.image(x, y, size, size, r, app.images.glyph(i))
    {
        return;
    }
    let col = mono_colour(name);
    c.rrect(x, y, size, size, r, mix(col, 0.16));
    let letter: String = name.chars().find(|ch| ch.is_alphanumeric()).map(|ch| ch.to_uppercase().collect()).unwrap_or_else(|| "?".into());
    let f = panel::ui(t, (size * 0.47).round(), true);
    let w = c.measure(&letter, f);
    c.text(x + (size - w) / 2.0, y + size / 2.0, &letter, f, col);
}

/// `a` towards `b` by `k` (0: a, 1: b).
fn blend(a: Rgba, b: Rgba, k: f32) -> Rgba {
    let m = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * k).round() as u8;
    Rgba(m(a.0, b.0), m(a.1, b.1), m(a.2, b.2), 255)
}

/// luneo's own mark for a coding agent (B-189, KC: stylised, fitting the theme, no copy of a logo):
/// a tile tinted with the agent's hue on the theme's surface, a simple line symbol on it.
pub(crate) fn agent_mark(c: &mut Canvas, t: &Theme, x: f32, y: f32, s: f32, r: f32, a: crate::agents::Agent) {
    use crate::agents::Agent;
    let hue = match a {
        Agent::Claude => Rgba(222, 128, 92, 255),
        Agent::Opencode => Rgba(150, 172, 196, 255),
        Agent::Agy => Rgba(104, 150, 240, 255),
        Agent::Codex => Rgba(92, 190, 150, 255),
    };
    // The hue softened towards the theme's text, the tile towards its surface: right on dark and light themes.
    let fg = blend(hue, t.text, 0.25);
    c.rrect(x, y, s, s, r, blend(t.surface_2, hue, 0.2));
    let (cx, cy) = (x + s / 2.0, y + s / 2.0);
    let w = (s * 0.085).max(1.5);
    match a {
        // A spark: eight rays, long and short in turn.
        Agent::Claude => {
            for i in 0..8 {
                let ang = i as f32 * std::f32::consts::FRAC_PI_4 + std::f32::consts::FRAC_PI_8;
                let (r0, r1) = if i % 2 == 0 { (s * 0.07, s * 0.31) } else { (s * 0.07, s * 0.2) };
                let (dx, dy) = (ang.cos(), ang.sin());
                c.line(cx + dx * r0, cy + dy * r0, cx + dx * r1, cy + dy * r1, w, fg);
            }
        }
        // Brackets around a block cursor.
        Agent::Opencode => {
            let (h, bw) = (s * 0.27, s * 0.09);
            for side in [-1.0f32, 1.0] {
                let ex = cx + side * s * 0.25;
                c.line(ex, cy - h, ex, cy + h, w, fg);
                c.line(ex, cy - h, ex - side * bw, cy - h, w, fg);
                c.line(ex, cy + h, ex - side * bw, cy + h, w, fg);
            }
            c.rect(cx - s * 0.06, cy - s * 0.1, s * 0.12, s * 0.2, fg);
        }
        // Rising: an arrow up, lifted off the ground line.
        Agent::Agy => {
            let top = cy - s * 0.27;
            c.line(cx, top, cx, cy + s * 0.12, w, fg);
            c.line(cx, top, cx - s * 0.16, top + s * 0.16, w, fg);
            c.line(cx, top, cx + s * 0.16, top + s * 0.16, w, fg);
            c.line(cx - s * 0.24, cy + s * 0.28, cx + s * 0.24, cy + s * 0.28, w, fg);
        }
        // A prompt: > and _.
        Agent::Codex => {
            let lx = cx - s * 0.22;
            c.line(lx, cy - s * 0.17, lx + s * 0.17, cy, w, fg);
            c.line(lx + s * 0.17, cy, lx, cy + s * 0.17, w, fg);
            c.line(cx + s * 0.02, cy + s * 0.2, cx + s * 0.24, cy + s * 0.2, w, fg);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_list(app: &App, c: &mut Canvas, t: &Theme, v: &[AppView], compact: bool, scroll: f32, w: f32, h: f32) -> Hits {
    let mut hits = Hits::default();
    c.rect(0.0, 0.0, w, h, t.surface);
    // Search: opens the palette.
    let (sx, sy, sw) = (PAD, 6.0, w - 2.0 * PAD);
    c.rrect(sx, sy, sw, SEARCH_H, 9.0, t.surface_2);
    c.border(sx, sy, sw, SEARCH_H, 9.0, t.border.max(1.0), t.line);
    let scy = sy + SEARCH_H / 2.0;
    let gw = c.text(sx + 11.0, scy, I_SEARCH, panel::icon(13.0), t.muted);
    let sf = panel::ui(t, 13.0, false);
    c.text(sx + 11.0 + gw + 8.0, scy, "Search", sf, t.muted);
    let kf = panel::ui(t, 11.0, false);
    let kw = c.measure("␣", kf);
    c.text(sx + sw - 10.0 - kw, scy, "␣", kf, t.faint);
    hits.push(sx, sy, sw, SEARCH_H, Hit::Frame(FHit::Search));
    // Section line.
    let ly = sy + SEARCH_H + 20.0;
    let lf = panel::ui(t, 11.0, false);
    c.text(PAD + 8.0, ly, "Apps", lf, t.muted);
    let count = v.len().to_string();
    let cw = c.measure(&count, lf);
    c.text(w - PAD - 8.0 - cw, ly, &count, lf, t.faint);
    // Entries, scrolled, clipped below the section line.
    let top = ly + 12.0;
    c.clip(0.0, top, w, h - top);
    let mut y = top - scroll;
    let nf = panel::ui(t, 13.0, false);
    let subf = panel::ui(t, 11.0, false);
    for a in v {
        let full = a.height();
        if y + full >= top && y < h {
            let (x0, rw) = (PAD, w - 2.0 * PAD);
            if matches!(a.seen, Seen::Here | Seen::Focused) {
                c.rrect(x0, y, rw, full, 8.0, t.surface_hi);
                let bar = if a.seen == Seen::Focused { t.accent } else { t.line_strong };
                c.rrect(x0 - 6.0, y + 9.0, 3.0, ROW_H - 18.0, 1.5, bar);
            }
            let tx = x0 + 8.0;
            tile(app, c, t, tx, y + (ROW_H - TILE) / 2.0, TILE, a.icon.as_deref(), &a.name);
            let nx = tx + TILE + 10.0;
            let mut maxw = x0 + rw - 8.0 - nx;
            // A folded entry with notes: their mark and count on the right.
            if !a.notes.is_empty() && a.unfolded() == 0 {
                let mf = panel::icon(11.0);
                let s = format!("{}", a.notes.len());
                let sw = c.measure(&s, subf);
                let gw = c.measure(I_NOTE, mf);
                let mx = x0 + rw - 8.0 - sw;
                c.text(mx, y + ROW_H / 2.0, &s, subf, t.faint);
                c.text(mx - 3.0 - gw, y + ROW_H / 2.0, I_NOTE, mf, t.faint);
                maxw -= sw + gw + 9.0;
            }
            let cy = y + ROW_H / 2.0;
            let sub = if a.needs { "needs you".to_string() } else { a.sub.clone() };
            let name_col = if a.seen == Seen::Hidden { t.muted } else { t.text };
            // The small list shows names only, unless two apps share one.
            let twin = compact && v.iter().filter(|b| b.name == a.name).count() > 1;
            if compact && !twin && !a.needs || sub.is_empty() {
                fitted(c, nx, cy, &a.name, nf, maxw, name_col);
            } else {
                fitted(c, nx, cy - 8.0, &a.name, nf, maxw, name_col);
                fitted(c, nx, cy + 9.0, &sub, subf, maxw, if a.needs { t.warn } else { t.muted });
            }
            hits.push(x0, y.max(top), rw, (y + ROW_H).min(h) - y.max(top), Hit::Frame(FHit::App(a.id)));
            if a.unfolded() > 0 {
                paint_notes(c, t, a, x0, y + ROW_H, rw, top, h, &mut hits);
            }
        }
        y += full + ROW_GAP;
    }
    c.unclip();
    hits
}

/// The focused app's notes and checklist under its entry; a click on a note opens it.
#[allow(clippy::too_many_arguments)]
fn paint_notes(c: &mut Canvas, t: &Theme, a: &AppView, x0: f32, y0: f32, rw: f32, top: f32, h: f32, hits: &mut Hits) {
    let (nx, maxw) = (x0 + 12.0, rw - 20.0);
    let f = panel::ui(t, 11.0, false);
    let gf = panel::icon(11.0);
    let mut y = y0;
    let mut line = |c: &mut Canvas, glyph: &str, text: &str, col: Rgba, hit: Option<FHit>, y: &mut f32| {
        let cy = *y + NOTE_H / 2.0;
        let gw = if glyph.is_empty() { 0.0 } else { c.text(nx, cy, glyph, gf, t.faint) + 5.0 };
        fitted(c, nx + gw, cy, text, f, maxw - gw, col);
        if let Some(h_) = hit
            && *y + NOTE_H > top
            && *y < h
        {
            hits.push(x0, y.max(top), rw, (*y + NOTE_H).min(h) - y.max(top), Hit::Frame(h_));
        }
        *y += NOTE_H;
    };
    for (id, text) in a.notes.iter().rev().take(NOTES_MAX).rev() {
        line(c, I_NOTE, text, t.text, Some(FHit::Note(a.id, Some(*id))), &mut y);
    }
    if let Some((title, items)) = &a.list {
        line(c, "", title, t.muted, None, &mut y);
        for i in items.iter().take(ITEMS_MAX) {
            line(c, "", &format!("· {i}"), t.text, None, &mut y);
        }
    }
    let more = a.notes.len().saturating_sub(NOTES_MAX);
    let add = if more > 0 { format!("+ note  ·  {more} more in search (+)") } else { "+ note".into() };
    line(c, "", &add, t.faint, Some(FHit::Note(a.id, None)), &mut y);
}

/// Width of a status chip.
fn chip_w(c: &mut Canvas, t: &Theme, ch: &ChipView) -> f32 {
    let tf = panel::ui(t, t.fs_small, false);
    let text = panel::fit(c, &ch.text, tf, 130.0);
    9.0 + c.measure(&ch.glyph, panel::icon(14.0)) + 6.0 + c.measure(&text, tf) + 10.0
}

fn paint_chip(c: &mut Canvas, t: &Theme, ch: &ChipView, x: f32, cy: f32, w: f32) {
    let y = cy - CHIP_H / 2.0;
    let r = 7.0;
    c.border(x, y, w, CHIP_H, r, t.border.max(1.0), if ch.bad { t.warn } else { t.line_strong });
    let (gcol, tcol) = if ch.bad { (t.warn, t.warn) } else if ch.off { (t.faint, t.muted) } else { (t.accent, t.text) };
    let gx = x + 9.0;
    let gw = c.text(gx, cy, &ch.glyph, panel::icon(14.0), gcol);
    let tf = panel::ui(t, t.fs_small, false);
    fitted(c, gx + gw + 6.0, cy, &ch.text, tf, 130.0, tcol);
}

fn separator(c: &mut Canvas, t: &Theme, x: f32, cy: f32) {
    c.rect(x, cy - 12.0, t.border.max(1.0), 24.0, t.line);
}

/// The browser controls after the date: back, forward, reload (stop while loading), the lock
/// and the address (host bright, the rest muted). Returns where they end.
#[allow(clippy::too_many_arguments)]
fn paint_web(c: &mut Canvas, t: &Theme, v: &WebView, x0: f32, cy: f32, h: f32, max_w: f32, hits: &mut Hits) -> f32 {
    let mut x = x0 + 12.0;
    separator(c, t, x, cy);
    x += 10.0;
    let f = panel::icon(14.0);
    let btn = 28.0;
    for (g, hit) in [("\u{f060}", FHit::WebBack(v.win)), ("\u{f061}", FHit::WebForward(v.win)), ("\u{f021}", FHit::WebReload(v.win))] {
        let gw = c.measure(g, f);
        // Reload in the accent while the page loads.
        let col = if v.loading && matches!(hit, FHit::WebReload(_)) { t.accent } else { t.muted };
        c.text(x + (btn - gw) / 2.0, cy, g, f, col);
        hits.push(x, 0.0, btn, h, Hit::Frame(hit));
        x += btn;
    }
    x += 6.0;
    // The address: a field like the search, the host bright, the rest muted.
    let aw = (max_w - (x - x0)).max(120.0);
    let ah = CHIP_H;
    c.rrect(x, cy - ah / 2.0, aw, ah, 7.0, t.surface_hi);
    let mut tx = x + 9.0;
    if let Some(sec) = v.secure {
        let (g, col) = if sec { ("\u{f023}", t.ok) } else { ("\u{f09c}", t.warn) };
        let lf = panel::icon(11.0);
        tx += c.text(tx, cy, g, lf, col) + 7.0;
    }
    // The star at the field's end: bookmark the page or take its bookmark away.
    let star = 26.0;
    let (sg, scol) = if v.marked { ("\u{f005}", t.accent) } else { ("\u{f006}", t.muted) };
    let sf = panel::icon(12.0);
    let sx = x + aw - star;
    let sw = c.measure(sg, sf);
    c.text(sx + (star - sw) / 2.0, cy, sg, sf, scol);
    let hf = panel::ui(t, 12.0, false);
    let room = sx - 4.0 - tx;
    let hw = fitted(c, tx, cy, &v.host, hf, room, t.text);
    if !v.rest.is_empty() && room - hw > 30.0 {
        fitted(c, tx + hw, cy, &v.rest, hf, room - hw, t.muted);
    }
    hits.push(x, 0.0, aw - star, h, Hit::Frame(FHit::WebAddress(v.win)));
    hits.push(sx, 0.0, star, h, Hit::Frame(FHit::WebStar(v.win)));
    x + aw
}

fn paint_top(c: &mut Canvas, t: &Theme, v: &TopView, w: f32, h: f32) -> Hits {
    let mut hits = Hits::default();
    c.rect(0.0, 0.0, w, h, t.surface);
    let cy = h / 2.0;
    // Left: the clock and the date.
    let x0 = 14.0;
    let cw = c.text(x0, cy, &v.time, panel::num(t, 17.0, true), if t.accent_figures { t.accent } else { t.text });
    let dw = c.text(x0 + cw + 10.0, cy, &v.date, panel::ui(t, 11.0, false), t.muted);
    let mut left_end = x0 + cw + 10.0 + dw;
    hits.push(0.0, 0.0, left_end + 8.0, h, Hit::Frame(FHit::Clock));
    if let Some(wv) = &v.web {
        left_end = paint_web(c, t, wv, left_end, cy, h, (w * 0.42).min(640.0), &mut hits);
    }
    let limit = left_end + 24.0;
    // Right to left: status chips, music, agent sessions.
    let mut right = w - 14.0;
    for ch in v.chips.iter().rev() {
        let cw = chip_w(c, t, ch);
        if right - cw < limit {
            return hits;
        }
        paint_chip(c, t, ch, right - cw, cy, cw);
        hits.push(right - cw, 0.0, cw, h, Hit::Frame(FHit::Chip(ch.key)));
        right -= cw + 6.0;
    }
    if !v.small
        && let Some(m) = &v.music
        && right - MUSIC_W - 20.0 > limit
    {
        right -= 6.0;
        separator(c, t, right, cy);
        right -= 12.0;
        let x = right - MUSIC_W;
        let art = 26.0;
        let has_cover = m.cover.is_some_and(|k| c.image(x, cy - art / 2.0, art, art, 6.0, k));
        if !has_cover {
            c.rrect(x, cy - art / 2.0, art, art, 6.0, t.surface_hi);
            let g = "\u{f075a}";
            let gw = c.measure(g, panel::icon(14.0));
            c.text(x + (art - gw) / 2.0, cy, g, panel::icon(14.0), t.accent);
        }
        let pg = if m.playing { I_PAUSE } else { I_PLAY };
        let pf = panel::icon(14.0);
        let pw = c.measure(pg, pf);
        let px = right - pw;
        c.text(px, cy, pg, pf, t.accent);
        hits.push(px - 8.0, 0.0, pw + 16.0, h, Hit::Frame(FHit::MusicPlay));
        let tx = x + art + 9.0;
        let tw = px - 10.0 - tx;
        let tf = panel::ui(t, 12.0, false);
        let af = panel::ui(t, 11.0, false);
        fitted(c, tx, cy - 7.0, &m.title, tf, tw, t.text);
        fitted(c, tx, cy + 8.0, &m.artist, af, tw, t.muted);
        hits.push(x, 0.0, px - 8.0 - x, h, Hit::Frame(FHit::Music));
        right = x - 6.0;
    }
    if v.agents.is_empty() {
        return hits;
    }
    right -= 6.0;
    separator(c, t, right, cy);
    right -= 12.0;
    // One dot per session in a pill; its edge warns while one waits. A click opens the Agents app.
    let waits = v.agents.first() == Some(&Dot::Waits);
    let shown = if v.small { v.agents.len().min(4) } else { v.agents.len().min(12) };
    let (d, gap) = (8.0, 6.0);
    let pw = 12.0 + shown as f32 * d + (shown as f32 - 1.0) * gap + 12.0;
    if right - pw < limit {
        return hits;
    }
    let x = right - pw;
    let ph = CHIP_H;
    c.rrect(x, cy - ph / 2.0, pw, ph, 8.0, if waits { mix(t.warn, 0.10) } else { t.surface });
    c.border(x, cy - ph / 2.0, pw, ph, 8.0, 1.0, if waits { t.warn } else { t.line });
    for (i, dot) in v.agents.iter().take(shown).enumerate() {
        let col = match dot {
            Dot::Waits => t.warn,
            Dot::Works => t.ok,
            Dot::Done => t.text,
            Dot::Other => t.faint,
        };
        let dx = x + 12.0 + i as f32 * (d + gap);
        if *dot == Dot::Waits {
            c.rrect(dx - 3.0, cy - d / 2.0 - 3.0, d + 6.0, d + 6.0, (d + 6.0) / 2.0, mix(t.warn, 0.25));
        }
        c.rrect(dx, cy - d / 2.0, d, d, d / 2.0, col);
    }
    hits.push(x, 0.0, pw, h, Hit::Frame(FHit::Agents));
    hits
}

// ---------------------------------------------------------------------------------------------
// Input

fn output_of(r: &Role) -> Option<&str> {
    match r {
        Role::FrameTop(o) | Role::FrameList(o) => Some(o),
        _ => None,
    }
}

fn hit_at(app: &App, r: &Role, x: f32, y: f32) -> Option<FHit> {
    match app.hits(r)?.at(x, y)? {
        Hit::Frame(h) => Some(h.clone()),
        _ => None,
    }
}

/// Pointer events on the frame. True: they were the frame's.
pub fn input(app: &mut App, ev: &Input) -> bool {
    match ev {
        Input::Click(r, x, y) if output_of(r).is_some() => {
            let out = output_of(r).unwrap_or_default().to_string();
            match hit_at(app, r, *x, *y) {
                // An app shows on release: a press that moves on drags it into the app area
                // (B-199 3, crate::dualview).
                Some(FHit::App(id)) => crate::dualview::press(app, &out, id, *x, *y),
                Some(h) => act(app, &out, h),
                None => {}
            }
            true
        }
        Input::Motion(r @ Role::FrameList(o), x, y) => {
            let o = o.clone();
            let _ = r;
            crate::dualview::motion(app, &o, *x, *y);
            true
        }
        Input::Release(r, ..) if output_of(r).is_some() => {
            if let Some((out, id)) = crate::dualview::release(app) {
                act(app, &out, FHit::App(id));
            }
            true
        }
        Input::Scroll(r @ Role::FrameList(o), dy) => {
            let o = o.clone();
            let n = list_len(app);
            let avail = app.surface_size(r).map_or(0.0, |s| s.1 as f32) - (6.0 + SEARCH_H + 32.0);
            let extra = app.ui.frame.extra.get(&o).copied().unwrap_or(0.0);
            let max = (n as f32 * (ROW_H + ROW_GAP) + extra - avail).max(0.0);
            let s = app.ui.frame.scroll.entry(o).or_insert(0.0);
            *s = (*s + dy).clamp(0.0, max);
            let r = r.clone();
            draw(app, &r);
            true
        }
        Input::Enter(r) | Input::Leave(r) | Input::Motion(r, ..) | Input::Release(r, ..) | Input::RightClick(r, ..) | Input::Scroll(r, _)
            if output_of(r).is_some() =>
        {
            true
        }
        _ => false,
    }
}

fn list_len(app: &App) -> usize {
    app.core.wm.apps.len()
}

fn act(app: &mut App, out: &str, h: FHit) {
    let mode = |m: &str| Mode::parse(m).unwrap_or(Mode::All);
    match h {
        FHit::App(id) => {
            if crate::palette::is_open(app) {
                crate::card::close(app);
            }
            // Shift+click: beside the focused app, like Super+Shift+N (Take 10 #86).
            // luneo-wm reports the person's keyboard; an agent's shift comes from its own click.
            let beside = app.core.wm.mods & luneo_wmconf::binds::MOD_SHIFT != 0 || crate::capture::control::shift_clicked(app);
            crate::wmc::show_app(app, id, out, beside);
        }
        FHit::Note(id, note) => open_note(app, out, id, note),
        FHit::WebBack(id) => crate::browser::tab_cmd(app, id, "back"),
        FHit::WebForward(id) => crate::browser::tab_cmd(app, id, "forward"),
        FHit::WebReload(id) => crate::browser::tab_cmd(app, id, "reload"),
        FHit::WebStar(id) => {
            if let Some((_, t)) = crate::browser::tab_of(app, id) {
                let (url, title) = (t.url.clone(), t.title.clone());
                crate::browser::pages::toggle_mark(app, &url, &title);
            }
        }
        FHit::Chip("download") => {
            // The newest download's folder in the file manager.
            let file = crate::browser::pages::shown_downloads(app).into_iter().max_by_key(|d| d.id).map(|d| d.file);
            if let Some(f) = file.filter(|f| !f.is_empty()) {
                let _ = crate::actions::run(app, luneo_proto::Call { name: "file.open".into(), params: serde_json::json!({ "path": f, "folder": true }) }, false, false, false);
            }
        }
        FHit::WebAddress(id) => {
            let url = crate::browser::tab_of(app, id).map(|(_, t)| t.url.clone()).unwrap_or_default();
            crate::palette::edit_address(app, Some(out.to_string()), id, &url);
        }
        FHit::MusicPlay => {
            if let Err(e) = crate::media::command(app, crate::media::Cmd::PlayPause, false) {
                eprintln!("luneod: frame: {e}");
            }
        }
        FHit::Agents => crate::pages::open(app, Mode::Agents, Some(out.to_string())),
        FHit::Clock | FHit::Search | FHit::Chip("battery" | "notify") => crate::palette::open_mode(app, Some(out.to_string()), Mode::All),
        FHit::Chip(k) => crate::palette::open_mode(app, Some(out.to_string()), mode(k)),
        FHit::Music => crate::palette::open_mode(app, Some(out.to_string()), mode("music")),
    }
}

/// Opens the note editor over the list for app `id`'s note (None: a new one).
fn open_note(app: &mut App, out: &str, id: u32, note: Option<u64>) {
    let role = Role::FrameList(out.to_string());
    let rect = app.hits(&role).and_then(|h| h.regions().iter().find(|(_, x)| *x == Hit::Frame(FHit::Note(id, note))).map(|(r, _)| *r));
    let Some(r) = rect else { return };
    let key = crate::appinfo::notes::app_key(app, id);
    crate::appinfo::note::open(app, out, &key, note, [r[0], TOP_H as f32 + r[1], r[2], r[3]]);
}

/// State for `introspect`.
pub fn state(app: &App) -> serde_json::Value {
    // Each surface with its global logical rectangle (where luneod thinks the compositor put it).
    let surfaces: Vec<serde_json::Value> = app
        .roles()
        .iter()
        .filter_map(|r| {
            let name = match r {
                Role::FrameTop(o) => format!("{o}:top"),
                Role::FrameList(o) => format!("{o}:list"),
                _ => return None,
            };
            let (x, y) = app.surface_global(r).unwrap_or_default();
            let (w, h) = app.surface_size(r).unwrap_or_default();
            Some(serde_json::json!({ "name": name, "rect": [x, y, w, h] }))
        })
        .collect();
    let mut apps = Vec::new();
    for r in app.roles() {
        if let Role::FrameList(o) = &r
            && let Some(hits) = app.hits(&r)
            && let Some((gx, gy)) = app.surface_global(&r)
        {
            for (rect, h) in hits.regions() {
                if let Hit::Frame(FHit::App(id)) = h {
                    let g = [gx + rect[0] as f64, gy + rect[1] as f64, rect[2] as f64, rect[3] as f64];
                    apps.push(serde_json::json!({ "output": o, "id": id, "rect": g }));
                }
            }
        }
    }
    serde_json::json!({ "surfaces": surfaces, "apps": apps })
}
