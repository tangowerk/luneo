//! luneo's own behaviour settings (M12f, SPEC 2026-12-05), split by topic since 2026-12-11 into
//! the pages in [`PAGES`]: Desktop (hot corners, panel, zoom), Effects, Power & lid,
//! Agents, Programs & drives, Games (W10b). Written through `config.set` /
//! `config.unset` (journalled).

use serde_json::{Value as Json, json};
use smithay_client_toolkit::seat::keyboard::Keysym;

use crate::app::{App, KeyIn};
use crate::config::DesktopCfg;
use crate::panel::{Hit, Hits};
use crate::setup::{DETAIL_H, ROW_H, SUB_H, fit, note, selection, ui, upper};
use crate::theme::Theme;
use luneo_render::Canvas;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Row {
    LidDocked,
    ZoomStep,
    /// `[agents]` toggle: 0 toast_waiting, 1 toast_done, 2 sound, 3 show_pointer.
    Agent(usize),
    /// `[agents]` picture size: 0 image_px, 1 action_image_px.
    AgentImg(usize),
    /// `[power]` profile: 0 on AC, 1 on battery.
    Power(usize),
    /// `[games]`: 0 mode, 1 quiet, 2 power_profile, 3 gamemode (W10b), 4 tearing (W10c).
    Game(usize),
    /// `[crash] toasts`.
    Crash,
    /// `[drives] automount`.
    Automount,
    /// `[desktop] app_scopes`: each app in its own systemd scope.
    AppScopes,
    /// `[desktop] window_header`: the bar above each window (R3).
    Header,
    /// `[desktop] frame`: status line and app list on every monitor (B-199).
    Frame,
    /// Claude Code's status line feeds the subscription gauges (agents.claude_limits).
    ClaudeLimits,
    /// `[corners]` action of a corner: 0 top-left, 1 top-right, 2 bottom-left, 3 bottom-right.
    Corner(usize),
    /// `[corners] delay_ms`.
    CornerDelay,
    /// `[corners] fullscreen`.
    CornerFull,
    /// `theme.overrides.motion_ms`: luneo's own fade (None = the theme's).
    Fade,
    /// `[panel] dim_pct`: darkening behind the open panel.
    Dim,
    /// `[focus]` (B-152, luneo-wm draws it): 0 gray, 1 dark (percent), 2 flash.
    Focus(usize),
    /// luneo-wm's GPU effects (`[look]`, B-141): see [`FX_KEYS`].
    Fx(usize),
    /// `[panel] shared`: other windows stay usable while the panel is open.
    PanelShared,
    PanelPreviews,
    /// `[panel] visualizer`: spectrum in the player line.
    PanelViz,
    /// `[notify]` in the panel: 0 click, 1 right_click, 2 keep_expired.
    Notif(usize),
    /// A remembered agent grant (B-187): del revokes it.
    Grant(usize),
}

const NOTIF_CLICKS: [&str; 2] = ["open", "open_remove"];
const NOTIF_RIGHT: [&str; 3] = ["dismiss", "menu", "nothing"];

fn notif_choice(c: &crate::config::NotifyCfg, i: usize) -> &str {
    if i == 0 { c.click.as_str() } else { c.right_click.as_str() }
}

fn notif_label(v: &str) -> &'static str {
    match v {
        "open_remove" => "Open and remove",
        "dismiss" => "Remove",
        "menu" => "Menu",
        "nothing" => "Nothing",
        _ => "Open, keep",
    }
}

const DIMS: [u8; 6] = [0, 20, 30, 40, 50, 60];
/// `[focus] gray` and `dark` choices (percent).
const FOCUS_GRAY: [u8; 5] = [0, 25, 50, 75, 100];
const FOCUS_DARK: [u8; 6] = [0, 10, 20, 30, 40, 50];

fn focus_pct(c: &crate::config::FocusCfg, i: usize) -> u8 {
    if i == 0 { c.gray } else { c.dark }
}

/// Focus rows 2–5 are switches: flash, frame, top line, lifted shadow; 6 is the fade.
const FOCUS_KEYS: [&str; 7] = ["focus.gray", "focus.dark", "focus.flash", "focus.border", "focus.top_line", "focus.lift", "focus.fade_ms"];
const FOCUS_FADES: [u32; 5] = [0, 80, 150, 250, 400];

fn focus_bool(c: &crate::config::FocusCfg, i: usize) -> bool {
    match i {
        2 => c.flash,
        3 => c.border,
        4 => c.top_line,
        _ => c.lift,
    }
}

fn focus_bool_texts(i: usize) -> (&'static str, &'static str) {
    match i {
        2 => ("Flash on focus", "the window that gets the focus lights up briefly"),
        3 => ("Frame around the focused window", "a thin line in the theme's accent"),
        4 => ("Accent line on top", "a 2 px line along the focused window's top edge"),
        _ => ("Lift the focused window", "its shadow deeper, as if it lay on top"),
    }
}

/// Fade choices: the theme's own, off (1 ms), then fixed durations.
const FADES: [Option<u32>; 6] = [None, Some(1), Some(60), Some(120), Some(200), Some(300)];

fn fade_val(app: &App) -> Option<u32> {
    app.core.config.theme.overrides.get("motion_ms").and_then(|v| v.as_integer().or_else(|| v.as_float().map(|f| f as i64))).map(|n| n.max(1) as u32)
}

const CORNER_KEYS: [&str; 4] = ["top_left", "top_right", "bottom_left", "bottom_right"];
const CORNER_DELAYS: [u32; 5] = [0, 150, 300, 500, 1000];

fn corner_label(a: &str) -> &'static str {
    match a {
        "panel" => "Panel",
        "music" => "Music",
        "clipboard" => "Clipboard",
        "emoji" => "Emoji",
        "menu" => "System menu",
        "network" => "Network",
        "audio" => "Audio",
        "bluetooth" => "Bluetooth",
        "setup" => "Setup",
        "keys" => "Key binds",
        "themes" => "Themes",
        _ => "Nothing",
    }
}

const PROFILES: [&str; 4] = ["", "power-saver", "balanced", "performance"];

fn power_val(c: &crate::config::PowerCfg, i: usize) -> &str {
    if i == 0 { &c.profile_ac } else { &c.profile_battery }
}

fn profile_label(p: &str) -> &'static str {
    match p {
        "power-saver" => "Power saver",
        "balanced" => "Balanced",
        "performance" => "Performance",
        _ => "Leave as is",
    }
}

/// The `[look]` keys of the effect rows and the values offered (shadow in px, strength and zoom
/// in %, slide in ms).
const FX_KEYS: [&str; 5] = ["shadow", "shadow_strength", "fade_zoom", "slide_ms", "blur"];
const FX_CHOICES: [&[u32]; 5] =
    [&[0, 10, 18, 30, 48], &[20, 35, 50, 70], &[100, 97, 94, 90, 85], &[0, 120, 180, 250, 400], &[0, 1, 2, 3, 4, 5, 6]];

fn fx_val(l: &luneo_wmconf::Look, i: usize) -> u32 {
    match i {
        0 => l.shadow,
        1 => (l.shadow_strength * 100.0).round() as u32,
        2 => (l.fade_zoom * 100.0).round() as u32,
        3 => l.slide_ms,
        _ => l.blur,
    }
}

