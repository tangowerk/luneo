//! Setup mode of the panel (M12b, SPEC 2026-12-05): every Hyprland option, edited live.
//!
//! The options come from the running Hyprland (`j/descriptions`: description, default, current,
//! min/max, enum map) and their value types from Hyprland's Lua stubs (integer vs number,
//! gradient, CSS gap, vector). Left the navigation (Hyprland's sections, small ones grouped, the
//! blocks still to come greyed out, Advanced), right one line per option, the selected option's
//! description in a strip at the bottom. A change goes through `config.set` / `config.unset` on
//! `hypr.<path>` (journalled: `luneo undo`), luneod regenerates the Hyprland config and reloads.
//! A value equal to luneo's default is removed from luneo.toml instead of written.

use std::cell::Cell;

use luneo_render::{Canvas, Font, Rgba};
use serde_json::{Value as Json, json};
use smithay_client_toolkit::seat::keyboard::Keysym;

use crate::app::{App, KeyIn};
use crate::panel::{Hit, Hits};
use crate::theme::Theme;

const NAV_W: f32 = 232.0;
const NAV_ROW: f32 = 25.0;
/// Height of a topic heading in the navigation.
const TOPIC_H: f32 = 22.0;
pub(crate) const ROW_H: f32 = 30.0;
pub(crate) const SUB_H: f32 = 26.0;
pub(crate) const DETAIL_H: f32 = 72.0;
const STUBS: &str = "/usr/share/hypr/stubs/hl.meta.lua";
/// Options the app theme sets (apptheme's hyprland.lua): a theme switch sets them again.
const THEME_OWNED: [&str; 4] =
    ["general:col.active_border", "general:col.inactive_border", "group:col.border_active", "group:col.border_inactive"];
/// String options with a fixed set of values.
const CHOICES: [(&str, &[&str]); 8] = [
    ("general:layout", &["lua:luneo-grid", "dwindle", "master", "scrolling", "monocle"]),
    ("master:new_status", &["master", "slave", "inherit"]),
    ("master:new_on_active", &["before", "after", "none"]),
    ("master:orientation", &["left", "right", "top", "bottom", "center"]),
    ("master:center_master_fallback", &["left", "right", "top", "bottom"]),
    ("scrolling:direction", &["right", "left", "down", "up"]),
    ("render:cm_sdr_eotf", &["default", "gamma22", "srgb"]),
    ("input:accel_profile", &["", "adaptive", "flat", "custom"]),
];

#[derive(Clone, Debug, PartialEq)]
enum Kind {
    Bool,
    Int,
    Float,
    /// Integer with names (Hyprland's map).
    Enum(Vec<(String, i64)>),
    /// String with fixed values.
    Choice(Vec<String>),
    Gaps,
    Colour,
    Gradient,
    Font,
    Vec2,
    Text,
    /// Fixed values with their own labels; `true`: ←→ cycles through them.
    Pick(Vec<(String, Json)>, bool),
    /// A search hit on one of luneo's own pages: its row there (Enter opens the page on it).
    Link(usize),
}

#[derive(Clone, Debug)]
struct Opt {
    /// Hyprland's name, e.g. "decoration:shadow:enabled".
    name: String,
    desc: String,
    def: Json,
    cur: Json,
    min: Option<f64>,
    max: Option<f64>,
    kind: Kind,
    /// Navigation entry id.
    nav: &'static str,
    sub: String,
    label: String,
    /// Monitor rule field (Monitors page, for the selected monitor); None: a Hyprland option.
    mon: Option<&'static str>,
}

impl Opt {
    /// The luneo.toml key: `hypr.decoration.shadow.enabled`, `hypr.general.col.active_border`.
    fn key(&self) -> String {
        format!("hypr.{}", self.name.replace(':', "."))
    }
    fn theme_owned(&self) -> bool {
        THEME_OWNED.contains(&self.name.as_str())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Default)]
enum Focus {
    #[default]
    Nav,
    List,
    /// The monitor arrangement (Monitors page).
    Arrange,
}

#[derive(Clone, Debug)]
enum Edit {
    Text(String),
    Menu(Vec<(String, Json)>, usize),
    Colour(ColourEd),
}

#[derive(Clone, Debug)]
struct ColourEd {
    stops: Vec<[u8; 4]>,
    stop: usize,
    angle: i64,
    /// 0 stops, 1 hex, 2 opacity, 3 angle, 4 theme swatches, 5 buttons.
    field: usize,
    hex: String,
    swatch: usize,
    button: usize,
    gradient: bool,
}

struct Nav {
    id: &'static str,
    label: &'static str,
    /// Topic heading above the first page of a topic (KC 2026-12-11: sorted by topics).
    topic: &'static str,
    /// Hyprland options of the page come from [`CURATED`]; the other pages draw themselves.
    hypr: bool,
}

/// Id and label of navigation entry `i` (panel:rows).
pub fn nav_info(i: usize) -> Option<(&'static str, &'static str)> {
    NAV.get(i).map(|n| (n.id, n.label))
}

const fn nav(id: &'static str, label: &'static str, topic: &'static str, hypr: bool) -> Nav {
    Nav { id, label, topic, hypr }
}

const NAV: [Nav; 32] = [
    nav("windows", "Windows", "Look", true),
    nav("effects", "Effects", "", false),
    nav("animations", "Animations", "", false),
    nav("cursor", "Pointer", "", true),
    nav("layouts", "Layout", "Windows", true),
    nav("focus", "Focus", "", true),
    nav("rules", "Rules", "", false),
    nav("desktop", "Desktop", "Desktop", false),
    nav("workspaces", "Workspace rules", "", false),
    nav("monitors", "Monitors", "", false),
    nav("input", "Keyboard & mouse", "Input", true),
    nav("keyboard", "Keyboard layout", "", false),
    nav("gestures", "Gestures", "", true),
    nav("keys", "Keys", "", false),
    nav("wmlook", "Look", "luneo-wm", false),
    nav("wmrules", "Window rules", "", false),
    nav("wminput", "Input", "", false),
    nav("idle", "Idle", "Power", false),
    nav("power", "Power & lid", "", false),
    nav("battery", "Battery", "", false),
    nav("ai", "AI", "Assistants", false),
    nav("agents", "Agents", "", false),
    nav("dictation", "Dictation", "", false),
    nav("whatsapp", "WhatsApp", "", false),
    nav("apps", "Default apps", "System", false),
    nav("time", "Date & time", "", false),
    nav("session", "Programs & drives", "", false),
    nav("autostart", "Autostart", "", false),
    nav("env", "Environment", "", false),
    nav("fingerprint", "Fingerprint", "", false),
    nav("updates", "System updates", "", false),
    nav("system", "System check", "", false),
];

/// Where the luneo-wm equivalent of a Hyprland-only page lives (None: no equivalent yet).
fn wm_alternative(id: &str) -> Option<&'static str> {
    match id {
        "windows" | "layouts" => Some("On luneo-wm see the Look page under luneo-wm"),
        "rules" => Some("On luneo-wm see Window rules under luneo-wm"),
        "input" | "cursor" => Some("On luneo-wm see Input under luneo-wm (touchpad, pointer, key repeat); the keyboard layout has its own page"),
        _ => None,
    }
}

/// Pages that only work in a Hyprland session: their rows are Hyprland options or `[hypr]` entries
/// that luneo-wm doesn't read. On luneo-wm they show one line instead (D-04).
const HYPR_ONLY: [&str; 12] = [
    "windows", "animations", "cursor", "layouts", "focus", "rules", "workspaces", "monitors", "input", "gestures",
    "autostart", "env",
];

/// Page `id` is Hyprland-only and this is a luneo-wm session.
pub(crate) fn na_here(app: &App, id: &str) -> bool {
    crate::wmc::on(app) && HYPR_ONLY.contains(&id)
}

/// The Hyprland options worth a place in Setup, in page order, with their sub-heading (KC
/// 2026-12-11: only sensible ones, inside the topics; the rest stays in luneo.toml).
const CURATED: &[(&str, &str, &str)] = &[
    ("general:gaps_in", "windows", "Gaps and borders"),
    ("general:gaps_out", "windows", "Gaps and borders"),
    ("general:border_size", "windows", "Gaps and borders"),
    ("general:col.active_border", "windows", "Gaps and borders"),
    ("general:col.inactive_border", "windows", "Gaps and borders"),
    ("decoration:rounding", "windows", "Gaps and borders"),
    ("decoration:active_opacity", "windows", "Transparency"),
    ("decoration:inactive_opacity", "windows", "Transparency"),
    ("decoration:fullscreen_opacity", "windows", "Transparency"),
    ("decoration:shadow:enabled", "windows", "Shadow"),
    ("decoration:shadow:range", "windows", "Shadow"),
    ("decoration:shadow:color", "windows", "Shadow"),
    ("decoration:blur:enabled", "windows", "Blur"),
    ("decoration:blur:size", "windows", "Blur"),
    ("decoration:blur:passes", "windows", "Blur"),
    ("decoration:dim_inactive", "windows", "Dimming"),
    ("decoration:dim_strength", "windows", "Dimming"),
    ("decoration:dim_special", "windows", "Dimming"),
    ("xwayland:force_zero_scaling", "windows", "X11 apps"),
    ("cursor:inactive_timeout", "cursor", ""),
    ("cursor:hide_on_key_press", "cursor", ""),
    ("cursor:no_warps", "cursor", ""),
    ("cursor:warp_on_change_workspace", "cursor", ""),
    ("cursor:no_hardware_cursors", "cursor", "Troubleshooting"),
    ("general:layout", "layouts", ""),
    ("layout:single_window_aspect_ratio", "layouts", ""),
    ("master:orientation", "layouts", "Master"),
    ("master:mfact", "layouts", "Master"),
    ("master:new_status", "layouts", "Master"),
    ("dwindle:preserve_split", "layouts", "Dwindle"),
    ("dwindle:force_split", "layouts", "Dwindle"),
    ("scrolling:column_width", "layouts", "Scrolling"),
    ("scrolling:direction", "layouts", "Scrolling"),
    ("input:follow_mouse", "focus", ""),
    ("input:mouse_refocus", "focus", ""),
    ("input:focus_on_close", "focus", ""),
    ("misc:focus_on_activate", "focus", ""),
    ("misc:mouse_move_focuses_monitor", "focus", ""),
    ("binds:workspace_back_and_forth", "focus", "Workspaces"),
    ("binds:allow_workspace_cycles", "focus", "Workspaces"),
    ("misc:initial_workspace_tracking", "focus", "Workspaces"),
    ("general:resize_on_border", "focus", "Moving and resizing"),
    ("general:snap:enabled", "focus", "Moving and resizing"),
    ("misc:enable_swallow", "focus", "Other"),
    ("misc:middle_click_paste", "focus", "Other"),
    ("input:kb_layout", "input", "Keyboard"),
    ("input:kb_variant", "input", "Keyboard"),
    ("input:kb_options", "input", "Keyboard"),
    ("input:repeat_rate", "input", "Keyboard"),
    ("input:repeat_delay", "input", "Keyboard"),
    ("input:numlock_by_default", "input", "Keyboard"),
    ("input:sensitivity", "input", "Mouse"),
    ("input:accel_profile", "input", "Mouse"),
    ("input:natural_scroll", "input", "Mouse"),
    ("input:scroll_factor", "input", "Mouse"),
    ("input:left_handed", "input", "Mouse"),
    ("input:touchpad:natural_scroll", "input", "Touchpad"),
    ("input:touchpad:tap-to-click", "input", "Touchpad"),
    ("input:touchpad:disable_while_typing", "input", "Touchpad"),
    ("input:touchpad:scroll_factor", "input", "Touchpad"),
    ("input:touchpad:clickfinger_behavior", "input", "Touchpad"),
    ("input:touchpad:drag_lock", "input", "Touchpad"),
    ("gestures:workspace_swipe_distance", "gestures", ""),
    ("gestures:workspace_swipe_invert", "gestures", ""),
    ("gestures:workspace_swipe_create_new", "gestures", ""),
    ("gestures:workspace_swipe_forever", "gestures", ""),
    ("gestures:workspace_swipe_cancel_ratio", "gestures", ""),
    ("gestures:workspace_swipe_touch", "gestures", ""),
];

/// A row of one of luneo's own pages for the search over all settings: its index in the page's
/// rows, label and short description as painted.
pub struct SearchRow {
    pub row: usize,
    pub label: String,
    pub what: String,
}

#[derive(Default)]
pub struct State {
    opts: Vec<Opt>,
    error: Option<String>,
    nav: usize,
    focus: Focus,
    sel: usize,
    scroll: Cell<usize>,
    rows_vis: Cell<usize>,
    edit: Option<Edit>,
    /// Option waiting for the screen colour picker.
    pub picking: Option<String>,
    /// Monitors page: the monitors and the selected one.
    mons: Vec<crate::monitors::Mon>,
    mon: usize,
    /// Dragged monitor: (index, press x, y, pointer x, y) in card coordinates.
    drag: Option<(usize, f32, f32, f32, f32)>,
    /// Last painted arrangement: origin x, y, px per logical px, layout min x, y.
    arr: Cell<(f32, f32, f32, i64, i64)>,
    /// Keys page (M12d).
    pub keys: crate::setup_keys::Page,
    /// Rules, Workspaces, Autostart, Environment pages (M12e).
    pub lists: crate::setup_lists::Page,
    /// Animations page (M12e).
    pub anim: crate::setup_anim::Page,
    /// luneo-wm pages: Look and Window rules (W8).
    pub wm: crate::setup_wm::Page,
    /// Desktop page (M12f).
    pub desktop: crate::setup_desktop::Page,
    /// System page (B-095).
    pub system: crate::setup_system::Page,
    /// Battery & fingerprint page (B-025).
    pub device: crate::setup_device::Page,
    /// Default apps page (B-121).
    pub apps: crate::setup_apps::Page,
    /// Keyboard layout page (B-122).
    pub keyboard: crate::setup_keyboard::Page,
    /// Date & time page (B-123).
    pub time: crate::setup_time::Page,
    /// System updates page (B-124).
    pub updates: crate::setup_updates::Page,
    /// Idle page (B-059).
    pub idle: crate::setup_idle::Page,
    /// Dictation page (B-061).
    pub dictate: crate::setup_dictate::Page,
    /// WhatsApp page (B-116).
    pub whatsapp: crate::setup_whatsapp::Page,
    pub ai: crate::setup_ai::Page,
}

/// Pages without a filter of their own give way to the search over all settings while
/// something is typed ("Filter all settings"); an empty field shows the page again.
fn unfiltered_page(app: &App, ids: &[&str]) -> bool {
    let id = NAV[app.ui.setup.nav].id;
    ids.contains(&id) && query(app).is_empty() && !na_here(app, id)
}

fn desktop_page(app: &App) -> bool {
    unfiltered_page(app, &crate::setup_desktop::PAGES)
}

fn idle_page(app: &App) -> bool {
    unfiltered_page(app, &["idle"])
}

fn dictate_page(app: &App) -> bool {
    unfiltered_page(app, &["dictation"])
}

fn whatsapp_page(app: &App) -> bool {
    unfiltered_page(app, &["whatsapp"])
}

fn ai_page(app: &App) -> bool {
    unfiltered_page(app, &["ai"])
}

fn time_page(app: &App) -> bool {
    unfiltered_page(app, &["time"])
}

fn keyboard_page(app: &App) -> bool {
    unfiltered_page(app, &["keyboard"])
}

fn apps_page(app: &App) -> bool {
    unfiltered_page(app, &["apps"])
}

fn device_page(app: &App) -> bool {
    unfiltered_page(app, &["battery", "fingerprint"])
}

/// Id of the open page.
pub(crate) fn nav_id(app: &App) -> &'static str {
    NAV[app.ui.setup.nav].id
}

fn system_page(app: &App) -> bool {
    unfiltered_page(app, &["system"])
}

fn updates_page(app: &App) -> bool {
    unfiltered_page(app, &["updates"])
}

/// One of the luneo-wm pages (Look, Window rules, Input): its id.
fn wm_page(app: &App) -> Option<&'static str> {
    let id = NAV[app.ui.setup.nav].id;
    unfiltered_page(app, &crate::setup_wm::PAGES).then_some(id)
}

fn anim_page(app: &App) -> bool {
    unfiltered_page(app, &["animations"])
}

fn keys_page(app: &App) -> bool {
    NAV[app.ui.setup.nav].id == "keys"
}

