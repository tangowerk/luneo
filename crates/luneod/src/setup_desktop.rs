//! luneo's own behaviour settings (M12f, SPEC 2026-12-05), split by topic since 2026-12-11 into
//! the pages in [`PAGES`]: Desktop (which monitor shows which workspace, hot corners, panel,
//! zoom), Effects, Power & lid, Agents, Programs & drives. Written through `config.set` /
//! `config.unset` (journalled).

use serde_json::{Value as Json, json};
use smithay_client_toolkit::seat::keyboard::Keysym;

use crate::app::{App, KeyIn};
use crate::config::DesktopCfg;
use crate::panel::{Hit, Hits};
use crate::setup::{DETAIL_H, ROW_H, SUB_H, fit, note, num_font, selection, ui, upper};
use crate::theme::Theme;
use crate::wsmap::COUNT;
use luneo_render::Canvas;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Row {
    /// `[desktop] workspace_mode`: per monitor or shared.
    WsMode,
    /// `[desktop] monitor_workspaces`: own workspaces per monitor (per-monitor mode).
    WsSlots,
    /// Shared mode: monitor index in `wsmap::monitors`.
    Grid(usize),
    LidDocked,
    LidAlone,
    ZoomStep,
    /// `[agents]` toggle: 0 toast_waiting, 1 toast_done, 2 sound, 3 show_pointer.
    Agent(usize),
    /// `[power]` profile: 0 on AC, 1 on battery.
    Power(usize),
    /// `[crash] toasts`.
    Crash,
    /// `[drives] automount`.
    Automount,
    /// `[desktop] app_scopes`: each app in its own systemd scope.
    AppScopes,
    /// Claude Code's status line feeds the subscription gauges (agents.claude_limits).
    ClaudeLimits,
    /// `[corners]` action of a corner: 0 top-left, 1 top-right, 2 bottom-left, 3 bottom-right.
    Corner(usize),
    /// `[corners] delay_ms`.
    CornerDelay,
    /// `[corners] fullscreen`.
    CornerFull,
    /// Hyprland's layer animation on luneo's surfaces (the default layer rule "luneo" off = on).
    HyprAnim,
    /// `theme.overrides.motion_ms`: luneo's own fade (None = the theme's).
    Fade,
    /// `[panel] dim_pct`: darkening behind the open panel.
    Dim,
    /// `[theme] blur`: Hyprland blurs what lies behind luneo's surfaces (auto: Glass only).
    Blur,
    /// `[panel] shared`: other windows stay usable while the panel is open.
    PanelShared,
    PanelPreviews,
    /// `[panel] visualizer`: spectrum in the player line.
    PanelViz,
    Islands,
    IslandSky,
    /// `[focus]`: 0 gray, 1 dark, 2 flash, 3 flash_pct, 4 flash_ms (B-099).
    Focus(usize),
}

const FOCUS_KEYS: [&str; 5] = ["gray", "dark", "flash", "flash_pct", "flash_ms"];
const FOCUS_STEPS: [&[u32]; 5] = [&[0, 25, 50, 75, 100], &[0, 10, 20, 30, 50], &[], &[10, 20, 30, 50], &[60, 100, 150, 250]];

fn focus_val(c: &crate::config::FocusCfg, i: usize) -> u32 {
    match i {
        0 => c.gray as u32,
        1 => c.dark as u32,
        2 => c.flash as u32,
        3 => c.flash_pct as u32,
        _ => c.flash_ms,
    }
}

const DIMS: [u8; 6] = [0, 20, 30, 40, 50, 60];

/// Fade choices: the theme's own, off (1 ms), then fixed durations.
const FADES: [Option<u32>; 6] = [None, Some(1), Some(60), Some(120), Some(200), Some(300)];

fn fade_val(app: &App) -> Option<u32> {
    app.core.config.theme.overrides.get("motion_ms").and_then(|v| v.as_integer().or_else(|| v.as_float().map(|f| f as i64))).map(|n| n.max(1) as u32)
}

/// Whether Hyprland animates luneo's surfaces: the user switched the "luneo" layer rule off.
fn hypr_anim(app: &App) -> bool {
    app.core.config.hypr.get("layer_rule").and_then(|v| v.as_array()).is_some_and(|a| {
        a.iter().any(|e| e.get("name").and_then(|n| n.as_str()) == Some("luneo") && e.get("enabled").and_then(|b| b.as_bool()) == Some(false))
    })
}