fn fx_json(i: usize, v: u32) -> Json {
    match i {
        1 | 2 => json!(v as f64 / 100.0),
        _ => json!(v),
    }
}

const GAME_KEYS: [&str; 5] = ["mode", "quiet", "power_profile", "gamemode", "tearing"];

/// A `[games]` switch (all but power_profile, 2).
fn game_on(c: &crate::config::GamesCfg, i: usize) -> bool {
    match i {
        0 => c.mode,
        1 => c.quiet,
        3 => c.gamemode,
        _ => c.tearing,
    }
}

const GAME_TEXTS: [(&str, &str); 5] = [
    ("Game mode", "while a game fills a monitor and has the focus (Steam games, apps that say they are games)"),
    ("Keep quiet", "no toasts and no luneo sounds during a game; do not disturb stays as it is"),
    ("Power profile during a game", "the one before comes back when the game ends or loses the focus"),
    ("Feral GameMode", "gamemoded tunes CPU, GPU and I/O for the game (needs the gamemode package)"),
    ("Tearing when a game asks", "frames go on screen at once instead of at the next refresh (less lag, may tear); window rules per game"),
];

const AGENT_KEYS: [&str; 4] = ["toast_waiting", "toast_done", "sound", "show_pointer"];

fn agent_val(c: &crate::config::AgentsCfg, i: usize) -> bool {
    match i {
        0 => c.toast_waiting,
        1 => c.toast_done,
        2 => c.sound,
        _ => c.show_pointer,
    }
}

const LID_DOCKED: [&str; 3] = ["display-off", "lock", "nothing"];
const ZOOM_STEPS: [f64; 3] = [0.5, 1.0, 2.0];

/// Long edges offered for agents' screenshots (`[agents] image_px`, `action_image_px`).
const IMAGE_PX: [u32; 5] = [512, 768, 1024, 1280, 1568];
const IMAGE_KEYS: [&str; 2] = ["image_px", "action_image_px"];

fn image_val(c: &crate::config::AgentsCfg, i: usize) -> u32 {
    if i == 0 { c.image_px } else { c.action_image_px }
}

/// Roughly the tokens a 16:10 picture of this long edge costs an AI (width × height / 750).
fn image_tokens(px: u32) -> u32 {
    (px as f64 * px as f64 * 0.625 / 750.0).round() as u32
}

#[derive(Default)]
pub struct Page {
    sel: usize,
}

impl Page {
    pub fn reset_view(&mut self) {
        self.sel = 0;
    }
}

/// The Setup pages this module draws (KC 2026-12-11: the old Desktop page split by topic).
pub const PAGES: [&str; 6] = ["desktop", "effects", "power", "agents", "session", "games"];

/// Rows of the open page.
fn rows(app: &App) -> Vec<Row> {
    rows_of(app, crate::setup::nav_id(app))
}

fn rows_of(app: &App, page: &str) -> Vec<Row> {
    match page {
        "desktop" => vec![
            Row::Frame,
            Row::Header,
            Row::Corner(0),
            Row::Corner(1),
            Row::Corner(2),
            Row::Corner(3),
            Row::CornerDelay,
            Row::CornerFull,
            Row::PanelShared,
            Row::PanelPreviews,
            Row::PanelViz,
            Row::Notif(0),
            Row::Notif(1),
            Row::Notif(2),
            Row::ZoomStep,
        ],
        "effects" => vec![Row::Focus(0), Row::Focus(1), Row::Focus(2), Row::Focus(3), Row::Focus(4), Row::Focus(5), Row::Focus(6), Row::Fx(0), Row::Fx(1), Row::Fx(2), Row::Fx(3), Row::Fx(4), Row::Fade, Row::Dim],
        "power" => vec![Row::LidDocked, Row::Power(0), Row::Power(1)],
        "agents" => {
            let mut v = vec![Row::Agent(0), Row::Agent(1), Row::Agent(2), Row::Agent(3), Row::AgentImg(0), Row::AgentImg(1), Row::ClaudeLimits];
            v.extend((0..app.cap.agent.remembered.entries().len()).map(Row::Grant));
            v
        }
        "session" => vec![Row::Crash, Row::Automount, Row::AppScopes],
        "games" => (0..GAME_KEYS.len()).map(Row::Game).collect(),
        _ => Vec::new(),
    }
}

fn cfg(app: &App) -> &DesktopCfg {
    &app.core.config.desktop
}

fn changed(app: &App, r: Row) -> bool {
    let (c, d) = (cfg(app), DesktopCfg::default());
    match r {
        Row::LidDocked => c.lid_docked != d.lid_docked,
        Row::ZoomStep => (c.zoom_step - d.zoom_step).abs() > 1e-6,
        Row::Agent(i) => agent_val(&app.core.config.agents, i) != agent_val(&Default::default(), i),
        Row::AgentImg(i) => image_val(&app.core.config.agents, i) != image_val(&Default::default(), i),
        Row::Power(i) => power_val(&app.core.config.power, i) != power_val(&Default::default(), i),
        Row::Game(2) => app.core.config.games.power_profile != crate::config::GamesCfg::default().power_profile,
        Row::Game(i) => game_on(&app.core.config.games, i) != game_on(&Default::default(), i),
        Row::Crash => app.core.config.crash.toasts != crate::config::CrashCfg::default().toasts,
        Row::PanelShared => app.core.config.panel.shared != crate::config::PanelCfg::default().shared,
        Row::PanelPreviews => app.core.config.panel.window_previews != crate::config::PanelCfg::default().window_previews,
        Row::PanelViz => app.core.config.panel.visualizer != crate::config::PanelCfg::default().visualizer,
        Row::Notif(2) => app.core.config.notify.keep_expired != crate::config::NotifyCfg::default().keep_expired,
        Row::Notif(i) => notif_choice(&app.core.config.notify, i) != notif_choice(&Default::default(), i),
        Row::Automount => app.core.config.drives.automount != crate::config::DrivesCfg::default().automount,
        Row::AppScopes => app.core.config.desktop.app_scopes != crate::config::DesktopCfg::default().app_scopes,
        Row::Header => app.core.config.desktop.window_header != crate::config::DesktopCfg::default().window_header,
        Row::Frame => app.core.config.desktop.frame != crate::config::DesktopCfg::default().frame,
        Row::ClaudeLimits => crate::agents::statusline_on(),
        Row::Corner(i) => app.core.config.corners.get(i) != crate::config::CornersCfg::default().get(i),
        Row::CornerDelay => app.core.config.corners.delay_ms != crate::config::CornersCfg::default().delay_ms,
        Row::CornerFull => app.core.config.corners.fullscreen != crate::config::CornersCfg::default().fullscreen,
        Row::Fade => fade_val(app).is_some(),
        Row::Dim => app.core.config.panel.dim_pct != crate::config::PanelCfg::default().dim_pct,
        Row::Focus(i @ 2..=5) => focus_bool(&app.core.config.focus, i) != focus_bool(&Default::default(), i),
        Row::Focus(6) => app.core.config.focus.fade_ms != crate::config::FocusCfg::default().fade_ms,
        Row::Focus(i) => focus_pct(&app.core.config.focus, i) != focus_pct(&Default::default(), i),
        Row::Fx(i) => fx_val(&app.core.config.look, i) != fx_val(&Default::default(), i),
        Row::Grant(_) => false,
    }
}

