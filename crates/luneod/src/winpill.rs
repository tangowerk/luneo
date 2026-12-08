//! Window pill (B-114): the title bar, rethought. One pill per monitor, top right, about the
//! focused window on that monitor: line 1 what it is (not the raw title) and the app, line 2
//! what happens in it. Claude Code terminals show the session's project, tool or question, a
//! state dot and the context in use. A click or Super+I opens the card under it: details and
//! the window actions a title bar used to carry (float, fullscreen, pin, hide, move, close).
//!
//! Cost: nothing ticks. The pill is recomputed on Hyprland events (title changes of the active
//! window at most once a second) and repainted only when its derived content changed, so a
//! spinner in a title doesn't reach the screen (eDP-1 commits make DP-2 drop frames).

use std::collections::HashMap;
use std::time::{Duration, Instant};

use calloop::RegistrationToken;
use calloop::timer::{TimeoutAction, Timer};
use serde_json::{Value as Json, json};
use smithay_client_toolkit::shell::wlr_layer::{Anchor, KeyboardInteractivity, Layer};
use xkbcommon::xkb::Keysym;

use crate::app::{App, Input, KeyIn, Role, Spec};
use crate::hypr::Client;
use crate::panel::{self, Hits, icon};

/// Distance from the output's top right corner.
const EDGE: f32 = 12.0;
const ICON: f32 = 28.0;
const MAX_W: f32 = 460.0;
const CARD_W: f32 = 430.0;
/// Title changes of the active window (spinners) are looked at this often at most.
const TITLE_EVERY: Duration = Duration::from_millis(1000);
/// Structural changes (focus, workspace, windows) are looked at after this.
const SOON: Duration = Duration::from_millis(40);
/// A terminal's processes are read again after this when its title didn't change.
const TERM_STALE: Duration = Duration::from_secs(5);

/// Glyphs (Material Design in the Nerd Font).
const G_TERM: &str = "\u{f018d}";
const G_WEB: &str = "\u{f059f}";
const G_AGENT: &str = "\u{f06a9}";
const G_EDIT: &str = "\u{f0219}";
const G_PLAY: &str = "\u{f040a}";

#[derive(Clone, Copy, Debug, PartialEq)]
enum Dot {
    Busy,
    Wait,
    Idle,
}

/// What a pill shows (compared to skip repaints).
#[derive(Clone, Debug, PartialEq, Default)]
struct Info {
    address: String,
    class: String,
    /// Glyph instead of the app icon (agents, terminals, browsers …).
    glyph: Option<&'static str>,
    /// App icon name for the theme lookup.
    icon_name: String,
    name: String,
    key: String,
    /// (text, accent) parts of line 2.
    line2: Vec<(String, bool)>,
    dot: Option<Dot>,
    state: String,
    /// Context in use, 0..1.
    ctx: Option<f32>,
    tags: Vec<&'static str>,
    /// Card rows (label, value, dim suffix).
    rows: Vec<(&'static str, String, String)>,
    /// Claude Code session pid with an open permission question.
    asks: Option<i64>,
    pid: i64,
    floating: bool,
    fullscreen: bool,
    pinned: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Act {
    Float,
    Full,
    Pin,
    Hide,
    Move,
    Close,
    Allow,
    Deny,
}

impl Act {
    fn label(self) -> &'static str {
        match self {
            Act::Float => "float",
            Act::Full => "full",
            Act::Pin => "pin",
            Act::Hide => "hide",
            Act::Move => "move",
            Act::Close => "close",
            Act::Allow => "allow",
            Act::Deny => "deny",
        }
    }
    fn key(self) -> &'static str {
        match self {
            Act::Float => "f",
            Act::Full => "m",
            Act::Pin => "p",
            Act::Hide => "h",
            Act::Move => "1…9",
            Act::Close => "q",
            Act::Allow => "a",
            Act::Deny => "d",
        }
    }
}

struct Card {
    output: String,
    address: String,
    sel: usize,
    opened: Instant,
    /// Move picks a workspace digit next.
    moving: bool,
    hits: Vec<([f32; 4], Act)>,
}

#[derive(Default)]
pub struct State {
    /// Painted info per output.
    shown: HashMap<String, Info>,
    /// Pill sizes per output (logical), for clicks and the card's place.
    sizes: HashMap<String, (f32, f32)>,
    /// Outputs whose last paint missed its app icon (image loading).
    icon_missing: Vec<String>,
    card: Option<Card>,
    timer: Option<(RegistrationToken, Instant)>,
    /// Terminal reads per window: (title then, when, info parts).
    terms: HashMap<String, (String, Instant, Term)>,
    last_error: Option<String>,
}

#[derive(Clone, Debug, Default)]
struct Term {
    /// Working directory of the newest process, home as ~.
    dir: String,
    /// What runs in the shell (None: the shell itself is the newest process).
    running: Option<String>,
    /// Program name of what runs (nvim …).
    prog: String,
    /// First file argument of an editor.
    file: Option<String>,
}

fn enabled(app: &App) -> bool {
    app.core.config.desktop.window_pill && app.core.hypr.as_ref().is_some_and(|h| h.connected)
}

// ---------------------------------------------------------------------------------------------
// Triggers

/// Focus, workspace or windows changed: look again shortly.
pub fn changed(app: &mut App) {
    schedule(app, SOON);
}

/// The active window's title changed (Claude Code's spinner: many times a second).
pub fn title_changed(app: &mut App) {
    schedule(app, TITLE_EVERY);
}