/// The current page is one of the keyed lists (rules, workspaces, autostart, env).
fn list_page(app: &App) -> Option<&'static str> {
    let id = NAV[app.ui.setup.nav].id;
    if na_here(app, id) {
        return None;
    }
    crate::setup_lists::which(id, 0).map(|_| id)
}

/// Keys or a list page: the page handles its own rows, search and form.
fn custom_page(app: &App) -> bool {
    keys_page(app) || list_page(app).is_some() || anim_page(app) || wm_page(app).is_some() || desktop_page(app) || idle_page(app) || dictate_page(app) || whatsapp_page(app) || ai_page(app) || system_page(app)
}

impl State {
    fn keys_form_closed(&self) -> bool {
        self.keys.form_closed()
    }
    fn keys_reset(&mut self) {
        self.keys.reset_view();
    }
}

fn humanize(key: &str) -> String {
    let (k, colour) = match key.strip_prefix("col.") {
        Some(k) => (k, true),
        None => (key, false),
    };
    let mut s = k.replace('_', " ");
    if colour {
        s.push_str(" colour");
    }
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
}

/// Value types from the stubs: `['decoration.shadow.color'] string|HL.Gradient`, keyed by the dotted
/// name (Hyprland's `general:col.active_border` is `general.col.active_border` there).
fn stub_types() -> std::collections::HashMap<String, String> {
    let mut m = std::collections::HashMap::new();
    let Ok(text) = std::fs::read_to_string(STUBS) else { return m };
    for l in text.lines() {
        let Some(rest) = l.strip_prefix("---@field ['") else { continue };
        let Some((name, ty)) = rest.split_once("'] ") else { continue };
        m.insert(name.to_string(), ty.trim_start_matches("? ").trim().to_string());
    }
    m
}

fn is_hex_colour(s: &str) -> bool {
    let t: Vec<&str> = s.split_whitespace().collect();
    !t.is_empty() && t.iter().all(|p| (p.len() == 8 && p.chars().all(|c| c.is_ascii_hexdigit())) || p.ends_with("deg"))
}

fn kind_of(name: &str, d: &Json, ty: Option<&String>) -> Kind {
    let ty = ty.map(String::as_str).unwrap_or("");
    let def = &d["default"];
    if let Some(m) = d["map"].as_array().filter(|m| !m.is_empty()) {
        let mut v: Vec<(String, i64)> = m
            .iter()
            .filter_map(|e| e.as_object()?.iter().next().and_then(|(k, v)| Some((k.replace('_', " "), v.as_i64()?))))
            .collect();
        v.sort_by_key(|e| e.1);
        return Kind::Enum(v);
    }
    if let Some((_, c)) = CHOICES.iter().find(|(n, _)| *n == name) {
        return Kind::Choice(c.iter().map(|s| s.to_string()).collect());
    }
    if name == "input:kb_layout" {
        return Kind::Choice(xkb_layouts());
    }
    if ty.contains("Gradient") {
        return Kind::Gradient;
    }
    if ty.contains("CssGap") {
        return Kind::Gaps;
    }
    if ty.contains("Vec2") || def.is_array() {
        return Kind::Vec2;
    }
    if def.is_boolean() || ty == "boolean" {
        return Kind::Bool;
    }
    if def.is_number() {
        return if ty.starts_with("integer") || (ty.is_empty() && def.is_i64()) { Kind::Int } else { Kind::Float };
    }
    if name.ends_with("font_family") {
        return Kind::Font;
    }
    if def.as_str().is_some_and(is_hex_colour) {
        return Kind::Colour;
    }
    Kind::Text
}

/// xkb layout names (`/usr/share/X11/xkb/rules/base.lst`, section `! layout`).
fn xkb_layouts() -> Vec<String> {
    let Ok(text) = std::fs::read_to_string("/usr/share/X11/xkb/rules/base.lst") else {
        return ["us", "de", "fr", "gb", "es", "it"].iter().map(|s| s.to_string()).collect();
    };
    let mut v = Vec::new();
    let mut on = false;
    for l in text.lines() {
        if l.starts_with('!') {
            on = l.trim() == "! layout";
            continue;
        }
        if on && let Some(n) = l.split_whitespace().next() {
            v.push(n.to_string());
        }
    }
    v
}

/// Loads the options from the running Hyprland.
pub fn load(app: &mut App) {
    if crate::wmc::on(app) {
        // luneo-wm has no Hyprland options and no Hyprland monitors: only luneo's own pages load.
        let s = &mut app.ui.setup;
        s.opts.clear();
        s.mons.clear();
        s.error = None;
        crate::setup_keys::load(app);
        return;
    }
    let Some(h) = app.core.hypr.as_ref() else {
        if crate::wmc::on(app) {
            // luneo-wm: no Hyprland options; the monitors and luneo's own pages work.
            let s = &mut app.ui.setup;
            s.opts.clear();
            s.error = None;
            if s.nav >= NAV.len() {
                s.nav = 0;
            }
            load_monitors(app);
            crate::setup_keys::load(app);
            return;
        }
        app.ui.setup.error = Some("Hyprland is not reachable".into());
        return;
    };
    let descs: Json = match h.request("j/descriptions").map(|r| serde_json::from_str(&r)) {
        Ok(Ok(j)) => j,
        Ok(Err(e)) => return app.ui.setup.error = Some(format!("descriptions: {e}")),
        Err(e) => return app.ui.setup.error = Some(e),
    };
    let types = stub_types();
    let mut opts = Vec::new();
    for d in descs.as_array().into_iter().flatten() {
        let Some(name) = d["name"].as_str() else { continue };
        // Only the curated options (the rest is set in luneo.toml).
        let Some(&(_, nav, sub)) = CURATED.iter().find(|(n, _, _)| *n == name) else { continue };
        let key = name.rsplit(':').next().unwrap_or(name);
        opts.push(Opt {
            name: name.to_string(),
            desc: d["description"].as_str().unwrap_or_default().to_string(),
            def: d["default"].clone(),
            cur: d["current"].clone(),
            min: d["min"].as_f64(),
            max: d["max"].as_f64(),
            kind: kind_of(name, d, types.get(&name.replace(':', "."))),
            nav,
            sub: sub.to_string(),
            label: humanize(key),
            mon: None,
        });
    }
    // The curated order.
    opts.sort_by_key(|o| CURATED.iter().position(|(n, _, _)| *n == o.name).unwrap_or(usize::MAX));
    let s = &mut app.ui.setup;
    s.opts = opts;
    s.error = None;
    if s.nav >= NAV.len() {
        s.nav = 0;
    }
    load_monitors(app);
    crate::setup_keys::load(app);
}

// ---------------------------------------------------------------------------------------------
// Monitors page (M12c)

const ARR_H: f32 = 200.0;
const ROTATIONS: [&str; 8] = ["normal", "90°", "180°", "270°", "flipped", "flipped 90°", "flipped 180°", "flipped 270°"];
const CMS: [&str; 9] = ["srgb", "auto", "wide", "edid", "dcip3", "dp3", "adobe", "hdr", "hdredid"];

/// Re-reads the monitors and rebuilds the selected monitor's lines.
fn load_monitors(app: &mut App) {
    let mons = crate::monitors::list(app);
    let s = &mut app.ui.setup;
    if s.mon >= mons.len() || s.mons.is_empty() {
        s.mon = mons.iter().position(|m| m.focused).unwrap_or(0);
    }
    s.mons = mons;
    s.opts.retain(|o| o.mon.is_none());
    let names: Vec<String> = s.mons.iter().filter_map(|m| m.name.clone()).collect();
    let wm = crate::wmc::on(app);
    let s = &mut app.ui.setup;
    if let Some(m) = s.mons.get(s.mon) {
        let extra = if wm { mon_opts_wm(m) } else { mon_opts(m, &names) };
        s.opts.extend(extra);
    }
}

fn cur_mon(app: &App) -> Option<&crate::monitors::Mon> {
    app.ui.setup.mons.get(app.ui.setup.mon)
}

/// Monitors changed (hotplug, reload, a revert): refresh an open Monitors page.
pub fn monitors_changed(app: &mut App) {
    if app.ui.pal.open.as_ref().is_some_and(|p| p.mode == crate::palette::Mode::Setup) && !app.ui.setup.opts.is_empty() {
        load_monitors(app);
        crate::card::refresh_soon(app);
    }
}

fn mopt(m: &crate::monitors::Mon, field: &'static str, label: &str, sub: &str, desc: &str, kind: Kind, cur: Json, def: Json) -> Opt {
    Opt {
        name: format!("monitor {} · {field}", m.key),
        desc: desc.into(),
        def,
        cur,
        min: None,
        max: None,
        kind,
        nav: "monitors",
        sub: sub.into(),
        label: label.into(),
        mon: Some(field),
    }
}

fn mon_opts(m: &crate::monitors::Mon, names: &[String]) -> Vec<Opt> {
    let mut v = Vec::new();
    let head = match &m.name {
        Some(n) if m.internal => format!("{} · {n}", m.label),
        Some(n) => format!("{} · {n} · matched by desc:", m.label),
        None => format!("{} · not connected", m.label),
    };
    let rule_s = |f: &str| m.ruled(f).cloned();
    if m.connected() {
        let modes = crate::monitors::sorted_modes(m);
        let mut items = vec![("preferred".to_string(), json!("preferred"))];
        items.extend(modes.iter().map(|s| (s.replace('x', "×").replace('@', " @ ") + " Hz", json!(s))));
        let cur = rule_s("mode").unwrap_or_else(|| json!(format!("{}x{}@{:.2}", m.w, m.h, m.hz)));
        v.push(mopt(m, "mode", "Mode", &head, "Resolution and refresh rate; \"preferred\" lets the monitor choose. Changing it asks “Keep?” for 15 s.", Kind::Pick(items, false), cur, json!("preferred")));
        let mut sc = vec![("auto".to_string(), json!("auto"))];
        for s in crate::monitors::scales(m.w, m.h) {
            let (lw, lh) = ((m.w as f64 / s).round() as i64, (m.h as f64 / s).round() as i64);
            sc.push((format!("{}  ({lw}×{lh})", num_str(s, false)), json!(s)));
        }
        let cur = rule_s("scale").unwrap_or(json!(m.scale));
        v.push(mopt(m, "scale", "Scale", &head, "Only scales that give a whole-pixel logical size. Asks “Keep?”.", Kind::Pick(sc, true), cur, json!("auto")));
        let rot = ROTATIONS.iter().enumerate().map(|(i, r)| (r.to_string(), i as i64)).collect();
        v.push(mopt(m, "transform", "Rotation", &head, "Rotation and flip of the picture. Asks “Keep?”.", Kind::Enum(rot), json!(m.transform), json!(0)));
        let vrr = vec![("off".to_string(), 0), ("on".to_string(), 1), ("fullscreen only".to_string(), 2), ("fullscreen video/game".to_string(), 3)];
        v.push(mopt(m, "vrr", "Variable refresh rate", &head, "Adaptive sync (FreeSync/G-Sync); applies at once.", Kind::Enum(vrr), rule_s("vrr").unwrap_or(json!(if m.vrr { 1 } else { 0 })), json!(0)));
        let bd = vec![("8".to_string(), json!(8)), ("10".to_string(), json!(10))];
        v.push(mopt(m, "bitdepth", "Bit depth", &head, "Colour depth per channel; 10 needs support by monitor and cable. Asks “Keep?”.", Kind::Pick(bd, true), json!(m.bitdepth), json!(8)));
        let mut mir = vec![("none".to_string(), Json::Null)];
        mir.extend(names.iter().filter(|n| Some(*n) != m.name.as_ref()).map(|n| (n.clone(), json!(n))));
        let cur = if m.mirror.is_empty() { Json::Null } else { json!(m.mirror) };
        v.push(mopt(m, "mirror", "Mirror", &head, "Show another monitor's picture instead of its own. Asks “Keep?”.", Kind::Pick(mir, true), cur, Json::Null));
        v.push(mopt(m, "disabled", "Enabled", &head, "Turns the monitor off (the last one can't be). Asks “Keep?”.", Kind::Bool, json!(!m.disabled), json!(true)));
        let sub = "Colour & HDR";
        let cms = CMS.iter().map(|c| (c.to_string(), json!(c))).collect();
        v.push(mopt(m, "cm", "Colour management", sub, "Colour preset of the output (srgb, wide gamut, EDID, HDR …).", Kind::Pick(cms, true), rule_s("cm").unwrap_or(json!(m.cm)), json!("srgb")));
        v.push(mopt(m, "icc", "ICC profile", sub, "Path to an ICC profile for this monitor (empty: none).", Kind::Text, rule_s("icc").unwrap_or(json!("")), json!("")));
        let mut f = |field: &'static str, label: &str, desc: &str, cur: f64, def: f64| {
            let mut o = mopt(m, field, label, sub, desc, Kind::Float, rule_s(field).unwrap_or(json!(cur)), json!(def));
            o.min = Some(0.0);
            o.max = Some(2.0);
            v.push(o);
        };
        f("sdrbrightness", "SDR brightness", "Brightness of SDR content in HDR mode.", m.sdr_brightness, 1.0);
        f("sdrsaturation", "SDR saturation", "Saturation of SDR content in HDR mode.", m.sdr_saturation, 1.0);
        if m.hdr {
            for (field, label) in [("sdr_min_luminance", "SDR min luminance"), ("sdr_max_luminance", "SDR max luminance"), ("min_luminance", "Min luminance"), ("max_luminance", "Max luminance"), ("max_avg_luminance", "Max average luminance")] {
                v.push(mopt(m, field, label, sub, "HDR luminance in nits (empty: from EDID).", Kind::Float, rule_s(field).unwrap_or(json!("")), json!("")));
            }
        }
        let res = rule_s("reserved").map(|r| match r {
            Json::Object(o) => json!(["top", "right", "bottom", "left"].iter().map(|k| o.get(*k).and_then(Json::as_i64).unwrap_or(0).to_string()).collect::<Vec<_>>().join(" ")),
            Json::Number(n) => json!(format!("{n} {n} {n} {n}")),
            _ => json!("0 0 0 0"),
        });
        v.push(mopt(m, "reserved", "Reserved area", "Reserved area", "Space at the edges windows don't use (top right bottom left), e.g. for a bar.", Kind::Gaps, res.unwrap_or(json!("0 0 0 0")), json!("0 0 0 0")));
    } else {
        let r = |f: &str| m.ruled(f).cloned().unwrap_or(json!(""));
        v.push(mopt(m, "mode", "Mode", &head, "Mode used when it is connected (WxH@Hz or preferred).", Kind::Text, r("mode"), json!("preferred")));
        v.push(mopt(m, "position", "Position", &head, "Position when connected (XxY, logical pixels).", Kind::Text, r("position"), json!("auto")));
        v.push(mopt(m, "scale", "Scale", &head, "Scale when connected.", Kind::Text, r("scale"), json!("auto")));
        v.push(mopt(m, "__rule", "Remembered settings", &head, "This monitor is not connected. Delete forgets its settings.", Kind::Text, json!("del forgets"), Json::Null));
    }
    v
}