fn set_hypr_anim(app: &mut App, on: bool) {
    let entry = if on { json!({ "name": "luneo", "enabled": false }) } else { Json::Null };
    let c = luneo_proto::Call { name: "hypr.entries".into(), params: json!({ "section": "layer_rule", "changes": [{ "key": "luneo", "entry": entry }] }) };
    match crate::actions::run(app, c, false, true, true) {
        Ok(_) => note(app, if on { "Hyprland animates luneo's surfaces again" } else { "only luneo's own fade" }, false),
        Err(e) => note(app, &e.message, true),
    }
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
const LID_ALONE: [&str; 3] = ["lock", "suspend", "nothing"];
const ZOOM_STEPS: [f64; 3] = [0.5, 1.0, 2.0];

#[derive(Default)]
pub struct Page {
    sel: usize,
    /// Grid column (workspace index 0…9).
    col: usize,
}

impl Page {
    pub fn reset_view(&mut self) {
        self.sel = 0;
        self.col = 0;
    }
}

/// The Setup pages this module draws (KC 2026-12-11: the old Desktop page split by topic).
pub const PAGES: [&str; 5] = ["desktop", "effects", "power", "agents", "session"];

/// Rows of the open page.
fn rows(app: &App) -> Vec<Row> {
    rows_of(app, crate::setup::nav_id(app))
}

fn rows_of(app: &App, page: &str) -> Vec<Row> {
    match page {
        "desktop" => {
            let mut r = vec![Row::Islands];
            if app.core.config.desktop.islands {
                r.push(Row::IslandSky);
            }
            // On luneo-wm islands replace workspaces: no workspace rows.
            if !crate::wmc::on(app) {
                r.push(Row::WsMode);
                if crate::wsmap::per_monitor(app) {
                    r.push(Row::WsSlots);
                } else {
                    r.extend((0..crate::wsmap::monitors(app).len()).map(Row::Grid));
                }
            }
            r.extend([Row::Corner(0), Row::Corner(1), Row::Corner(2), Row::Corner(3), Row::CornerDelay, Row::CornerFull, Row::PanelShared, Row::PanelPreviews, Row::PanelViz, Row::ZoomStep]);
            r
        }
        // Layer animation and the focus effects go through Hyprland (layer rules, window shader).
        "effects" if crate::wmc::on(app) => vec![Row::Fade, Row::Dim, Row::Blur],
        "effects" => vec![Row::Fade, Row::Dim, Row::HyprAnim, Row::Blur, Row::Focus(0), Row::Focus(1), Row::Focus(2), Row::Focus(3), Row::Focus(4)],
        "power" => vec![Row::LidDocked, Row::LidAlone, Row::Power(0), Row::Power(1)],
        "agents" => vec![Row::Agent(0), Row::Agent(1), Row::Agent(2), Row::Agent(3), Row::ClaudeLimits],
        "session" => vec![Row::Crash, Row::Automount, Row::AppScopes],
        _ => Vec::new(),
    }
}

fn cfg(app: &App) -> &DesktopCfg {
    &app.core.config.desktop
}

fn changed(app: &App, r: Row) -> bool {
    let (c, d) = (cfg(app), DesktopCfg::default());
    match r {
        Row::WsMode => c.workspace_mode != d.workspace_mode,
        Row::WsSlots => c.monitor_workspaces != d.monitor_workspaces,
        Row::Grid(_) => !c.workspaces.is_empty(),
        Row::LidDocked => c.lid_docked != d.lid_docked,
        Row::LidAlone => c.lid_alone != d.lid_alone,
        Row::ZoomStep => (c.zoom_step - d.zoom_step).abs() > 1e-6,
        Row::Agent(i) => agent_val(&app.core.config.agents, i) != agent_val(&Default::default(), i),
        Row::Power(i) => power_val(&app.core.config.power, i) != power_val(&Default::default(), i),
        Row::Crash => app.core.config.crash.toasts != crate::config::CrashCfg::default().toasts,
        Row::PanelShared => app.core.config.panel.shared != crate::config::PanelCfg::default().shared,
        Row::PanelPreviews => app.core.config.panel.window_previews != crate::config::PanelCfg::default().window_previews,
        Row::PanelViz => app.core.config.panel.visualizer != crate::config::PanelCfg::default().visualizer,
        Row::Islands => app.core.config.desktop.islands != crate::config::DesktopCfg::default().islands,
        Row::IslandSky => app.core.config.desktop.island_sky != crate::config::DesktopCfg::default().island_sky,
        Row::Automount => app.core.config.drives.automount != crate::config::DrivesCfg::default().automount,
        Row::AppScopes => app.core.config.desktop.app_scopes != crate::config::DesktopCfg::default().app_scopes,
        Row::ClaudeLimits => crate::agents::statusline_on(),
        Row::Corner(i) => app.core.config.corners.get(i) != crate::config::CornersCfg::default().get(i),
        Row::CornerDelay => app.core.config.corners.delay_ms != crate::config::CornersCfg::default().delay_ms,
        Row::CornerFull => app.core.config.corners.fullscreen != crate::config::CornersCfg::default().fullscreen,
        Row::HyprAnim => hypr_anim(app),
        Row::Blur => app.core.config.theme.blur != crate::config::ThemeCfg::default().blur,
        Row::Fade => fade_val(app).is_some(),
        Row::Dim => app.core.config.panel.dim_pct != crate::config::PanelCfg::default().dim_pct,
        Row::Focus(i) => focus_val(&app.core.config.focus, i) != focus_val(&Default::default(), i),
    }
}

/// Navigation counts: (settings changed, settings).
/// Label and short description of a row, as painted (search over all settings).
fn texts(app: &App, r: Row) -> (String, &'static str) {
    let s = |l: &str, w: &'static str| (l.to_string(), w);
    match r {
        Row::WsMode => s("Workspaces", "with more than one monitor"),
        Row::WsSlots => s("Own workspaces per monitor", "the keys after them: an unplugged monitor's"),
        Row::Grid(mi) => (crate::wsmap::monitors(app).get(mi).map(|m| m.name.clone()).unwrap_or_default(), "which workspaces it shows"),
        Row::LidDocked => s("Lid closed, with an external monitor", "e.g. at the desk"),
        Row::LidAlone => s("Lid closed, laptop alone", "e.g. on the go"),
        Row::ZoomStep => s("Zoom step", "how much one press zooms in or out"),
        Row::Agent(i) => s(AGENT_TEXTS[i].0, AGENT_TEXTS[i].1),
        Row::ClaudeLimits => s("Show my Claude subscription limits", "5-hour and weekly gauges in the panel's status line"),
        Row::Corner(i) => (format!("Hot corner {}", ["top left", "top right", "bottom left", "bottom right"][i]), "what this corner opens"),
        Row::CornerDelay => s("Hot corners: wait before opening", "how long the pointer rests in the corner"),
        Row::CornerFull => s("Hot corners also over fullscreen windows", "games and videos in fullscreen"),
        Row::Fade => s("Fade in and out", "toasts and the OSD"),
        Row::Focus(i) => s(FOCUS_TEXTS[i].0, FOCUS_TEXTS[i].1),
        Row::Dim => s("Darken behind the panel", "the desktop around the open panel"),
        Row::Blur => s("Blur behind panel, toasts, OSD", "what lies behind them, for translucent themes"),
        Row::HyprAnim => s("Hyprland animation on top", "Hyprland's layer animation for luneo's surfaces too"),
        Row::Automount => s("Mount USB sticks and SD cards", "when one is plugged in"),
        Row::AppScopes => s("Each app in its own scope", "memory per app is visible; when memory runs out, only that app is stopped"),
        Row::PanelShared => s("Keep other windows usable", "a click beside the open panel focuses that window"),
        Row::PanelPreviews => s("Window pictures in the workspaces", "the panel shows each window as a small picture instead of icon and title"),
        Row::Islands => s("Islands instead of workspaces", "each workspace an island of its windows, the focused one in the middle; named after its project"),
        Row::IslandSky => s("Space behind the islands", "stars that move with every flight and a nebula in each island's colours, instead of the wallpaper"),
        Row::PanelViz => s("Music visualizer in the player", "a synthwave horizon: the sun breathes with the bass, mountains follow the sound, the floor runs on"),
        Row::Crash => s("Tell me when a program crashes", "a toast with the program's name"),
        Row::Power(i) => s(if i == 0 { "Power profile on AC" } else { "Power profile on battery" }, "set when the power source changes"),
    }
}

const AGENT_TEXTS: [(&str, &str); 4] = [
    ("Tell me when a session needs me", "a toast when Claude Code waits for a permission or an answer"),
    ("Tell me when a session is done", "a toast when Claude Code has finished and waits for the next prompt"),
    ("With sound", "luneo's notification sound with these toasts (never during do not disturb)"),
    ("Show where an agent works", "the pointer glides to its target with the agent's name; typing frames the window"),
];

const FOCUS_TEXTS: [(&str, &str); 5] = [
    ("Inactive windows grey", "windows without the focus lose colour"),
    ("Inactive windows darker", "how much darker they get"),
    ("Flash on focus", "the window that gets the focus lights up briefly"),
    ("Flash brightness", "how bright the flash is"),
    ("Flash length", "how long it stays before it fades"),
];

/// Setup search: the rows of `page`.
pub fn search(app: &App, page: &str) -> Vec<crate::setup::SearchRow> {
    rows_of(app, page)
        .into_iter()
        .enumerate()
        .map(|(row, r)| {
            let (label, what) = texts(app, r);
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
    let r = rows_of(app, page);
    let grid = r.iter().any(|x| matches!(x, Row::Grid(_)));
    let others: Vec<Row> = r.into_iter().filter(|x| !matches!(x, Row::Grid(_))).collect();
    let n = others.iter().filter(|x| changed(app, **x)).count() + usize::from(grid && !cfg(app).workspaces.is_empty());
    (n, others.len() + usize::from(grid))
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

/// The monitor key written to the configuration: `desc:<description>`, else the connector.
fn monitor_key(m: &crate::wintypes::Monitor) -> String {
    if m.description.trim().is_empty() { m.name.clone() } else { format!("desc:{}", m.description.trim()) }
}

/// Gives workspace `ws` (1…10) to monitor `mi`: writes the full split for the connected monitors,
/// keeping entries of monitors that aren't connected (without `ws`).
fn assign(app: &mut App, mi: usize, ws: i64) {
    let (mons, own, explicit) = crate::wsmap::current(app);
    let Some(m) = mons.get(mi) else { return };
    if own[ws as usize - 1] == Some(mi) {
        note(app, &format!("{} already shows workspace {}", m.name, key_of(ws)), false);
        return;
    }
    let mut list: Vec<(String, Vec<i64>)> = Vec::new();
    for (i, mon) in mons.iter().enumerate() {
        let ids = (0..COUNT).filter(|w| own[*w] == Some(i)).map(|w| w as i64 + 1).filter(|w| *w != ws).collect();
        list.push((monitor_key(mon), ids));
    }
    if explicit {
        for a in &cfg(app).workspaces {
            let connected = mons.iter().any(|m| crate::monitors::rule_matches(&a.monitor, &m.name, &m.description));
            if !connected {
                list.push((a.monitor.clone(), a.workspaces.iter().copied().filter(|w| *w != ws).collect()));
            }
        }
    }
    if let Some(e) = list.get_mut(mi) {
        e.1.push(ws);
        e.1.sort_unstable();
    }
    let v: Vec<Json> = list.into_iter().map(|(m, w)| json!({ "monitor": m, "workspaces": w })).collect();
    let name = m.name.clone();
    set(app, "desktop.workspaces", Some(Json::Array(v)));
    note(app, &format!("workspace {} → {name}", key_of(ws)), false);
}

fn key_of(ws: i64) -> String {
    if ws == 10 { "0".into() } else { ws.to_string() }
}

const BLURS: [&str; 3] = ["auto", "on", "off"];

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
        Row::WsMode => {
            let v = if crate::wsmap::per_monitor(app) { "shared" } else { "monitor" };
            set_field(app, "workspace_mode", json!(v), json!(def.workspace_mode));
        }
        Row::WsSlots => {
            // Round like the other choosers (a click or Enter only steps up).
            let v = (c.monitor_workspaces.clamp(1, COUNT as u8) as i64 - 1 + d).rem_euclid(COUNT as i64) + 1;
            set_field(app, "monitor_workspaces", json!(v), json!(def.monitor_workspaces));
        }
        Row::Grid(mi) => assign(app, mi, app.ui.setup.desktop.col as i64 + 1),
        Row::LidDocked => set_field(app, "lid_docked", json!(cycle(&LID_DOCKED, c.lid_docked.as_str(), d)), json!(def.lid_docked)),
        Row::LidAlone => set_field(app, "lid_alone", json!(cycle(&LID_ALONE, c.lid_alone.as_str(), d)), json!(def.lid_alone)),
        Row::ZoomStep => {
            let v = cycle(&ZOOM_STEPS, closest(&ZOOM_STEPS, c.zoom_step), d);
            set_field(app, "zoom_step", json!(v), json!(def.zoom_step));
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
        Row::Islands => {
            let v = !app.core.config.desktop.islands;
            set(app, "desktop.islands", (v != crate::config::DesktopCfg::default().islands).then_some(json!(v)));
        }
        Row::IslandSky => {
            let v = !app.core.config.desktop.island_sky;
            set(app, "desktop.island_sky", (v != crate::config::DesktopCfg::default().island_sky).then_some(json!(v)));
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
        Row::HyprAnim => set_hypr_anim(app, !hypr_anim(app)),
        Row::Blur => {
            let cur = BLURS.iter().copied().find(|b| *b == app.core.config.theme.blur).unwrap_or("auto");
            let v = cycle(&BLURS, cur, d);
            set(app, "theme.blur", (v != crate::config::ThemeCfg::default().blur).then_some(json!(v)));
        }
        Row::Fade => {
            let v = cycle(&FADES, FADES.iter().copied().find(|f| *f == fade_val(app)).unwrap_or(None), d);
            set(app, "theme.overrides.motion_ms", v.map(|n| json!(n)));
        }
        Row::Focus(i) => {
            let cur = focus_val(&app.core.config.focus, i);
            let def = focus_val(&Default::default(), i);
            let v = if i == 2 {
                json!(cur == 0)
            } else {
                let steps = FOCUS_STEPS[i];
                let near = *steps.iter().min_by_key(|x| x.abs_diff(cur)).unwrap_or(&steps[0]);
                json!(cycle(steps, near, d))
            };
            let same = if i == 2 { v == json!(def == 1) } else { v == json!(def) };
            set(app, &format!("focus.{}", FOCUS_KEYS[i]), (!same).then_some(v));
        }
        Row::Dim => {
            let cur = app.core.config.panel.dim_pct;
            let near = *DIMS.iter().min_by_key(|x| x.abs_diff(cur)).unwrap_or(&40);
            let v = cycle(&DIMS, near, d);
            set(app, "panel.dim_pct", (v != crate::config::PanelCfg::default().dim_pct).then_some(json!(v)));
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
        Row::WsMode => "workspace_mode",
        Row::WsSlots => "monitor_workspaces",
        Row::Grid(_) => "workspaces",
        Row::LidDocked => "lid_docked",
        Row::LidAlone => "lid_alone",
        Row::ZoomStep => "zoom_step",
        Row::Agent(i) => {
            set(app, &format!("agents.{}", AGENT_KEYS[i]), None);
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
        Row::Islands => {
            set(app, "desktop.islands", None);
            note(app, "back to luneo's default", false);
            return;
        }
        Row::IslandSky => {
            set(app, "desktop.island_sky", None);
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
        Row::ClaudeLimits => {
            claude_limits(app, false);
            return;
        }
        Row::Corner(i) => {
            set(app, &format!("corners.{}", CORNER_KEYS[i]), None);
            note(app, "back to luneo's default", false);
            return;
        }
        Row::HyprAnim => {
            set_hypr_anim(app, false);
            return;
        }
        Row::Focus(i) => {
            set(app, &format!("focus.{}", FOCUS_KEYS[i]), None);
            note(app, "back to luneo's default", false);
            return;
        }
        Row::Dim => {
            set(app, "panel.dim_pct", None);
            note(app, "back to luneo's default", false);
            return;
        }
        Row::Blur => {
            set(app, "theme.blur", None);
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
    note(app, if key == "workspaces" { "workspaces: split evenly again" } else { "back to luneo's default" }, false);
}

// ---------------------------------------------------------------------------------------------
// Input

pub fn key(app: &mut App, k: &KeyIn) -> bool {
    let list = rows(app);
    let n = list.len();
    let sel = app.ui.setup.desktop.sel.min(n.saturating_sub(1));
    let Some(&r) = list.get(sel) else { return false };
    let grid = matches!(r, Row::Grid(_));
    let p = &mut app.ui.setup.desktop;
    match k.sym {
        Keysym::Down => p.sel = (sel + 1).min(n - 1),
        Keysym::Up => p.sel = sel.saturating_sub(1),
        Keysym::Right if grid => p.col = (p.col + 1).min(COUNT - 1),
        Keysym::Right => change(app, r, 1),
        Keysym::space | Keysym::Return | Keysym::KP_Enter => change(app, r, 1),
        Keysym::Delete => reset(app, r),
        _ => {
            // Digits jump to a workspace column (0 = workspace 10).
            let digit = k.text.as_deref().and_then(|t| t.chars().next()).and_then(|c| c.to_digit(10));
            match digit {
                Some(dg) if grid => p.col = if dg == 0 { COUNT - 1 } else { dg as usize - 1 },
                _ => return false,
            }
        }
    }
    true
}

/// ← on the page: a step back on choosers and in the grid; false (to the navigation) at the
/// grid's first column and on toggles.
pub fn left(app: &mut App) -> bool {
    let list = rows(app);
    let Some(&r) = list.get(app.ui.setup.desktop.sel) else { return false };
    match r {
        Row::Grid(_) if app.ui.setup.desktop.col > 0 => {
            app.ui.setup.desktop.col -= 1;
            true
        }
        Row::Grid(_) | Row::Agent(_) | Row::Crash | Row::PanelShared | Row::PanelPreviews | Row::PanelViz | Row::Islands | Row::IslandSky | Row::Automount | Row::AppScopes | Row::ClaudeLimits | Row::CornerFull | Row::HyprAnim | Row::Focus(2) => false,
        _ => {
            change(app, r, -1);
            true
        }
    }
}

/// Grid cell clicks: Hit::SetupField(row * 16 + column).
const CELL: usize = 16;

pub fn click(app: &mut App, hit: &Hit) {
    match *hit {
        Hit::SetupRow(r) => {
            let again = app.ui.setup.desktop.sel == r;
            app.ui.setup.desktop.sel = r;
            let list = rows(app);
            if again && let Some(&row) = list.get(r) && !matches!(row, Row::Grid(_)) {
                change(app, row, 1);
            }
        }
        Hit::SetupField(i) => {
            let (r, col) = (i / CELL, i % CELL);
            app.ui.setup.desktop.sel = r;
            app.ui.setup.desktop.col = col.min(COUNT - 1);
            if let Some(&Row::Grid(mi)) = rows(app).get(r) {
                assign(app, mi, col as i64 + 1);
            }
        }
        _ => {}
    }
}

pub fn scroll(app: &mut App, delta: i64) {
    let n = rows(app).len();
    let p = &mut app.ui.setup.desktop;
    p.sel = (p.sel as i64 + delta).clamp(0, n.saturating_sub(1) as i64) as usize;
}

pub fn hint(app: &App) -> &'static str {
    match rows(app).get(app.ui.setup.desktop.sel) {
        Some(Row::Grid(_)) => "←→ workspace (or type 1…0) · space give it to this monitor · del split evenly · tab sections",
        Some(Row::Agent(_) | Row::Crash | Row::PanelShared | Row::PanelPreviews | Row::PanelViz | Row::Islands | Row::IslandSky | Row::Automount | Row::AppScopes | Row::ClaudeLimits | Row::CornerFull | Row::HyprAnim | Row::Focus(2)) => "space on/off · del default · tab sections",
        _ => "←→ change · del default · tab sections · esc back",
    }
}

pub fn state(app: &App) -> Json {
    let (mons, own, explicit) = crate::wsmap::current(app);
    let split: Vec<Json> = mons
        .iter()
        .enumerate()
        .map(|(i, m)| {
            let ids: Vec<i64> = (0..COUNT).filter(|w| own[*w] == Some(i)).map(|w| w as i64 + 1).collect();
            json!({ "monitor": m.name, "workspaces": crate::wsmap::label(&ids) })
        })
        .collect();
    let p = &app.ui.setup.desktop;
    let bases: Vec<Json> = crate::wsmap::bases(app).into_iter().map(|(m, b)| json!({ "monitor": m, "ids": format!("{}–{}", b + 1, b + 10) })).collect();
    json!({
        "mode": cfg(app).workspace_mode,
        "monitor_workspaces": cfg(app).monitor_workspaces,
        "blocks": bases,
        "selected": rows(app).get(p.sel).map(|r| format!("{r:?}")),
        "column": p.col + 1,
        "split": split,
        "explicit": explicit,
    })
}

/// `which`: "" the first row, "-end" the last (page scrolled down), "-effects" the Effects rows.
pub fn snapshot_state(app: &mut App, which: &str) {
    let list = rows(app);
    app.ui.setup.desktop.sel = match which {
        "-end" => list.len() - 1,
        "-effects" => list.iter().position(|r| *r == Row::Focus(4)).unwrap_or(0),
        "-power" | "-agents" => 1,
        _ => 0,
    };
    app.ui.setup.desktop.col = 2;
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
    let (mons, own, explicit) = crate::wsmap::current(app);
    let c_ = cfg(app);
    let lf = ui(t, t.fs_label, false);
    let sf = ui(t, t.fs_small, false);
    let bf = ui(t, t.fs_body, false);
    let nf = num_font(t, t.fs_body);
    let vx = lx + 36.0 + 300.0;
    let row_h = ROW_H + 24.0;
    let head_of = |r: &Row| match r {
        Row::WsMode => Some("Workspaces · Super+1…0"),
        Row::Grid(0) => Some(if explicit {
            "Which monitor shows which · your split"
        } else {
            "Which monitor shows which · split evenly left to right (automatic)"
        }),
        Row::LidDocked => Some("Lid"),
        Row::ZoomStep => Some("Zoom · Super+Ctrl and the keys right of 0"),
        Row::Corner(0) => Some("Hot corners · push the pointer into a screen corner"),
        Row::PanelShared => Some("Panel"),
        Row::Fade => Some("luneo's surfaces · panel, toasts, OSD"),
        Row::Focus(0) => Some("Window focus · the active window and the others"),
        Row::Agent(0) => Some("Agents · Claude Code sessions (panel, right column)"),
        Row::Power(0) => Some("Power profile · set when the power source changes"),
        Row::Crash => Some("Crashes"),
        Row::Automount => Some("Drives"),
        Row::AppScopes => Some("Apps"),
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
        if changed(app, *r) && !matches!(r, Row::Grid(_)) {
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
            Row::WsMode => {
                let per = crate::wsmap::per_monitor(app);
                c.text(lx + 36.0, ly, "Workspaces", label_f, t.text);
                what(c, "with more than one monitor");
                chooser(c, if per { "Each monitor its own" } else { "Shared across monitors" });
                meaning(c, if per { "Super+N: the focused monitor's own" } else { "ten workspaces split across them" });
            }
            Row::WsSlots => {
                let n = c_.monitor_workspaces.clamp(1, COUNT as u8);
                c.text(lx + 36.0, ly, "Own workspaces per monitor", label_f, t.text);
                what(c, "the keys after them: an unplugged monitor's");
                chooser(c, &if n == 1 { "1".to_string() } else { format!("1–{}", if n == 10 { "0".into() } else { n.to_string() }) });
                let k = |n: u8| if n == 10 { "0".to_string() } else { n.to_string() };
                meaning(c, &format!("Super+1…{} on every monitor", k(n)));
            }
            Row::Grid(mi) => {
                let m = &mons[mi];
                c.text(lx + 36.0, ly, &m.name, label_f, t.text);
                let d = fit(c, &m.description, sf, 280.0);
                what(c, &d);
                let (cw, ch, gap) = (40.0, 30.0, 6.0);
                for (w, owner) in own.iter().enumerate() {
                    let x = vx + w as f32 * (cw + gap);
                    let mine = *owner == Some(mi);
                    let cursor = is_sel && p.col == w;
                    if mine {
                        c.rrect(x, cy - ch / 2.0, cw, ch, t.radius.min(6.0), t.accent);
                    } else {
                        c.border(x, cy - ch / 2.0, cw, ch, t.radius.min(6.0), 1.0, t.line);
                    }
                    if cursor {
                        c.border(x - 3.0, cy - ch / 2.0 - 3.0, cw + 6.0, ch + 6.0, t.radius.min(8.0), 2.0, t.text);
                    }
                    let s = key_of(w as i64 + 1);
                    let tw = c.measure(&s, nf);
                    c.text(x + (cw - tw) / 2.0, cy, &s, nf, if mine { t.on_accent } else { t.faint });
                    hits.push(x, cy - ch / 2.0, cw, ch, Hit::SetupField(i * CELL + w));
                }
                let ids: Vec<i64> = (0..COUNT).filter(|w| own[*w] == Some(mi)).map(|w| w as i64 + 1).collect();
                let s = if ids.is_empty() { "none".to_string() } else { crate::wsmap::label(&ids) };
                let gx = vx + COUNT as f32 * (cw + gap) + 16.0;
                c.text(gx, cy, &s, num_font(t, t.fs_small), t.muted);
            }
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
            Row::LidAlone => {
                c.text(lx + 36.0, ly, "Closed, laptop alone", label_f, t.text);
                what(c, "e.g. on the go");
                chooser(c, match c_.lid_alone.as_str() {
                    "suspend" => "Lock and sleep",
                    "nothing" => "Nothing",
                    _ => "Lock",
                });
                meaning(c, match c_.lid_alone.as_str() {
                    "suspend" => "locks, then the laptop sleeps",
                    "nothing" => "nothing happens (the system may still sleep)",
                    _ => "the screen locks; whether the laptop sleeps is the system's setting",
                });
            }
            Row::ZoomStep => {
                c.text(lx + 36.0, ly, "Step", label_f, t.text);
                what(c, "how much one press zooms in or out");
                chooser(c, &format!("×{}", c_.zoom_step).replace('.', ","));
                meaning(c, "Super+Ctrl+´ zooms in, Super+Ctrl+ß out, Super+Ctrl+0 back to normal");
            }
            Row::Agent(i) => {
                let (l, w) = AGENT_TEXTS[i];
                c.text(lx + 36.0, ly, l, label_f, t.text);
                what(c, w);
                toggle(c, t, vx, ly, agent_val(&app.core.config.agents, i));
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
            Row::Focus(i) => {
                let f = &app.core.config.focus;
                let v = focus_val(f, i);
                let (l, w) = FOCUS_TEXTS[i];
                c.text(lx + 36.0, ly, l, label_f, t.text);
                what(c, w);
                if i == 2 {
                    toggle(c, t, vx, ly, f.flash);
                } else {
                    chooser(c, &match i {
                        4 => format!("{v} ms"),
                        _ if v == 0 => "off".to_string(),
                        _ => format!("{v} %"),
                    });
                    meaning(c, match i {
                        0 if v == 0 => "colours as they are",
                        0 if v == 100 => "black and white; Hyprland fades it with the dim animation",
                        0 => "paler; Hyprland fades it with the dim animation",
                        1 if v == 0 => "as bright as the active one",
                        1 => "Hyprland fades it with the dim animation",
                        3 => "a light veil over the window",
                        _ => "Hyprland fades it in and out (Setup → Animations, layers)",
                    });
                }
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
                        if crate::wmc::on(app) { "it fades in and out" } else { "Hyprland fades it in and out (speed: Setup → Animations)" }
                    },
                );
            }
            Row::Blur => {
                let v = app.core.config.theme.blur.as_str();
                c.text(lx + 36.0, ly, "Blur behind panel, toasts, OSD", label_f, t.text);
                what(c, "what lies behind them, for translucent themes");
                chooser(c, match v {
                    "on" => "on",
                    "off" => "off",
                    _ => "auto",
                });
                meaning(c, match v {
                    "on" => "for every theme",
                    "off" => "never",
                    _ => if crate::hyprconf::blur_on(app) { "on: the theme is translucent (Glass)" } else { "off: the theme is opaque" },
                });
            }
            Row::HyprAnim => {
                c.text(lx + 36.0, ly, "Hyprland animation on top", label_f, t.text);
                what(c, "Hyprland's layer animation (Setup → Animations) for luneo's surfaces too");
                toggle(c, t, vx, ly, hypr_anim(app));
            }
            Row::Automount => {
                c.text(lx + 36.0, ly, "Mount USB sticks and SD cards", label_f, t.text);
                what(c, "when one is plugged in; a toast opens it, \"Eject …\" in the search removes it");
                toggle(c, t, vx, ly, app.core.config.drives.automount);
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
            Row::PanelViz => {
                c.text(lx + 36.0, ly, "Music visualizer in the player", label_f, t.text);
                what(c, "a synthwave horizon that moves with the music; only while the panel is open");
                toggle(c, t, vx, ly, app.core.config.panel.visualizer);
            }
            Row::Islands => {
                c.text(lx + 36.0, ly, "Islands instead of workspaces", label_f, t.text);
                what(c, "each workspace an island, the focused window in the middle; super+arrows fly to a window, super+tab to the next island, super+^ the map");
                toggle(c, t, vx, ly, app.core.config.desktop.islands);
            }
            Row::IslandSky => {
                c.text(lx + 36.0, ly, "Space behind the islands", label_f, t.text);
                what(c, "stars in three depths move with every flight, a nebula in each island's colours");
                toggle(c, t, vx, ly, app.core.config.desktop.island_sky);
            }
            Row::Crash => {
                c.text(lx + 36.0, ly, "Tell me when a program crashes", label_f, t.text);
                what(c, "a toast with the program's name; test binaries and build artefacts stay quiet");
                toggle(c, t, vx, ly, app.core.config.crash.toasts);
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
        Some(Row::Grid(_)) => (
            "Super+1…0 opens a workspace on its monitor. Unplugged monitors lend theirs out until they return.",
            if explicit { "Space gives the marked workspace to this monitor · del: split evenly again" } else { "Space gives the marked workspace to this monitor (saves the split for these monitors)" },
        ),
        Some(Row::LidDocked | Row::LidAlone) => ("What closing the laptop lid does.", "←→ choose · del: luneo's default"),
        Some(Row::ZoomStep) => ("Magnifies the screen around the pointer.", "←→ choose · del: luneo's default"),
        Some(Row::Automount) => (
            "Only removable drives and disk images you set up; internal disks are never touched.",
            "space on/off · del: luneo's default",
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
        Some(Row::Focus(_)) => (
            match &app.ui.focusfx.error {
                Some(_) => "Grey isn't in place: see `luneo --json introspect | jq .focus` (error).",
                None => "Grey and darker go through a copy of Hyprland's window shader that luneo keeps (~/.config/hypr/shaders).",
            },
            "←→ choose · space on/off · del: luneo's default",
        ),
        Some(Row::PanelPreviews) => (
            "On: the dashboard shows each window as a small picture (taken when the panel opens). Off: icon and title per window, all workspaces in a few lines.",
            "space on/off · del: luneo's default (off)",
        ),
        Some(Row::Islands) => (
            "On: every workspace becomes an island named after its project (the folder under ~/projects its terminals work in). Its windows lie loosely on it, all of one size ([desktop] island_size characters), the focused one in the middle. Super+arrows fly to the nearest window in that direction, Super+Shift+arrows move a window, Super+Tab / Super+Shift+Tab change islands, Super+1…9 go to that island ([desktop] island_flights = false switches without flying). Super+^ opens the map: wheel or touchpad zooms, dragging the sea pans, dragging an island moves it (it keeps that place, Delete forgets it), dragging a window onto another island moves it there, onto the sea starts a new island; ←/→ pick, Enter or a click lands, Esc goes back. A terminal opened in another project's folder goes to that project's island (or a new one).",
            "space on/off · del: luneo's default (off)",
        ),
        Some(Row::IslandSky) => (
            "On: space instead of the wallpaper behind the islands. Stars lie in three depths: on every flight the near ones pass faster than the far ones, and zooming out draws them together by their depth. Each island has its own nebula colours, a flight between islands blends them. Drawn by luneo (no image), still while nothing moves.",
            "space on/off · del: luneo's default (on)",
        ),
        Some(Row::PanelViz) => (
            "On: while music plays and the panel is open, the player line becomes a synthwave horizon that listens to the player: the sun's stripes breathe with the bass, mountains follow the spectrum, the neon floor runs toward you with a push on every kick, the cover flickers like a worn tape. Nothing runs while the panel is closed; paused, the scene comes to rest and stops.",
            "space on/off · del: luneo's default (on)",
        ),
        Some(Row::PanelShared) => (
            "On: no darkening, the panel lets go of the keyboard when you click a window. Off: the panel holds the keyboard and a click beside it closes it.",
            "space on/off · del: luneo's default (on)",
        ),
        Some(Row::Blur) => (
            if crate::wmc::on(app) {
                "Costs about 1 % GPU with a still picture behind, more with video."
            } else {
                "Windows themselves stay unblurred unless your Hyprland blur is on. Costs about 1 % GPU with a still picture behind, more with video."
            },
            "←→ choose · del: luneo's default (auto)",
        ),
        Some(Row::Fade | Row::Dim | Row::HyprAnim) => (
            if crate::wmc::on(app) {
                "The panel itself appears at once; only the darkening behind it fades."
            } else {
                "The panel itself appears at once; only the darkening behind it fades (by Hyprland, in step with the display)."
            },
            "←→ choose · space on/off · del: luneo's default",
        ),
        Some(Row::ClaudeLimits) => (
            "Puts luneo's command into Claude Code's settings (statusLine); your own status line keeps showing.",
            "space on/off · del: off (Claude Code's settings as before)",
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