/// Navigation counts: (settings changed, settings).
/// Label and short description of a row, as painted (search over all settings).
fn texts(r: Row) -> (String, &'static str) {
    let s = |l: &str, w: &'static str| (l.to_string(), w);
    match r {
        Row::LidDocked => s("Lid closed, with an external monitor", "e.g. at the desk"),
        Row::ZoomStep => s("Zoom step", "how much one press zooms in or out"),
        Row::Agent(i) => s(AGENT_TEXTS[i].0, AGENT_TEXTS[i].1),
        Row::AgentImg(0) => s("Screenshot size for agents", "smaller pictures cost an AI fewer tokens"),
        Row::AgentImg(_) => s("Screenshot size after an agent's click or key", "the check picture of input calls"),
        Row::ClaudeLimits => s("Show my Claude subscription limits", "5-hour and weekly gauges in the panel's status line"),
        Row::Corner(i) => (format!("Hot corner {}", ["top left", "top right", "bottom left", "bottom right"][i]), "what this corner opens"),
        Row::CornerDelay => s("Hot corners: wait before opening", "how long the pointer rests in the corner"),
        Row::CornerFull => s("Hot corners also over fullscreen windows", "games and videos in fullscreen"),
        Row::Fade => s("Fade in and out", "toasts and the OSD"),
        Row::Dim => s("Darken behind the panel", "the desktop around the open panel"),
        Row::Focus(0) => s("Grey windows without the focus", "only the focused window keeps its colours; fullscreen ones too"),
        Row::Focus(1) => s("Darken windows without the focus", "on top of the grey"),
        Row::Focus(i @ 2..=5) => s(focus_bool_texts(i).0, focus_bool_texts(i).1),
        Row::Focus(_) => s("Focus change takes", "how softly the focus moves"),
        Row::Fx(0) => s("Window shadows", "a soft shadow under each window that isn't fullscreen"),
        Row::Fx(1) => s("Shadow strength", "how dark the shadow is at the window's edge"),
        Row::Fx(2) => s("Windows grow when they open", "and shrink when they close, while they fade (Look → Fade windows)"),
        Row::Fx(4) => s("Blur behind panel, OSD, toasts", "the desktop background, where they are see-through (Glass); windows with a blur rule too"),
        Row::Fx(_) => s("Windows slide to their new place", "when the layout moves them: a window opens or closes, gaps, layout"),

        Row::Automount => s("Mount USB sticks and SD cards", "when one is plugged in"),
        Row::Grant(_) => s("Remembered agent access", "an agent that doesn't ask again; del revokes"),
        Row::AppScopes => s("Each app in its own scope", "memory per app is visible; when memory runs out, only that app is stopped"),
        Row::Header => s("Bar above each window", "folder, git, notes and agent; the pointer on it opens notes, folder and move"),
        Row::Frame => s("luneo frame", "status line on top and the app list on the left of every monitor"),
        Row::PanelShared => s("Keep other windows usable", "a click beside the open panel focuses that window"),
        Row::PanelPreviews => s("Window pictures in the workspaces", "the panel shows each window as a small picture instead of icon and title"),
        Row::PanelViz => s("Music visualizer in the player", "a synthwave horizon: the sun breathes with the bass, mountains follow the sound, the floor runs on"),
        Row::Notif(0) => s("Click on a notification", "in the panel: opens its app"),
        Row::Notif(1) => s("Right click on a notification", "in the panel"),
        Row::Notif(_) => s("Keep notifications when their time runs out", "only the toast goes; ×, right click or Clear all remove them"),
        Row::Crash => s("Tell me when a program crashes", "a toast with the program's name"),
        Row::Power(i) => s(if i == 0 { "Power profile on AC" } else { "Power profile on battery" }, "set when the power source changes"),
        Row::Game(i) => s(GAME_TEXTS[i].0, GAME_TEXTS[i].1),
    }
}

const AGENT_TEXTS: [(&str, &str); 4] = [
    ("Tell me when a session needs me", "a toast when Claude Code waits for a permission or an answer"),
    ("Tell me when a session is done", "a toast when Claude Code has finished and waits for the next prompt"),
    ("With sound", "luneo's notification sound with these toasts (never during do not disturb)"),
    ("Show where an agent works", "the pointer glides to its target with the agent's name; typing frames the window"),
];

/// Setup search: the rows of `page`.
pub fn search(app: &App, page: &str) -> Vec<crate::setup::SearchRow> {
    rows_of(app, page)
        .into_iter()
        .enumerate()
        .map(|(row, r)| {
            let (label, what) = texts(r);
            crate::setup::SearchRow { row, label, what: what.to_string() }
        })
        .collect()
}

/// Selects row `i` (a search hit on this page was opened).
pub fn select(app: &mut App, i: usize) {
    let n = rows(app).len();
    let p = &mut app.ui.setup.desktop;
    p.reset_view();
    p.sel = i.min(n.saturating_sub(1));
}

pub fn counts(app: &App, page: &str) -> (usize, usize) {
    let r: Vec<Row> = rows_of(app, page).into_iter().filter(|r| !matches!(r, Row::Grant(_))).collect();
    (r.iter().filter(|x| changed(app, **x)).count(), r.len())
}

// ---------------------------------------------------------------------------------------------
// Changes

fn set(app: &mut App, key: &str, value: Option<Json>) {
    let call = match value {
        Some(v) => luneo_proto::Call { name: "config.set".into(), params: json!({ "key": key, "value": v }) },
        None => luneo_proto::Call { name: "config.unset".into(), params: json!({ "key": key }) },
    };
    if let Err(e) = crate::actions::run(app, call, false, false, true) {
        note(app, &e.message, true);
    }
}

/// A `[desktop]` field; the default value is unset instead of written.
fn set_field(app: &mut App, field: &str, value: Json, default: Json) {
    set(app, &format!("desktop.{field}"), (value != default).then_some(value));
}

fn cycle<T: PartialEq + Copy>(list: &[T], cur: T, d: i64) -> T {
    let i = list.iter().position(|x| *x == cur).unwrap_or(0) as i64;
    list[(i + d).rem_euclid(list.len() as i64) as usize]
}

fn closest(list: &[f64], v: f64) -> f64 {
    *list.iter().min_by(|a, b| (*a - v).abs().total_cmp(&(*b - v).abs())).unwrap_or(&list[0])
}