/// The rows of a monitor on luneo-wm: what `[[output]]` has (mode, scale, VRR, on/off; the
/// position comes from the arrangement). Rotation, bit depth, mirroring, colour and reserved
/// areas don't exist there yet.
fn mon_opts_wm(m: &crate::monitors::Mon) -> Vec<Opt> {
    let mut v = Vec::new();
    let head = match &m.name {
        Some(n) if m.internal => format!("{} · {n}", m.label),
        Some(n) if m.key.starts_with("desc:") => format!("{} · {n} · matched by desc:", m.label),
        Some(n) => format!("{} · {n}", m.label),
        None => format!("{} · not connected", m.label),
    };
    let rule_s = |f: &str| m.ruled(f).cloned();
    if m.connected() {
        let modes = crate::monitors::sorted_modes(m);
        let mut items = vec![("preferred".to_string(), json!("preferred"))];
        items.extend(modes.iter().map(|s| (s.replace('x', "×").replace('@', " @ ") + " Hz", json!(s))));
        let cur = rule_s("mode").unwrap_or_else(|| json!("preferred"));
        v.push(mopt(m, "mode", "Mode", &head, "Resolution and refresh rate; \"preferred\" lets the monitor choose. Changing it asks “Keep?” for 15 s.", Kind::Pick(items, false), cur, json!("preferred")));
        let mut sc = vec![("1 (default)".to_string(), json!("auto"))];
        for s in crate::monitors::scales(m.w, m.h) {
            let (lw, lh) = ((m.w as f64 / s).round() as i64, (m.h as f64 / s).round() as i64);
            sc.push((format!("{}  ({lw}×{lh})", num_str(s, false)), json!(s)));
        }
        let cur = rule_s("scale").unwrap_or(json!(m.scale));
        v.push(mopt(m, "scale", "Scale", &head, "Only scales that give a whole-pixel logical size. Asks “Keep?”.", Kind::Pick(sc, true), cur, json!("auto")));
        let vrr = vec![("off".to_string(), json!("off")), ("on".to_string(), json!("on")), ("fullscreen only".to_string(), json!("fullscreen"))];
        v.push(mopt(m, "vrr", "Variable refresh rate", &head, "Adaptive sync (FreeSync/G-Sync); applies at once.", Kind::Pick(vrr, true), rule_s("vrr").unwrap_or(json!("fullscreen")), json!("fullscreen")));
        v.push(mopt(m, "disabled", "Enabled", &head, "Turns the monitor off (the last one can't be). Asks “Keep?”.", Kind::Bool, json!(!m.disabled), json!(true)));
    } else {
        let r = |f: &str| m.ruled(f).cloned().unwrap_or(json!(""));
        v.push(mopt(m, "mode", "Mode", &head, "Mode used when it is connected (WxH@Hz or preferred).", Kind::Text, r("mode"), json!("preferred")));
        v.push(mopt(m, "position", "Position", &head, "Position when connected (XxY, logical pixels).", Kind::Text, r("position"), json!("auto")));
        v.push(mopt(m, "scale", "Scale", &head, "Scale when connected.", Kind::Text, r("scale"), json!("auto")));
        v.push(mopt(m, "__rule", "Remembered settings", &head, "This monitor is not connected. Delete forgets its settings.", Kind::Text, json!("del forgets"), Json::Null));
    }
    v
}

/// Whether `o` is set in luneo.toml.
fn changed(app: &App, o: &Opt) -> bool {
    match o.mon {
        Some("__rule") => cur_mon(app).is_some_and(|m| m.rule.is_some()),
        Some(f) => cur_mon(app).is_some_and(|m| m.ruled(f).is_some()),
        None => user_value(app, o).is_some(),
    }
}

/// Writes a monitor field (None: remove it from the rule).
fn set_mon(app: &mut App, field: &'static str, value: Option<Json>) {
    let Some(m) = cur_mon(app).cloned() else { return };
    let res = if field == "__rule" {
        if value.is_some() {
            return;
        }
        crate::monitors::forget(app, &m)
    } else {
        let value = match (field, value) {
            ("disabled", Some(Json::Bool(on))) => (!on).then_some(json!(true)),
            // luneo-wm's scale is a number (the text row of a monitor that isn't connected).
            ("scale", Some(Json::String(s))) if crate::wmc::on(app) && s.parse::<f64>().is_ok() => s.parse::<f64>().ok().map(|f| json!(f)),
            ("reserved", Some(Json::Number(n))) if n.as_i64() == Some(0) => None,
            ("icc", Some(Json::String(s))) if s.is_empty() => None,
            (_, Some(Json::String(s))) if s.is_empty() => None,
            (_, v) => v,
        };
        crate::monitors::update(app, &m, field, value)
    };
    load_monitors(app);
    match res {
        Ok(()) => note(app, "", false),
        Err(e) => note(app, &e, true),
    }
}

/// Monitor indices in the arrangement and the rest (off, mirroring, not connected).
fn placed(s: &State) -> Vec<usize> {
    (0..s.mons.len()).filter(|&i| s.mons[i].placed()).collect()
}

fn logical_rect(m: &crate::monitors::Mon) -> crate::monitors::Rect {
    let (w, h) = m.logical();
    (m.x, m.y, w, h)
}

fn others(s: &State, sel: usize) -> Vec<crate::monitors::Rect> {
    placed(s).into_iter().filter(|&i| i != sel).map(|i| logical_rect(&s.mons[i])).collect()
}

/// Arrow keys in the arrangement: dock to the next spot (Shift: slide along the edge).
fn arrange_key(app: &mut App, k: &KeyIn) -> bool {
    let s = &app.ui.setup;
    let (dx, dy) = match k.sym {
        Keysym::Left => (-1, 0),
        Keysym::Right => (1, 0),
        Keysym::Up => (0, -1),
        Keysym::Down => (0, 1),
        _ => return false,
    };
    let sel = s.mon;
    let Some(m) = s.mons.get(sel).filter(|m| m.placed()) else { return true };
    let others = others(s, sel);
    if others.is_empty() {
        return true;
    }
    let r = logical_rect(m);
    let target = if k.shift {
        crate::monitors::slide(r, &others, dx, dy, 40)
    } else {
        crate::monitors::step_dock(&crate::monitors::candidates(r.2, r.3, &others), (r.0, r.1), dx, dy)
    };
    if let Some((x, y)) = target {
        let mons = s.mons.clone();
        if let Err(e) = crate::monitors::move_to(app, &mons, sel, x, y) {
            note(app, &e, true);
        }
        load_monitors(app);
    }
    true
}

/// Selects monitor `i` (its lines rebuild).
fn select_mon(app: &mut App, i: usize) {
    let s = &mut app.ui.setup;
    if i < s.mons.len() && i != s.mon {
        s.mon = i;
        s.sel = 0;
        s.scroll.set(0);
        s.edit = None;
        load_monitors(app);
    }
}

pub fn dragging(app: &App) -> bool {
    app.ui.setup.drag.is_some()
}

pub fn drag_motion(app: &mut App, x: f32, y: f32) {
    if let Some(d) = app.ui.setup.drag.as_mut() {
        d.3 = x;
        d.4 = y;
    }
}

/// Drop: dock at the nearest free spot to where the monitor was let go.
pub fn drag_end(app: &mut App, x: f32, y: f32) {
    let Some((i, px, py, _, _)) = app.ui.setup.drag.take() else { return };
    if (x - px).abs() < 4.0 && (y - py).abs() < 4.0 {
        return;
    }
    let s = &app.ui.setup;
    let Some(m) = s.mons.get(i) else { return };
    let (_, _, k, _, _) = s.arr.get();
    let r = logical_rect(m);
    let (nx, ny) = (r.0 + ((x - px) / k) as i64, r.1 + ((y - py) / k) as i64);
    let others = others(s, i);
    let Some((tx, ty)) = crate::monitors::nearest(&crate::monitors::candidates(r.2, r.3, &others), nx, ny) else { return };
    let mons = s.mons.clone();
    if let Err(e) = crate::monitors::move_to(app, &mons, i, tx, ty) {
        note(app, &e, true);
    }
    load_monitors(app);
}

#[allow(clippy::too_many_arguments)]
fn paint_arrangement(c: &mut Canvas, t: &Theme, app: &App, x: f32, y: f32, w: f32, h: f32, hits: &mut Hits) {
    let s = &app.ui.setup;
    let lf = ui(t, t.fs_label, false);
    let sf = ui(t, t.fs_small, false);
    let nf = num_font(t, t.fs_small);
    c.rect(x, y + h - 1.0, w, t.border.max(1.0), t.line);
    c.text(x + 20.0, y + 16.0, &upper(t, "Arrangement"), lf, if s.focus == Focus::Arrange { t.accent } else { t.faint });
    let hint = "drag · arrows dock · shift+arrows slide · space next · enter settings";
    let hw = c.measure(hint, sf);
    c.text(x + w - 20.0 - hw, y + 16.0, hint, sf, t.faint);
    let pl = placed(s);
    let rest: Vec<usize> = (0..s.mons.len()).filter(|i| !pl.contains(i)).collect();
    let area_h = h - 44.0 - if rest.is_empty() { 0.0 } else { 26.0 };
    if !pl.is_empty() {
        let rects: Vec<_> = pl.iter().map(|&i| (i, logical_rect(&s.mons[i]))).collect();
        let minx = rects.iter().map(|r| r.1.0).min().unwrap_or(0);
        let miny = rects.iter().map(|r| r.1.1).min().unwrap_or(0);
        let maxx = rects.iter().map(|r| r.1.0 + r.1.2).max().unwrap_or(1);
        let maxy = rects.iter().map(|r| r.1.1 + r.1.3).max().unwrap_or(1);
        let k = ((w - 80.0) / (maxx - minx).max(1) as f32).min(area_h / (maxy - miny).max(1) as f32);
        let ox = x + (w - (maxx - minx) as f32 * k) / 2.0;
        let oy = y + 32.0;
        s.arr.set((ox, oy, k, minx, miny));
        let panel_out = app.ui.card.output.clone().or_else(|| crate::wmc::active_output(app));
        let mut order: Vec<_> = rects.clone();
        order.sort_by_key(|r| r.0 == s.mon);
        for (i, r) in order {
            let m = &s.mons[i];
            let (mut rx, mut ry) = (ox + (r.0 - minx) as f32 * k, oy + (r.1 - miny) as f32 * k);
            if let Some((di, px, py, cx, cy)) = s.drag
                && di == i
            {
                rx += cx - px;
                ry += cy - py;
            }
            let (rw, rh) = (r.2 as f32 * k, r.3 as f32 * k);
            let on = i == s.mon;
            c.rect(rx, ry, rw, rh, if on { Rgba(t.accent.0 / 6, t.accent.1 / 6, t.accent.2 / 6, 255) } else { t.surface_2 });
            c.border(rx, ry, rw, rh, 0.0, if on { 2.0 } else { 1.0 }, if on && s.focus == Focus::Arrange { t.accent } else if on { t.muted } else { t.line_strong });
            let tw = rw - 16.0;
            let name = fit(c, &m.label, ui(t, t.fs_body, true), tw);
            c.text(rx + 8.0, ry + 14.0, &name, ui(t, t.fs_body, true), t.text);
            if rh > 44.0 {
                let l1 = fit(c, &format!("{}×{} @ {:.2}", m.w, m.h, m.hz), nf, tw);
                c.text(rx + 8.0, ry + 31.0, &l1, nf, t.muted);
            }
            if rh > 60.0 {
                let l2 = fit(c, &format!("scale {} · {}", num_str(m.scale, false), m.name.as_deref().unwrap_or("")), nf, tw);
                c.text(rx + 8.0, ry + 46.0, &l2, nf, t.muted);
            }
            if rh > 76.0 && m.name.is_some() && m.name == panel_out {
                c.text(rx + 8.0, ry + rh - 10.0, "● panel", nf, t.active);
            }
            hits.push(rx, ry, rw, rh, Hit::SetupMon(i));
        }
    }
    // Monitors outside the arrangement.
    let mut cx = x + 20.0;
    let cy = y + h - 18.0;
    for i in rest {
        let m = &s.mons[i];
        let why = if !m.connected() { "not connected" } else if m.disabled { "off" } else { "mirroring" };
        let txt = format!("{} · {why}", m.label);
        let tw = c.measure(&txt, sf) + 16.0;
        let on = i == s.mon;
        c.border(cx, cy - 10.0, tw, 20.0, 0.0, 1.0, if on { t.accent } else { t.line });
        c.text(cx + 8.0, cy, &txt, sf, if on { t.text } else { t.faint });
        hits.push(cx, cy - 10.0, tw, 20.0, Hit::SetupMon(i));
        cx += tw + 8.0;
    }
}

/// The page setup opens on next (the welcome toast opens System).
/// Whether `nav` names a setup page.
pub fn has_page(nav: &str) -> bool {
    !nav.is_empty() && NAV.iter().any(|n| n.id == nav)
}

pub fn preselect(app: &mut App, nav: &str) {
    if let Some(i) = NAV.iter().position(|n| n.id == nav) {
        let s = &mut app.ui.setup;
        s.nav = i;
        s.sel = 0;
        s.focus = Focus::List;
    }
}

/// Entering setup (the panel switched to the mode).
pub fn enter(app: &mut App) {
    crate::setup_keys::closed(app);
    crate::setup_lists::closed(app);
    crate::setup_anim::closed(app);
    crate::setup_wm::closed(app);
    load(app);
    let id = NAV[app.ui.setup.nav].id;
    crate::setup_lists::load(app, id);
    crate::setup_system::load(app, id);
    crate::setup_device::load(app, id);
    crate::setup_apps::load(app, id);
    crate::setup_keyboard::load(app, id);
    crate::setup_time::load(app, id);
    crate::setup_updates::load(app, id);
    let s = &mut app.ui.setup;
    s.edit = None;
    s.focus = Focus::List;
}

// ---------------------------------------------------------------------------------------------
// Rows and values

fn query(app: &App) -> String {
    // While a key is typed the field holds it, not a filter.
    if crate::palette::secret_open(app) {
        return String::new();
    }
    app.ui.pal.open.as_ref().map(|p| p.query.trim().to_lowercase()).unwrap_or_default()
}

/// Search words of luneo's own pages (their settings aren't Hyprland options, so the filter over
/// all settings can't find them): the navigation marks a matching page, Enter opens it.
const PAGE_WORDS: [(&str, &str); 15] = [
    ("monitors", "monitor display screen resolution mode scale rotate mirror refresh hdr vrr"),
    ("keys", "keys binds bindings shortcuts hotkeys keyboard"),
    ("rules", "window rules layer float opacity"),
    ("workspaces", "workspace workspaces"),
    ("desktop", "desktop workspaces lid hot corners copy paste universal split"),
    ("idle", "idle screensaver saver screen lock sleep suspend hibernate displays off dpms timeout bildschirmschoner"),
    ("dictation", "dictation dictate speech voice microphone mic whisper speak diktat sprache"),
    ("ai", "ai model models provider providers llm ollama llama anthropic openai gemini mistral openrouter claude key api ki modell"),
    ("whatsapp", "whatsapp chats messages link qr messenger nachrichten"),
    ("battery", "battery charge limit threshold power"),
    ("fingerprint", "fingerprint fprint finger enroll"),
    ("updates", "updates update upgrade pacman packages aur yay paru restart reboot aktualisierung"),
    ("wmlook", "luneo-wm gaps gap rounding corners dim modal dialog fade look"),
    ("wmrules", "luneo-wm window rules app_id title island output fullscreen floating size"),
    ("wminput", "luneo-wm input touchpad tap click clickfinger natural scrolling scroll speed pointer mouse acceleration left-handed key repeat"),
];

/// NAV indices of pages whose label or search words hold every word of `q` (empty `q`: none).
fn page_hits_for(app: &App, q: &str) -> Vec<usize> {
    let mut v = page_hits(q);
    v.retain(|&i| !na_here(app, NAV[i].id));
    v
}

fn page_hits(q: &str) -> Vec<usize> {
    let words: Vec<&str> = q.split_whitespace().collect();
    if words.is_empty() {
        return Vec::new();
    }
    (0..NAV.len())
        .filter(|&i| !NAV[i].hypr)
        .filter(|&i| {
            let extra = PAGE_WORDS.iter().find(|(id, _)| *id == NAV[i].id).map_or("", |(_, w)| w);
            let hay = format!("{} {} {extra}", NAV[i].label, NAV[i].id).to_lowercase();
            words.iter().all(|w| hay.split_whitespace().any(|h| h.starts_with(w)))
        })
        .collect()
}

/// The rows of luneo's own pages as search entries.
fn link_opts(app: &App) -> Vec<Opt> {
    let mut v = Vec::new();
    for n in NAV.iter().filter(|n| !n.hypr && !na_here(app, n.id)) {
        let rows = match n.id {
            id if crate::setup_desktop::PAGES.contains(&id) => crate::setup_desktop::search(app, id),
            "idle" => crate::setup_idle::search(app),
            "dictation" => crate::setup_dictate::search(app),
            "whatsapp" => crate::setup_whatsapp::search(app),
            "ai" => crate::setup_ai::search(app),
            "battery" | "fingerprint" => crate::setup_device::search(app, n.id),
            "apps" => crate::setup_apps::search(app),
            "keyboard" => crate::setup_keyboard::search(app),
            "time" => crate::setup_time::search(app),
            "updates" => crate::setup_updates::search(app),
            "animations" => crate::setup_anim::search(app),
            id if crate::setup_wm::PAGES.contains(&id) => crate::setup_wm::search(app, id),
            _ => continue,
        };
        v.extend(rows.into_iter().filter(|r| !r.label.is_empty()).map(|r| Opt {
            name: String::new(),
            desc: r.what,
            def: Json::Null,
            cur: Json::Null,
            min: None,
            max: None,
            kind: Kind::Link(r.row),
            nav: n.id,
            sub: String::new(),
            label: r.label,
            mon: None,
        }));
    }
    v
}