fn schedule(app: &mut App, after: Duration) {
    let at = Instant::now() + after;
    if let Some((t, when)) = app.ui.winpill.timer.take() {
        if when <= at {
            app.ui.winpill.timer = Some((t, when));
            return;
        }
        app.handle().remove(t);
    }
    let t = app.handle().insert_source(Timer::from_duration(after), |_, _, app: &mut App| {
        app.ui.winpill.timer = None;
        sync(app);
        TimeoutAction::Drop
    });
    if let Ok(t) = t {
        app.ui.winpill.timer = Some((t, at));
    }
}

/// Theme or config changed: repaint every pill (or hide them when switched off).
pub fn config_changed(app: &mut App) {
    app.ui.winpill.shown.clear();
    changed(app);
}

/// An app icon arrived: repaint the pills that waited for theirs.
pub fn image_done(app: &mut App) {
    for out in std::mem::take(&mut app.ui.winpill.icon_missing) {
        let role = Role::WinPill(out);
        if app.is_mapped(&role) {
            draw_pill(app, &role);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Model

/// Recomputes every output's pill; places, repaints or hides what changed.
pub fn sync(app: &mut App) {
    let outs = app.user_output_names();
    if !enabled(app) || crate::lock::is_locked(app) {
        hide_all(app);
        return;
    }
    let clients = match app.core.hypr.as_ref().map(|h| h.clients()) {
        Some(Ok(c)) => c,
        Some(Err(e)) => {
            app.ui.winpill.last_error = Some(e);
            return;
        }
        None => return,
    };
    let monitors = app.core.hypr.as_ref().map(|h| h.model.monitors.clone()).unwrap_or_default();
    // Agent details (transcripts) only when a Claude Code window is shown somewhere.
    let mut want: Vec<(String, Option<Client>)> = Vec::new();
    for out in &outs {
        let Some(m) = monitors.iter().find(|m| &m.name == out) else {
            want.push((out.clone(), None));
            continue;
        };
        let ws = if m.special_workspace.name.is_empty() { None } else { Some(m.special_workspace.name.as_str()) };
        let c = clients
            .iter()
            .filter(|c| c.mapped && !c.hidden && c.monitor == m.id)
            .filter(|c| match ws {
                Some(s) => c.workspace.name == s,
                None => c.workspace.id == m.active_workspace.id,
            })
            .min_by_key(|c| c.focus_history)
            .cloned();
        want.push((out.clone(), c));
    }
    let agent_shown = want.iter().any(|(_, c)| c.as_ref().is_some_and(|c| agent_of(app, &c.address).is_some()));
    if agent_shown {
        crate::agents::refresh_details(app);
    }
    for (out, c) in want {
        let role = Role::WinPill(out.clone());
        // Fullscreen hides the pill, except while its card is open (Super+I over a fullscreen
        // window: the card is the way back).
        let carded = app.ui.winpill.card.as_ref().is_some_and(|k| k.output == out);
        let Some(c) = c.filter(|c| c.fullscreen == 0 || carded) else {
            app.ui.winpill.shown.remove(&out);
            app.unmap(&role);
            close_card_on(app, &out);
            continue;
        };
        let info = derive(app, &c, &monitors);
        // The card belongs to one window: another one focused there closes it.
        if app.ui.winpill.card.as_ref().is_some_and(|k| k.output == out && !k.address.is_empty() && k.address != info.address) {
            close_card(app);
        }
        let same = app.ui.winpill.shown.get(&out) == Some(&info);
        if same && app.is_mapped(&role) {
            continue;
        }
        let size = measure(app, &out, &info);
        if crate::capture::video::records(app, &out, (0.0, 0.0, 1e5, (EDGE + size.1) as f64)) && records_corner(app, &out, size) {
            app.ui.winpill.shown.remove(&out);
            app.unmap(&role);
            continue;
        }
        app.ui.winpill.shown.insert(out.clone(), info);
        app.ui.winpill.sizes.insert(out.clone(), size);
        let spec = Spec {
            layer: Layer::Top,
            anchor: Anchor::TOP | Anchor::RIGHT,
            size: (size.0.ceil() as u32, size.1.ceil() as u32),
            margin: [EDGE as i32, EDGE as i32, 0, 0],
            keyboard: KeyboardInteractivity::None,
            input: true,
            namespace: "luneo-pill",
            output: Some(out.clone()),
            tiny: false,
        };
        app.place(role.clone(), spec);
        if app.is_mapped(&role) {
            draw_pill(app, &role);
        }
        if app.ui.winpill.card.as_ref().is_some_and(|k| k.output == out) {
            place_card(app);
        }
    }
    // Outputs that went away.
    let gone: Vec<String> = app.ui.winpill.shown.keys().filter(|o| !outs.contains(o)).cloned().collect();
    for o in gone {
        app.ui.winpill.shown.remove(&o);
        app.unmap(&Role::WinPill(o));
    }
}

/// The pill's own corner is in the running recording.
fn records_corner(app: &App, out: &str, size: (f32, f32)) -> bool {
    let Some(o) = crate::capture::user_outputs(app).into_iter().find(|o| o.name == out) else { return false };
    let x = o.w - (EDGE + size.0) as f64;
    crate::capture::video::records(app, out, (x, EDGE as f64, size.0 as f64, size.1 as f64))
}

fn hide_all(app: &mut App) {
    app.ui.winpill.shown.clear();
    for role in app.roles() {
        if matches!(role, Role::WinPill(_)) {
            app.unmap(&role);
        }
    }
    close_card(app);
}

fn agent_of<'a>(app: &'a App, address: &str) -> Option<&'a crate::agents::Session> {
    app.core.agents.list.iter().find(|s| s.window.as_deref() == Some(address))
}

/// Home as ~; absolute paths outside it only by their last component.
fn tilde(p: &str) -> String {
    let home = std::env::var("HOME").unwrap_or_default();
    if !home.is_empty() && (p == home || p.starts_with(&format!("{home}/"))) {
        return format!("~{}", &p[home.len()..]);
    }
    if p.starts_with('/') && p.len() > 1 {
        return p.rsplit('/').find(|s| !s.is_empty()).unwrap_or(p).to_string();
    }
    p.to_string()
}

/// "google-chrome" → "Google Chrome", "org.gnome.Nautilus" → "Nautilus" (no desktop entry found).
fn pretty_class(class: &str) -> String {
    let last = class.rsplit('.').next().unwrap_or(class);
    last.split(['-', '_'])
        .filter(|w| !w.is_empty())
        .map(|w| {
            let mut c = w.chars();
            c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn base(p: &str) -> String {
    p.trim_end_matches('/').rsplit('/').next().unwrap_or(p).to_string()
}

/// Words of a command line with paths shortened.
fn short_cmd(s: &str) -> String {
    s.split_whitespace().map(|w| if w.starts_with('/') { tilde(w) } else { w.to_string() }).collect::<Vec<_>>().join(" ")
}

/// " - Google Chrome", " — Mozilla Firefox" … taken off a title.
fn clean_title(title: &str, app_name: &str) -> String {
    let t = title.trim();
    for sep in [" - ", " — ", " – ", " | "] {
        if let Some((head, tail)) = t.rsplit_once(sep) {
            let tl = tail.to_lowercase();
            let an = app_name.to_lowercase();
            if !head.is_empty() && (tl.contains(&an) || an.contains(&tl) || tail.len() <= 24 && tl.split_whitespace().count() <= 3) {
                return head.trim().to_string();
            }
        }
    }
    t.to_string()
}

const SHELLS: [&str; 7] = ["bash", "zsh", "fish", "sh", "nu", "dash", "xonsh"];
const EDITORS: [&str; 8] = ["nvim", "vim", "vi", "hx", "helix", "nano", "micro", "emacs"];

fn read_term(pid: i64) -> Term {
    let kids = crate::launch::children();
    let chain = crate::launch::leaf(&kids, pid);
    let mut t = Term::default();
    if let Some(d) = chain.iter().rev().find_map(|p| crate::launch::cwd(*p)) {
        t.dir = tilde(&d.to_string_lossy());
    }
    let Some(&leaf) = chain.last() else { return t };
    let prog = crate::launch::comm(leaf);
    if leaf == pid || SHELLS.contains(&prog.as_str()) {
        return t;
    }
    let args: Vec<String> = std::fs::read(format!("/proc/{leaf}/cmdline"))
        .map(|b| b.split(|c| *c == 0).filter(|a| !a.is_empty()).map(|a| String::from_utf8_lossy(a).to_string()).collect())
        .unwrap_or_default();
    let mut line = short_cmd(&args.join(" "));
    if let Some(first) = args.first() {
        // The program by its name, not its path.
        line = std::iter::once(base(first)).chain(args.iter().skip(1).map(|a| short_cmd(a))).collect::<Vec<_>>().join(" ");
    }
    if EDITORS.contains(&prog.as_str()) {
        t.file = args.iter().skip(1).find(|a| !a.starts_with('-') && !a.starts_with('+')).map(|a| base(a));
    }
    t.running = Some(line.chars().take(120).collect());
    t.prog = prog;
    t
}

fn term_of(app: &mut App, c: &Client) -> Term {
    let now = Instant::now();
    if let Some((title, at, t)) = app.ui.winpill.terms.get(&c.address)
        && *title == c.title
        && now.duration_since(*at) < TERM_STALE
    {
        return t.clone();
    }
    let t = read_term(c.pid);
    app.ui.winpill.terms.insert(c.address.clone(), (c.title.clone(), now, t.clone()));
    if app.ui.winpill.terms.len() > 64 {
        app.ui.winpill.terms.retain(|_, (_, at, _)| now.duration_since(*at) < Duration::from_secs(60));
    }
    t
}

fn ago(ms: u64) -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
    let s = now.saturating_sub(ms) / 1000;
    match s {
        0..60 => String::new(),
        60..3600 => format!(" {}m", s / 60),
        _ => format!(" {}h", s / 3600),
    }
}

fn kilo(n: u64) -> String {
    if n >= 1000 { format!("{}k", n / 1000) } else { n.to_string() }
}

fn derive(app: &mut App, c: &Client, monitors: &[crate::hypr::Monitor]) -> Info {
    let entry = app.ui.pal.apps.for_class(&c.class);
    let app_name = entry.map(|a| a.name.clone()).filter(|n| !n.is_empty()).unwrap_or_else(|| pretty_class(&c.class));
    let icon_name = entry.map(|a| a.icon.clone()).filter(|i| !i.is_empty()).unwrap_or_else(|| c.class.to_lowercase());
    let mon = monitors.iter().find(|m| m.id == c.monitor).map_or(String::new(), |m| m.name.clone());
    let ws = if c.workspace.id < 0 { c.workspace.name.trim_start_matches("special:").to_string() } else { crate::wsmap::key(app, c.workspace.id) };
    let mut win_row = format!("{} · workspace {ws} · {mon} · {}×{}", app_name, c.size.0, c.size.1);
    let mut tags: Vec<&'static str> = Vec::new();
    if c.floating {
        tags.push("floating");
    }
    if c.pinned {
        tags.push("pinned");
    }
    if !tags.is_empty() {
        win_row.push_str(&format!(" · {}", tags.join(" · ")));
    }
    let mut info = Info {
        address: c.address.clone(),
        class: c.class.clone(),
        icon_name,
        tags,
        pid: c.pid,
        floating: c.floating,
        fullscreen: c.fullscreen != 0,
        pinned: c.pinned,
        ..Info::default()
    };
    let lc = c.class.to_lowercase();
    if let Some(s) = agent_of(app, &c.address).cloned() {
        use crate::agents::Phase;
        info.glyph = Some(G_AGENT);
        info.name = "Claude Code".into();
        info.key = base(&s.dir);
        let d = &s.detail;
        let ask = crate::agents::ask_of(app, &s).map(|a| (a.tool.clone(), a.target.clone()));
        match s.phase {
            Phase::NeedsYou => {
                info.dot = Some(Dot::Wait);
                info.state = "waiting for you".into();
                match &ask {
                    Some((tool, target)) => {
                        info.line2 = vec![("asks ".into(), true), (format!("{tool}: {}", short_cmd(target)), false)];
                        info.asks = Some(s.pid);
                    }
                    None => info.line2 = vec![("waits for your answer".into(), false)],
                }
            }
            Phase::Working => {
                info.dot = Some(Dot::Busy);
                info.state = format!("working{}", ago(s.since));
                match &d.activity {
                    Some((tool, target)) => info.line2 = vec![(format!("{tool} "), true), (short_cmd(target), false)],
                    None => info.line2 = vec![("thinking …".into(), false)],
                }
            }
            Phase::Done | Phase::Other => {
                info.dot = Some(Dot::Idle);
                info.state = s.phase.label().into();
                let last = d.last.lines().find(|l| !l.trim().is_empty()).unwrap_or("").trim().to_string();
                info.line2 = vec![(if last.is_empty() { "ready".into() } else { last }, false)];
            }
        }
        if d.window > 0 && d.context > 0 {
            info.ctx = Some((d.context as f32 / d.window as f32).clamp(0.0, 1.0));
        }
        let branch = if d.branch.is_empty() { String::new() } else { format!(" · {}", d.branch) };
        info.rows.push(("project", s.dir.clone(), branch));
        if let Some((tool, target)) = &ask {
            info.rows.push(("asks", format!("{tool}: {}", short_cmd(target)), String::new()));
        } else if let Some((tool, target)) = &d.activity {
            info.rows.push(("doing", format!("{tool} {}", short_cmd(target)), String::new()));
        }
        let last = d.last.lines().find(|l| !l.trim().is_empty()).unwrap_or("").trim().to_string();
        if !last.is_empty() {
            info.rows.push(("last said", last, String::new()));
        }
        if d.window > 0 && d.context > 0 {
            let pct = d.context * 100 / d.window;
            info.rows.push(("context", format!("{} / {}", kilo(d.context), kilo(d.window)), format!(" ({pct} %)")));
        }
    } else if crate::launch::is_terminal(&c.class) {
        let t = term_of(app, c);
        let dir = if t.dir.is_empty() { "~".to_string() } else { t.dir.clone() };
        if let Some(f) = &t.file {
            info.glyph = Some(G_EDIT);
            info.name = f.clone();
            info.key = t.prog.clone();
            info.line2 = vec![(dir.clone(), false)];
            info.rows.push(("file", f.clone(), String::new()));
        } else {
            info.glyph = Some(G_TERM);
            info.name = dir.clone();
            info.key = app_name.to_lowercase();
            match &t.running {
                Some(r) => info.line2 = vec![(r.clone(), true)],
                None => info.line2 = vec![("shell".into(), false)],
            }
        }
        info.rows.push(("directory", dir, String::new()));
        if let Some(r) = &t.running {
            info.rows.push(("running", r.clone(), String::new()));
        }
    } else if ["chrome", "chromium", "firefox", "brave", "zen", "vivaldi", "librewolf", "epiphany"].iter().any(|b| lc.contains(b)) {
        info.glyph = Some(G_WEB);
        let page = clean_title(&c.title, &app_name);
        info.name = if page.is_empty() { app_name.clone() } else { page.clone() };
        info.key = app_name.clone();
        info.rows.push(("page", page, String::new()));
    } else if let Some(m) = crate::media::view(app).filter(|m| m.player.to_lowercase().contains(&lc) || lc.contains(&m.player.to_lowercase())) {
        info.glyph = Some(G_PLAY);
        info.name = if m.title.is_empty() { clean_title(&c.title, &app_name) } else { m.title.clone() };
        info.key = app_name.clone();
        if !m.artist.is_empty() {
            info.line2 = vec![(m.artist.clone(), false)];
        }
        info.rows.push(("playing", info.name.clone(), if m.artist.is_empty() { String::new() } else { format!(" · {}", m.artist) }));
    } else {
        let t = clean_title(&c.title, &app_name);
        if t.is_empty() || t == app_name {
            info.name = app_name.clone();
        } else {
            info.name = t.clone();
            info.key = app_name.clone();
        }
        info.rows.push(("title", if c.title.is_empty() { "—".into() } else { c.title.clone() }, String::new()));
    }
    info.rows.push(("window", win_row, String::new()));
    info
}

// ---------------------------------------------------------------------------------------------
// Painting

fn two_lines(i: &Info) -> bool {
    !i.line2.is_empty()
}

/// Pill size for `info` on `out` (logical).
fn measure(app: &mut App, out: &str, info: &Info) -> (f32, f32) {
    let t = app.theme;
    let scale = app.output_scale(Some(out));
    let i = info.clone();
    app.measure(scale, |_, c| {
        let (w, h) = layout(c, &t, &i);
        (w.min(MAX_W), h)
    })
}

/// Natural width and height.
fn layout(c: &mut luneo_render::Canvas, t: &crate::theme::Theme, i: &Info) -> (f32, f32) {
    let f1 = panel::num(t, t.fs_body, true);
    let fk = panel::num(t, t.fs_small, false);
    let mut l1 = c.measure(&i.name, f1);
    if !i.key.is_empty() {
        l1 += 8.0 + c.measure(&i.key, fk);
    }
    if !i.tags.is_empty() {
        l1 += c.measure(&format!(" · {}", i.tags.join(" · ")), fk);
    }
    let l2: f32 = i.line2.iter().map(|(s, _)| c.measure(s, fk)).sum();
    let mut w = 10.0 + ICON + 10.0 + l1.max(l2) + 12.0;
    if !i.state.is_empty() {
        // Dot (14) and the gaps around it (10 + 10), as draw_pill spends them.
        w += 14.0 + 20.0 + c.measure(&i.state, panel::num(t, t.fs_label, false));
    }
    if i.ctx.is_some() {
        w += 54.0;
    }
    (w.ceil(), if two_lines(i) { 46.0 } else { 38.0 })
}

fn draw_pill(app: &mut App, role: &Role) {
    let Role::WinPill(out) = role else { return };
    let Some(info) = app.ui.winpill.shown.get(out).cloned() else { return };
    let t = app.theme;
    let key = info.glyph.is_none().then(|| app.images.icon(&info.icon_name));
    let open = app.ui.winpill.card.as_ref().is_some_and(|k| &k.output == out);
    let mut missing = false;
    app.present(role, |_, c, w, h| {
        let r = (t.radius_pill).min(12.0).min(h / 2.0);
        c.rrect(0.0, 0.0, w, h, r, t.surface);
        c.border(0.0, 0.0, w, h, r, t.border.max(1.0), if open { t.accent } else { t.line_strong });
        let (ix, iy) = (10.0, (h - ICON) / 2.0);
        match info.glyph {
            Some(g) => {
                c.rrect(ix, iy, ICON, ICON, 7.0, t.surface_hi);
                let f = icon(16.0);
                let gw = c.measure(g, f);
                c.text(ix + (ICON - gw) / 2.0, iy + ICON / 2.0, g, f, t.accent);
            }
            None => {
                if let Some(k) = key
                    && !c.image(ix + 2.0, iy + 2.0, ICON - 4.0, ICON - 4.0, 0.0, k)
                {
                    missing = true;
                    panel::monogram(c, &t, ix, iy, ICON, &info.name);
                }
            }
        }
        // Right side first: context bar, state.
        let mut right = w - 12.0;
        if let Some(p) = info.ctx {
            let bw = 44.0;
            right -= bw;
            c.rrect(right, h / 2.0 - 2.0, bw, 4.0, 2.0, t.surface_hi);
            c.rrect(right, h / 2.0 - 2.0, (bw * p).max(2.0), 4.0, 2.0, if p > 0.8 { t.warn } else { t.muted });
            right -= 10.0;
        }
        if !info.state.is_empty() {
            let f = panel::num(&t, t.fs_label, false);
            let sw = c.measure(&info.state, f);
            right -= sw;
            c.text(right, h / 2.0, &info.state, f, t.muted);
            if let Some(d) = info.dot {
                let col = match d {
                    Dot::Busy => t.accent,
                    Dot::Wait => WAIT,
                    Dot::Idle => t.muted,
                };
                right -= 14.0;
                if d != Dot::Idle {
                    c.rrect(right - 3.0, h / 2.0 - 7.0, 14.0, 14.0, 7.0, col.with_alpha(0.22));
                }
                c.rrect(right + 1.0, h / 2.0 - 3.0, 8.0, 8.0, 4.0, col);
            }
            right -= 10.0;
        }
        let tx = ix + ICON + 10.0;
        let tw = (right - tx).max(20.0);
        let f1 = panel::num(&t, t.fs_body, true);
        let fk = panel::num(&t, t.fs_small, false);
        let y1 = if two_lines(&info) { h / 2.0 - 8.0 } else { h / 2.0 };
        let name = panel::fit(c, &info.name, f1, tw);
        let nw = c.text(tx, y1, &name, f1, t.text);
        let mut kx = tx + nw + 8.0;
        let mut rest = info.key.clone();
        if !info.tags.is_empty() {
            rest.push_str(&format!(" · {}", info.tags.join(" · ")));
        }
        if !rest.is_empty() && kx < tx + tw - 20.0 {
            let k = panel::fit(c, &rest, fk, tx + tw - kx);
            kx += c.text(kx, y1 + 1.0, &k, fk, t.muted);
        }
        let _ = kx;
        if two_lines(&info) {
            let y2 = h / 2.0 + 9.0;
            let mut x = tx;
            for (s, acc) in &info.line2 {
                if x >= tx + tw {
                    break;
                }
                let part = panel::fit(c, s, fk, tx + tw - x);
                x += c.text(x, y2, &part, fk, if *acc { t.accent } else { t.muted });
            }
        }
        Hits::default()
    });
    let list = &mut app.ui.winpill.icon_missing;
    if missing && !list.contains(out) {
        list.push(out.clone());
    }
}

/// Amber of a waiting agent (as in the agents column).
const WAIT: luneo_render::Rgba = luneo_render::Rgba::hex(0xe6c20d);

// ---------------------------------------------------------------------------------------------
// Card

fn acts(info: &Info) -> Vec<Act> {
    let mut v = Vec::new();
    if info.asks.is_some() {
        v.extend([Act::Allow, Act::Deny]);
    }
    v.extend([Act::Float, Act::Full, Act::Pin, Act::Hide, Act::Move, Act::Close]);
    v
}

pub fn card_open(app: &App) -> bool {
    app.ui.winpill.card.is_some()
}

/// Opens (or closes) the card of the pill on `output` (None: the focused monitor's).
pub fn toggle_card(app: &mut App, output: Option<String>) -> Result<String, String> {
    if !app.core.config.desktop.window_pill {
        return Err("the window pill is off ([desktop] window_pill)".into());
    }
    if app.ui.winpill.card.take().is_some() {
        close_card(app);
        return Ok("window card closed".into());
    }
    let out = output
        .or_else(|| app.core.hypr.as_ref().and_then(|h| h.model.focused_monitor.clone()))
        .ok_or("no focused monitor")?;
    if crate::card::is_open(app) {
        crate::card::close(app);
    }
    app.ui.winpill.card =
        Some(Card { output: out.clone(), address: String::new(), sel: 0, opened: Instant::now(), moving: false, hits: Vec::new() });
    sync(app);
    let Some(info) = app.ui.winpill.shown.get(&out).cloned() else {
        app.ui.winpill.card = None;
        return Err("no window on that monitor".into());
    };
    if let Some(k) = app.ui.winpill.card.as_mut() {
        k.address = info.address.clone();
    }
    place_card(app);
    draw_pill(app, &Role::WinPill(out));
    Ok(format!("window card of {} open", info.name))
}

fn close_card_on(app: &mut App, out: &str) {
    if app.ui.winpill.card.as_ref().is_some_and(|k| k.output == out) {
        close_card(app);
    }
}

pub fn close_card(app: &mut App) {
    let k = app.ui.winpill.card.take();
    for role in app.roles() {
        if matches!(role, Role::WinCard(_)) {
            app.unmap(&role);
        }
    }
    if let Some(k) = k {
        let role = Role::WinPill(k.output);
        if app.is_mapped(&role) {
            draw_pill(app, &role);
        }
    }
}

fn card_layout(c: &mut luneo_render::Canvas, t: &crate::theme::Theme, i: &Info, w: f32) -> f32 {
    let fv = panel::num(t, t.fs_small, false);
    let vw = w - 28.0 - 100.0;
    let mut h = 12.0 + 38.0 + 8.0;
    for (_, v, _) in &i.rows {
        let lines = (c.measure(v, fv) / vw).ceil().clamp(1.0, 2.0);
        h += 18.0 * lines + 2.0;
    }
    h + 10.0 + 42.0
}

fn place_card(app: &mut App) {
    let Some(k) = app.ui.winpill.card.as_ref() else { return };
    let out = k.output.clone();
    let Some(info) = app.ui.winpill.shown.get(&out).cloned() else {
        close_card(app);
        return;
    };
    let t = app.theme;
    let scale = app.output_scale(Some(&out));
    let h = app.measure(scale, |_, c| card_layout(c, &t, &info, CARD_W));
    let ph = app.ui.winpill.sizes.get(&out).map_or(46.0, |s| s.1);
    let spec = Spec {
        layer: Layer::Overlay,
        anchor: Anchor::TOP | Anchor::RIGHT,
        size: (CARD_W as u32, h.ceil() as u32),
        margin: [(EDGE + ph + 8.0) as i32, EDGE as i32, 0, 0],
        keyboard: KeyboardInteractivity::OnDemand,
        input: true,
        namespace: "luneo-pill",
        output: Some(out.clone()),
        tiny: false,
    };
    let role = Role::WinCard(out);
    app.place(role.clone(), spec);
    if app.is_mapped(&role) {
        draw_card(app, &role);
    }
}

fn draw_card(app: &mut App, role: &Role) {
    let Role::WinCard(out) = role else { return };
    let Some(info) = app.ui.winpill.shown.get(out).cloned() else { return };
    let Some(k) = app.ui.winpill.card.as_ref() else { return };
    let (sel, moving) = (k.sel, k.moving);
    let t = app.theme;
    let key = info.glyph.is_none().then(|| app.images.icon(&info.icon_name));
    let list = acts(&info);
    let mut hits: Vec<([f32; 4], Act)> = Vec::new();
    app.present(role, |_, c, w, h| {
        let r = t.radius.min(12.0);
        c.rrect(0.0, 0.0, w, h, r, t.surface);
        c.border(0.0, 0.0, w, h, r, t.border.max(1.0), t.line_strong);
        // Header.
        let (ix, iy, s) = (14.0, 12.0, 34.0);
        match info.glyph {
            Some(g) => {
                c.rrect(ix, iy, s, s, 8.0, t.surface_hi);
                let f = icon(18.0);
                let gw = c.measure(g, f);
                c.text(ix + (s - gw) / 2.0, iy + s / 2.0, g, f, t.accent);
            }
            None => panel::app_icon(c, &t, ix, iy, s, key, &info.name),
        }
        let tx = ix + s + 10.0;
        let tw = w - tx - 14.0;
        let fb = panel::num(&t, t.fs_body, true);
        let fs = panel::num(&t, t.fs_small, false);
        let name = panel::fit(c, &info.name, fb, tw);
        c.text(tx, iy + 9.0, &name, fb, t.text);
        let sub = [info.key.as_str(), info.state.as_str()].iter().filter(|s| !s.is_empty()).copied().collect::<Vec<_>>().join(" · ");
        let sub = panel::fit(c, &sub, fs, tw);
        c.text(tx, iy + 26.0, &sub, fs, t.muted);
        // Rows.
        let fl = panel::num(&t, t.fs_label, false);
        let mut y = iy + s + 12.0;
        let vx = 14.0 + 100.0;
        let vw = w - vx - 14.0;
        for (label, v, dim) in &info.rows {
            c.text(14.0, y + 8.0, &panel::label(&t, label), fl, t.faint);
            // Up to two lines, the rest cut.
            let mut text = v.clone();
            let mut ly = y + 8.0;
            for line in 0..2 {
                if text.is_empty() {
                    break;
                }
                let fits = panel::fit(c, &text, fs, vw);
                let piece = if line == 1 || fits == text {
                    fits.clone()
                } else {
                    // Break at the last space that fits.
                    let cut = fits.trim_end_matches('…');
                    match cut.rfind(' ').filter(|i| *i > 8) {
                        Some(i) => cut[..i].to_string(),
                        None => cut.to_string(),
                    }
                };
                let pw = c.text(vx, ly, &piece, fs, t.text);
                text = text[piece.len().min(text.len())..].trim_start().to_string();
                if text.is_empty() && !dim.is_empty() && pw + 10.0 < vw {
                    let d = panel::fit(c, dim, fs, vw - pw);
                    c.text(vx + pw, ly, &d, fs, t.muted);
                }
                if !text.is_empty() {
                    ly += 18.0;
                }
            }
            y = ly + 10.0 + 2.0;
        }
        // Actions.
        let ay = h - 42.0;
        c.rect(0.0, ay, w, t.border.max(1.0), t.line);
        let n = list.len() as f32;
        let bw = w / n;
        for (i, a) in list.iter().enumerate() {
            let bx = i as f32 * bw;
            if i == sel {
                c.rect(bx, ay + 1.0, bw, 41.0, t.surface_hi);
            }
            if i > 0 {
                c.rect(bx, ay, t.border.max(1.0), 42.0, t.line);
            }
            let col = match a {
                Act::Close => t.warn,
                _ if i == sel => t.accent,
                _ => t.muted,
            };
            let on = match a {
                Act::Float => info.floating,
                Act::Full => info.fullscreen,
                Act::Pin => info.pinned,
                _ => false,
            };
            let label = if *a == Act::Move && moving { "to …" } else { a.label() };
            let lw = c.measure(label, fs);
            c.text(bx + (bw - lw) / 2.0, ay + 15.0, label, fs, if on { t.accent } else { col });
            let kf = panel::num(&t, (t.fs_label - 1.0).max(9.0), false);
            let kw = c.measure(a.key(), kf);
            c.text(bx + (bw - kw) / 2.0, ay + 30.0, a.key(), kf, t.faint);
            hits.push(([bx, ay, bw, 42.0], *a));
        }
        Hits::default()
    });
    if let Some(k) = app.ui.winpill.card.as_mut() {
        k.hits = hits;
    }
}

pub fn redraw(app: &mut App, role: &Role) {
    match role {
        Role::WinPill(_) => draw_pill(app, role),
        Role::WinCard(_) => draw_card(app, role),
        _ => {}
    }
}

fn run(app: &mut App, name: &str, params: Json) -> Result<String, String> {
    let call = luneo_proto::Call { name: name.into(), params };
    crate::actions::run(app, call, false, true, true).map(|r| r.effect).map_err(|e| e.message)
}

fn act(app: &mut App, a: Act) {
    let Some(k) = app.ui.winpill.card.as_ref() else { return };
    let (out, addr) = (k.output.clone(), k.address.clone());
    let Some(info) = app.ui.winpill.shown.get(&out).cloned() else { return };
    let r = match a {
        Act::Float => run(app, "window.set", json!({ "address": addr, "floating": !info.floating })),
        Act::Full => run(app, "window.set", json!({ "address": addr, "fullscreen": if info.fullscreen { "off" } else { "fullscreen" } })),
        Act::Pin => pin(app, &addr, &info),
        Act::Hide => run(app, "window.minimize", json!({ "address": addr })),
        Act::Close => run(app, "window.close", json!({ "address": addr })),
        Act::Move => {
            if let Some(k) = app.ui.winpill.card.as_mut() {
                k.moving = !k.moving;
            }
            redraw(app, &Role::WinCard(out));
            return;
        }
        Act::Allow | Act::Deny => match info.asks {
            Some(pid) => crate::agents::answer(app, pid, a == Act::Allow, false),
            None => Ok(String::new()),
        },
    };
    if let Err(e) = r {
        eprintln!("luneod: window card: {e}");
        app.ui.winpill.last_error = Some(e);
    }
    close_card(app);
    changed(app);
}

/// Pins a window (floating first: Hyprland pins floating windows only).
fn pin(app: &mut App, addr: &str, info: &Info) -> Result<String, String> {
    let h = app.core.hypr.as_ref().ok_or("no Hyprland")?;
    let w = format!("window = \"address:{addr}\"");
    let mut lua = String::new();
    if !info.floating && !info.pinned {
        lua.push_str(&format!("hl.dispatch(hl.dsp.window.float({{ action = \"enable\", {w} }}))\n"));
    }
    lua.push_str(&format!("hl.dispatch(hl.dsp.window.pin({{ action = \"toggle\", {w} }}))\n"));
    let r = h.request(&format!("eval {lua}"))?;
    if r.trim() == "ok" { Ok("pinned".into()) } else { Err(r.trim().to_string()) }
}

fn move_to(app: &mut App, slot: i64) {
    let Some(k) = app.ui.winpill.card.as_ref() else { return };
    let (out, addr) = (k.output.clone(), k.address.clone());
    let id = crate::wsmap::slot_id(app, &out, slot);
    // Hyprland keeps a pinned window on every workspace and refuses to move it.
    if let Some(info) = app.ui.winpill.shown.get(&out).cloned().filter(|i| i.pinned)
        && let Err(e) = pin(app, &addr, &info)
    {
        eprintln!("luneod: window card: {e}");
    }
    if let Err(e) = run(app, "window.move", json!({ "address": addr, "workspace": id.to_string() })) {
        eprintln!("luneod: window card: {e}");
    }
    close_card(app);
    changed(app);
}

fn key(app: &mut App, k: &KeyIn) {
    let Some(card) = app.ui.winpill.card.as_ref() else { return };
    let Some(info) = app.ui.winpill.shown.get(&card.output).cloned() else { return };
    let list = acts(&info);
    let (sel, moving) = (card.sel, card.moving);
    let digit = k.text.as_deref().and_then(|s| s.chars().next()).and_then(|c| c.to_digit(10)).map(|d| if d == 0 { 10 } else { d as i64 });
    if let Some(d) = digit {
        move_to(app, d);
        return;
    }
    let ch = k.text.as_deref().map(|s| s.to_lowercase()).unwrap_or_default();
    let by_key = list.iter().copied().find(|a| a.key() == ch);
    match k.sym {
        Keysym::Escape if moving => {
            if let Some(c) = app.ui.winpill.card.as_mut() {
                c.moving = false;
            }
            redraw(app, &Role::WinCard(info_out(app)));
        }
        Keysym::Escape => close_card(app),
        Keysym::Left | Keysym::ISO_Left_Tab => set_sel(app, (sel + list.len() - 1) % list.len()),
        Keysym::Right | Keysym::Tab => set_sel(app, (sel + 1) % list.len()),
        Keysym::Return | Keysym::KP_Enter | Keysym::space => act(app, list[sel.min(list.len() - 1)]),
        _ => {
            if let Some(a) = by_key {
                act(app, a);
            }
        }
    }
}

fn info_out(app: &App) -> String {
    app.ui.winpill.card.as_ref().map(|k| k.output.clone()).unwrap_or_default()
}

fn set_sel(app: &mut App, i: usize) {
    if let Some(k) = app.ui.winpill.card.as_mut() {
        k.sel = i;
    }
    let out = info_out(app);
    redraw(app, &Role::WinCard(out));
}

/// Pointer and keys for the pills and the card. True: handled.
pub fn input(app: &mut App, ev: &Input) -> bool {
    match ev {
        Input::Click(Role::WinPill(o), ..) => {
            let o = o.clone();
            if let Err(e) = toggle_card(app, Some(o)) {
                eprintln!("luneod: {e}");
            }
            true
        }
        Input::Click(Role::WinCard(_), x, y) => {
            let hit = app.ui.winpill.card.as_ref().and_then(|k| {
                k.hits.iter().find(|(r, _)| *x >= r[0] && *x < r[0] + r[2] && *y >= r[1] && *y < r[1] + r[3]).map(|(_, a)| *a)
            });
            if let Some(a) = hit {
                act(app, a);
            }
            true
        }
        Input::Key(k) if card_open(app) && app.kb_role.as_ref().is_some_and(|r| matches!(r, Role::WinCard(_))) => {
            let k = k.clone();
            key(app, &k);
            true
        }
        // A click elsewhere takes the keyboard away: the card goes (not while it is just opening).
        Input::KeyboardLeave => {
            if app.ui.winpill.card.as_ref().is_some_and(|k| k.opened.elapsed() > Duration::from_millis(400)) {
                let _ = app.handle().insert_source(Timer::from_duration(Duration::from_millis(120)), |_, _, app: &mut App| {
                    if card_open(app) && !app.kb_role.as_ref().is_some_and(|r| matches!(r, Role::WinCard(_))) {
                        close_card(app);
                    }
                    TimeoutAction::Drop
                });
            }
            false
        }
        Input::Enter(Role::WinPill(_) | Role::WinCard(_))
        | Input::Leave(Role::WinPill(_) | Role::WinCard(_))
        | Input::Motion(Role::WinPill(_) | Role::WinCard(_), ..)
        | Input::Release(Role::WinPill(_) | Role::WinCard(_), ..)
        | Input::RightClick(Role::WinPill(_) | Role::WinCard(_), ..)
        | Input::Scroll(Role::WinPill(_) | Role::WinCard(_), _) => true,
        _ => false,
    }
}

pub fn state(app: &App) -> Json {
    let s = &app.ui.winpill;
    let pills: Json = s
        .shown
        .iter()
        .map(|(o, i)| {
            let line2: String = i.line2.iter().map(|(t, _)| t.as_str()).collect();
            (o.clone(), json!({ "address": i.address, "name": i.name, "key": i.key, "line2": line2, "state": i.state, "ctx": i.ctx, "tags": i.tags }))
        })
        .collect::<serde_json::Map<_, _>>()
        .into();
    json!({
        "enabled": app.core.config.desktop.window_pill,
        "pills": pills,
        "card": s.card.as_ref().map(|k| json!({ "output": k.output, "address": k.address, "sel": k.sel, "moving": k.moving })),
        "error": s.last_error,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles() {
        assert_eq!(clean_title("Actions · tangowerk/luneo - Google Chrome", "Google Chrome"), "Actions · tangowerk/luneo");
        assert_eq!(clean_title("Inbox — Mozilla Thunderbird", "Thunderbird"), "Inbox");
        assert_eq!(clean_title("plain title", "App"), "plain title");
        assert_eq!(pretty_class("google-chrome"), "Google Chrome");
        assert_eq!(pretty_class("org.gnome.Nautilus"), "Nautilus");
    }

    #[test]
    fn paths() {
        let home = std::env::var("HOME").unwrap_or_default();
        if !home.is_empty() {
            assert_eq!(tilde(&format!("{home}/projects/x")), "~/projects/x");
        }
        assert_eq!(tilde("/etc/pacman.conf"), "pacman.conf");
        assert_eq!(short_cmd("cargo build --manifest-path /opt/x/Cargo.toml"), "cargo build --manifest-path Cargo.toml");
    }
}