fn change(app: &mut App, r: Row, d: i64) {
    let (c, def) = (cfg(app).clone(), DesktopCfg::default());
    match r {
        Row::Grant(_) => note(app, "del revokes it", false),
        Row::LidDocked => set_field(app, "lid_docked", json!(cycle(&LID_DOCKED, c.lid_docked.as_str(), d)), json!(def.lid_docked)),
        Row::ZoomStep => {
            let v = cycle(&ZOOM_STEPS, closest(&ZOOM_STEPS, c.zoom_step), d);
            set_field(app, "zoom_step", json!(v), json!(def.zoom_step));
        }
        Row::AgentImg(i) => {
            let cur = image_val(&app.core.config.agents, i);
            let cur = *IMAGE_PX.iter().min_by_key(|p| p.abs_diff(cur)).unwrap_or(&IMAGE_PX[4]);
            let v = cycle(&IMAGE_PX, cur, d);
            set(app, &format!("agents.{}", IMAGE_KEYS[i]), (v != image_val(&Default::default(), i)).then_some(json!(v)));
        }
        Row::Agent(i) => {
            let v = !agent_val(&app.core.config.agents, i);
            let d = agent_val(&Default::default(), i);
            set(app, &format!("agents.{}", AGENT_KEYS[i]), (v != d).then_some(json!(v)));
        }
        Row::Power(i) => {
            let cur = power_val(&app.core.config.power, i).to_string();
            let v = cycle(&PROFILES, PROFILES.iter().copied().find(|p| *p == cur).unwrap_or(""), d);
            let def = crate::config::PowerCfg::default();
            let key = if i == 0 { "profile_ac" } else { "profile_battery" };
            set(app, &format!("power.{key}"), (v != power_val(&def, i)).then_some(json!(v)));
        }
        Row::Game(2) => {
            let cur = app.core.config.games.power_profile.clone();
            let v = cycle(&PROFILES, PROFILES.iter().copied().find(|p| *p == cur).unwrap_or(""), d);
            let def = crate::config::GamesCfg::default().power_profile;
            set(app, "games.power_profile", (v != def).then_some(json!(v)));
        }
        Row::Game(i) => {
            let v = !game_on(&app.core.config.games, i);
            set(app, &format!("games.{}", GAME_KEYS[i]), (v != game_on(&Default::default(), i)).then_some(json!(v)));
        }
        Row::PanelShared => {
            let v = !app.core.config.panel.shared;
            set(app, "panel.shared", (v != crate::config::PanelCfg::default().shared).then_some(json!(v)));
        }
        Row::PanelPreviews => {
            let v = !app.core.config.panel.window_previews;
            set(app, "panel.window_previews", (v != crate::config::PanelCfg::default().window_previews).then_some(json!(v)));
        }
        Row::PanelViz => {
            let v = !app.core.config.panel.visualizer;
            set(app, "panel.visualizer", (v != crate::config::PanelCfg::default().visualizer).then_some(json!(v)));
        }
        Row::Notif(2) => {
            let v = !app.core.config.notify.keep_expired;
            set(app, "notify.keep_expired", (v != crate::config::NotifyCfg::default().keep_expired).then_some(json!(v)));
        }
        Row::Notif(i) => {
            let list: &[&str] = if i == 0 { &NOTIF_CLICKS } else { &NOTIF_RIGHT };
            let cur = notif_choice(&app.core.config.notify, i).to_string();
            let v = cycle(list, list.iter().copied().find(|x| *x == cur).unwrap_or(list[0]), d);
            let key = if i == 0 { "notify.click" } else { "notify.right_click" };
            set(app, key, (v != notif_choice(&Default::default(), i)).then_some(json!(v)));
        }
        Row::Crash => {
            let v = !app.core.config.crash.toasts;
            set(app, "crash.toasts", (v != crate::config::CrashCfg::default().toasts).then_some(json!(v)));
        }
        Row::Automount => {
            let v = !app.core.config.drives.automount;
            set(app, "drives.automount", (v != crate::config::DrivesCfg::default().automount).then_some(json!(v)));
        }
        Row::AppScopes => {
            let v = !app.core.config.desktop.app_scopes;
            set(app, "desktop.app_scopes", (v != crate::config::DesktopCfg::default().app_scopes).then_some(json!(v)));
        }
        Row::Frame => {
            let v = !app.core.config.desktop.frame;
            set(app, "desktop.frame", (v != crate::config::DesktopCfg::default().frame).then_some(json!(v)));
        }
        Row::Header => {
            let v = !app.core.config.desktop.window_header;
            set(app, "desktop.window_header", (v != crate::config::DesktopCfg::default().window_header).then_some(json!(v)));
        }
        Row::ClaudeLimits => claude_limits(app, !crate::agents::statusline_on()),
        Row::Corner(i) => {
            let cur = app.core.config.corners.get(i).to_string();
            let cur = crate::corners::ACTIONS.iter().copied().find(|a| *a == cur).unwrap_or("off");
            let v = cycle(&crate::corners::ACTIONS, cur, d);
            let def = crate::config::CornersCfg::default();
            set(app, &format!("corners.{}", CORNER_KEYS[i]), (v != def.get(i)).then_some(json!(v)));
        }
        Row::CornerDelay => {
            let cur = app.core.config.corners.delay_ms;
            let near = *CORNER_DELAYS.iter().min_by_key(|x| x.abs_diff(cur)).unwrap_or(&0);
            let v = cycle(&CORNER_DELAYS, near, d);
            set(app, "corners.delay_ms", (v != crate::config::CornersCfg::default().delay_ms).then_some(json!(v)));
        }
        Row::CornerFull => {
            let v = !app.core.config.corners.fullscreen;
            set(app, "corners.fullscreen", (v != crate::config::CornersCfg::default().fullscreen).then_some(json!(v)));
        }
        Row::Fade => {
            let v = cycle(&FADES, FADES.iter().copied().find(|f| *f == fade_val(app)).unwrap_or(None), d);
            set(app, "theme.overrides.motion_ms", v.map(|n| json!(n)));
        }

        Row::Dim => {
            let cur = app.core.config.panel.dim_pct;
            let near = *DIMS.iter().min_by_key(|x| x.abs_diff(cur)).unwrap_or(&40);
            let v = cycle(&DIMS, near, d);
            set(app, "panel.dim_pct", (v != crate::config::PanelCfg::default().dim_pct).then_some(json!(v)));
        }
        Row::Focus(i @ 2..=5) => {
            let v = !focus_bool(&app.core.config.focus, i);
            set(app, FOCUS_KEYS[i], (v != focus_bool(&Default::default(), i)).then_some(json!(v)));
        }
        Row::Focus(6) => {
            let cur = app.core.config.focus.fade_ms;
            let near = *FOCUS_FADES.iter().min_by_key(|x| x.abs_diff(cur)).unwrap_or(&150);
            let v = cycle(&FOCUS_FADES, near, d);
            set(app, "focus.fade_ms", (v != crate::config::FocusCfg::default().fade_ms).then_some(json!(v)));
        }
        Row::Fx(i) => {
            let cur = fx_val(&app.core.config.look, i);
            let near = *FX_CHOICES[i].iter().min_by_key(|x| x.abs_diff(cur)).unwrap_or(&0);
            let v = cycle(FX_CHOICES[i], near, d);
            set(app, &format!("look.{}", FX_KEYS[i]), (v != fx_val(&Default::default(), i)).then(|| fx_json(i, v)));
        }
        Row::Focus(i) => {
            let list: &[u8] = if i == 0 { &FOCUS_GRAY } else { &FOCUS_DARK };
            let cur = focus_pct(&app.core.config.focus, i);
            let near = *list.iter().min_by_key(|x| x.abs_diff(cur)).unwrap_or(&0);
            let v = cycle(list, near, d);
            let key = if i == 0 { "focus.gray" } else { "focus.dark" };
            set(app, key, (v != focus_pct(&Default::default(), i)).then_some(json!(v)));
        }
    }
}

/// Switches Claude Code's status line through the journaled action (undo works).
fn claude_limits(app: &mut App, on: bool) {
    let c = luneo_proto::Call { name: "agents.claude_limits".into(), params: json!({ "on": on }) };
    match crate::actions::run(app, c, false, false, true) {
        Ok(r) => note(app, &r.effect, false),
        Err(e) => note(app, &e.message, true),
    }
}