/// Opens the page of a search hit on one of luneo's own pages, on its row.
fn open_link(app: &mut App, nav: &str, row: usize) {
    let Some(i) = NAV.iter().position(|n| n.id == nav) else { return };
    open_page(app, i);
    app.ui.setup.opts.retain(|o| !matches!(o.kind, Kind::Link(_)));
    match nav {
        id if crate::setup_desktop::PAGES.contains(&id) => crate::setup_desktop::select(app, row),
        "idle" => crate::setup_idle::select(app, row),
        "dictation" => crate::setup_dictate::select(app, row),
        "whatsapp" => crate::setup_whatsapp::select(app, row),
        "ai" => crate::setup_ai::select(app, row),
        "battery" | "fingerprint" => crate::setup_device::select(app, row),
        "apps" => crate::setup_apps::select(app, row),
        "keyboard" => crate::setup_keyboard::select(app, row),
        "time" => crate::setup_time::select(app, row),
        "updates" => crate::setup_updates::select(app, row),
        "animations" => crate::setup_anim::select(app, row),
        id if crate::setup_wm::PAGES.contains(&id) => crate::setup_wm::select(app, id, row),
        _ => {}
    }
}

/// Opens page `i` (navigation click, Enter on a page found by the filter): the filter clears.
fn open_page(app: &mut App, i: usize) {
    crate::setup_keys::closed(app);
    let s = &mut app.ui.setup;
    if NAV[i].id == "keys" {
        s.keys_reset();
    }
    s.lists.reset_view();
    s.anim.reset_view();
    s.wm.reset_view();
    s.desktop.reset_view();
    s.idle.reset_view();
    s.dictate.reset_view();
    s.whatsapp.reset_view();
    s.ai.reset_view();
    s.system.reset_view();
    s.updates.reset_view();
    s.nav = i;
    s.sel = 0;
    s.scroll.set(0);
    s.focus = Focus::List;
    s.edit = None;
    if let Some(p) = app.ui.pal.open.as_mut() {
        p.query.clear();
        p.cursor = 0;
    }
    crate::setup_system::load(app, NAV[i].id);
    crate::setup_device::load(app, NAV[i].id);
    crate::setup_apps::load(app, NAV[i].id);
    crate::setup_keyboard::load(app, NAV[i].id);
    crate::setup_time::load(app, NAV[i].id);
    crate::setup_updates::load(app, NAV[i].id);
}

/// Indices of the shown options.
fn rows(app: &App) -> Vec<usize> {
    let s = &app.ui.setup;
    let q = query(app);
    if !q.is_empty() {
        let words: Vec<&str> = q.split_whitespace().collect();
        return (0..s.opts.len())
            .filter(|&i| {
                let o = &s.opts[i];
                let hay = format!("{} {} {} {}", o.label, o.name, o.desc, o.sub).to_lowercase();
                words.iter().all(|w| hay.contains(w))
            })
            .collect();
    }
    let id = NAV[s.nav].id;
    (0..s.opts.len()).filter(|&i| s.opts[i].nav == id).collect()
}

/// The user's value in luneo.toml, if set.
fn user_value<'a>(app: &'a App, o: &Opt) -> Option<&'a toml::Value> {
    let mut cur = app.core.config.hypr.get(o.name.split([':', '.']).next()?)?;
    for p in o.name.split([':', '.']).skip(1) {
        cur = cur.as_table()?.get(p)?;
    }
    Some(cur)
}

fn defaults_value(o: &Opt) -> Option<toml::Value> {
    // Compiled-in defaults: parse once, not on every paint.
    static DEFAULTS: std::sync::OnceLock<Option<toml::Table>> = std::sync::OnceLock::new();
    let d = DEFAULTS.get_or_init(|| crate::hyprconf::merged(&toml::Table::new()).ok()).as_ref()?;
    let mut cur = d.get(o.name.split([':', '.']).next()?)?.clone();
    for p in o.name.split([':', '.']).skip(1) {
        cur = cur.as_table()?.get(p)?.clone();
    }
    Some(cur)
}

/// AARRGGBB tokens → RGBA.
fn parse_colours(s: &str) -> (Vec<[u8; 4]>, i64) {
    let mut stops = Vec::new();
    let mut angle = 0;
    for t in s.split_whitespace() {
        if let Some(a) = t.strip_suffix("deg") {
            angle = a.parse::<f64>().map(|a| a as i64).unwrap_or(0);
        } else if t.len() == 8
            && let Ok(v) = u32::from_str_radix(t, 16)
        {
            stops.push([(v >> 16) as u8, (v >> 8) as u8, v as u8, (v >> 24) as u8]);
        }
    }
    (stops, angle)
}

fn rgba(c: [u8; 4]) -> Rgba {
    Rgba(c[0], c[1], c[2], c[3])
}

fn hex6(c: [u8; 4]) -> String {
    format!("{:02x}{:02x}{:02x}", c[0], c[1], c[2])
}

/// The colour value Hyprland reports now (theme-owned ones: what the theme set).
fn colour_now(o: &Opt) -> (Vec<[u8; 4]>, i64) {
    let (mut s, a) = parse_colours(o.cur.as_str().unwrap_or(""));
    if s.is_empty() {
        s.push([0, 0, 0, 255]);
    }
    (s, a)
}

fn num_str(v: f64, int: bool) -> String {
    if int {
        format!("{}", v.round() as i64)
    } else {
        let s = format!("{v:.3}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

/// Short text for a value (descriptions format).
fn same(a: &Json, b: &Json) -> bool {
    match (a.as_f64(), b.as_f64()) {
        (Some(x), Some(y)) => (x - y).abs() < 1e-3,
        _ => a == b,
    }
}

fn show(o: &Opt, v: &Json) -> String {
    match (&o.kind, v) {
        (Kind::Pick(items, _), v) => items.iter().find(|(_, x)| same(x, v)).map_or_else(
            || v.as_str().map_or(v.to_string(), str::to_string),
            |(l, _)| l.split("  (").next().unwrap_or(l).to_string(),
        ),
        (Kind::Bool, Json::Bool(b)) => if *b { "on" } else { "off" }.into(),
        (Kind::Enum(m), v) => {
            let i = v.as_i64().unwrap_or(0);
            m.iter().find(|e| e.1 == i).map_or(i.to_string(), |e| e.0.clone())
        }
        (Kind::Int | Kind::Float, v) => num_str(v.as_f64().unwrap_or(0.0), o.kind == Kind::Int),
        (Kind::Vec2, Json::Array(a)) => a.iter().map(|x| num_str(x.as_f64().unwrap_or(0.0), false)).collect::<Vec<_>>().join(" "),
        (_, Json::String(s)) if s == "[[EMPTY]]" || s.is_empty() => "empty".into(),
        (_, Json::String(s)) => s.clone(),
        (_, v) => v.to_string(),
    }
}

// ---------------------------------------------------------------------------------------------
// Changing values

/// Writes `value` (TOML-shaped JSON; None: back to luneo's default) for `o`.
fn set(app: &mut App, idx: usize, value: Option<Json>) {
    let Some(o) = app.ui.setup.opts.get(idx).cloned() else { return };
    if matches!(o.kind, Kind::Link(_)) {
        return;
    }
    if let Some(field) = o.mon {
        return set_mon(app, field, value);
    }
    let value = value.filter(|v| {
        let d = defaults_value(&o).map(|d| serde_json::to_value(d).unwrap_or(Json::Null));
        let same = match (&d, v) {
            (Some(Json::Number(a)), Json::Number(b)) => (a.as_f64().unwrap_or(0.0) - b.as_f64().unwrap_or(1.0)).abs() < 1e-9,
            (Some(d), v) => d == v,
            (None, _) => false,
        };
        !same
    });
    let call = match &value {
        Some(v) => luneo_proto::Call { name: "config.set".into(), params: json!({ "key": o.key(), "value": v }) },
        None => luneo_proto::Call { name: "config.unset".into(), params: json!({ "key": o.key() }) },
    };
    match crate::actions::run(app, call, false, false, true) {
        Ok(_) => {
            reload_values(app);
            match app.core.hyprconf.error.clone() {
                Some(e) => note(app, &e, true),
                None => note(app, "", false),
            }
        }
        Err(e) => note(app, &e.message, true),
    }
}

pub(crate) fn note(app: &mut App, msg: &str, err: bool) {
    if let Some(p) = app.ui.pal.open.as_mut() {
        p.set_note((!msg.is_empty()).then(|| (msg.to_string(), err)));
    }
}

/// Current values after a reload (cheap: one request).
fn reload_values(app: &mut App) {
    let Some(h) = app.core.hypr.as_ref() else { return };
    let Ok(Ok(Json::Array(d))) = h.request("j/descriptions").map(|r| serde_json::from_str::<Json>(&r)) else { return };
    let cur: std::collections::HashMap<&str, &Json> =
        d.iter().filter_map(|e| Some((e["name"].as_str()?, &e["current"]))).collect();
    for o in &mut app.ui.setup.opts {
        if let Some(v) = cur.get(o.name.as_str()) {
            o.cur = (*v).clone();
        }
    }
}

fn colour_toml(stops: &[[u8; 4]], angle: i64, gradient: bool) -> Json {
    let one = |c: &[u8; 4]| format!("rgba({:02x}{:02x}{:02x}{:02x})", c[0], c[1], c[2], c[3]);
    if !gradient || (stops.len() == 1 && angle == 0) {
        return Json::String(one(&stops[0]));
    }
    json!({ "colors": stops.iter().map(one).collect::<Vec<_>>(), "angle": angle })
}

/// Parses typed text into the TOML value for `o`.
fn parse_text(o: &Opt, text: &str) -> Result<Json, String> {
    let t = text.trim();
    let num = |s: &str| s.parse::<f64>().map_err(|_| format!("not a number: {s}"));
    match &o.kind {
        Kind::Int | Kind::Float => {
            let mut v = num(t)?;
            if let Some(lo) = o.min {
                v = v.max(lo);
            }
            if let Some(hi) = o.max {
                v = v.min(hi);
            }
            Ok(if o.kind == Kind::Int { json!(v.round() as i64) } else { json!(v) })
        }
        Kind::Gaps => {
            let p: Vec<i64> = t.split_whitespace().map(|s| s.parse::<i64>().map_err(|_| format!("not a number: {s}"))).collect::<Result<_, _>>()?;
            gaps_toml(&p)
        }
        Kind::Vec2 => {
            let p: Vec<f64> = t.split([' ', ',']).filter(|s| !s.is_empty()).map(num).collect::<Result<_, _>>()?;
            if p.len() != 2 {
                return Err("two numbers: x y".into());
            }
            Ok(json!(p))
        }
        Kind::Colour | Kind::Gradient => {
            let h = t.trim_start_matches('#');
            let v = u32::from_str_radix(h, 16).map_err(|_| "hex colour: rrggbb or rrggbbaa".to_string())?;
            let c = match h.len() {
                6 => [(v >> 16) as u8, (v >> 8) as u8, v as u8, 255],
                8 => [(v >> 24) as u8, (v >> 16) as u8, (v >> 8) as u8, v as u8],
                _ => return Err("hex colour: rrggbb or rrggbbaa".into()),
            };
            Ok(colour_toml(&[c], 0, false))
        }
        _ => Ok(Json::String(t.to_string())),
    }
}

fn gaps_toml(p: &[i64]) -> Result<Json, String> {
    match p {
        [a] => Ok(json!(a)),
        [a, b, c, d] if a == b && b == c && c == d => Ok(json!(a)),
        [a, b, c, d] => Ok(json!({ "top": a, "right": b, "bottom": c, "left": d })),
        _ => Err("one value or four: top right bottom left".into()),
    }
}

fn gaps_now(o: &Opt) -> Vec<i64> {
    o.cur.as_str().unwrap_or("0 0 0 0").split_whitespace().filter_map(|s| s.parse().ok()).collect()
}

/// ←→ on the selected option.
fn step(app: &mut App, idx: usize, dir: i64, big: bool) -> bool {
    let Some(o) = app.ui.setup.opts.get(idx).cloned() else { return false };
    let v = match &o.kind {
        Kind::Link(_) => return false,
        Kind::Bool => json!(dir > 0),
        Kind::Int | Kind::Float => {
            let cur = o.cur.as_f64().unwrap_or(0.0);
            let range = match (o.min, o.max) {
                (Some(a), Some(b)) if b > a => b - a,
                _ => 0.0,
            };
            let unit = if o.kind == Kind::Int {
                if big { 10.0 } else { 1.0 }
            } else if range > 0.0 && range <= 2.0 {
                if big { 0.1 } else { 0.01 }
            } else if big {
                1.0
            } else {
                0.1
            };
            let mut n = cur + dir as f64 * unit;
            if let Some(lo) = o.min {
                n = n.max(lo);
            }
            if let Some(hi) = o.max {
                n = n.min(hi);
            }
            if o.kind == Kind::Int { json!(n.round() as i64) } else { json!((n * 1000.0).round() / 1000.0) }
        }
        Kind::Enum(m) => {
            let i = m.iter().position(|e| Some(e.1) == o.cur.as_i64()).unwrap_or(0) as i64;
            let j = (i + dir).rem_euclid(m.len() as i64) as usize;
            json!(m[j].1)
        }
        Kind::Choice(c) => {
            let i = c.iter().position(|e| Some(e.as_str()) == o.cur.as_str()).unwrap_or(0) as i64;
            let j = (i + dir).rem_euclid(c.len() as i64) as usize;
            json!(c[j])
        }
        Kind::Gaps => {
            let g = gaps_now(&o);
            let base = g.first().copied().unwrap_or(0);
            json!((base + dir * if big { 10 } else { 1 }).max(0))
        }
        Kind::Pick(_, false) => return true,
        Kind::Pick(items, true) => {
            let i = items.iter().position(|(_, x)| same(x, &o.cur)).unwrap_or(0) as i64;
            let j = (i + dir).rem_euclid(items.len() as i64) as usize;
            items[j].1.clone()
        }
        _ => return false,
    };
    set(app, idx, Some(v));
    true
}

/// Enter on the selected option: toggle, or open its editor.
fn open_editor(app: &mut App, idx: usize) {
    let Some(o) = app.ui.setup.opts.get(idx).cloned() else { return };
    let edit = match &o.kind {
        Kind::Link(row) => {
            open_link(app, o.nav, *row);
            return;
        }
        Kind::Bool => {
            set(app, idx, Some(json!(!o.cur.as_bool().unwrap_or(false))));
            return;
        }
        Kind::Enum(m) => {
            let sel = m.iter().position(|e| Some(e.1) == o.cur.as_i64()).unwrap_or(0);
            Edit::Menu(m.iter().map(|(k, v)| (k.clone(), json!(v))).collect(), sel)
        }
        Kind::Choice(c) => {
            let sel = c.iter().position(|e| Some(e.as_str()) == o.cur.as_str()).unwrap_or(0);
            Edit::Menu(c.iter().map(|k| (if k.is_empty() { "(none)".into() } else { k.clone() }, json!(k))).collect(), sel)
        }
        Kind::Font => {
            let fams = font_families();
            let cur = o.cur.as_str().unwrap_or("");
            let sel = fams.iter().position(|f| f == cur).unwrap_or(0);
            Edit::Menu(fams.into_iter().map(|f| (f.clone(), json!(f))).collect(), sel)
        }
        Kind::Colour | Kind::Gradient => {
            let (stops, angle) = colour_now(&o);
            Edit::Colour(ColourEd {
                hex: hex6(stops[0]),
                stops,
                stop: 0,
                angle,
                field: 1,
                swatch: 0,
                button: 0,
                gradient: o.kind == Kind::Gradient,
            })
        }
        Kind::Gaps => Edit::Text(gaps_now(&o).iter().map(i64::to_string).collect::<Vec<_>>().join(" ")),
        Kind::Pick(items, _) => {
            let sel = items.iter().position(|(_, x)| same(x, &o.cur)).unwrap_or(0);
            Edit::Menu(items.clone(), sel)
        }
        _ if o.mon == Some("__rule") => return,
        _ => Edit::Text(match show(&o, &o.cur).as_str() {
            "empty" => String::new(),
            s => s.to_string(),
        }),
    };
    app.ui.setup.edit = Some(edit);
}

fn font_families() -> Vec<String> {
    let out = crate::spawn::command("fc-list").args([":", "family"]).output();
    let mut v: Vec<String> = out
        .map(|o| String::from_utf8_lossy(&o.stdout).lines().filter_map(|l| l.split(',').next()).map(str::to_string).collect())
        .unwrap_or_default();
    v.sort();
    v.dedup();
    v.retain(|f| !f.is_empty());
    v.insert(0, "monospace".into());
    v.insert(0, "sans-serif".into());
    v
}

/// Theme colours offered as swatches.
fn swatches(t: &Theme) -> [Rgba; 8] {
    [t.accent, t.text, t.muted, t.faint, t.warn, t.ok, t.active, t.surface]
}

// ---------------------------------------------------------------------------------------------
// Keys

/// Keys of the setup mode. False: not handled (typing goes to the search).
pub fn key(app: &mut App, k: &KeyIn) -> bool {
    if app.ui.setup.edit.is_some() {
        edit_key(app, k);
        return true;
    }
    if keys_page(app) && app.ui.setup.focus != Focus::Nav {
        let free = app.ui.setup.keys_form_closed();
        if free && matches!(k.sym, Keysym::Tab | Keysym::ISO_Left_Tab | Keysym::Left) {
            app.ui.setup.focus = Focus::Nav;
            return true;
        }
        return crate::setup_keys::key(app, k);
    }
    if desktop_page(app) && app.ui.setup.focus != Focus::Nav {
        let back = match k.sym {
            Keysym::Tab | Keysym::ISO_Left_Tab => true,
            Keysym::Left => !crate::setup_desktop::left(app),
            _ => return crate::setup_desktop::key(app, k),
        };
        if back {
            app.ui.setup.focus = Focus::Nav;
        }
        return true;
    }
    if idle_page(app) && app.ui.setup.focus != Focus::Nav {
        let back = match k.sym {
            Keysym::Tab | Keysym::ISO_Left_Tab => true,
            Keysym::Left => !crate::setup_idle::left(app),
            _ => return crate::setup_idle::key(app, k),
        };
        if back {
            app.ui.setup.focus = Focus::Nav;
        }
        return true;
    }
    if dictate_page(app) && app.ui.setup.focus != Focus::Nav {
        let back = match k.sym {
            Keysym::Tab | Keysym::ISO_Left_Tab => true,
            Keysym::Left => !crate::setup_dictate::left(app),
            _ => return crate::setup_dictate::key(app, k),
        };
        if back {
            app.ui.setup.focus = Focus::Nav;
        }
        return true;
    }
    if whatsapp_page(app) && app.ui.setup.focus != Focus::Nav {
        let back = match k.sym {
            Keysym::Tab | Keysym::ISO_Left_Tab | Keysym::Left => true,
            _ => return crate::setup_whatsapp::key(app, k),
        };
        if back {
            app.ui.setup.focus = Focus::Nav;
        }
        return true;
    }
    if ai_page(app) && app.ui.setup.focus != Focus::Nav {
        let back = match k.sym {
            Keysym::Tab | Keysym::ISO_Left_Tab => true,
            _ => return crate::setup_ai::key(app, k),
        };
        if back {
            app.ui.setup.focus = Focus::Nav;
        }
        return true;
    }
    if device_page(app) && app.ui.setup.focus != Focus::Nav {
        if matches!(k.sym, Keysym::Tab | Keysym::ISO_Left_Tab) {
            app.ui.setup.focus = Focus::Nav;
            return true;
        }
        return crate::setup_device::key(app, k);
    }
    if apps_page(app) && app.ui.setup.focus != Focus::Nav {
        if matches!(k.sym, Keysym::Tab | Keysym::ISO_Left_Tab) {
            app.ui.setup.focus = Focus::Nav;
            return true;
        }
        return crate::setup_apps::key(app, k);
    }
    if keyboard_page(app) && app.ui.setup.focus != Focus::Nav {
        let picking = crate::setup_keyboard::picking(app);
        if !picking && matches!(k.sym, Keysym::Tab | Keysym::ISO_Left_Tab) {
            app.ui.setup.focus = Focus::Nav;
            return true;
        }
        return crate::setup_keyboard::key(app, k);
    }
    if time_page(app) && app.ui.setup.focus != Focus::Nav {
        let picking = crate::setup_time::picking(app);
        if !picking && matches!(k.sym, Keysym::Tab | Keysym::ISO_Left_Tab) {
            app.ui.setup.focus = Focus::Nav;
            return true;
        }
        return crate::setup_time::key(app, k);
    }
    if system_page(app) && app.ui.setup.focus != Focus::Nav {
        if matches!(k.sym, Keysym::Tab | Keysym::ISO_Left_Tab | Keysym::Left) {
            app.ui.setup.focus = Focus::Nav;
            return true;
        }
        return crate::setup_system::key(app, k);
    }
    if updates_page(app) && app.ui.setup.focus != Focus::Nav {
        // ← changes the interval on its row; elsewhere it goes to the navigation.
        if matches!(k.sym, Keysym::Tab | Keysym::ISO_Left_Tab) || (k.sym == Keysym::Left && !crate::setup_updates::left(app)) {
            app.ui.setup.focus = Focus::Nav;
            return true;
        }
        return crate::setup_updates::key(app, k);
    }
    if anim_page(app) && app.ui.setup.focus != Focus::Nav {
        let back = match k.sym {
            Keysym::Tab | Keysym::ISO_Left_Tab => true,
            Keysym::Left => !crate::setup_anim::left(app, k),
            _ => return crate::setup_anim::key(app, k),
        };
        if back {
            app.ui.setup.focus = Focus::Nav;
        }
        return true;
    }
    if let Some(nav) = wm_page(app)
        && app.ui.setup.focus != Focus::Nav
    {
        let form = crate::setup_wm::form_open(app, nav);
        let back = match k.sym {
            Keysym::Tab | Keysym::ISO_Left_Tab if !form => true,
            Keysym::Left if !form => !crate::setup_wm::left(app, nav, k),
            _ => return crate::setup_wm::key(app, nav, k),
        };
        if back {
            app.ui.setup.focus = Focus::Nav;
        }
        return true;
    }
    if let Some(nav) = list_page(app)
        && app.ui.setup.focus != Focus::Nav
    {
        let free = app.ui.setup.lists.form_closed();
        // ← switches the rules tabs on the rules page; elsewhere it goes to the navigation.
        let left_nav = k.sym == Keysym::Left && !(nav == "rules" && app.ui.setup.lists.tab == 1);
        if free && (matches!(k.sym, Keysym::Tab | Keysym::ISO_Left_Tab) || left_nav) {
            app.ui.setup.focus = Focus::Nav;
            return true;
        }
        return crate::setup_lists::key(app, nav, k);
    }
    let list = rows(app);
    let searching = !query(app).is_empty() && !custom_page(app);
    let mon_page = NAV[app.ui.setup.nav].id == "monitors" && !searching;
    let s = &mut app.ui.setup;
    if searching {
        s.focus = Focus::List;
    }
    if mon_page && s.focus == Focus::Arrange {
        match k.sym {
            Keysym::Tab | Keysym::Return | Keysym::KP_Enter => {
                s.focus = Focus::List;
                s.sel = 0;
            }
            Keysym::ISO_Left_Tab => s.focus = Focus::Nav,
            Keysym::space => {
                let n = s.mons.len().max(1);
                let next = (s.mon + 1) % n;
                select_mon(app, next);
            }
            _ => return arrange_key(app, k),
        }
        return true;
    }
    match (s.focus, k.sym) {
        (_, Keysym::Tab | Keysym::ISO_Left_Tab) if !searching => {
            let fwd = k.sym == Keysym::Tab;
            s.focus = match (s.focus, fwd, mon_page) {
                (Focus::Nav, true, true) | (Focus::List, false, true) => Focus::Arrange,
                (Focus::Nav, _, _) => Focus::List,
                _ => Focus::Nav,
            };
            s.sel = 0;
            s.scroll.set(0);
        }
        (Focus::Nav, Keysym::Right | Keysym::Return | Keysym::KP_Enter) if mon_page => s.focus = Focus::Arrange,
        (Focus::List, Keysym::Up) if mon_page && s.sel == 0 => s.focus = Focus::Arrange,
        (Focus::Nav, Keysym::Down | Keysym::Up) => {
            let d: i64 = if k.sym == Keysym::Down { 1 } else { -1 };
            let i = s.nav as i64 + d;
            if i >= 0 && (i as usize) < NAV.len() {
                if NAV[i as usize].id == "keys" {
                    s.keys_reset();
                }
                s.lists.reset_view();
                s.anim.reset_view();
                s.wm.reset_view();
                s.desktop.reset_view();
                s.idle.reset_view();
                s.dictate.reset_view();
                s.whatsapp.reset_view();
                s.ai.reset_view();
                s.system.reset_view();
                s.updates.reset_view();
                s.nav = i as usize;
                s.sel = 0;
                s.scroll.set(0);
                let id = NAV[i as usize].id;
                crate::setup_lists::load(app, id);
                crate::setup_system::load(app, id);
                crate::setup_device::load(app, id);
                crate::setup_apps::load(app, id);
                crate::setup_keyboard::load(app, id);
                crate::setup_time::load(app, id);
                crate::setup_updates::load(app, id);
                return true;
            }
        }
        (Focus::Nav, Keysym::Right | Keysym::Return | Keysym::KP_Enter) => {
            s.focus = Focus::List;
            s.sel = 0;
        }
        (Focus::List, Keysym::Down) => s.sel = (s.sel + 1).min(list.len().saturating_sub(1)),
        (Focus::List, Keysym::Up) => s.sel = s.sel.saturating_sub(1),
        (Focus::List, Keysym::Page_Down) => s.sel = (s.sel + s.rows_vis.get().max(1)).min(list.len().saturating_sub(1)),
        (Focus::List, Keysym::Page_Up) => s.sel = s.sel.saturating_sub(s.rows_vis.get().max(1)),
        (Focus::List, Keysym::Left | Keysym::Right) => {
            let Some(&idx) = list.get(s.sel) else { return true };
            let dir = if k.sym == Keysym::Right { 1 } else { -1 };
            if !step(app, idx, dir, k.shift) && k.sym == Keysym::Left && !searching {
                app.ui.setup.focus = Focus::Nav;
            }
        }
        (Focus::List, Keysym::space) => {
            let Some(&idx) = list.get(s.sel) else { return true };
            if s.opts[idx].kind == Kind::Bool {
                open_editor(app, idx);
            } else {
                return false;
            }
        }
        (Focus::List, Keysym::Return | Keysym::KP_Enter) => {
            if let Some(&idx) = list.get(s.sel) {
                open_editor(app, idx);
            } else if searching && let Some(&i) = page_hits_for(app, &query(app)).first() {
                open_page(app, i);
            }
        }
        (Focus::List, Keysym::Delete) => {
            if let Some(&idx) = list.get(s.sel) {
                set(app, idx, None);
            }
        }
        _ => return false,
    }
    true
}

fn selected_idx(app: &App) -> Option<usize> {
    rows(app).get(app.ui.setup.sel).copied()
}

fn edit_key(app: &mut App, k: &KeyIn) {
    let Some(idx) = selected_idx(app) else {
        app.ui.setup.edit = None;
        return;
    };
    let Some(edit) = app.ui.setup.edit.take() else { return };
    let o = app.ui.setup.opts[idx].clone();
    let typed = k.text.as_deref().filter(|t| !t.is_empty() && !t.chars().any(char::is_control) && !k.ctrl && !k.alt);
    match edit {
        Edit::Text(mut buf) => match k.sym {
            Keysym::Escape => {}
            Keysym::Return | Keysym::KP_Enter => match parse_text(&o, &buf) {
                Ok(v) => set(app, idx, Some(v)),
                Err(e) => {
                    note(app, &e, true);
                    app.ui.setup.edit = Some(Edit::Text(buf));
                }
            },
            Keysym::BackSpace => {
                buf.pop();
                app.ui.setup.edit = Some(Edit::Text(buf));
            }
            Keysym::u if k.ctrl => app.ui.setup.edit = Some(Edit::Text(String::new())),
            _ => {
                if let Some(t) = typed {
                    buf.push_str(t);
                }
                app.ui.setup.edit = Some(Edit::Text(buf));
            }
        },
        Edit::Menu(items, mut sel) => match k.sym {
            Keysym::Escape => {}
            Keysym::Down => {
                sel = (sel + 1).min(items.len().saturating_sub(1));
                app.ui.setup.edit = Some(Edit::Menu(items, sel));
            }
            Keysym::Up => {
                sel = sel.saturating_sub(1);
                app.ui.setup.edit = Some(Edit::Menu(items, sel));
            }
            Keysym::Page_Down | Keysym::Page_Up => {
                sel = if k.sym == Keysym::Page_Down { (sel + 10).min(items.len().saturating_sub(1)) } else { sel.saturating_sub(10) };
                app.ui.setup.edit = Some(Edit::Menu(items, sel));
            }
            Keysym::Return | Keysym::KP_Enter => {
                if let Some((_, v)) = items.get(sel) {
                    set(app, idx, Some(v.clone()));
                }
            }
            _ => {
                // Typing jumps to the first entry starting with the letter.
                if let Some(t) = typed.map(str::to_lowercase)
                    && let Some(j) = items.iter().position(|(l, _)| l.to_lowercase().starts_with(&t))
                {
                    sel = j;
                }
                app.ui.setup.edit = Some(Edit::Menu(items, sel));
            }
        },
        Edit::Colour(mut ed) => {
            let keep = colour_key(app, idx, &mut ed, k, typed);
            if keep {
                app.ui.setup.edit = Some(Edit::Colour(ed));
            }
        }
    }
}

/// Keys of the colour editor; false: it closes.
fn colour_key(app: &mut App, idx: usize, ed: &mut ColourEd, k: &KeyIn, typed: Option<&str>) -> bool {
    let last_field = 5;
    let dir: i64 = match k.sym {
        Keysym::Right => 1,
        Keysym::Left => -1,
        _ => 0,
    };
    let sync_hex = |ed: &mut ColourEd| ed.hex = hex6(ed.stops[ed.stop]);
    match k.sym {
        Keysym::Escape => return false,
        Keysym::Down | Keysym::Tab => {
            ed.field = (ed.field + 1).min(last_field);
            if ed.field == 3 && !ed.gradient {
                ed.field = 4;
            }
            if ed.field == 0 && !ed.gradient {
                ed.field = 1;
            }
        }
        Keysym::Up | Keysym::ISO_Left_Tab => {
            ed.field = ed.field.saturating_sub(1);
            if ed.field == 3 && !ed.gradient {
                ed.field = 2;
            }
            if ed.field == 0 && !ed.gradient {
                ed.field = 1;
            }
        }
        Keysym::Return | Keysym::KP_Enter => match ed.field {
            4 => {
                let c = swatches(&app.theme)[ed.swatch];
                ed.stops[ed.stop] = [c.0, c.1, c.2, ed.stops[ed.stop][3]];
                sync_hex(ed);
            }
            5 if ed.button == 0 && ed.gradient && ed.stops.len() < 8 => {
                let c = *ed.stops.last().expect("stop");
                ed.stops.push(c);
                ed.stop = ed.stops.len() - 1;
                sync_hex(ed);
            }
            5 if ed.button == 1 && ed.stops.len() > 1 => {
                ed.stops.remove(ed.stop);
                ed.stop = ed.stop.min(ed.stops.len() - 1);
                sync_hex(ed);
            }
            5 if ed.button == 2 => {
                pick(app, idx, ed.clone());
                return false;
            }
            _ => {
                let v = colour_toml(&ed.stops, ed.angle, ed.gradient);
                set(app, idx, Some(v));
                return false;
            }
        },
        _ if dir != 0 => match ed.field {
            0 => {
                ed.stop = (ed.stop as i64 + dir).clamp(0, ed.stops.len() as i64 - 1) as usize;
                sync_hex(ed);
            }
            1 => {}
            2 => {
                let a = &mut ed.stops[ed.stop][3];
                *a = (*a as i64 + dir * if k.shift { 64 } else { 13 }).clamp(0, 255) as u8;
            }
            3 => ed.angle = (ed.angle + dir * if k.shift { 45 } else { 15 }).rem_euclid(360),
            4 => ed.swatch = (ed.swatch as i64 + dir).clamp(0, 7) as usize,
            _ => ed.button = (ed.button as i64 + dir).clamp(0, 2) as usize,
        },
        Keysym::BackSpace if ed.field == 1 => {
            ed.hex.pop();
        }
        _ => {
            if ed.field == 1
                && let Some(t) = typed
            {
                for ch in t.chars().filter(char::is_ascii_hexdigit) {
                    if ed.hex.len() < 6 {
                        ed.hex.push(ch.to_ascii_lowercase());
                    }
                }
                if ed.hex.len() == 6
                    && let Ok(v) = u32::from_str_radix(&ed.hex, 16)
                {
                    let a = ed.stops[ed.stop][3];
                    ed.stops[ed.stop] = [(v >> 16) as u8, (v >> 8) as u8, v as u8, a];
                }
            }
        }
    }
    true
}

/// Closes the panel and starts the screen colour picker for the open colour editor's stop.
fn pick(app: &mut App, idx: usize, ed: ColourEd) {
    let name = app.ui.setup.opts[idx].name.clone();
    app.ui.setup.picking = Some(name.clone());
    crate::palette::close(app);
    let res = crate::capture::start(app, crate::capture::Mode::Color, crate::capture::Target::Select, 0);
    if let Err(e) = res {
        app.ui.setup.picking = None;
        eprintln!("luneod: setup colour pick: {e}");
        return;
    }
    app.cap.on_color = Some(Box::new(move |app: &mut App, c: [u8; 3]| {
        app.ui.setup.picking = None;
        let mut ed = ed;
        let a = ed.stops[ed.stop][3];
        ed.stops[ed.stop] = [c[0], c[1], c[2], a];
        if app.ui.setup.opts.get(idx).is_none_or(|o| o.name != name) {
            load(app);
        }
        let Some(i) = app.ui.setup.opts.iter().position(|o| o.name == name) else { return };
        let v = colour_toml(&ed.stops, ed.angle, ed.gradient);
        set(app, i, Some(v));
    }));
}

// ---------------------------------------------------------------------------------------------
// Mouse

pub fn click(app: &mut App, hit: &Hit, x: f32, y: f32) {
    if keys_page(app) && matches!(hit, Hit::SetupRow(_) | Hit::SetupField(_)) {
        app.ui.setup.focus = Focus::List;
        crate::setup_keys::click(app, hit);
        return;
    }
    if desktop_page(app) && matches!(hit, Hit::SetupRow(_) | Hit::SetupField(_)) {
        app.ui.setup.focus = Focus::List;
        crate::setup_desktop::click(app, hit);
        return;
    }
    if idle_page(app) && matches!(hit, Hit::SetupRow(_) | Hit::SetupField(_)) {
        app.ui.setup.focus = Focus::List;
        crate::setup_idle::click(app, hit);
        return;
    }
    if dictate_page(app) && matches!(hit, Hit::SetupRow(_) | Hit::SetupField(_)) {
        app.ui.setup.focus = Focus::List;
        crate::setup_dictate::click(app, hit);
        return;
    }
    if whatsapp_page(app) && matches!(hit, Hit::SetupRow(_) | Hit::SetupField(_)) {
        app.ui.setup.focus = Focus::List;
        crate::setup_whatsapp::click(app, hit);
        return;
    }
    if ai_page(app) && matches!(hit, Hit::SetupRow(_) | Hit::SetupField(_)) {
        app.ui.setup.focus = Focus::List;
        crate::setup_ai::click(app, hit);
        return;
    }
    if device_page(app) && matches!(hit, Hit::SetupRow(_) | Hit::SetupField(_)) {
        app.ui.setup.focus = Focus::List;
        crate::setup_device::click(app, hit);
        return;
    }
    if apps_page(app) && matches!(hit, Hit::SetupRow(_) | Hit::SetupField(_)) {
        app.ui.setup.focus = Focus::List;
        crate::setup_apps::click(app, hit);
        return;
    }
    if keyboard_page(app) && matches!(hit, Hit::SetupRow(_) | Hit::SetupField(_)) {
        app.ui.setup.focus = Focus::List;
        crate::setup_keyboard::click(app, hit);
        return;
    }
    if time_page(app) && matches!(hit, Hit::SetupRow(_) | Hit::SetupField(_)) {
        app.ui.setup.focus = Focus::List;
        crate::setup_time::click(app, hit);
        return;
    }
    if system_page(app) && matches!(hit, Hit::SetupRow(_)) {
        app.ui.setup.focus = Focus::List;
        crate::setup_system::click(app, hit);
        return;
    }
    if updates_page(app) && matches!(hit, Hit::SetupRow(_)) {
        app.ui.setup.focus = Focus::List;
        crate::setup_updates::click(app, hit);
        return;
    }
    if let Some(nav) = wm_page(app)
        && matches!(hit, Hit::SetupRow(_) | Hit::SetupField(_))
    {
        app.ui.setup.focus = Focus::List;
        crate::setup_wm::click(app, nav, hit);
        return;
    }
    if anim_page(app) && matches!(hit, Hit::SetupRow(_) | Hit::SetupField(_)) {
        app.ui.setup.focus = Focus::List;
        crate::setup_anim::click(app, hit);
        return;
    }
    if let Some(nav) = list_page(app)
        && matches!(hit, Hit::SetupRow(_) | Hit::SetupField(_))
    {
        app.ui.setup.focus = Focus::List;
        crate::setup_lists::click(app, nav, hit);
        return;
    }
    match *hit {
        Hit::SetupMon(i) => {
            select_mon(app, i);
            let s = &mut app.ui.setup;
            s.focus = Focus::Arrange;
            if s.mons.get(i).is_some_and(|m| m.placed()) {
                s.drag = Some((i, x, y, x, y));
            }
        }
        Hit::SetupNav(i) if i < NAV.len() => open_page(app, i),
        Hit::SetupRow(r) => {
            let s = &mut app.ui.setup;
            let again = s.sel == r && s.focus == Focus::List;
            s.sel = r;
            s.focus = Focus::List;
            s.edit = None;
            if again && let Some(&idx) = rows(app).get(r) {
                open_editor(app, idx);
            }
        }
        Hit::SetupBar(r, x0, w) => {
            let Some(&idx) = rows(app).get(r) else { return };
            let o = app.ui.setup.opts[idx].clone();
            app.ui.setup.sel = r;
            if let (Some(lo), Some(hi)) = (o.min, o.max) {
                let f = ((x - x0) / w).clamp(0.0, 1.0) as f64;
                let v = lo + f * (hi - lo);
                let v = if o.kind == Kind::Int { json!(v.round() as i64) } else { json!((v * 100.0).round() / 100.0) };
                set(app, idx, Some(v));
            }
        }
        Hit::SetupToggle(r) => {
            if let Some(&idx) = rows(app).get(r) {
                app.ui.setup.sel = r;
                open_editor(app, idx);
            }
        }
        Hit::SetupMenu(j) => {
            let Some(idx) = selected_idx(app) else { return };
            if let Some(Edit::Menu(items, _)) = app.ui.setup.edit.take()
                && let Some((_, v)) = items.get(j)
            {
                set(app, idx, Some(v.clone()));
            }
        }
        _ => {}
    }
}

/// Wheel over the list or an open menu.
pub fn scroll(app: &mut App, rows_delta: i64) {
    if keys_page(app) {
        return crate::setup_keys::scroll(app, rows_delta);
    }
    if list_page(app).is_some() {
        return crate::setup_lists::scroll(app, rows_delta);
    }
    if anim_page(app) {
        return crate::setup_anim::scroll(app, rows_delta);
    }
    if let Some(nav) = wm_page(app) {
        return crate::setup_wm::scroll(app, nav, rows_delta);
    }
    if desktop_page(app) {
        return crate::setup_desktop::scroll(app, rows_delta);
    }
    if idle_page(app) {
        return crate::setup_idle::scroll(app, rows_delta);
    }
    if dictate_page(app) {
        return crate::setup_dictate::scroll(app, rows_delta);
    }
    if whatsapp_page(app) {
        return crate::setup_whatsapp::scroll(app, rows_delta);
    }
    if ai_page(app) {
        return crate::setup_ai::scroll(app, rows_delta);
    }
    if system_page(app) {
        return crate::setup_system::scroll(app, rows_delta);
    }
    if updates_page(app) {
        return crate::setup_updates::scroll(app, rows_delta);
    }
    if device_page(app) {
        return crate::setup_device::scroll(app, rows_delta);
    }
    if apps_page(app) {
        return crate::setup_apps::scroll(app, rows_delta);
    }
    if keyboard_page(app) {
        return crate::setup_keyboard::scroll(app, rows_delta);
    }
    if time_page(app) {
        return crate::setup_time::scroll(app, rows_delta);
    }
    let s = &mut app.ui.setup;
    if let Some(Edit::Menu(items, sel)) = s.edit.as_mut() {
        *sel = (*sel as i64 + rows_delta).clamp(0, items.len() as i64 - 1) as usize;
        return;
    }
    let n = rows(app).len();
    let s = &mut app.ui.setup;
    s.sel = (s.sel as i64 + rows_delta).clamp(0, n.saturating_sub(1) as i64) as usize;
}

// ---------------------------------------------------------------------------------------------
// Paint

pub(crate) fn ui(t: &Theme, size: f32, strong: bool) -> Font {
    Font { family: t.font_ui, size, weight: if strong { t.weight_strong } else { 400 } }
}

pub(crate) fn num_font(t: &Theme, size: f32) -> Font {
    Font { family: t.font_num, size, weight: 400 }
}

pub(crate) fn upper(t: &Theme, s: &str) -> String {
    if t.label_upper { s.to_uppercase() } else { s.to_string() }
}

pub(crate) fn fit(c: &mut Canvas, s: &str, f: Font, w: f32) -> String {
    if c.measure(s, f) <= w {
        return s.to_string();
    }
    let mut out: String = s.to_string();
    while !out.is_empty() && c.measure(&(out.clone() + "…"), f) > w {
        out.pop();
    }
    out + "…"
}

pub(crate) fn selection(c: &mut Canvas, t: &Theme, x: f32, y: f32, w: f32, h: f32) {
    if t.selection_edge {
        c.rect(x, y, 2.0, h, t.accent);
        c.rect(x + 2.0, y, w - 2.0, h, t.surface_hi);
    } else {
        c.rrect(x + 6.0, y + 1.0, w - 12.0, h - 2.0, (t.radius * 0.7).min(8.0), t.surface_hi);
    }
}

/// Horizontal gradient strip (stops spread evenly).
fn gradient(c: &mut Canvas, x: f32, y: f32, w: f32, h: f32, stops: &[[u8; 4]]) {
    if stops.len() == 1 {
        c.rect(x, y, w, h, rgba(stops[0]));
        return;
    }
    let n = 48;
    for i in 0..n {
        let f = i as f32 / (n - 1) as f32 * (stops.len() - 1) as f32;
        let a = (f.floor() as usize).min(stops.len() - 2);
        let u = f - a as f32;
        let mix = |p: u8, q: u8| (p as f32 + (q as f32 - p as f32) * u).round() as u8;
        let (s, e) = (stops[a], stops[a + 1]);
        let col = Rgba(mix(s[0], e[0]), mix(s[1], e[1]), mix(s[2], e[2]), mix(s[3], e[3]));
        c.rect(x + w * i as f32 / n as f32, y, w / n as f32 + 0.5, h, col);
    }
}

/// The setup body in (x, y, w, h): navigation, list, detail strip and an open editor.
pub fn paint(c: &mut Canvas, t: &Theme, app: &App, x: f32, y: f32, w: f32, h: f32, hits: &mut Hits) {
    let s = &app.ui.setup;
    let searching = !query(app).is_empty() && !custom_page(app);
    let found_pages = if searching { page_hits_for(app, &query(app)) } else { Vec::new() };
    let (keys_changed, keys_total) = crate::setup_keys::counts(app);
    let list_counts: Vec<(&str, (usize, usize))> =
        ["rules", "workspaces", "autostart", "env"].iter().map(|id| (*id, crate::setup_lists::counts(app, id))).collect();
    let anim_counts = crate::setup_anim::counts(app);
    let idle_counts = crate::setup_idle::counts(app);
    let dictate_counts = crate::setup_dictate::counts(app);
    let whatsapp_counts = crate::setup_whatsapp::counts(app);
    let ai_counts = crate::setup_ai::counts(app);
    let system_counts = crate::setup_system::counts(app);
    let battery_counts = crate::setup_device::counts(app, "battery");
    let finger_counts = crate::setup_device::counts(app, "fingerprint");
    let apps_counts = crate::setup_apps::counts(app);
    let keyboard_counts = crate::setup_keyboard::counts(app);
    let time_counts = crate::setup_time::counts(app);
    let updates_counts = crate::setup_updates::counts(app);
    let list_count = |id: &str| {
        if id == "animations" {
            return Some(anim_counts);
        }
        if crate::setup_wm::PAGES.contains(&id) {
            return Some(crate::setup_wm::counts(app, id));
        }
        if crate::setup_desktop::PAGES.contains(&id) {
            return Some(crate::setup_desktop::counts(app, id));
        }
        if id == "idle" {
            return Some(idle_counts);
        }
        if id == "dictation" {
            return Some(dictate_counts);
        }
        if id == "whatsapp" {
            return Some(whatsapp_counts);
        }
        if id == "ai" {
            return Some(ai_counts);
        }
        if id == "system" {
            return Some(system_counts);
        }
        if id == "apps" {
            return Some(apps_counts);
        }
        if id == "keyboard" {
            return Some(keyboard_counts);
        }
        if id == "time" {
            return Some(time_counts);
        }
        if id == "updates" {
            return Some(updates_counts);
        }
        if id == "battery" {
            return Some(battery_counts);
        }
        if id == "fingerprint" {
            return Some(finger_counts);
        }
        list_counts.iter().find(|(i, _)| *i == id).map(|(_, c)| *c)
    };
    // Navigation.
    c.rect(x + NAV_W, y, t.border.max(1.0), h, t.line);
    let lf = ui(t, t.fs_label, false);
    let bf = ui(t, t.fs_body, false);
    let mut ny = y + 10.0;
    let counts = |id: &str| {
        if id == "monitors" {
            s.mons.iter().filter(|m| m.rule.is_some()).count()
        } else if id == "keys" {
            keys_changed
        } else if let Some((c, _)) = list_count(id) {
            c
        } else {
            s.opts.iter().filter(|o| o.nav == id && user_value(app, o).is_some()).count()
        }
    };
    let totals = |id: &str| match id {
        "monitors" => s.mons.len(),
        "keys" => keys_total,
        id if list_count(id).is_some() => list_count(id).map_or(0, |c| c.1),
        _ => s.opts.iter().filter(|o| o.nav == id).count(),
    };
    // Rows and topic headings shrink together when the card is too low for every entry.
    let topics = NAV.iter().filter(|n| !n.topic.is_empty()).count() as f32;
    let entries = NAV.len() as f32;
    let shrink = ((h - 16.0) / (entries * NAV_ROW + topics * TOPIC_H)).min(1.0);
    let nav_row = (NAV_ROW * shrink).max(16.0);
    let topic_h = (TOPIC_H * shrink).max(12.0);
    for (i, n) in NAV.iter().enumerate() {
        if !n.topic.is_empty() {
            c.text(x + 18.0, ny + topic_h / 2.0 + 2.0, &upper(t, n.topic), lf, t.faint);
            ny += topic_h;
        }
        let soon = false;
        let on = i == s.nav && !searching;
        if on {
            if s.focus == Focus::Nav { selection(c, t, x, ny, NAV_W, nav_row) } else { c.rect(x, ny, NAV_W, nav_row, t.surface_2) }
        }
        let cy = ny + nav_row / 2.0;
        let found = searching && found_pages.contains(&i);
        let na = na_here(app, n.id);
        let col = if soon || (na && !on) { t.faint } else if on { t.text } else if found { t.accent } else { t.muted };
        c.text(x + 18.0, cy, n.label, bf, col);
        let sf = num_font(t, t.fs_small);
        let right = x + NAV_W - 16.0;
        if soon {
            let tw = c.measure("coming", sf);
            c.text(right - tw, cy, "coming", sf, t.faint);
        } else if na {
            hits.push(x, ny, NAV_W, nav_row, Hit::SetupNav(i));
        } else {
            let ch = counts(n.id);
            let txt = if ch > 0 { format!("● {ch}") } else { totals(n.id).to_string() };
            let tw = c.measure(&txt, sf);
            c.text(right - tw, cy, &txt, sf, if ch > 0 { t.accent } else { t.faint });
            hits.push(x, ny, NAV_W, nav_row, Hit::SetupNav(i));
        }
        ny += nav_row;
    }

    // List (on the Monitors page under the arrangement).
    let lx = x + NAV_W + 1.0;
    let lw = w - NAV_W - 1.0;
    if let Some(e) = &s.error {
        c.text(lx + 20.0, y + 30.0, e, bf, t.warn);
        return;
    }
    if na_here(app, NAV[s.nav].id) && !searching {
        c.text(lx + 20.0, y + 30.0, "Hyprland session only", bf, t.muted);
        if let Some(hint) = wm_alternative(NAV[s.nav].id) {
            let sf = ui(t, t.fs_small, false);
            c.text(lx + 20.0, y + 54.0, hint, sf, t.faint);
        }
        return;
    }
    if keys_page(app) {
        crate::setup_keys::paint(c, t, app, lx, y, lw, h, hits);
        return;
    }
    if let Some(nav) = list_page(app) {
        crate::setup_lists::paint(c, t, app, nav, lx, y, lw, h, hits);
        return;
    }
    if anim_page(app) {
        crate::setup_anim::paint(c, t, app, lx, y, lw, h, hits);
        return;
    }
    if let Some(nav) = wm_page(app) {
        crate::setup_wm::paint(c, t, app, nav, lx, y, lw, h, hits);
        return;
    }
    if desktop_page(app) {
        crate::setup_desktop::paint(c, t, app, lx, y, lw, h, hits);
        return;
    }
    if idle_page(app) {
        crate::setup_idle::paint(c, t, app, lx, y, lw, h, hits);
        return;
    }
    if dictate_page(app) {
        crate::setup_dictate::paint(c, t, app, lx, y, lw, h, hits);
        return;
    }
    if whatsapp_page(app) {
        crate::setup_whatsapp::paint(c, t, app, lx, y, lw, h, hits);
        return;
    }
    if ai_page(app) {
        crate::setup_ai::paint(c, t, app, lx, y, lw, h, hits);
        return;
    }
    if system_page(app) {
        crate::setup_system::paint(c, t, app, lx, y, lw, h, hits);
        return;
    }
    if updates_page(app) {
        crate::setup_updates::paint(c, t, app, lx, y, lw, h, hits);
        return;
    }
    if device_page(app) {
        crate::setup_device::paint(c, t, app, lx, y, lw, h, hits);
        return;
    }
    if apps_page(app) {
        crate::setup_apps::paint(c, t, app, lx, y, lw, h, hits);
        return;
    }
    if keyboard_page(app) {
        crate::setup_keyboard::paint(c, t, app, lx, y, lw, h, hits);
        return;
    }
    if time_page(app) {
        crate::setup_time::paint(c, t, app, lx, y, lw, h, hits);
        return;
    }
    let full_h = h;
    let y0 = y;
    let mon_page = NAV[s.nav].id == "monitors" && !searching;
    if !mon_page && !searching && app.core.hypr.is_none() && crate::wmc::on(app) && rows(app).is_empty() {
        c.text(lx + 20.0, y + 30.0, "Hyprland settings: not used on luneo-wm", bf, t.muted);
        return;
    }
    if mon_page {
        paint_arrangement(c, t, app, lx, y, lw, ARR_H, hits);
    }
    let y = if mon_page { y + ARR_H } else { y };
    let list_h = full_h - DETAIL_H - (y - y0);
    let list = rows(app);
    let sel = s.sel.min(list.len().saturating_sub(1));
    // Rows with their sub-headings, laid out first to scroll the selection into view.
    let mut lines: Vec<(Option<String>, usize)> = Vec::new(); // (heading, row index)
    let mut last_sub: Option<String> = None;
    for (r, &idx) in list.iter().enumerate() {
        let o = &s.opts[idx];
        let sub = if searching {
            let nav = NAV.iter().find(|n| n.id == o.nav).map_or("", |n| n.label);
            if o.sub.is_empty() { nav.to_string() } else { format!("{nav} › {}", o.sub) }
        } else {
            o.sub.clone()
        };
        if !sub.is_empty() && last_sub.as_deref() != Some(&sub) {
            lines.push((Some(sub.clone()), r));
        }
        last_sub = Some(sub);
        lines.push((None, r));
    }
    let height = |l: &(Option<String>, usize)| if l.0.is_some() { SUB_H } else { ROW_H };
    if lines.is_empty() {
        s.scroll.set(0);
        if searching && let Some(&i) = page_hits_for(app, &query(app)).first() {
            c.text(lx + 20.0, y + 30.0, &format!("No Hyprland option matches · Enter opens {}", NAV[i].label), bf, t.muted);
            return;
        }
        let msg = if searching { "No setting matches" } else if s.opts.is_empty() { "Loading Hyprland's options failed" } else if mon_page { "No monitor" } else { "Nothing here yet" };
        c.text(lx + 20.0, y + 30.0, msg, bf, t.muted);
        return;
    }
    let sel_line = lines.iter().position(|l| l.0.is_none() && l.1 == sel).unwrap_or(0);
    let mut first = s.scroll.get().min(lines.len().saturating_sub(1));
    if sel_line < first {
        first = sel_line.saturating_sub(1);
    }
    loop {
        let used: f32 = lines[first..=sel_line.max(first)].iter().map(height).sum();
        if used + 12.0 <= list_h || first >= sel_line {
            break;
        }
        first += 1;
    }
    s.scroll.set(first);
    s.rows_vis.set(((list_h - 12.0) / ROW_H) as usize);
    let mut ry = y + 6.0;
    let mut sel_y = None;
    for l in &lines[first..] {
        if ry + height(l) > y + list_h - 4.0 {
            break;
        }
        match &l.0 {
            Some(sub) => {
                c.text(lx + 20.0, ry + SUB_H - 9.0, &upper(t, sub), lf, t.faint);
                ry += SUB_H;
            }
            None => {
                let r = l.1;
                let o = &s.opts[list[r]];
                let is_sel = r == sel && s.focus == Focus::List;
                if is_sel {
                    selection(c, t, lx, ry, lw, ROW_H);
                    sel_y = Some(ry);
                }
                paint_row(c, t, app, o, r, lx, ry, lw, is_sel, hits);
                ry += ROW_H;
            }
        }
    }
    if list.is_empty() {
        c.text(lx + 20.0, y + 30.0, if searching { "No setting matches" } else { "Nothing here yet" }, bf, t.muted);
    }

    // Detail strip.
    let dy = y + list_h;
    c.rect(lx, dy, lw, t.border.max(1.0), t.line);
    if let Some(&idx) = list.get(sel) {
        let o = &s.opts[idx];
        let user = changed(app, o);
        let right_w = 260.0;
        let df = ui(t, t.fs_body, false);
        let mf = num_font(t, t.fs_small);
        let desc = fit(c, &o.desc, df, lw - 40.0 - right_w);
        c.text(lx + 20.0, dy + 24.0, &desc, df, t.text);
        let mut meta = o.name.clone();
        if let (Some(a), Some(b)) = (o.min, o.max) {
            meta.push_str(&format!(" · {} – {}", num_str(a, o.kind == Kind::Int), num_str(b, o.kind == Kind::Int)));
        }
        if o.theme_owned() {
            meta.push_str(" · set by the theme, a theme switch sets it again");
        }
        if let Kind::Link(_) = o.kind {
            let label = NAV.iter().find(|n| n.id == o.nav).map_or("", |n| n.label);
            c.text(lx + 20.0, dy + 50.0, &format!("enter opens {label} on this setting"), mf, t.faint);
            return;
        }
        let meta = fit(c, &meta, mf, lw - 40.0 - right_w);
        c.text(lx + 20.0, dy + 50.0, &meta, mf, t.faint);
        let def = defaults_value(o)
            .map(|v| match v {
                toml::Value::String(s) => s,
                v => serde_json::to_value(&v).map(|j| j.to_string()).unwrap_or_default(),
            })
            .unwrap_or_else(|| show(o, &o.def));
        let d = fit(c, &format!("default {def}"), mf, right_w);
        let dw = c.measure(&d, mf);
        c.text(lx + lw - 20.0 - dw, dy + 24.0, &d, mf, t.muted);
        if user {
            let m = "● changed · del resets";
            let mw = c.measure(m, mf);
            c.text(lx + lw - 20.0 - mw, dy + 50.0, m, mf, t.accent);
        }
    }

    // Editor popover under the selected row.
    if let (Some(edit), Some(ry), Some(&idx)) = (&s.edit, sel_y, list.get(sel)) {
        paint_editor(c, t, &s.opts[idx], edit, lx, lw, ry + ROW_H + 4.0, y0, y + list_h, hits);
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_row(c: &mut Canvas, t: &Theme, app: &App, o: &Opt, r: usize, x: f32, y: f32, w: f32, sel: bool, hits: &mut Hits) {
    let cy = y + ROW_H / 2.0;
    hits.push(x, y, w, ROW_H, Hit::SetupRow(r));
    if changed(app, o) {
        c.rrect(x + 20.0, cy - 3.0, 6.0, 6.0, 3.0, t.accent);
    }
    let bf = ui(t, t.fs_body, sel);
    let nf = num_font(t, t.fs_body);
    let mut right = x + w - 20.0;
    // Value / editor preview.
    match &o.kind {
        Kind::Link(_) => {
            let sf = ui(t, t.fs_small, false);
            let lw = c.measure("open ›", sf);
            c.text(right - lw, cy, "open ›", sf, if sel { t.accent } else { t.muted });
            right -= lw + 12.0;
        }
        Kind::Bool => {
            let on = o.cur.as_bool().unwrap_or(false);
            let (tw, th) = (34.0, 16.0);
            let tx = right - tw;
            c.border(tx, cy - th / 2.0, tw, th, t.radius.min(8.0), 1.0, if on { t.accent } else { t.line_strong });
            let kx = if on { tx + tw - 13.0 } else { tx + 3.0 };
            c.rrect(kx, cy - 5.0, 10.0, 10.0, t.radius.min(5.0), if on { t.accent } else { t.muted });
            hits.push(tx - 4.0, y, tw + 8.0, ROW_H, Hit::SetupToggle(r));
            right = tx - 12.0;
        }
        Kind::Int | Kind::Float => {
            let v = o.cur.as_f64().unwrap_or(0.0);
            let s = num_str(v, o.kind == Kind::Int);
            let sw = c.measure(&s, nf).max(44.0);
            let w0 = c.measure(&s, nf);
            c.text(right - w0, cy, &s, nf, t.text);
            right -= sw + 10.0;
            if let (Some(lo), Some(hi)) = (o.min, o.max)
                && hi > lo
                && hi - lo < 1e6
            {
                let bw = 90.0;
                let f = ((v - lo) / (hi - lo)).clamp(0.0, 1.0) as f32;
                c.rect(right - bw, cy - 2.0, bw, 4.0, t.surface_hi);
                c.rect(right - bw, cy - 2.0, (bw * f).max(2.0), 4.0, if sel { t.accent } else { t.muted });
                hits.push(right - bw, y, bw, ROW_H, Hit::SetupBar(r, right - bw, bw));
                right -= bw + 12.0;
            }
        }
        Kind::Colour | Kind::Gradient => {
            let (stops, _) = colour_now(o);
            let txt = format!("{}{}", hex6(stops[0]), if stops.len() > 1 { format!(" +{}", stops.len() - 1) } else { String::new() });
            let tw = c.measure(&txt, nf);
            c.text(right - tw, cy, &txt, nf, t.muted);
            right -= tw + 10.0;
            gradient(c, right - 26.0, cy - 7.0, 26.0, 14.0, &stops);
            c.border(right - 26.0, cy - 7.0, 26.0, 14.0, 0.0, 1.0, t.line_strong);
            right -= 38.0;
            if o.theme_owned() {
                let sf = ui(t, t.fs_small, false);
                let lw = c.measure("theme", sf);
                c.text(right - lw, cy, "theme", sf, t.active);
                right -= lw + 12.0;
            }
        }
        Kind::Gaps => {
            let g = gaps_now(o);
            let all = g.iter().all(|v| Some(v) == g.first());
            let shown: Vec<String> = if all { vec![g.first().copied().unwrap_or(0).to_string()] } else { g.iter().map(i64::to_string).collect() };
            if all {
                let sf = ui(t, t.fs_small, false);
                let lw = c.measure("all sides", sf);
                c.text(right - lw, cy, "all sides", sf, t.faint);
                right -= lw + 10.0;
            }
            for v in shown.iter().rev() {
                let bw = c.measure(v, nf).max(14.0) + 10.0;
                c.border(right - bw, cy - 9.0, bw, 18.0, 0.0, 1.0, t.line);
                let vw = c.measure(v, nf);
                c.text(right - bw + (bw - vw) / 2.0, cy, v, nf, t.text);
                right -= bw + 4.0;
            }
            right -= 8.0;
        }
        Kind::Enum(_) | Kind::Choice(_) | Kind::Font | Kind::Pick(..) => {
            let v = show(o, &o.cur);
            let v = if v == "empty" { "default".to_string() } else { v };
            let af = ui(t, t.fs_body, false);
            let arrow = if matches!(o.kind, Kind::Font) { " ▾" } else { " ›" };
            let aw = c.measure(arrow, af);
            c.text(right - aw, cy, arrow, af, t.faint);
            right -= aw;
            let v = fit(c, &v, nf, 260.0);
            let vw = c.measure(&v, nf);
            c.text(right - vw, cy, &v, nf, t.text);
            right -= vw;
            if !matches!(o.kind, Kind::Font | Kind::Pick(_, false)) {
                let lw = c.measure("‹ ", af);
                c.text(right - lw, cy, "‹ ", af, t.faint);
                right -= lw;
            }
            right -= 12.0;
        }
        Kind::Vec2 | Kind::Text => {
            let v = show(o, &o.cur);
            let col = if v == "empty" { t.faint } else { t.muted };
            let v = fit(c, &v, nf, 300.0);
            let vw = c.measure(&v, nf);
            c.text(right - vw, cy, &v, nf, col);
            right -= vw + 12.0;
        }
    }
    let label = fit(c, &o.label, bf, right - x - 40.0);
    c.text(x + 36.0, cy, &label, bf, if sel { t.text } else { t.text });
}

#[allow(clippy::too_many_arguments)]
fn paint_editor(c: &mut Canvas, t: &Theme, o: &Opt, edit: &Edit, lx: f32, lw: f32, top: f32, min_y: f32, max_y: f32, hits: &mut Hits) {
    let bf = ui(t, t.fs_body, false);
    let nf = num_font(t, t.fs_body);
    let lf = ui(t, t.fs_label, false);
    let pw = 380.0;
    let px = lx + lw - 20.0 - pw;
    let panel_box = |c: &mut Canvas, y: f32, h: f32| {
        c.shadow(px, y, pw, h, t.radius.min(10.0), 24.0, Rgba(0, 0, 0, 150));
        c.rrect(px, y, pw, h, t.radius.min(10.0), t.surface_2);
        c.border(px, y, pw, h, t.radius.min(10.0), 1.0, t.accent);
    };
    let place = |h: f32| if top + h <= max_y { top } else { (top - ROW_H - 8.0 - h).max(min_y + 4.0) };
    match edit {
        Edit::Text(buf) => {
            let h = 62.0;
            let y = place(h);
            panel_box(c, y, h);
            c.text(px + 14.0, y + 16.0, &upper(t, &o.label), lf, t.muted);
            c.border(px + 12.0, y + 28.0, pw - 24.0, 24.0, 0.0, 1.0, t.accent);
            let shown = fit(c, buf, nf, pw - 44.0);
            let tw = c.text(px + 20.0, y + 40.0, &shown, nf, t.text);
            c.rect(px + 21.0 + tw, y + 32.0, 2.0, 16.0, t.accent);
        }
        Edit::Menu(items, sel) => {
            let vis = items.len().min(10);
            let h = vis as f32 * 26.0 + 10.0;
            let y = place(h);
            panel_box(c, y, h);
            let start = sel.saturating_sub(vis / 2).min(items.len().saturating_sub(vis));
            for (k, (label, _)) in items.iter().enumerate().skip(start).take(vis) {
                let ry = y + 5.0 + (k - start) as f32 * 26.0;
                if k == *sel {
                    c.rect(px + 1.0, ry, pw - 2.0, 26.0, t.surface_hi);
                }
                let l = fit(c, label, bf, pw - 28.0);
                c.text(px + 14.0, ry + 13.0, &l, bf, if k == *sel { t.text } else { t.muted });
                hits.push(px, ry, pw, 26.0, Hit::SetupMenu(k));
            }
        }
        Edit::Colour(ed) => {
            let h = 172.0 + if ed.gradient { 22.0 } else { 0.0 } + if o.theme_owned() { 18.0 } else { 0.0 };
            let y = place(h);
            panel_box(c, y, h);
            let mut yy = y + 16.0;
            c.text(px + 14.0, yy, &upper(t, &o.label), lf, t.muted);
            yy += 14.0;
            if o.theme_owned() {
                let sf = ui(t, t.fs_small, false);
                let l = fit(c, "Theme colour · the next theme switch resets it", sf, pw - 28.0);
                c.text(px + 14.0, yy + 4.0, &l, sf, t.active);
                yy += 18.0;
            }
            // Gradient bar + stop markers.
            gradient(c, px + 14.0, yy, pw - 28.0, 20.0, &ed.stops);
            c.border(px + 14.0, yy, pw - 28.0, 20.0, 0.0, 1.0, t.line_strong);
            yy += 24.0;
            if ed.gradient {
                let n = ed.stops.len();
                for (i, s) in ed.stops.iter().enumerate() {
                    let fx = if n > 1 { i as f32 / (n - 1) as f32 } else { 0.0 };
                    let mx = px + 14.0 + fx * (pw - 40.0);
                    c.rect(mx, yy, 12.0, 12.0, rgba(*s));
                    let on = i == ed.stop;
                    c.border(mx, yy, 12.0, 12.0, 0.0, 2.0, if on && ed.field == 0 { t.accent } else if on { t.text } else { t.line_strong });
                }
                yy += 22.0;
            }
            let field = |c: &mut Canvas, x: f32, y: f32, w: f32, txt: &str, on: bool| {
                c.border(x, y - 11.0, w, 22.0, 0.0, 1.0, if on { t.accent } else { t.line_strong });
                c.text(x + 8.0, y, txt, nf, t.text);
            };
            let kf = ui(t, t.fs_small, false);
            c.text(px + 14.0, yy + 8.0, &format!("Stop {}", ed.stop + 1), kf, t.muted);
            field(c, px + 80.0, yy + 8.0, 120.0, &format!("#{}", ed.hex), ed.field == 1);
            if ed.gradient {
                c.text(px + 214.0, yy + 8.0, "angle", kf, t.muted);
                field(c, px + 262.0, yy + 8.0, 70.0, &format!("{}°", ed.angle), ed.field == 3);
            }
            yy += 32.0;
            c.text(px + 14.0, yy, "Opacity", kf, t.muted);
            let a = ed.stops[ed.stop][3];
            let (bx, bw) = (px + 80.0, pw - 150.0);
            c.rect(bx, yy - 4.0, bw, 8.0, t.surface_hi);
            c.rect(bx, yy - 4.0, bw * a as f32 / 255.0, 8.0, if ed.field == 2 { t.accent } else { t.muted });
            c.text(bx + bw + 12.0, yy, &format!("{}%", (a as f32 / 2.55).round()), nf, t.text);
            yy += 26.0;
            c.text(px + 14.0, yy, "Theme", kf, t.muted);
            for (i, col) in swatches(t).iter().enumerate() {
                let sx = px + 80.0 + i as f32 * 28.0;
                c.rect(sx, yy - 10.0, 20.0, 20.0, *col);
                let on = ed.field == 4 && ed.swatch == i;
                c.border(sx - 2.0, yy - 12.0, 24.0, 24.0, 0.0, if on { 2.0 } else { 1.0 }, if on { t.accent } else { t.line_strong });
            }
            yy += 30.0;
            let labels = ["+ stop", "− stop", "pick"];
            let mut bx = px + 14.0;
            for (i, l) in labels.iter().enumerate() {
                if !ed.gradient && i < 2 {
                    continue;
                }
                let lw = c.measure(l, kf) + 16.0;
                let on = ed.field == 5 && ed.button == i;
                c.border(bx, yy - 11.0, lw, 22.0, 0.0, 1.0, if on { t.accent } else { t.line_strong });
                c.text(bx + 8.0, yy, l, kf, if on { t.text } else { t.muted });
                bx += lw + 8.0;
            }
            let ap = "enter apply";
            let aw = c.measure(ap, kf) + 16.0;
            c.border(px + pw - 14.0 - aw, yy - 11.0, aw, 22.0, 0.0, 1.0, t.accent);
            c.text(px + pw - 6.0 - aw, yy, ap, kf, t.accent);
        }
    }
}

/// The search text changed: start at the first match.
/// luneo.toml changed: refresh an open list page.
pub fn lists_config_changed(app: &mut App) {
    let id = NAV[app.ui.setup.nav].id;
    crate::setup_lists::config_changed(app, id);
}

pub fn query_changed(app: &mut App) {
    crate::setup_keys::query_changed(app);
    crate::setup_lists::query_changed(app);
    // The search covers luneo's own pages row by row (KC 2026-12-11); rows() filters them.
    let links = if query(app).is_empty() { Vec::new() } else { link_opts(app) };
    let s = &mut app.ui.setup;
    s.opts.retain(|o| !matches!(o.kind, Kind::Link(_)));
    s.opts.extend(links);
    s.sel = 0;
    s.scroll.set(0);
    s.edit = None;
}

/// Snapshot variants: `colour` (active border colour editor open), `menu` (layout list open).
pub fn snapshot_state(app: &mut App, which: &str) {
    if which == "battery" || which == "fingerprint" {
        let s = &mut app.ui.setup;
        s.nav = NAV.iter().position(|n| n.id == which).unwrap_or(0);
        s.focus = Focus::List;
        if !app.core.fingerprint.loaded {
            crate::fingerprint::refresh(app);
        }
        return;
    }
    if which == "system" {
        let s = &mut app.ui.setup;
        s.nav = NAV.iter().position(|n| n.id == "system").unwrap_or(0);
        s.focus = Focus::List;
        crate::setup_system::snapshot_state(app);
        return;
    }
    if which == "updates" {
        let s = &mut app.ui.setup;
        s.nav = NAV.iter().position(|n| n.id == "updates").unwrap_or(0);
        s.focus = Focus::List;
        crate::setup_updates::snapshot_state(app);
        return;
    }
    if which == "ai" {
        let s = &mut app.ui.setup;
        s.nav = NAV.iter().position(|n| n.id == "ai").unwrap_or(0);
        s.focus = Focus::List;
        crate::setup_ai::snapshot_state(app);
        return;
    }
    if let Some(rest) = which.strip_prefix("whatsapp") {
        let s = &mut app.ui.setup;
        s.nav = NAV.iter().position(|n| n.id == "whatsapp").unwrap_or(0);
        s.focus = Focus::List;
        crate::setup_whatsapp::snapshot_state(app, rest);
        return;
    }
    if let Some(rest) = which.strip_prefix("dictation") {
        let s = &mut app.ui.setup;
        s.nav = NAV.iter().position(|n| n.id == "dictation").unwrap_or(0);
        s.focus = Focus::List;
        crate::setup_dictate::snapshot_state(app, rest);
        return;
    }
    if let Some(rest) = which.strip_prefix("idle") {
        let s = &mut app.ui.setup;
        s.nav = NAV.iter().position(|n| n.id == "idle").unwrap_or(0);
        s.focus = Focus::List;
        crate::setup_idle::snapshot_state(app, rest);
        return;
    }
    if let Some(rest) = which.strip_prefix("desktop") {
        let s = &mut app.ui.setup;
        // desktop-<page> shows one of the pages split from Desktop; -end the last row of the last.
        let page = match rest.strip_prefix('-') {
            Some("end") => "session",
            Some(p) if crate::setup_desktop::PAGES.contains(&p) => p,
            _ => "desktop",
        };
        s.nav = NAV.iter().position(|n| n.id == page).unwrap_or(0);
        s.focus = Focus::List;
        crate::setup_desktop::snapshot_state(app, rest);
        return;
    }
    for nav in crate::setup_wm::PAGES {
        if let Some(rest) = which.strip_prefix(nav) {
            let s = &mut app.ui.setup;
            s.nav = NAV.iter().position(|n| n.id == nav).unwrap_or(0);
            s.focus = Focus::List;
            crate::setup_wm::snapshot_state(app, nav, rest == "-edit");
            return;
        }
    }
    if let Some(rest) = which.strip_prefix("animations") {
        let s = &mut app.ui.setup;
        s.nav = NAV.iter().position(|n| n.id == "animations").unwrap_or(0);
        s.focus = Focus::List;
        crate::setup_anim::snapshot_state(app, rest == "-edit");
        return;
    }
    for nav in ["rules", "workspaces", "autostart", "env"] {
        if let Some(rest) = which.strip_prefix(nav) {
            let s = &mut app.ui.setup;
            s.nav = NAV.iter().position(|n| n.id == nav).unwrap_or(0);
            s.focus = Focus::List;
            s.lists.tab = 0;
            crate::setup_lists::snapshot_state(app, nav, rest == "-edit");
            return;
        }
    }
    if let Some(rest) = which.strip_prefix("keys") {
        let s = &mut app.ui.setup;
        s.nav = NAV.iter().position(|n| n.id == "keys").unwrap_or(0);
        s.focus = Focus::List;
        crate::setup_keys::snapshot_state(app, rest == "-edit");
        return;
    }
    if let Some(rest) = which.strip_prefix("monitors") {
        let s = &mut app.ui.setup;
        s.nav = NAV.iter().position(|n| n.id == "monitors").unwrap_or(0);
        // The external monitor if there is one (more to see), else the first.
        s.mon = s.mons.iter().position(|m| m.connected() && !m.internal).unwrap_or(0);
        s.focus = Focus::List;
        s.sel = 0;
        load_monitors(app);
        if rest == "-mode"
            && let Some(&idx) = rows(app).first()
        {
            open_editor(app, idx);
        }
        return;
    }
    let (nav, name) = match which {
        "colour" => ("windows", "general:col.active_border"),
        "menu" => ("layouts", "general:layout"),
        _ => return,
    };
    let s = &mut app.ui.setup;
    s.nav = NAV.iter().position(|n| n.id == nav).unwrap_or(0);
    s.focus = Focus::List;
    let list = rows(app);
    if let Some(r) = list.iter().position(|&i| app.ui.setup.opts[i].name == name) {
        app.ui.setup.sel = r;
        let idx = list[r];
        if !matches!(app.ui.setup.opts[idx].kind, Kind::Bool) {
            open_editor(app, idx);
        }
    }
}

/// Footer hint of the setup mode.
pub fn hint(app: &App) -> &'static str {
    if keys_page(app) && app.ui.setup.focus != Focus::Nav {
        return crate::setup_keys::hint(app);
    }
    if let Some(nav) = list_page(app)
        && app.ui.setup.focus != Focus::Nav
    {
        return crate::setup_lists::hint(app, nav);
    }
    if anim_page(app) && app.ui.setup.focus != Focus::Nav {
        return crate::setup_anim::hint(app);
    }
    if let Some(nav) = wm_page(app)
        && app.ui.setup.focus != Focus::Nav
    {
        return crate::setup_wm::hint(app, nav);
    }
    if desktop_page(app) && app.ui.setup.focus != Focus::Nav {
        return crate::setup_desktop::hint(app);
    }
    if idle_page(app) && app.ui.setup.focus != Focus::Nav {
        return crate::setup_idle::hint(app);
    }
    if dictate_page(app) && app.ui.setup.focus != Focus::Nav {
        return crate::setup_dictate::hint(app);
    }
    if whatsapp_page(app) && app.ui.setup.focus != Focus::Nav {
        return crate::setup_whatsapp::hint(app);
    }
    if ai_page(app) && app.ui.setup.focus != Focus::Nav {
        return crate::setup_ai::hint(app);
    }
    if system_page(app) && app.ui.setup.focus != Focus::Nav {
        return crate::setup_system::hint(app);
    }
    if updates_page(app) && app.ui.setup.focus != Focus::Nav {
        return crate::setup_updates::hint(app);
    }
    if device_page(app) && app.ui.setup.focus != Focus::Nav {
        return crate::setup_device::hint(app);
    }
    if apps_page(app) && app.ui.setup.focus != Focus::Nav {
        return crate::setup_apps::hint(app);
    }
    if keyboard_page(app) && app.ui.setup.focus != Focus::Nav {
        return crate::setup_keyboard::hint(app);
    }
    if time_page(app) && app.ui.setup.focus != Focus::Nav {
        return crate::setup_time::hint(app);
    }
    match &app.ui.setup.edit {
        Some(Edit::Text(_)) => "type · enter apply · esc cancel",
        Some(Edit::Menu(..)) => "↑↓ choose · enter apply · type a letter to jump · esc cancel",
        Some(Edit::Colour(_)) => "↑↓ field · ←→ change · hex digits · enter apply · esc cancel",
        None if app.ui.setup.focus == Focus::Nav => "↑↓ sections · → or enter settings · type to search all · esc back",
        None => "↑↓ move · ←→ change · space toggle · enter edit · del reset · tab sections · esc back",
    }
}

/// Esc in setup: closes an editor first. True: handled.
pub fn escape(app: &mut App) -> bool {
    app.ui.setup.edit.take().is_some()
}

/// Introspection.
pub fn state(app: &App) -> Json {
    let s = &app.ui.setup;
    let sel = selected_idx(app).and_then(|i| s.opts.get(i)).map(|o| o.name.clone());
    json!({
        "options": s.opts.len(),
        "nav": NAV[s.nav].id,
        "focus": format!("{:?}", s.focus),
        "selected": sel,
        "editing": s.edit.as_ref().map(|e| match e { Edit::Text(b) => format!("text {b}"), Edit::Menu(_, i) => format!("menu {i}"), Edit::Colour(c) => format!("colour field {}", c.field) }),
        "error": s.error,
        // Pages the filter's words point to (luneo's own pages aren't options: Enter opens the first).
        "pages": page_hits_for(app, &query(app)).iter().map(|&i| NAV[i].id).collect::<Vec<_>>(),
        "keys": crate::setup_keys::state(app),
        "lists": crate::setup_lists::state(app),
        "anim": crate::setup_anim::state(app),
        "wm": crate::setup_wm::state(app),
        "desktop": crate::setup_desktop::state(app),
        "idle": crate::setup_idle::state(app),
        "dictation": crate::setup_dictate::state(app),
        "whatsapp": crate::setup_whatsapp::state(app),
        "ai": crate::setup_ai::state(app),
        "system": crate::setup_system::state(app),
        "device": crate::setup_device::state(app),
        "apps": crate::setup_apps::state(app),
        "keyboard": crate::setup_keyboard::state(app),
        "time": crate::setup_time::state(app),
        "updates": crate::setup_updates::state(app),
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn hypr_only_pages_exist_and_luneo_pages_are_not_listed() {
        for id in HYPR_ONLY {
            assert!(NAV.iter().any(|n| n.id == id), "{id}");
        }
        // Pages that work on luneo-wm must stay out of the list.
        for id in ["effects", "desktop", "keyboard", "keys", "wmlook", "wmrules", "wminput", "idle", "power"] {
            assert!(!HYPR_ONLY.contains(&id), "{id}");
        }
    }

    use super::*;

    #[test]
    fn page_words() {
        let ids = |q: &str| page_hits(q).iter().map(|&i| NAV[i].id).collect::<Vec<_>>();
        assert_eq!(ids("screensaver"), ["idle"]);
        assert_eq!(ids("Fingerpr"), [] as [&str; 0], "query() lowercases; page_hits gets lowercase");
        assert_eq!(ids("fingerpr"), ["fingerprint"]);
        assert!(ids("lid").contains(&"desktop"));
        assert!(ids("").is_empty());
    }

    #[test]
    fn colours_round_trip() {
        let (s, a) = parse_colours("ffe68e0d 66777700 45deg");
        assert_eq!(s, vec![[0xe6, 0x8e, 0x0d, 0xff], [0x77, 0x77, 0x00, 0x66]]);
        assert_eq!(a, 45);
        assert_eq!(colour_toml(&s[..1], 0, true), json!("rgba(e68e0dff)"));
        assert_eq!(colour_toml(&s, 45, true), json!({ "colors": ["rgba(e68e0dff)", "rgba(77770066)"], "angle": 45 }));
    }

    #[test]
    fn gaps_values() {
        assert_eq!(gaps_toml(&[5, 5, 5, 5]).unwrap(), json!(5));
        assert_eq!(gaps_toml(&[1, 2, 3, 4]).unwrap(), json!({ "top": 1, "right": 2, "bottom": 3, "left": 4 }));
        assert!(gaps_toml(&[1, 2]).is_err());
    }

    #[test]
    fn labels() {
        assert_eq!(humanize("col.active_border"), "Active border colour");
        assert_eq!(humanize("gaps_in"), "Gaps in");
    }
}