fn reset(app: &mut App, r: Row) {
    if !changed(app, r) {
        note(app, "already luneo's default", false);
        return;
    }
    let key = match r {
        Row::Grant(_) => return revoke(app, r),
        Row::LidDocked => "lid_docked",
        Row::ZoomStep => "zoom_step",
        Row::AgentImg(i) => {
            set(app, &format!("agents.{}", IMAGE_KEYS[i]), None);
            note(app, "back to luneo's default", false);
            return;
        }
        Row::Agent(i) => {
            set(app, &format!("agents.{}", AGENT_KEYS[i]), None);
            note(app, "back to luneo's default", false);
            return;
        }
        Row::Game(i) => {
            set(app, &format!("games.{}", GAME_KEYS[i]), None);
            note(app, "back to luneo's default", false);
            return;
        }
        Row::Power(i) => {
            set(app, if i == 0 { "power.profile_ac" } else { "power.profile_battery" }, None);
            note(app, "back to luneo's default", false);
            return;
        }
        Row::PanelShared => {
            set(app, "panel.shared", None);
            note(app, "back to luneo's default", false);
            return;
        }
        Row::PanelPreviews => {
            set(app, "panel.window_previews", None);
            note(app, "back to luneo's default", false);
            return;
        }
        Row::PanelViz => {
            set(app, "panel.visualizer", None);
            note(app, "back to luneo's default", false);
            return;
        }
        Row::Notif(i) => {
            set(app, ["notify.click", "notify.right_click", "notify.keep_expired"][i], None);
            note(app, "back to luneo's default", false);
            return;
        }
        Row::Crash => {
            set(app, "crash.toasts", None);
            note(app, "back to luneo's default", false);
            return;
        }
        Row::Automount => {
            set(app, "drives.automount", None);
            note(app, "back to luneo's default", false);
            return;
        }
        Row::AppScopes => {
            set(app, "desktop.app_scopes", None);
            note(app, "back to luneo's default", false);
            return;
        }
        Row::Frame => {
            set(app, "desktop.frame", None);
            note(app, "back to luneo's default", false);
            return;
        }
        Row::Header => {
            set(app, "desktop.window_header", None);
            note(app, "back to luneo's default", false);
            return;
        }
        Row::ClaudeLimits => {
            claude_limits(app, false);
            return;
        }
        Row::Corner(i) => {
            set(app, &format!("corners.{}", CORNER_KEYS[i]), None);
            note(app, "back to luneo's default", false);
            return;
        }
        Row::Dim => {
            set(app, "panel.dim_pct", None);
            note(app, "back to luneo's default", false);
            return;
        }
        Row::Fx(i) => {
            set(app, &format!("look.{}", FX_KEYS[i]), None);
            note(app, "back to luneo's default", false);
            return;
        }
        Row::Focus(i) => {
            set(app, FOCUS_KEYS[i.min(6)], None);
            note(app, "back to luneo's default", false);
            return;
        }
        Row::Fade => {
            set(app, "theme.overrides.motion_ms", None);
            note(app, "back to the theme's fade", false);
            return;
        }
        Row::CornerDelay | Row::CornerFull => {
            set(app, if r == Row::CornerDelay { "corners.delay_ms" } else { "corners.fullscreen" }, None);
            note(app, "back to luneo's default", false);
            return;
        }
    };
    set(app, &format!("desktop.{key}"), None);
    note(app, "back to luneo's default", false);
}

// ---------------------------------------------------------------------------------------------
// Input

pub fn key(app: &mut App, k: &KeyIn) -> bool {
    let list = rows(app);
    let n = list.len();
    let sel = app.ui.setup.desktop.sel.min(n.saturating_sub(1));
    let Some(&r) = list.get(sel) else { return false };
    let p = &mut app.ui.setup.desktop;
    match k.sym {
        Keysym::Down => p.sel = (sel + 1).min(n - 1),
        Keysym::Up => p.sel = sel.saturating_sub(1),
        Keysym::Right | Keysym::space | Keysym::Return | Keysym::KP_Enter => change(app, r, 1),
        Keysym::Delete if matches!(r, Row::Grant(_)) => revoke(app, r),
        Keysym::Delete => reset(app, r),
        _ => return false,
    }
    true
}

/// ← on the page: a step back on choosers; false (to the navigation) on toggles.
pub fn left(app: &mut App) -> bool {
    let list = rows(app);
    let Some(&r) = list.get(app.ui.setup.desktop.sel) else { return false };
    match r {
        Row::Agent(_) | Row::Crash | Row::PanelShared | Row::PanelPreviews | Row::PanelViz | Row::Notif(2) | Row::Automount | Row::AppScopes | Row::Header | Row::Frame | Row::ClaudeLimits | Row::CornerFull | Row::Focus(2..=5) | Row::Grant(_) => false,
        _ => {
            change(app, r, -1);
            true
        }
    }
}

/// Forgets a remembered agent grant (connections that have it keep it until they end).
fn revoke(app: &mut App, r: Row) {
    let Row::Grant(i) = r else { return };
    let Some(e) = app.cap.agent.remembered.forget(i) else { return };
    let n = rows(app).len();
    let p = &mut app.ui.setup.desktop;
    p.sel = p.sel.min(n.saturating_sub(1));
    note(app, &format!("{} in {}: asks again next time", e.name, crate::ai::remember::short_dir(&e.cwd)), false);
}

pub fn click(app: &mut App, hit: &Hit) {
    if let Hit::SetupRow(r) = *hit {
        let again = app.ui.setup.desktop.sel == r;
        app.ui.setup.desktop.sel = r;
        if again && let Some(&row) = rows(app).get(r) {
            change(app, row, 1);
        }
    }
}

pub fn scroll(app: &mut App, delta: i64) {
    let n = rows(app).len();
    let p = &mut app.ui.setup.desktop;
    p.sel = (p.sel as i64 + delta).clamp(0, n.saturating_sub(1) as i64) as usize;
}

pub fn hint(app: &App) -> &'static str {
    match rows(app).get(app.ui.setup.desktop.sel) {
        Some(Row::Agent(_) | Row::Crash | Row::PanelShared | Row::PanelPreviews | Row::PanelViz | Row::Notif(2) | Row::Automount | Row::AppScopes | Row::Header | Row::Frame | Row::ClaudeLimits | Row::CornerFull | Row::Focus(2..=5)) => "space on/off · del default · tab sections",
        Some(Row::Grant(_)) => "del revokes · tab sections · esc back",
        _ => "←→ change · del default · tab sections · esc back",
    }
}

pub fn state(app: &App) -> Json {
    let p = &app.ui.setup.desktop;
    json!({ "selected": rows(app).get(p.sel).map(|r| format!("{r:?}")) })
}

/// `which`: "" the first row, "-end" the last (page scrolled down), "-effects" the Effects rows.
pub fn snapshot_state(app: &mut App, which: &str) {
    let list = rows(app);
    app.ui.setup.desktop.sel = match which {
        "-end" | "-effects" => list.len() - 1,
        "-power" | "-agents" => 1,
        _ => 0,
    };
}

// ---------------------------------------------------------------------------------------------
// Paint

fn toggle(c: &mut Canvas, t: &Theme, x: f32, cy: f32, on: bool) {
    let (tw, th) = (34.0, 16.0);
    c.border(x, cy - th / 2.0, tw, th, t.radius.min(8.0), 1.0, if on { t.accent } else { t.line_strong });
    let kx = if on { x + tw - 13.0 } else { x + 3.0 };
    c.rrect(kx, cy - 5.0, 10.0, 10.0, t.radius.min(5.0), if on { t.accent } else { t.muted });
}

#[allow(clippy::too_many_arguments)]
pub fn paint(c: &mut Canvas, t: &Theme, app: &App, lx: f32, y: f32, lw: f32, h: f32, hits: &mut Hits) {
    let p = &app.ui.setup.desktop;
    let list = rows(app);
    let sel = p.sel.min(list.len().saturating_sub(1));
    let c_ = cfg(app);
    let lf = ui(t, t.fs_label, false);
    let sf = ui(t, t.fs_small, false);
    let bf = ui(t, t.fs_body, false);
    let vx = lx + 36.0 + 300.0;
    let row_h = ROW_H + 24.0;
    let head_of = |r: &Row| match r {
        Row::LidDocked => Some("Lid"),
        Row::ZoomStep => Some("Zoom · Super+Ctrl and the keys right of 0"),
        Row::Corner(0) => Some("Hot corners · push the pointer into a screen corner"),
        Row::PanelShared => Some("Panel"),
        Row::Notif(0) => Some("Notifications in the panel"),
        Row::Focus(0) => Some("Windows · drawn by luneo-wm"),
        Row::Fade => Some("luneo's surfaces · panel, toasts, OSD"),
        Row::Agent(0) => Some("Agents · Claude Code sessions (panel, right column)"),
        Row::Power(0) => Some("Power profile · set when the power source changes"),
        Row::Game(0) => Some("Games · Super keys, monitor, fullscreen and tearing per game: Window rules"),
        Row::Crash => Some("Crashes"),
        Row::Automount => Some("Drives"),
        Row::AppScopes => Some("Apps"),
        Row::Frame => Some("Windows"),
        Row::Grant(0) => Some("Remembered access · agents that don't ask again"),
        _ => None,
    };
    // Scroll so the selected row is in view.
    let bottom = y + h - DETAIL_H;
    let mut sel_end = y + 6.0;
    for r in list.iter().take(sel + 1) {
        sel_end += if head_of(r).is_some() { SUB_H } else { 0.0 } + row_h;
    }
    let mut ry = y + 6.0 - (sel_end - bottom).max(0.0);
    for (i, r) in list.iter().enumerate() {
        if let Some(head) = head_of(r) {
            // A heading without room for its first row below stays out of the help strip.
            if ry + SUB_H + row_h > bottom {
                break;
            }
            if ry >= y {
                c.text(lx + 20.0, ry + SUB_H - 9.0, &upper(t, head), lf, t.faint);
            }
            ry += SUB_H;
        }
        if ry + row_h > bottom {
            break;
        }
        if ry < y {
            ry += row_h;
            continue;
        }
        let is_sel = i == sel;
        let cy = ry + row_h / 2.0;
        let (ly, dy) = (cy - 10.0, cy + 12.0);
        if is_sel {
            selection(c, t, lx, ry, lw, row_h);
        }
        hits.push(lx, ry, lw, row_h, Hit::SetupRow(i));
        if changed(app, *r) {
            c.rrect(lx + 20.0, ly - 3.0, 6.0, 6.0, 3.0, t.accent);
        }
        let label_f = ui(t, t.fs_body, is_sel);
        let chooser = |c: &mut Canvas, s: &str| {
            c.text(vx, ly, &format!("‹  {s}  ›"), ui(t, t.fs_body, is_sel), if is_sel { t.text } else { t.muted });
        };
        let what = |c: &mut Canvas, s: &str| {
            let s = fit(c, s, sf, vx - lx - 50.0);
            c.text(lx + 36.0, dy, &s, sf, t.faint);
        };
        let meaning = |c: &mut Canvas, s: &str| {
            c.text(vx, dy, s, sf, t.faint);
        };
        match *r {
            Row::LidDocked => {
                c.text(lx + 36.0, ly, "Closed, with an external monitor", label_f, t.text);
                what(c, "e.g. at the desk");
                chooser(c, match c_.lid_docked.as_str() {
                    "lock" => "Lock",
                    "nothing" => "Nothing",
                    _ => "Laptop display off",
                });
                meaning(c, match c_.lid_docked.as_str() {
                    "lock" => "the screen locks, the laptop display stays on",
                    "nothing" => "nothing happens",
                    _ => "its workspaces move to the external monitor; opening turns it on again",
                });
            }
            Row::ZoomStep => {
                c.text(lx + 36.0, ly, "Step", label_f, t.text);
                what(c, "how much one press zooms in or out");
                chooser(c, &format!("×{}", c_.zoom_step).replace('.', ","));
                meaning(c, "Super+Ctrl+´ zooms in, Super+Ctrl+ß out, Super+Ctrl+0 back to normal");
            }
            Row::AgentImg(i) => {
                let label = if i == 0 { "Screenshot size" } else { "After a click or key" };
                c.text(lx + 36.0, ly, label, label_f, t.text);
                what(c, if i == 0 { "the pictures agents look at" } else { "the check picture of input calls" });
                let px = image_val(&app.core.config.agents, i);
                chooser(c, &format!("{px} px"));
                meaning(c, &format!("about {} tokens per picture; screen:zoom still shows details", image_tokens(px)));
            }
            Row::Agent(i) => {
                let (l, w) = AGENT_TEXTS[i];
                c.text(lx + 36.0, ly, l, label_f, t.text);
                what(c, w);
                toggle(c, t, vx, ly, agent_val(&app.core.config.agents, i));
            }
            Row::Grant(i) => {
                let Some(e) = app.cap.agent.remembered.entries().get(i) else { continue };
                let dir = crate::ai::remember::short_dir(&e.cwd);
                c.text(lx + 36.0, ly, &format!("{} · {dir}", e.name), label_f, t.text);
                let ago = |t: u64| match crate::items::age(t).as_str() {
                    "now" => "just now".to_string(),
                    a => format!("{a} ago"),
                };
                what(c, &format!("remembered {} · last used {}", ago(e.since), ago(e.last)));
                let scope = crate::ai::scope::Scope::parse(&e.scope).map_or(e.scope.clone(), |s| s.label(app));
                let vf = ui(t, t.fs_body, is_sel);
                let scope = fit(c, &scope, vf, lx + lw - vx - 20.0);
                c.text(vx, ly, &scope, vf, t.muted);
            }
            Row::ClaudeLimits => {
                c.text(lx + 36.0, ly, "Show my Claude subscription limits", label_f, t.text);
                what(c, "5-hour and weekly gauges in the panel's status line, from Claude Code's status line");
                toggle(c, t, vx, ly, crate::agents::statusline_on());
            }
            Row::Corner(i) => {
                let v = app.core.config.corners.get(i);
                c.text(lx + 36.0, ly, ["Top left", "Top right", "Bottom left", "Bottom right"][i], label_f, t.text);
                what(c, "what this corner opens");
                chooser(c, corner_label(v));
                meaning(c, match v {
                    "panel" => "search, overview, agents and notifications",
                    "off" | "" => "the corner stays quiet",
                    _ => "the panel in this mode",
                });
            }
            Row::CornerDelay => {
                let v = app.core.config.corners.delay_ms;
                c.text(lx + 36.0, ly, "Wait before opening", label_f, t.text);
                what(c, "how long the pointer rests in the corner");
                chooser(c, &if v == 0 { "at once".to_string() } else { format!("{v} ms") });
                meaning(c, if v == 0 { "fastest; a quick swipe past the corner opens it too" } else { "a swipe past the corner doesn't count" });
            }
            Row::CornerFull => {
                c.text(lx + 36.0, ly, "Also over fullscreen windows", label_f, t.text);
                what(c, "games and videos in fullscreen: off keeps the corners quiet there");
                toggle(c, t, vx, ly, app.core.config.corners.fullscreen);
            }
            Row::Fade => {
                let v = fade_val(app);
                c.text(lx + 36.0, ly, "Fade in and out", label_f, t.text);
                what(c, "toasts and the OSD");
                chooser(c, &match v {
                    None => "theme".to_string(),
                    Some(1) => "off".to_string(),
                    Some(n) => format!("{n} ms"),
                });
                meaning(c, &match v {
                    None => format!("as the theme has it ({} ms)", app.theme.motion.ms),
                    Some(1) => "appears and vanishes at once".to_string(),
                    Some(_) => "the same for every theme".to_string(),
                });
            }
            Row::Focus(i @ 2..=5) => {
                let (l, w) = focus_bool_texts(i);
                c.text(lx + 36.0, ly, l, label_f, t.text);
                what(c, w);
                toggle(c, t, vx, ly, focus_bool(&app.core.config.focus, i));
            }
            Row::Focus(6) => {
                let v = app.core.config.focus.fade_ms;
                let (l, w) = texts(Row::Focus(6));
                c.text(lx + 36.0, ly, &l, label_f, t.text);
                what(c, w);
                chooser(c, &if v == 0 { "at once".to_string() } else { format!("{v} ms") });
                meaning(c, if v == 0 { "no transition" } else if v <= 150 { "quick and soft" } else { "slow" });
            }
            Row::Focus(i) => {
                let v = focus_pct(&app.core.config.focus, i);
                let (l, w) = texts(Row::Focus(i));
                c.text(lx + 36.0, ly, &l, label_f, t.text);
                what(c, w);
                chooser(c, &if v == 0 { "off".to_string() } else { format!("{v} %") });
                meaning(c, match (i, v) {
                    (_, 0) => "all windows keep their colours",
                    (0, 100) => "black and white",
                    (0, _) => "paler colours",
                    _ => "dimmer",
                });
            }
            Row::Fx(i) => {
                let v = fx_val(&app.core.config.look, i);
                let (l, w) = texts(Row::Fx(i));
                c.text(lx + 36.0, ly, &l, label_f, t.text);
                what(c, w);
                let look = &app.core.config.look;
                chooser(c, &match (i, v) {
                    (0, 0) | (3, 0) | (2, 100) | (4, 0) => "off".to_string(),
                    (4, _) => format!("{v} of 6"),
                    (0, _) => format!("{v} px"),
                    (3, _) => format!("{v} ms"),
                    (2, _) => format!("from {v} %"),
                    _ => format!("{v} %"),
                });
                meaning(c, match (i, v) {
                    (0, 0) => "windows sit flat on the desktop",
                    (0, n) if n <= 12 => "tight, close to the window",
                    (0, n) if n <= 20 => "soft, the windows lift off the desktop",
                    (0, _) => "wide and diffuse",
                    (1, _) if look.shadow == 0 => "shadows are off",
                    (1, n) if n <= 35 => "subtle",
                    (1, _) => "pronounced",
                    (2, _) if !look.fade => "fading is off (Look)",
                    (2, 100) => "they only fade",
                    (2, n) if n >= 94 => "a hint of depth",
                    (2, _) => "a clear zoom",
                    (4, 0) => "see-through surfaces show the desktop sharp",
                    (4, n) if n <= 2 => "light, shapes stay recognisable",
                    (4, n) if n <= 4 => "frosted",
                    (4, _) => "only colours remain",
                    (_, 0) => "windows jump to their new place",
                    (_, n) if n <= 180 => "quick",
                    _ => "slow, easy to follow",
                });
            }
            Row::Dim => {
                let v = app.core.config.panel.dim_pct;
                c.text(lx + 36.0, ly, "Darken behind the panel", label_f, t.text);
                what(c, "the desktop around the open panel");
                chooser(c, &if v == 0 { "off".to_string() } else { format!("{v} %") });
                meaning(
                    c,
                    if app.core.config.panel.shared {
                        "not while other windows stay usable (Panel above)"
                    } else if v == 0 {
                        "the desktop stays as it is"
                    } else {
                        "it fades in and out"
                    },
                );
            }
            Row::Automount => {
                c.text(lx + 36.0, ly, "Mount USB sticks and SD cards", label_f, t.text);
                what(c, "when one is plugged in; a toast opens it, \"Eject …\" in the search removes it");
                toggle(c, t, vx, ly, app.core.config.drives.automount);
            }
            Row::Frame => {
                c.text(lx + 36.0, ly, "luneo frame", label_f, t.text);
                what(c, "status line on top and the app list on the left of every monitor");
                toggle(c, t, vx, ly, app.core.config.desktop.frame);
            }
            Row::Header => {
                c.text(lx + 36.0, ly, "Bar above each window", label_f, t.text);
                what(c, "folder, git, notes and agent; the pointer on it opens notes, folder and move");
                toggle(c, t, vx, ly, app.core.config.desktop.window_header);
            }
            Row::AppScopes => {
                c.text(lx + 36.0, ly, "Each app in its own scope", label_f, t.text);
                what(c, "memory per app is visible; when memory runs out, only that app is stopped");
                toggle(c, t, vx, ly, app.core.config.desktop.app_scopes);
            }
            Row::PanelShared => {
                c.text(lx + 36.0, ly, "Keep other windows usable", label_f, t.text);
                what(c, "a click beside the open panel focuses that window, the panel stays; its hotkey brings it back");
                toggle(c, t, vx, ly, app.core.config.panel.shared);
            }
            Row::PanelPreviews => {
                c.text(lx + 36.0, ly, "Window pictures in the workspaces", label_f, t.text);
                what(c, "off: one line per workspace with each window's icon and title (fits more, no screen grabs)");
                toggle(c, t, vx, ly, app.core.config.panel.window_previews);
            }
            Row::Notif(2) => {
                let (l, w) = texts(*r);
                c.text(lx + 36.0, ly, &l, label_f, t.text);
                what(c, w);
                toggle(c, t, vx, ly, app.core.config.notify.keep_expired);
            }
            Row::Notif(i) => {
                let v = notif_choice(&app.core.config.notify, i);
                let (l, w) = texts(*r);
                c.text(lx + 36.0, ly, &l, label_f, t.text);
                what(c, w);
                chooser(c, notif_label(v));
                meaning(c, match v {
                    "open_remove" => "it leaves the panel once opened",
                    "dismiss" => "like ×",
                    "menu" => "Open, its actions, Reply, Mute, Dismiss",
                    "nothing" => "right clicks do nothing there",
                    _ => "it stays, dimmed; × or Clear all remove it",
                });
            }
            Row::PanelViz => {
                c.text(lx + 36.0, ly, "Music visualizer in the player", label_f, t.text);
                what(c, "a synthwave horizon that moves with the music; only while the panel is open");
                toggle(c, t, vx, ly, app.core.config.panel.visualizer);
            }
            Row::Crash => {
                c.text(lx + 36.0, ly, "Tell me when a program crashes", label_f, t.text);
                what(c, "a toast with the program's name; test binaries and build artefacts stay quiet");
                toggle(c, t, vx, ly, app.core.config.crash.toasts);
            }
            Row::Game(2) => {
                let v = app.core.config.games.power_profile.as_str();
                c.text(lx + 36.0, ly, GAME_TEXTS[2].0, label_f, t.text);
                what(c, GAME_TEXTS[2].1);
                chooser(c, profile_label(v));
                meaning(c, match v {
                    "power-saver" => "quieter and cooler",
                    "balanced" => "the usual middle",
                    "performance" => "fastest, louder and warmer",
                    _ => "luneo doesn't touch the profile",
                });
            }
            Row::Game(i) => {
                let (l, w) = GAME_TEXTS[i];
                c.text(lx + 36.0, ly, l, label_f, t.text);
                what(c, w);
                toggle(c, t, vx, ly, game_on(&app.core.config.games, i));
            }
            Row::Power(i) => {
                let v = power_val(&app.core.config.power, i);
                c.text(lx + 36.0, ly, if i == 0 { "On AC" } else { "On battery" }, label_f, t.text);
                what(c, if i == 0 { "charger plugged in, and at start" } else { "charger unplugged, and at start" });
                chooser(c, profile_label(v));
                meaning(c, match v {
                    "power-saver" => "quieter and cooler, the battery lasts longer",
                    "balanced" => "the usual middle",
                    "performance" => "fastest, louder and warmer",
                    _ => "luneo doesn't touch the profile",
                });
            }
        }
        ry += row_h;
    }
    // Detail strip.
    let dy = y + h - DETAIL_H;
    c.rect(lx, dy, lw, t.border.max(1.0), t.line);
    let (l1, l2) = match list.get(sel) {
        Some(Row::LidDocked) => ("What closing the laptop lid does.", "←→ choose · del: luneo's default"),
        Some(Row::ZoomStep) => ("Magnifies the screen around the pointer.", "←→ choose · del: luneo's default"),
        Some(Row::Automount) => (
            "Only removable drives and disk images you set up; internal disks are never touched.",
            "space on/off · del: luneo's default",
        ),
        Some(Row::Frame) => (
            "Clock, agents, music and status on top; every open app on the left, a click brings it up. Windows keep out of both.",
            "space on/off · del: luneo's default (on)",
        ),
        Some(Row::Header) => (
            "The folder comes from the window's agent, terminal, title or open files; Folder › picks it by hand. Hold Super for the buttons.",
            "space on/off · del: luneo's default (on)",
        ),
        Some(Row::AppScopes) => (
            if crate::spawn::uwsm() { "uwsm is installed: it starts each app in a scope itself, this switch has no effect." } else { "systemd-run --user --scope app-luneo-<app>-….scope; see them with systemctl --user status." },
            "space on/off · del: luneo's default (on)",
        ),
        Some(Row::Crash) => (
            "systemd-coredump saved a core: Details opens coredumpctl info in a terminal.",
            "space on/off · del: luneo's default",
        ),
        Some(Row::Power(_)) => (
            "A profile you pick yourself stays until the power source changes again.",
            "←→ choose · del: luneo's default",
        ),
        Some(Row::Corner(_) | Row::CornerDelay | Row::CornerFull) => (
            "Only real screen corners count: corners on an edge shared with another monitor stay off.",
            "←→ choose · del: luneo's default",
        ),

        Some(Row::PanelPreviews) => (
            "On: the dashboard shows each window as a small picture (taken when the panel opens). Off: icon and title per window, all workspaces in a few lines.",
            "space on/off · del: luneo's default (off)",
        ),
        Some(Row::PanelViz) => (
            "On: while music plays and the panel is open, the player line becomes a synthwave horizon that listens to the player: the sun's stripes breathe with the bass, mountains follow the spectrum, the neon floor runs toward you with a push on every kick, the cover flickers like a worn tape. Nothing runs while the panel is closed; paused, the scene comes to rest and stops.",
            "space on/off · del: luneo's default (on)",
        ),
        Some(Row::Notif(_)) => (
            "Notifications leave the panel only by ×, a right click (if set), Clear all, or when their app takes them back.",
            "←→ choose · space on/off · del: luneo's default",
        ),
        Some(Row::PanelShared) => (
            "On: no darkening, the panel lets go of the keyboard when you click a window. Off: the panel holds the keyboard and a click beside it closes it.",
            "space on/off · del: luneo's default (on)",
        ),
        Some(Row::Focus(2)) => (
            "Lights the window up for a moment when the keyboard goes to it (`[focus] flash_pct`, `flash_ms` in luneo.toml).",
            "space on/off · del: luneo's default (off)",
        ),
        Some(Row::Focus(3..=5)) => (
            "Drawn by luneo-wm in the theme's accent; they fade in and out with the focus change (GPU only).",
            "space on/off · del: luneo's default (on)",
        ),
        Some(Row::Focus(6)) => (
            "How long the grey, the frame, the line and the shadow take when the focus moves (`[focus] fade_ms`).",
            "←→ choose · del: luneo's default (at once)",
        ),
        Some(Row::Focus(_)) => (
            "The window with the keyboard keeps its colours, so does any fullscreen window; the change takes as long as Focus change takes.",
            "←→ choose · del: luneo's default",
        ),
        Some(Row::Fx(_)) => (
            "GPU only (`luneo doctor`). luneo.toml `[look]`: shadow, shadow_strength, fade_zoom, slide_ms, blur; window rule `blur = true`.",
            "←→ choose · del: luneo's default",
        ),
        Some(Row::Fade | Row::Dim) => (
            "The panel itself appears at once; only the darkening behind it fades.",
            "←→ choose · del: luneo's default",
        ),

        Some(Row::ClaudeLimits) => (
            "Puts luneo's command into Claude Code's settings (statusLine); your own status line keeps showing.",
            "space on/off · del: off (Claude Code's settings as before)",
        ),
        Some(Row::AgentImg(_)) => (
            "Long edge of the screenshots agents get over MCP; fewer pixels, fewer tokens per picture.",
            "←→ choose · del: luneo's default",
        ),
        Some(Row::Grant(_)) => (
            "A new connection of this program in this folder gets this access without asking; forgotten after 30 days unused.",
            "del revokes (connections that have it keep it until they end; the kill switch ends them)",
        ),
        Some(Row::Agent(_)) => (
            "Claude Code sessions show in the panel; toasts only when their terminal isn't focused.",
            "space on/off · del: luneo's default",
        ),
        _ => ("", "del: luneo's default"),
    };
    let l1 = fit(c, l1, bf, lw - 40.0);
    c.text(lx + 20.0, dy + 24.0, &l1, bf, t.text);
    let l2 = fit(c, l2, sf, lw - 40.0);
    c.text(lx + 20.0, dy + 50.0, &l2, sf, t.faint);
}
