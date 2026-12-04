//! Command palette: one search-first list over apps, windows, actions and settings, plus the
//! prefixes `=` (calculator), `>` (shell command: Enter in a terminal, Shift+Enter in the
//! background with failures as a notice), `?` (web search) and `<` (ask the AI: the list area
//! becomes the conversation, see [`crate::ai`]).
//!
//! Opens with the info panel (keyboard mode; the palette takes the keyboard instead of the
//! strip), centred on the focused monitor. Enter runs the default of the selected entry, Tab
//! opens its sub-actions, irreversible actions need a second Enter. Theme entries preview
//! live while selected. Ranking: fuzzy score (nucleo) plus frecency.

use std::cell::Cell;
use std::time::Instant;

use luneo_proto::{Call, Class};
use luneo_render::{Canvas, Font};
use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Matcher, Utf32Str};
use serde_json::{Value as Json, json};
use smithay_client_toolkit::seat::keyboard::Keysym;
use smithay_client_toolkit::shell::wlr_layer::{Anchor, KeyboardInteractivity, Layer};

use crate::app::{App, KeyIn, Role, Spec};
use crate::frecency::{self, Frecency};
use crate::items::{Item, Kind as ItemKind, Urgency};
use crate::panel::{self, Hit, Hits};
use crate::theme::Theme;
use crate::{actions, apps, calc, ipc, spawn, ui};

/// Box width (logical px).
pub const W: f32 = 680.0;
const INPUT_H: f32 = 54.0;
const ROW_H: f32 = 40.0;
/// Icon column of the list.
const ICON: f32 = 24.0;
const ROWS: usize = 8;
const FOOT_H: f32 = 30.0;
/// Entries kept after ranking.
const MAX_RESULTS: usize = 60;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    App,
    Window,
    Action,
    Setting,
    Undo,
    Calc,
    Shell,
    Web,
    Ai,
    /// Sub-action in the Tab menu.
    Sub,
    /// A background in the background picker.
    Background,
    /// A theme in the theme picker.
    Theme,
    /// A clipboard history entry.
    Clip,
    Emoji,
    /// System menu entry (power, toggles, audio output, displays).
    Menu,
    /// The same entry in the full palette (tagged).
    System,
}

impl Kind {
    fn tag(self) -> &'static str {
        match self {
            Kind::App => "app",
            Kind::Window => "window",
            Kind::Action => "action",
            Kind::Setting => "setting",
            Kind::Undo => "undo",
            Kind::Calc => "calc",
            Kind::Shell => "shell",
            Kind::Web => "web",
            Kind::Ai => "ai",
            Kind::System => "system",
            Kind::Sub | Kind::Background | Kind::Theme | Kind::Clip | Kind::Emoji | Kind::Menu => "",
        }
    }

    /// Ranking bias for equal fuzzy scores.
    fn bias(self) -> f32 {
        match self {
            Kind::App => 12.0,
            Kind::Window => 10.0,
            Kind::Setting => 4.0,
            _ => 0.0,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Run {
    /// A registry action.
    Call(Call),
    /// Puts text into the input (actions and settings that need a value).
    Complete(String),
    Undo,
    /// Copies text to the clipboard.
    Copy(String),
    Shell(String),
    /// Shell command in a terminal.
    Terminal(String),
    Web(String),
    /// Shows a dry run's effect in the footer.
    DryRun(Call),
    /// Sends the text to the AI.
    Ai(String),
    /// Masked input of the API key for a provider.
    SecretInput(String),
    /// Picks a background for the shown theme.
    Background(crate::themes::Pick),
    /// Pastes a clipboard history entry (Shift+Enter: copies it only).
    Clip(u64),
    /// Inserts an emoji (Shift+Enter: copies it only).
    Emoji(String),
    /// Opens a system menu list (`audio`, `mirror`, `scale:<monitor>`) as the sub-menu.
    Menu(String),
    /// Nothing to run (invalid input; the detail says why).
    None,
}

/// What the palette lists.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Mode {
    /// Everything: apps, windows, actions, settings.
    #[default]
    All,
    /// Theme picker with a preview.
    Themes,
    /// Background picker for the current theme with a preview.
    Backgrounds,
    /// Clipboard history.
    Clipboard,
    Emoji,
    /// System menu: power, toggles, audio output, displays.
    Menu,
}

impl Mode {
    pub fn parse(s: &str) -> Option<Mode> {
        match s {
            "all" => Some(Mode::All),
            "themes" | "theme" => Some(Mode::Themes),
            "backgrounds" | "background" => Some(Mode::Backgrounds),
            "clipboard" | "clip" => Some(Mode::Clipboard),
            "emoji" | "emojis" => Some(Mode::Emoji),
            "menu" | "system" => Some(Mode::Menu),
            _ => None,
        }
    }
}

/// Large preview of a picker entry.
#[derive(Clone, Debug, PartialEq)]
pub enum Preview {
    /// Image key (cover).
    Image(u64),
    Procedural(crate::background::Proc),
    /// Image key, fitted whole (clipboard images).
    Contain(u64),
    /// Text (clipboard entry).
    Text(String),
    /// Emoji large, with its name and keywords.
    Emoji(String, String, String),
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub kind: Kind,
    /// Frecency key.
    pub key: String,
    pub title: String,
    pub detail: String,
    hay: String,
    pub run: Run,
    /// Shift+Enter alternative (shell: in a terminal).
    pub alt: Option<Run>,
    /// Detail in the warn colour (invalid input).
    pub warn: bool,
    /// Ordering for an empty query among unused entries (windows: focus history).
    order: i64,
    /// App icon (image key) of apps and windows; thumbnail of backgrounds.
    pub icon: Option<u64>,
    /// Picker preview: background plus theme colour swatches.
    pub preview: Option<(Preview, Vec<luneo_render::Rgba>)>,
}

impl Entry {
    fn new(kind: Kind, key: impl Into<String>, title: impl Into<String>, detail: impl Into<String>, run: Run) -> Entry {
        let (title, detail) = (title.into(), detail.into());
        Entry { kind, key: key.into(), hay: format!("{title} {detail}"), title, detail, run, alt: None, warn: false, order: i64::MAX, icon: None, preview: None }
    }

    fn hay(mut self, h: impl Into<String>) -> Entry {
        self.hay = h.into();
        self
    }
}

struct Sub {
    title: String,
    items: Vec<Entry>,
    sel: usize,
    scroll: usize,
}

/// Open palette.
pub struct Palette {
    pub query: String,
    base: Vec<Entry>,
    results: Vec<Entry>,
    sel: usize,
    scroll: usize,
    sub: Option<Sub>,
    /// Frecency key of the entry waiting for its confirming Enter, and the effect.
    confirm: Option<(String, String)>,
    /// Footer message (text, is error).
    note: Option<(String, bool)>,
    /// Theme (and its name) shown before a theme preview started.
    preview_from: Option<(Theme, String)>,
    /// The background picker shows a selection live (Esc puts the configured one back).
    bg_preview: bool,
    pub mode: Mode,
    matcher: Matcher,
    pub output: Option<String>,
    /// Key press → frame committed, last and worst (µs).
    pub key_us: (u64, u64),
    /// Provider whose API key is being typed (the query is masked).
    secret: Option<String>,
    /// Selected row of the AI view (confirm / undo).
    ai_sel: usize,
    /// AI view: lines scrolled up from the end (0: follows new output). Painting clamps it and
    /// keeps the view still while output grows.
    ai_scroll: Cell<usize>,
    /// AI view at the last paint: (lines, visible lines, search hits).
    ai_lines: Cell<(usize, usize, usize)>,
    /// Wheel pixels not yet turned into lines/rows.
    wheel: f32,
    /// Search in the AI view (Ctrl+F): text and current hit (wraps at the hit count).
    ai_find: Option<(String, usize)>,
    /// Ctrl+A: the whole query is selected (typing replaces it, Backspace clears it).
    all: bool,
}

impl Palette {
    fn new(output: Option<String>) -> Palette {
        Palette {
            query: String::new(),
            base: Vec::new(),
            results: Vec::new(),
            sel: 0,
            scroll: 0,
            sub: None,
            confirm: None,
            note: None,
            preview_from: None,
            bg_preview: false,
            mode: Mode::All,
            matcher: Matcher::new(nucleo_matcher::Config::DEFAULT),
            output,
            key_us: (0, 0),
            secret: None,
            ai_sel: 0,
            ai_scroll: Cell::new(0),
            ai_lines: Cell::new((0, 0, 0)),
            wheel: 0.0,
            ai_find: None,
            all: false,
        }
    }
}

/// Offscreen render of the palette's AI view with the current session (also a headless one),
/// for visual checks without taking the keyboard. None: no conversation.
/// Renders the list for `query` offscreen without opening the palette (None while it's open).
pub fn snapshot_list(app: &mut App, scale: f32, query: &str, mode: Mode) -> Result<Option<(u32, u32, Vec<u8>)>, String> {
    if is_open(app) {
        return Ok(None);
    }
    if app.ui.pal.frecency.is_none() {
        app.ui.pal.frecency = Some(Frecency::open(frecency::default_path()));
    }
    app.ui.pal.apps.refresh();
    app.refresh_icon_theme();
    let mut pal = Palette::new(None);
    pal.mode = mode;
    app.ui.pal.open = Some(Box::new(pal));
    let base = build_base(app);
    if let Some(p) = app.ui.pal.open.as_mut() {
        p.base = base;
        p.query = query.into();
    }
    search(app);
    let Some(p) = app.ui.pal.open.take() else { return Ok(None) };
    let t = app.theme;
    let spec = spec(app, None);
    app.snapshot_with(spec.size.0 as f32, spec.size.1 as f32, scale, |_, c| {
        paint(c, &t, &p, 1.0, None);
    })
    .map(Some)
}

pub fn snapshot_ai(app: &mut App, scale: f32) -> Result<Option<(u32, u32, Vec<u8>)>, String> {
    let Some(s) = app.core.ai.session.as_ref().filter(|s| !s.turns.is_empty()) else { return Ok(None) };
    let n = s.turns.len();
    let view = AiView {
        turns: s.turns[n.saturating_sub(4)..].to_vec(),
        busy: s.busy.is_some(),
        rows: ai_rows(app),
        sel: 0,
        provider: format!("{} · {}", s.provider, s.model),
    };
    let mut p = Palette::new(None);
    p.query = "<".into();
    let t = app.theme;
    let spec = spec(app, None);
    app.snapshot_with(spec.size.0 as f32, spec.size.1 as f32, scale, |_, c| {
        paint(c, &t, &p, 1.0, Some(&view));
    })
    .map(Some)
}

/// Palette state that outlives one opening.
#[derive(Default)]
pub struct State {
    pub open: Option<Box<Palette>>,
    pub(crate) apps: apps::Index,
    frecency: Option<Frecency>,
}

impl ui::Ui {
    pub fn pal_apps_refresh(&mut self) {
        self.pal.apps.refresh();
    }

    pub fn pal_app(&self, id: &str) -> Option<&apps::Entry> {
        self.pal.apps.get(id)
    }

    /// The app a window class, app id or app name belongs to.
    pub fn pal_app_for(&self, class: &str) -> Option<&apps::Entry> {
        self.pal.apps.for_class(class)
    }
}

/// Installed applications (index refreshed on palette open / AI use).
pub fn app_list(app: &App) -> Vec<apps::Entry> {
    app.ui.pal.apps.apps.clone()
}

// ---------------------------------------------------------------------------------------------
// Entries

fn windows(app: &App) -> Vec<Entry> {
    let Some(h) = app.core.hypr.as_ref().filter(|h| h.connected) else { return Vec::new() };
    let clients = match h.clients() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("luneod: palette: {e}");
            return Vec::new();
        }
    };
    let cur_ws = h.active_workspace();
    clients
        .into_iter()
        .filter(|c| c.mapped && (!c.class.is_empty() || !c.title.is_empty()))
        .map(|c| {
            let ws = if c.workspace.name == c.workspace.id.to_string() { c.workspace.id.to_string() } else { c.workspace.name.clone() };
            let title = if c.title.is_empty() { c.class.clone() } else { c.title.clone() };
            let addr = c.address.clone();
            let minimized = c.workspace.name == crate::minimize::WS;
            let (detail, run) = if minimized {
                (format!("{} · minimized", c.class), Run::Call(Call { name: "window.restore".into(), params: json!({ "address": addr }) }))
            } else {
                (format!("{} · ws {ws}", c.class), Run::Call(Call { name: "window.focus".into(), params: json!({ "address": addr }) }))
            };
            let mut e = Entry::new(Kind::Window, format!("win:{}", c.class), title, detail, run)
            .hay(format!("{} {} {}", c.class, c.title, ws));
            e.order = c.focus_history;
            let icon = app.ui.pal.apps.for_class(&c.class).map(|a| a.icon.clone()).filter(|i| !i.is_empty());
            e.icon = Some(app.images.icon(icon.as_deref().unwrap_or(&c.class.to_lowercase())));
            // Tab menu needs these; kept in the alt slot as data.
            e.alt = Some(Run::Call(Call {
                name: "window.move".into(),
                params: json!({ "address": c.address, "workspace": cur_ws.map(|w| w.to_string()), "from": c.workspace.id }),
            }));
            e
        })
        .collect()
}

fn app_entries(st: &State, images: &crate::images::Images) -> Vec<Entry> {
    st.apps
        .apps
        .iter()
        .map(|a| {
            let detail = if !a.generic.is_empty() { a.generic.clone() } else { a.comment.clone() };
            let bin = apps::exec_line(&a.exec).split_whitespace().next().unwrap_or("").rsplit('/').next().unwrap_or("").to_string();
            let mut e = Entry::new(Kind::App, format!("app:{}", a.id), a.name.clone(), detail, Run::Call(launch(&a.id, None, false, true)))
                .hay(format!("{} {} {} {bin}", a.name, a.generic, a.keywords));
            e.icon = (!a.icon.is_empty()).then(|| images.icon(&a.icon));
            e
        })
        .collect()
}

/// `focus`: Enter on an app focuses its most recent window if it has one (launch-or-focus).
fn launch(id: &str, action: Option<&str>, new_ws: bool, focus: bool) -> Call {
    let mut p = json!({ "id": id });
    if focus {
        p["focus"] = json!(true);
    }
    if let Some(a) = action {
        p["action"] = json!(a);
    }
    if new_ws {
        p["workspace"] = json!("empty");
    }
    Call { name: "app.launch".into(), params: p }
}

fn requires_params(schema: &Json) -> bool {
    schema.get("required").and_then(Json::as_array).is_some_and(|r| !r.is_empty())
}

/// Actions the system menu lists with their state (not repeated as plain action entries).
const MENU_ACTIONS: &[&str] = &[
    "lock",
    "system.suspend",
    "system.hibernate",
    "system.logout",
    "system.reboot",
    "system.shutdown",
    "notify.dnd",
    "idle.stay_awake",
    "display.nightlight",
    "display.scale",
    "display.mirror",
    "audio.output",
    "capture.start",
    "capture.edit",
];

fn call(name: &str, params: Json) -> Run {
    Run::Call(Call { name: name.into(), params })
}

fn on_off(b: bool) -> &'static str {
    if b { "on" } else { "off" }
}

/// Scale as shown: 1, 1.25, 1.6.
fn scale_str(s: f64) -> String {
    let t = format!("{s:.2}");
    t.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// System menu, in the order shown: power, toggles, audio output, displays.
fn menu_entries(app: &App) -> Vec<Entry> {
    let mut v = Vec::new();
    let mut add = |key: &str, title: String, detail: String, run: Run, hay: &str| {
        let mut e = Entry::new(Kind::Menu, format!("menu:{key}"), title.clone(), detail.clone(), run).hay(format!("{title} {detail} {hay}"));
        e.order = v.len() as i64;
        v.push(e);
    };
    add("lock", "Lock".into(), String::new(), call("lock", json!({})), "screen");
    add("suspend", "Suspend".into(), String::new(), call("system.suspend", json!({})), "sleep standby");
    if crate::lock::can(app, "CanHibernate").is_some_and(|c| c != "na" && c != "no") {
        add("hibernate", "Hibernate".into(), String::new(), call("system.hibernate", json!({})), "disk");
    }
    add("logout", "Log out".into(), String::new(), call("system.logout", json!({})), "logout exit session");
    add("reboot", "Restart".into(), String::new(), call("system.reboot", json!({})), "reboot");
    add("shutdown", "Shut down".into(), String::new(), call("system.shutdown", json!({})), "power off poweroff");
    let windows = app.core.hypr.as_ref().and_then(|h| h.clients().ok()).map_or(0, |cs| cs.iter().filter(|c| c.mapped).count());
    add("closeall", "Close all windows".into(), format!("{windows} open"), call("window.close_all", json!({})), "quit kill everything apps");
    if app.cap.wl.available() {
        let cap = |mode: &str, target: &str, delay: u32| call("capture.start", json!({ "mode": mode, "target": target, "delay": delay }));
        add("shot", "Screenshot".into(), "select".into(), cap("screenshot", "select", 0), "capture screen region window print");
        add("shot3", "Screenshot in 3 s".into(), "monitor".into(), cap("screenshot", "monitor", 3), "capture delay timer");
        add("shot5", "Screenshot in 5 s".into(), "monitor".into(), cap("screenshot", "monitor", 5), "capture delay timer");
        add("edit", "Edit last screenshot".into(), String::new(), call("capture.edit", json!({})), "annotate draw arrow markup pixelate crop");
        add("text", "Recognise text".into(), "select".into(), cap("text", "select", 0), "ocr text read copy capture");
        add("color", "Colour picker".into(), String::new(), cap("color", "select", 0), "color colour pick eyedropper hex");
    }
    let dnd = app.core.config.notify.dnd;
    add("dnd", "Do not disturb".into(), on_off(dnd).into(), call("notify.dnd", json!({ "on": !dnd })), "dnd notifications quiet");
    let awake = app.core.idle.stay_awake;
    add("awake", "Stay awake".into(), on_off(awake).into(), call("idle.stay_awake", json!({ "on": !awake })), "idle caffeine");
    if crate::system::nightlight_available() {
        let n = app.core.config.display.nightlight;
        add("nightlight", "Nightlight".into(), on_off(n).into(), call("display.nightlight", json!({ "on": !n })), "night light warm sunset");
    }
    if let Some(a) = &app.core.audio {
        let outs = a.outputs();
        let cur = outs.iter().find(|o| o.default).map_or_else(|| "none".to_string(), |o| short_desc(&o.desc));
        add("audio", "Audio output".into(), cur, Run::Menu("audio".into()), "sound speaker headphones sink device");
    }
    let mons = crate::system::monitors(app);
    if mons.len() > 1 {
        let cur: Vec<String> = mons.iter().filter(|m| crate::system::is_mirroring(m)).map(|m| format!("{} shows {}", m.name, m.mirror_of)).collect();
        let detail = if cur.is_empty() { "off".to_string() } else { cur.join(", ") };
        add("mirror", "Mirror displays".into(), detail, Run::Menu("mirror".into()), "monitor screen duplicate");
    }
    for m in mons.iter().filter(|m| crate::system::is_internal(&m.name)) {
        add(
            &format!("scale:{}", m.name),
            format!("Scale {}", m.name),
            scale_str(m.scale),
            Run::Menu(format!("scale:{}", m.name)),
            "monitor screen size zoom",
        );
    }
    v
}

/// Sink description without the controller name: "Radeon … HDMI / DisplayPort 4 Output
/// [PL3493WQ] (Stereo)" → "PL3493WQ (HDMI / DisplayPort 4)", "Ryzen HD Audio Controller
/// Speaker" → "Speaker".
fn short_desc(d: &str) -> String {
    let d = d.trim_end_matches(" (Stereo)").trim();
    if let (Some(a), Some(b)) = (d.find('['), d.rfind(']'))
        && a < b
    {
        let port = d[..a].rsplit("Controller ").next().unwrap_or("").trim().trim_end_matches(" Output");
        let name = &d[a + 1..b];
        return if port.is_empty() { name.to_string() } else { format!("{name} ({port})") };
    }
    match d.rsplit_once("Controller ") {
        Some((_, rest)) if !rest.trim().is_empty() => rest.trim().to_string(),
        _ => d.to_string(),
    }
}

/// Nerd Font glyph of a system menu entry.
fn menu_glyph(key: &str) -> &'static str {
    match key.trim_start_matches("menu:").split(':').next().unwrap_or("") {
        "lock" => "\u{f023}",
        "suspend" => "\u{f186}",
        "hibernate" => "\u{f2dc}",
        "logout" => "\u{f08b}",
        "reboot" => "\u{f021}",
        "shutdown" => "\u{f011}",
        "dnd" => "\u{f1f6}",
        "awake" => "\u{f0f4}",
        "nightlight" => "\u{f0eb}",
        "shot" | "shot3" | "shot5" => "\u{f030}",
        "text" => "\u{f031}",
        "color" => "\u{f1fb}",
        "audio" => "\u{f028}",
        "mirror" => "\u{f24d}",
        "scale" => "\u{f108}",
        _ => "\u{f013}",
    }
}

/// Lists behind a menu entry.
fn menu_sub(app: &App, id: &str) -> Vec<Entry> {
    let sub = |title: String, detail: &str, run: Run| Entry::new(Kind::Sub, "", title, detail, run);
    let mut v = Vec::new();
    if id == "audio" {
        if let Some(a) = &app.core.audio {
            for o in a.outputs() {
                v.push(sub(short_desc(&o.desc), if o.default { "current" } else { "" }, call("audio.output", json!({ "name": o.name }))));
            }
        }
    } else if id == "mirror" {
        let mons = crate::system::monitors(app);
        for m in &mons {
            for of in mons.iter().filter(|o| o.name != m.name) {
                let on = m.mirror_of == of.name;
                v.push(sub(format!("{} shows {}", m.name, of.name), if on { "current" } else { "" }, call("display.mirror", json!({ "output": m.name, "of": of.name }))));
            }
        }
        for m in mons.iter().filter(|m| crate::system::is_mirroring(m)) {
            v.push(sub(format!("Stop mirroring on {}", m.name), "", call("display.mirror", json!({ "output": m.name }))));
        }
    } else if let Some(name) = id.strip_prefix("scale:")
        && let Ok(m) = crate::system::monitor(app, name)
    {
        for s in crate::system::SCALES {
            let s = crate::system::clean_scale(s, m.width, m.height);
            let cur = (m.scale - s).abs() < 0.005;
            v.push(sub(scale_str(s), if cur { "current" } else { "" }, call("display.scale", json!({ "output": name, "scale": s }))));
        }
    }
    v
}

fn action_entries() -> Vec<Entry> {
    actions::list()
        .into_iter()
        .filter(|a| !a.name.starts_with("palette.") && !MENU_ACTIONS.contains(&a.name.as_str()))
        .map(|a| {
            let run = if requires_params(&a.params) {
                Run::Complete(format!("{} ", a.name))
            } else {
                Run::Call(Call { name: a.name.clone(), params: json!({}) })
            };
            Entry::new(Kind::Action, format!("act:{}", a.name), a.summary.clone(), a.name.clone(), run)
                .hay(format!("{} {}", a.name.replace(['.', '_'], " "), a.summary))
        })
        .collect()
}

/// Scalar config keys with their current values (theme.name handled as theme entries).
fn config_keys(app: &App) -> Vec<(String, Json)> {
    let mut out = Vec::new();
    if let Json::Object(top) = json!(app.core.config) {
        for (sec, v) in top {
            let Json::Object(m) = v else { continue };
            for (k, v) in m {
                if matches!(v, Json::Bool(_) | Json::Number(_) | Json::String(_)) && !(sec == "theme" && k == "name") {
                    out.push((format!("{sec}.{k}"), v));
                }
            }
        }
    }
    out
}

fn setting_entries(app: &App) -> Vec<Entry> {
    let mut v = Vec::new();
    let cur = app.core.config.theme.name.as_str();
    for name in crate::themes::list() {
        let name = name.as_str();
        let mut title = format!("Theme: {}{}", name[..1].to_uppercase(), &name[1..]);
        if name == cur {
            title.push_str(" (current)");
        }
        let run = Run::Call(Call { name: "config.set".into(), params: json!({ "key": "theme.name", "value": name }) });
        v.push(Entry::new(Kind::Setting, format!("theme:{name}"), title, "theme.name", run).hay(format!("theme {name} look style")));
    }
    let ai = &app.core.config.ai;
    let active = ai.active().map(|(n, _)| n.to_string());
    for (name, p) in &ai.providers {
        let mut title = format!("AI provider: {name}");
        if active.as_deref() == Some(name) {
            title.push_str(" (current)");
        }
        let run = Run::Call(Call { name: "config.set".into(), params: json!({ "key": "ai.provider", "value": name }) });
        v.push(Entry::new(Kind::Setting, format!("aiprov:{name}"), title, p.model.clone(), run).hay(format!("ai provider model llm {name} {}", p.model)));
        if p.key {
            v.push(
                Entry::new(Kind::Setting, format!("aikey:{name}"), format!("AI key: {name}"), "stored in the keyring", Run::SecretInput(name.clone()))
                    .hay(format!("ai api key token secret {name}")),
            );
        }
    }
    for (key, val) in config_keys(app) {
        let shown = match &val {
            Json::String(s) => s.clone(),
            v => v.to_string(),
        };
        let run = match val {
            Json::Bool(b) => Run::Call(Call { name: "config.set".into(), params: json!({ "key": key, "value": !b }) }),
            _ => Run::Complete(format!("{key} ")),
        };
        let hay = key.replace(['.', '_'], " ");
        v.push(Entry::new(Kind::Setting, format!("set:{key}"), key.clone(), shown, run).hay(hay));
    }
    v
}

fn undo_entry(app: &mut App) -> Option<Entry> {
    app.core.journal.last()?;
    let effect = actions::undo(app, true).map(|r| r.effect).unwrap_or_else(|e| e.message);
    Some(Entry::new(Kind::Undo, "undo", format!("Undo: {effect}"), "undo last change", Run::Undo).hay(format!("undo revert {effect}")))
}

fn build_base(app: &mut App) -> Vec<Entry> {
    match app.ui.pal.open.as_ref().map_or(Mode::All, |p| p.mode) {
        Mode::All => {}
        Mode::Themes => return theme_picker_entries(app),
        Mode::Backgrounds => return background_entries(app),
        Mode::Clipboard => return clip_entries(app),
        Mode::Emoji => return emoji_entries(app),
        Mode::Menu => return menu_entries(app),
    }
    let mut v = windows(app);
    v.extend(app_entries(&app.ui.pal, &app.images));
    v.extend(action_entries());
    v.extend(menu_entries(app).into_iter().map(|e| Entry { kind: Kind::System, ..e }));
    v.extend(setting_entries(app));
    v.extend(undo_entry(app));
    v
}

fn swatches(t: &Theme) -> Vec<luneo_render::Rgba> {
    let o = |c: luneo_render::Rgba| luneo_render::Rgba(c.0, c.1, c.2, 255);
    vec![o(t.surface), o(t.surface_hi), t.text, t.muted, t.accent, t.active, t.warn, t.ok]
}

fn pick_preview(app: &App, pick: &crate::themes::Pick, t: &Theme) -> Preview {
    match pick {
        crate::themes::Pick::File(f) => Preview::Image(app.images.file(f)),
        crate::themes::Pick::Procedural => Preview::Procedural(crate::background::procedural(t)),
    }
}

/// Theme picker: every theme with its background and colours.
fn theme_picker_entries(app: &App) -> Vec<Entry> {
    let mut v = setting_entries(app);
    v.retain(|e| e.key.starts_with("theme:"));
    for e in &mut v {
        let name = e.key.trim_start_matches("theme:").to_string();
        let Ok(def) = crate::themes::load(&name) else { continue };
        let mut cfg = app.core.config.clone();
        cfg.theme.name = name.clone();
        let Ok(t) = cfg.theme() else { continue };
        let pick = crate::themes::background_for(&def);
        e.preview = Some((pick_preview(app, &pick, &t), swatches(&t)));
        e.kind = Kind::Theme;
        e.title = e.title.trim_start_matches("Theme: ").trim_end_matches(" (current)").to_string();
        e.detail = if name == app.core.config.theme.name {
            "current".into()
        } else if crate::theme::ThemeName::parse(&name).is_some() {
            String::new()
        } else {
            format!("{} based", def.base.as_str())
        };
    }
    v
}

/// Background picker: the shown theme's images plus the procedural backdrop.
fn background_entries(app: &App) -> Vec<Entry> {
    use crate::themes::Pick;
    let theme = app.theme_id.clone();
    let cur = crate::themes::load(&theme).map(|d| crate::themes::background_for(&d)).ok();
    let path_set = !app.core.config.background.path.is_empty();
    let mut picks: Vec<Pick> = crate::themes::backgrounds(&theme).into_iter().map(Pick::File).collect();
    picks.push(Pick::Procedural);
    picks
        .into_iter()
        .map(|pick| {
            let (title, icon) = match &pick {
                Pick::File(f) => {
                    let stem = f.file_stem().map(|s| s.to_string_lossy().replace(['-', '_'], " ")).unwrap_or_default();
                    (stem, Some(app.images.file(f)))
                }
                Pick::Procedural => ("Procedural".to_string(), None),
            };
            let mut detail = String::new();
            if cur.as_ref() == Some(&pick) && !path_set {
                detail = "current".into();
            }
            let mut e = Entry::new(Kind::Background, format!("bg:{}", pick.as_string()), title, detail, Run::Background(pick.clone()));
            e.icon = icon;
            e.preview = Some((pick_preview(app, &pick, &app.theme), Vec::new()));
            e
        })
        .collect()
}

/// Short age: "now", "5m", "3h", "2d".
fn age(t: u64) -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    match now.saturating_sub(t) {
        0..60 => "now".into(),
        s @ 60..3600 => format!("{}m", s / 60),
        s @ 3600..86400 => format!("{}h", s / 3600),
        s => format!("{}d", s / 86400),
    }
}

/// Clipboard history, newest first.
fn clip_entries(app: &mut App) -> Vec<Entry> {
    use crate::clipboard::Kind as K;
    let list: Vec<crate::clipboard::Entry> = app.clip.entries().to_vec();
    list.into_iter()
        .enumerate()
        .map(|(i, c)| {
            let (title, pv, icon) = match c.kind {
                K::Text => {
                    let one: String = c.preview.split_whitespace().collect::<Vec<_>>().join(" ");
                    (one.chars().take(120).collect::<String>(), Preview::Text(c.preview.clone()), None)
                }
                K::Image => {
                    let path = app.clip.path(&c);
                    let t = match c.size {
                        Some((w, h)) => format!("Image {w}×{h}"),
                        None => "Image".into(),
                    };
                    (t, Preview::Contain(app.images.file_fit(&path, crate::images::Fit::Contain)), Some(app.images.file(&path)))
                }
            };
            let mut e = Entry::new(Kind::Clip, format!("clip:{}", c.id), title, age(c.time), Run::Clip(c.id)).hay(c.preview.clone());
            e.icon = icon;
            e.order = i as i64;
            e.preview = Some((pv, Vec::new()));
            e
        })
        .collect()
}

/// Every emoji with a large preview.
fn emoji_entries(app: &mut App) -> Vec<Entry> {
    let _ = app;
    crate::emoji::load()
        .into_iter()
        .enumerate()
        .map(|(i, em)| {
            let mut e = Entry::new(Kind::Emoji, format!("emoji:{}", em.emoji), em.name.clone(), "", Run::Emoji(em.emoji.clone()))
                .hay(format!("{} {}", em.name, em.keywords));
            e.order = i as i64;
            e.preview = Some((Preview::Emoji(em.emoji, em.name, em.group), Vec::new()));
            e
        })
        .collect()
}

/// The clipboard history changed while the palette is open: refresh its list.
pub fn clipboard_changed(app: &mut App) {
    if app.ui.pal.open.as_ref().is_none_or(|p| p.mode != Mode::Clipboard) {
        return;
    }
    let sel_key = app.ui.pal.open.as_ref().and_then(|p| selected(p).map(|e| e.key.clone()));
    let base = build_base(app);
    if let Some(p) = app.ui.pal.open.as_mut() {
        p.base = base;
    }
    search(app);
    if let (Some(k), Some(p)) = (sel_key, app.ui.pal.open.as_mut())
        && let Some(i) = p.results.iter().position(|e| e.key == k)
    {
        p.sel = i;
        p.scroll = i.saturating_sub(ROWS - 1);
    }
    draw(app, ui::panel_vis(app));
}

/// Entries computed from the query itself: prefixes and commands with arguments.
fn dynamic(app: &mut App, q: &str) -> Vec<Entry> {
    let mut out = Vec::new();
    let qt = q.trim_start();
    if let Some(expr) = qt.strip_prefix('=') {
        let e = match calc::eval(expr) {
            Ok(v) => {
                let s = calc::format(v);
                Entry::new(Kind::Calc, "calc", format!("= {s}"), "enter copies", Run::Copy(s))
            }
            Err(e) if expr.trim().is_empty() => Entry::new(Kind::Calc, "calc", "Calculator", e, Run::None),
            Err(e) => {
                let mut x = Entry::new(Kind::Calc, "calc", format!("= {}", expr.trim()), e, Run::None);
                x.warn = true;
                x
            }
        };
        return vec![e];
    }
    if let Some(cmd) = qt.strip_prefix('>') {
        let cmd = cmd.trim().to_string();
        if cmd.is_empty() {
            return vec![Entry::new(Kind::Shell, "shell", "Run a shell command", "enter: terminal · shift+enter: background", Run::None)];
        }
        let mut e = Entry::new(Kind::Shell, "shell", cmd.clone(), "enter: terminal · shift+enter: background", Run::Terminal(cmd.clone()));
        e.alt = Some(Run::Shell(cmd));
        return vec![e];
    }
    if let Some(t) = qt.strip_prefix('<') {
        let t = t.trim().to_string();
        let mut e = match crate::ai::provider_label(app) {
            Err(e) => {
                let mut x = Entry::new(Kind::Ai, "ai", "Ask the AI", e, Run::None);
                x.warn = true;
                x
            }
            Ok(l) if t.is_empty() && app.core.ai.attachment.is_some() => {
                Entry::new(Kind::Ai, "ai", "Ask the AI about the screenshot: type a question", l, Run::None)
            }
            Ok(l) if t.is_empty() => Entry::new(Kind::Ai, "ai", "Ask the AI: type a request", l, Run::None),
            Ok(l) => Entry::new(Kind::Ai, "ai", t.clone(), l, Run::Ai(t)),
        };
        e.order = 0;
        return vec![e];
    }
    if let Some(s) = qt.strip_prefix('?') {
        let s = s.trim().to_string();
        let run = if s.is_empty() { Run::None } else { Run::Web(s.clone()) };
        return vec![Entry::new(Kind::Web, "web", if s.is_empty() { "Search the web".into() } else { s.clone() }, "web search", run)];
    }

    let words: Vec<&str> = qt.split_whitespace().collect();
    if words.len() < 2 {
        return out;
    }
    let rest = &words[1..];
    // Shortcuts shared with the CLI.
    let shortcut = match words[0] {
        "volume" => Some(luneo_proto::level(Some("output"), rest[0])),
        "mic" => Some(luneo_proto::level(Some("input"), rest[0])),
        "brightness" => Some(luneo_proto::level(None, rest[0])),
        "workspace" | "ws" => Some(rest[0].parse::<i64>().map(|id| ("workspace.focus", json!({ "id": id }))).map_err(|_| "workspace <id>".to_string())),
        _ => None,
    };
    if let Some(r) = shortcut {
        out.push(checked(app, Kind::Action, &format!("act:{}", words[0]), qt.trim(), r.map(|(n, p)| Call { name: n.into(), params: p })));
    }
    // `action.name k=v …`
    if let Some(def) = actions::find(words[0]) {
        let call = luneo_proto::kv(&rest.iter().map(|s| s.to_string()).collect::<Vec<_>>()).map(|p| Call { name: def.name.into(), params: p });
        out.push(checked(app, Kind::Action, &format!("act:{}", def.name), qt.trim(), call));
    }
    // `<setting words> <value>`: the best matching config key.
    let head = words[..words.len() - 1].join(" ");
    let val = luneo_proto::value(words[words.len() - 1]);
    let mut best: Option<(u32, String)> = None;
    let mut keys: Vec<String> = config_keys(app).into_iter().map(|(k, _)| k).collect();
    keys.push("theme.name".into());
    if let Some(p) = app.ui.pal.open.as_mut() {
        let pat = Pattern::parse(&head, CaseMatching::Ignore, Normalization::Smart);
        let mut buf = Vec::new();
        for k in keys {
            let hay = k.replace(['.', '_'], " ");
            if let Some(s) = pat.score(Utf32Str::new(&hay, &mut buf), &mut p.matcher)
                && best.as_ref().is_none_or(|b| s > b.0)
            {
                best = Some((s, k));
            }
        }
    }
    if let Some((_, key)) = best {
        let call = Call { name: "config.set".into(), params: json!({ "key": key, "value": val }) };
        out.push(checked(app, Kind::Setting, &format!("set:{key}"), &format!("{key} = {}", words[words.len() - 1]), Ok(call)));
    }
    out
}

/// Entry for a parsed call, validated by a dry run (errors show in the detail).
fn checked(app: &mut App, kind: Kind, key: &str, title: &str, call: Result<Call, String>) -> Entry {
    let call = match call {
        Ok(c) => c,
        Err(e) => {
            let mut x = Entry::new(kind, key, title, e, Run::None);
            x.warn = true;
            return x;
        }
    };
    match actions::run(app, call.clone(), true, false, false) {
        Ok(r) => Entry::new(kind, key, title, r.effect, Run::Call(call)),
        Err(e) => {
            let mut x = Entry::new(kind, key, title, e.message, Run::None);
            x.warn = true;
            x
        }
    }
}

/// Ranks the base entries for the query and prepends the dynamic ones.
fn search(app: &mut App) {
    let Some(p) = app.ui.pal.open.as_ref() else { return };
    let q = p.query.clone();
    let picker = p.mode != Mode::All;
    let dynamic = if picker { Vec::new() } else { dynamic(app, &q) };
    let prefixed = !picker && matches!(q.trim_start().chars().next(), Some('=' | '>' | '?' | '<'));
    let fr = app.ui.pal.frecency.as_ref();
    let Some(p) = app.ui.pal.open.as_mut() else { return };
    let mut scored: Vec<(f32, usize)> = Vec::new();
    if prefixed {
        // Only the prefix entry.
    } else if picker && q.trim().is_empty() {
        // Emoji: recently used first.
        let recent = |e: &Entry| if p.mode == Mode::Emoji { fr.map_or(0.0, |f| f.score(&e.key)) } else { 0.0 };
        scored = p.base.iter().enumerate().map(|(i, e)| (recent(e) * 1e6 - i as f32, i)).collect();
    } else if q.trim().is_empty() {
        for (i, e) in p.base.iter().enumerate() {
            let f = fr.map_or(0.0, |f| f.score(&e.key));
            if f > 0.0 {
                scored.push((1000.0 + f, i));
            } else if e.kind == Kind::Window && e.order > 0 {
                // Windows by focus history (the focused one, 0, last).
                scored.push((500.0 - e.order as f32, i));
            } else if e.kind == Kind::Undo {
                scored.push((400.0, i));
            }
        }
    } else {
        let pat = Pattern::parse(q.trim(), CaseMatching::Ignore, Normalization::Smart);
        let mut buf = Vec::new();
        for (i, e) in p.base.iter().enumerate() {
            if let Some(s) = pat.score(Utf32Str::new(&e.hay, &mut buf), &mut p.matcher) {
                // A match in the title counts more than one spread over the other words.
                let st = pat.score(Utf32Str::new(&e.title, &mut buf), &mut p.matcher).unwrap_or(0);
                let f = fr.map_or(0.0, |f| f.score(&e.key));
                let mut score = s.max(st * 3 / 2) as f32 + e.kind.bias() + 6.0 * f.min(40.0);
                if p.mode == Mode::Emoji {
                    // Keywords are words: a whole word beats a word start beats a fuzzy hit.
                    score += word_bonus(&e.hay, q.trim());
                }
                scored.push((score, i));
            }
        }
    }
    scored.sort_by(|a, b| b.0.total_cmp(&a.0));
    let mut results = dynamic;
    results.extend(scored.into_iter().take(MAX_RESULTS).map(|(_, i)| p.base[i].clone()));
    p.results = results;
    p.sel = 0;
    p.scroll = 0;
}

/// Bonus for `q` (lowercase words) found as whole words or word starts in `hay`.
fn word_bonus(hay: &str, q: &str) -> f32 {
    let q = q.to_lowercase();
    let words: Vec<String> = hay.split_whitespace().map(|w| w.trim_matches(|c: char| !c.is_alphanumeric()).to_lowercase()).collect();
    let mut bonus = 0.0;
    for qw in q.split_whitespace() {
        if words.iter().any(|w| *w == qw) {
            bonus += 400.0;
        } else if words.iter().any(|w| w.starts_with(qw)) {
            bonus += 200.0;
        }
    }
    // Earlier words (the name) count a little more.
    if words.first().is_some_and(|w| q.split_whitespace().next().is_some_and(|qw| w.starts_with(qw))) {
        bonus += 50.0;
    }
    bonus
}

fn sub_actions(e: &Entry, app: &App) -> Vec<Entry> {
    let sub = |title: &str, run: Run| Entry::new(Kind::Sub, "", title, "", run);
    let mut v = Vec::new();
    match (&e.kind, &e.run) {
        (Kind::App, Run::Call(c)) => {
            let id = c.params["id"].as_str().unwrap_or_default().to_string();
            v.push(sub("Open or focus", e.run.clone()));
            v.push(sub("Open a new window", Run::Call(launch(&id, None, false, false))));
            v.push(sub("Open on an empty workspace", Run::Call(launch(&id, None, true, false))));
            if let Some(a) = app.ui.pal.apps.get(&id) {
                for (aid, name) in &a.actions {
                    v.push(sub(name, Run::Call(launch(&id, Some(aid), false, false))));
                }
            }
        }
        (Kind::Window, Run::Call(c)) => {
            let addr = c.params["address"].clone();
            v.push(sub("Focus", e.run.clone()));
            if let Some(Run::Call(m)) = &e.alt
                && m.params["workspace"].as_str().is_some_and(|w| m.params["from"].as_i64().map(|f| f.to_string()).as_deref() != Some(w))
            {
                v.push(sub("Move to the current workspace", Run::Call(Call { name: m.name.clone(), params: json!({ "address": addr, "workspace": m.params["workspace"] }) })));
            }
            v.push(sub("Close", Run::Call(Call { name: "window.close".into(), params: json!({ "address": addr }) })));
        }
        (Kind::Action, Run::Call(c)) => {
            v.push(sub("Run", e.run.clone()));
            v.push(sub("Dry run (show the effect)", Run::DryRun(c.clone())));
        }
        (Kind::Action, Run::Complete(_)) => v.push(sub("Enter parameters", e.run.clone())),
        (Kind::Clip, Run::Clip(id)) => {
            let image = app.clip.peek(*id).is_some_and(|c| c.kind == crate::clipboard::Kind::Image);
            v.push(sub("Paste", e.run.clone()));
            if image {
                v.push(sub("Edit", Run::Call(Call { name: "capture.edit".into(), params: json!({ "clipboard_id": id }) })));
            }
        }
        (Kind::Menu | Kind::System, Run::Menu(id)) => v = menu_sub(app, id),
        (Kind::Setting, _) => {
            v.push(sub("Set", e.run.clone()));
            let key = if e.key.starts_with("theme:") { "theme.name".to_string() } else { e.key.trim_start_matches("set:").to_string() };
            v.push(sub("Reset to default", Run::Call(Call { name: "config.unset".into(), params: json!({ "key": key }) })));
        }
        _ => {}
    }
    v
}

// ---------------------------------------------------------------------------------------------
// Open / close

pub fn is_open(app: &App) -> bool {
    app.ui.pal.open.is_some()
}

pub fn open(app: &mut App, output: Option<String>) {
    open_mode(app, output, Mode::All);
}

/// Opens the palette in `mode` (an open palette switches to it).
pub fn open_mode(app: &mut App, output: Option<String>, mode: Mode) {
    if let Some(p) = app.ui.pal.open.as_ref() {
        if p.mode == mode {
            return;
        }
        hide(app);
    }
    let t0 = Instant::now();
    let output = output.or_else(|| app.output.clone());
    if app.ui.pal.frecency.is_none() {
        app.ui.pal.frecency = Some(Frecency::open(frecency::default_path()));
    }
    app.ui.pal.apps.refresh();
    app.refresh_icon_theme();
    let mut pal = Palette::new(output.clone());
    pal.mode = mode;
    app.ui.pal.open = Some(Box::new(pal));
    let base = build_base(app);
    if let Some(p) = app.ui.pal.open.as_mut() {
        p.base = base;
    }
    search(app);
    // Pickers start on what is shown.
    let cur = match mode {
        Mode::All => None,
        Mode::Themes => Some(format!("theme:{}", app.theme_id)),
        Mode::Backgrounds => app.bg.current_pick().map(|p| format!("bg:{}", p.as_string())),
        Mode::Clipboard | Mode::Emoji | Mode::Menu => None,
    };
    if let (Some(cur), Some(p)) = (cur, app.ui.pal.open.as_mut())
        && let Some(i) = p.results.iter().position(|e| e.key == cur)
    {
        p.sel = i;
        p.scroll = i.saturating_sub(ROWS - 1);
    }
    // The panel comes along; the palette holds the keyboard instead of the strip.
    if app.ui.open.is_some() && app.ui.panel_output != output {
        ui::close_panel_now(app);
    }
    if app.ui.open.is_some() {
        ui::replace_strip(app);
    } else {
        ui::open_panel(app, ui::Mode::Keyboard, output.clone());
    }
    let spec = spec(app, output);
    app.place(Role::Palette, spec);
    if std::env::var_os("LUNEO_DEBUG").is_some() {
        eprintln!("luneod: palette open in {:?}", t0.elapsed());
    }
    ipc::broadcast(app, "palette", json!({ "open": true }));
}

/// Closes palette and panel.
pub fn close(app: &mut App) {
    hide(app);
    ui::close_panel(app);
}

/// Removes the palette only (the panel closes on its own path); restores a previewed theme.
pub fn hide(app: &mut App) {
    let Some(p) = app.ui.pal.open.take() else { return };
    if p.mode == Mode::Clipboard {
        app.clip.unload();
    }
    let big_list = matches!(p.mode, Mode::Clipboard | Mode::Emoji);
    crate::ai::end(app);
    app.unmap(&Role::Palette);
    if let Some((t, id)) = p.preview_from {
        app.theme_id = id;
        app.set_theme(t);
    }
    if p.bg_preview {
        crate::background::sync(app);
    }
    drop(p.base);
    drop(p.results);
    if big_list {
        // The emoji / clipboard lists are gone: give the freed heap back.
        // SAFETY: malloc_trim only releases free heap memory.
        unsafe { libc::malloc_trim(0) };
    }
    ipc::broadcast(app, "palette", json!({ "open": false }));
}

/// Replaces the query (MCP `palette_show` with `query`).
pub fn set_query(app: &mut App, q: &str) {
    if let Some(p) = app.ui.pal.open.as_mut() {
        p.all = false;
    }
    let q = q.to_string();
    edit(app, |s| *s = q);
    sync_preview(app);
    draw(app, ui::panel_vis(app));
}

/// Sends the query's AI request (`< …`) like Enter would.
pub fn submit_ai(app: &mut App) -> Result<(), String> {
    let q = app.ui.pal.open.as_ref().map(|p| p.query.clone()).ok_or("palette is not open")?;
    let text = q.trim_start().strip_prefix('<').map(str::trim).filter(|t| !t.is_empty()).ok_or("no AI request in the input")?;
    let text = text.to_string();
    crate::ai::ask(app, &text, false, false, false)?;
    if let Some(p) = app.ui.pal.open.as_mut() {
        p.query = "<".into();
        p.ai_sel = 0;
        p.ai_scroll.set(0);
        p.ai_find = None;
    }
    search(app);
    draw(app, ui::panel_vis(app));
    Ok(())
}

/// Runs the query's shell command (`> …`) like Enter (terminal) or Shift+Enter (`background`)
/// would; the palette closes like after the key.
pub fn submit_shell(app: &mut App, background: bool) -> Result<(), String> {
    let p = app.ui.pal.open.as_ref().ok_or("palette is not open")?;
    let e = p
        .results
        .iter()
        .find(|e| e.kind == Kind::Shell && matches!(e.run, Run::Terminal(_)))
        .cloned()
        .ok_or("no shell command in the input")?;
    if run(app, &e, background) {
        close(app);
        return Ok(());
    }
    // A failure is shown as the palette's note.
    Err(app.ui.pal.open.as_ref().and_then(|p| p.note.as_ref().map(|n| n.0.clone())).unwrap_or_else(|| "not run".into()))
}

/// Opens the palette (if needed) on the AI view of the current session.
pub fn open_ai(app: &mut App) {
    if !is_open(app) {
        open(app, None);
    }
    if let Some(p) = app.ui.pal.open.as_mut() {
        p.query = "<".into();
        p.ai_sel = 0;
    }
    draw(app, ui::panel_vis(app));
}

pub fn toggle(app: &mut App, output: Option<String>) {
    if is_open(app) { close(app) } else { open(app, output) }
}

/// Surface: fixed size for the largest box, centred; the box grows downward inside it.
fn spec(app: &App, output: Option<String>) -> Spec {
    let t = &app.theme;
    let (side, top, below) = panel::shadow_room(t);
    let box_h = INPUT_H + ROWS as f32 * ROW_H + 8.0 + FOOT_H;
    let out_h = app.output_size(output.as_deref()).map_or(1080.0, |s| s.1);
    let margin = ((out_h - box_h) / 2.0 - top).max(0.0);
    Spec {
        layer: Layer::Overlay,
        anchor: Anchor::TOP,
        size: ((W + 2.0 * side).ceil() as u32, (top + box_h + below.max(t.motion.enter_y)).ceil() as u32),
        margin: [margin as i32, 0, 0, 0],
        keyboard: KeyboardInteractivity::Exclusive,
        input: true,
        namespace: "luneo-palette",
        output,
        tiny: false,
    }
}

pub fn theme_changed(app: &mut App) {
    if let Some(out) = app.ui.pal.open.as_ref().map(|p| p.output.clone()) {
        let spec = spec(app, out);
        let same = app.surface_spec(&Role::Palette) == Some(&spec);
        app.place(Role::Palette, spec);
        if same {
            draw(app, ui::panel_vis(app));
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Running entries

fn bump(app: &mut App, key: &str) {
    if !key.is_empty()
        && let Some(f) = app.ui.pal.frecency.as_mut()
    {
        f.bump(key);
    }
}

fn set_note(app: &mut App, text: impl Into<String>, error: bool) {
    if let Some(p) = app.ui.pal.open.as_mut() {
        p.note = Some((text.into(), error));
    }
}

fn notice(app: &mut App, title: String, body: String) {
    let id = format!("shell-{}", crate::items::unix_now());
    let mut it = crate::items::needs(&id, "shell", title, body, Urgency::Normal);
    it.kind = ItemKind::Notice;
    it.dismissable = true;
    let item: Item = it;
    let (id, _) = app.core.items.add(item);
    app.items_changed(Some(&id));
}

fn shell(app: &mut App, cmd: &str, terminal: bool) -> Result<(), String> {
    if terminal {
        let inner = format!("{cmd}; exec \"${{SHELL:-sh}}\"");
        let argv = spawn::session_argv(&["xdg-terminal-exec".into(), "sh".into(), "-c".into(), inner]);
        spawn::spawn(app, &argv, None)?;
        return Ok(());
    }
    let argv = spawn::session_argv(&["sh".into(), "-c".into(), cmd.into()]);
    let shown = cmd.to_string();
    spawn::spawn(
        app,
        &argv,
        Some(Box::new(move |app: &mut App, code| {
            if code != Some(0) {
                let what = code.map_or("was killed".to_string(), |c| format!("failed (exit {c})"));
                notice(app, format!("Command {what}"), shown);
            }
        })),
    )?;
    Ok(())
}

fn url_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Runs an entry. Returns whether the palette should close.
fn run(app: &mut App, e: &Entry, alt: bool) -> bool {
    let run = if alt && e.kind == Kind::Shell { e.alt.clone().unwrap_or(e.run.clone()) } else { e.run.clone() };
    let result: Result<bool, String> = match run {
        Run::None => Ok(false),
        Run::Background(pick) => {
            let theme = app.theme_id.clone();
            let res = crate::themes::save_pick(&theme, &pick).map(|_| true);
            if res.is_ok() && !app.core.config.background.path.is_empty() {
                // A fixed path would hide the pick.
                let c = Call { name: "config.unset".into(), params: json!({ "key": "background.path" }) };
                if let Err(e) = actions::run(app, c, false, true, true) {
                    return { set_note(app, e.message, true); false };
                }
            }
            if let Some(p) = app.ui.pal.open.as_mut() {
                p.bg_preview = false;
            }
            crate::background::sync(app);
            res
        }
        Run::Clip(id) => crate::clipboard::use_entry(app, id, !alt).map(|_| true),
        Run::Menu(_) => {
            let items = sub_actions(e, app);
            if let Some(p) = app.ui.pal.open.as_mut() {
                if items.is_empty() {
                    p.note = Some(("nothing to choose".into(), true));
                } else {
                    p.sub = Some(Sub { title: e.title.clone(), items, sel: 0, scroll: 0 });
                    p.confirm = None;
                    p.note = None;
                }
            }
            return false;
        }
        Run::Emoji(s) => crate::clipboard::put_text(app, &s, !alt).map(|_| true),
        Run::Complete(s) => {
            if let Some(p) = app.ui.pal.open.as_mut() {
                p.query = s;
                p.sub = None;
            }
            search(app);
            return false;
        }
        Run::DryRun(c) => {
            match actions::run(app, c, true, false, false) {
                Ok(r) => set_note(app, format!("would: {}", r.effect), false),
                Err(e) => set_note(app, e.message, true),
            }
            return false;
        }
        Run::Ai(text) => {
            if let Err(e) = crate::ai::ask(app, &text, false, false, false) {
                set_note(app, e, true);
            } else if let Some(p) = app.ui.pal.open.as_mut() {
                p.query = "<".into();
                p.ai_sel = 0;
                p.ai_scroll.set(0);
                p.ai_find = None;
            }
            search(app);
            return false;
        }
        Run::SecretInput(provider) => {
            if let Some(p) = app.ui.pal.open.as_mut() {
                p.query.clear();
                p.sub = None;
                p.secret = Some(provider.clone());
                p.note = Some((format!("Type or paste the API key for {provider}, Enter stores it in the keyring"), false));
            }
            return false;
        }
        Run::Undo => actions::undo(app, false).map(|_| true).map_err(|e| e.message),
        Run::Copy(s) => crate::clipboard::copy_text(app, &s).map(|_| true),
        Run::Shell(cmd) => shell(app, &cmd, false).map(|_| true),
        Run::Terminal(cmd) => shell(app, &cmd, true).map(|_| true),
        Run::Web(q) => {
            let url = app.core.config.palette.web_search.replace("{q}", &url_encode(&q));
            spawn::spawn(app, &spawn::session_argv(&["xdg-open".into(), url]), None).map(|_| true)
        }
        Run::Call(c) => {
            let class = actions::find(&c.name).map(|d| d.class);
            let ckey = format!("{}:{}", e.key, c.params);
            let confirmed = app.ui.pal.open.as_ref().and_then(|p| p.confirm.as_ref()).is_some_and(|(k, _)| *k == ckey);
            if class == Some(Class::Irreversible) && !confirmed {
                let effect = actions::run(app, c.clone(), true, false, false).map(|r| r.effect).unwrap_or_else(|e| e.message);
                if let Some(p) = app.ui.pal.open.as_mut() {
                    p.confirm = Some((ckey, effect.clone()));
                    let text = if c.name.starts_with("system.") {
                        format!("Enter again to {effect}")
                    } else {
                        format!("Can't be undone: {effect}. Enter again to confirm.")
                    };
                    p.note = Some((text, true));
                }
                return false;
            }
            // A previewed theme becomes the real one.
            if c.name == "config.set" && c.params["key"] == "theme.name"
                && let Some(p) = app.ui.pal.open.as_mut()
            {
                p.preview_from = None;
            }
            actions::run(app, c, false, true, true).map(|_| true).map_err(|e| e.message)
        }
    };
    match result {
        Ok(done) => {
            if done {
                bump(app, &e.key);
            }
            done
        }
        Err(msg) => {
            set_note(app, msg, true);
            false
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Input

fn selected(p: &Palette) -> Option<&Entry> {
    match &p.sub {
        Some(s) => s.items.get(s.sel),
        None => p.results.get(p.sel),
    }
}

/// Theme preview follows the selection.
fn sync_preview(app: &mut App) {
    let Some(p) = app.ui.pal.open.as_ref() else { return };
    if p.mode == Mode::Backgrounds {
        let pick = selected(p).and_then(|e| match &e.run {
            Run::Background(pick) => Some(pick.clone()),
            _ => None,
        });
        if let Some(pick) = pick {
            let src = match pick {
                crate::themes::Pick::File(f) => crate::background::Source::Image(f),
                crate::themes::Pick::Procedural => crate::background::Source::Procedural(crate::background::procedural(&app.theme)),
            };
            if let Some(p) = app.ui.pal.open.as_mut() {
                p.bg_preview = true;
            }
            crate::background::show(app, src);
        }
        return;
    }
    let want: Option<String> = selected(p).and_then(|e| match &e.run {
        Run::Call(c) if c.name == "config.set" && c.params["key"] == "theme.name" && matches!(e.kind, Kind::Setting | Kind::Theme) => {
            c.params["value"].as_str().map(str::to_string)
        }
        _ => None,
    });
    let from = p.preview_from.clone();
    match (want, from) {
        (Some(name), from) => {
            if name == app.theme_id {
                return; // shown already (the current theme, or previewed)
            }
            let mut cfg = app.core.config.clone();
            cfg.theme.name = name.clone();
            let Ok(t) = cfg.theme() else { return };
            let orig = from.unwrap_or_else(|| (app.theme, app.theme_id.clone()));
            if let Some(p) = app.ui.pal.open.as_mut() {
                p.preview_from = Some(orig);
            }
            app.theme_id = name;
            app.set_theme(t);
        }
        (None, Some((t, id))) => {
            if let Some(p) = app.ui.pal.open.as_mut() {
                p.preview_from = None;
            }
            app.theme_id = id;
            app.set_theme(t);
        }
        (None, None) => {}
    }
}

fn move_sel(app: &mut App, d: i64) {
    let Some(p) = app.ui.pal.open.as_mut() else { return };
    let (sel, scroll, n) = match &mut p.sub {
        Some(s) => (&mut s.sel, &mut s.scroll, s.items.len()),
        None => (&mut p.sel, &mut p.scroll, p.results.len()),
    };
    if n == 0 {
        return;
    }
    *sel = ((*sel as i64 + d).rem_euclid(n as i64)) as usize;
    if *sel < *scroll {
        *scroll = *sel;
    } else if *sel >= *scroll + ROWS {
        *scroll = *sel + 1 - ROWS;
    }
    p.confirm = None;
    p.note = None;
}

fn edit(app: &mut App, f: impl FnOnce(&mut String)) {
    let Some(p) = app.ui.pal.open.as_mut() else { return };
    let before = p.query.clone();
    f(&mut p.query);
    if p.query != before {
        p.sub = None;
        p.confirm = None;
        p.note = None;
        search(app);
    }
}

fn delete_word(s: &mut String) {
    let t = s.trim_end().len();
    s.truncate(t);
    let cut = s.rfind(|c: char| c.is_whitespace() || c == '.' || c == '/').map_or(0, |i| i + 1);
    s.truncate(cut);
}

// ---------------------------------------------------------------------------------------------
// AI view

#[derive(Clone, Debug, PartialEq)]
enum AiRow {
    /// Effect, detail line.
    Confirm(String, String),
    Undo,
}

/// The list area shows the AI conversation (query starts with `<` and there is one).
fn ai_view(app: &App) -> bool {
    let Some(p) = app.ui.pal.open.as_ref() else { return false };
    p.secret.is_none()
        && p.query.trim_start().starts_with('<')
        && app.core.ai.session.as_ref().is_some_and(|s| !s.headless && !s.turns.is_empty())
}

fn ai_rows(app: &App) -> Vec<AiRow> {
    let Some(s) = app.core.ai.session.as_ref() else { return Vec::new() };
    if let Some(p) = &s.pending {
        return vec![AiRow::Confirm(p.effect.clone(), p.detail.clone())];
    }
    if s.busy.is_none() && crate::ai::can_undo(app) { vec![AiRow::Undo] } else { Vec::new() }
}

/// Redraw after AI progress.
pub fn ai_changed(app: &mut App) {
    if is_open(app) {
        if let Some(p) = app.ui.pal.open.as_mut() {
            p.ai_sel = 0;
        }
        draw(app, ui::panel_vis(app));
    }
}

pub fn key_stored(app: &mut App, provider: &str, result: Result<(), String>) {
    match result {
        Ok(()) => set_note(app, format!("API key for {provider} stored in the keyring"), false),
        Err(e) => set_note(app, e, true),
    }
    if is_open(app) {
        draw(app, ui::panel_vis(app));
    }
}

/// Ctrl+V text arrived: into the API key field (trimmed) or the query (first line).
fn pasted(app: &mut App, t: String) {
    let Some(p) = app.ui.pal.open.as_mut() else { return };
    if p.secret.is_some() {
        p.query.push_str(t.trim());
    } else {
        let line = t.lines().next().unwrap_or("").to_string();
        edit(app, |q| q.push_str(&line));
    }
    draw(app, ui::panel_vis(app));
}

/// Enter / Esc / arrows while the AI view is shown with an empty prompt. True: handled.
fn ai_key(app: &mut App, k: &KeyIn) -> bool {
    if !ai_view(app) {
        return false;
    }
    let empty = app.ui.pal.open.as_ref().is_some_and(|p| p.query.trim() == "<");
    if ai_view_key(app, k, empty) {
        return true;
    }
    let rows = ai_rows(app);
    match k.sym {
        Keysym::Escape => {
            if crate::ai::is_busy(app) {
                crate::ai::cancel(app);
                return true;
            }
            if app.core.ai.session.as_ref().is_some_and(|s| s.pending.is_some()) {
                crate::ai::decline_one(app, "the user declined");
                return true;
            }
            false
        }
        Keysym::Up | Keysym::Down if !rows.is_empty() => {
            if let Some(p) = app.ui.pal.open.as_mut() {
                p.ai_sel = (p.ai_sel + if k.sym == Keysym::Down { 1 } else { rows.len() - 1 }) % rows.len();
            }
            true
        }
        Keysym::Return | Keysym::KP_Enter if empty => {
            let sel = app.ui.pal.open.as_ref().map_or(0, |p| p.ai_sel);
            match rows.get(sel) {
                Some(AiRow::Confirm(..)) => crate::ai::confirm(app),
                Some(AiRow::Undo) => match actions::undo(app, false) {
                    Ok(r) => set_note(app, format!("undone: {}", r.effect), false),
                    Err(e) => set_note(app, e.message, true),
                },
                None => {}
            }
            true
        }
        _ => false,
    }
}

/// Scrolling, search (Ctrl+F) and copy (Ctrl+C) in the AI view. True: handled.
fn ai_view_key(app: &mut App, k: &KeyIn, empty: bool) -> bool {
    let Some(p) = app.ui.pal.open.as_mut() else { return false };
    let (total, fit, hits) = p.ai_lines.get();
    let page = fit.saturating_sub(1).max(1);
    let max = total.saturating_sub(fit);
    let sc = p.ai_scroll.get();
    match k.sym {
        Keysym::f | Keysym::F if k.ctrl => {
            p.ai_find = Some((String::new(), 0));
            return true;
        }
        Keysym::c | Keysym::C if k.ctrl => {
            let answer = app.core.ai.session.as_ref().and_then(|s| s.turns.last()).map(|t| t.answer.trim().to_string());
            match answer.filter(|a| !a.is_empty()) {
                Some(a) => match crate::clipboard::copy_text(app, &a) {
                    Ok(_) => set_note(app, "answer copied".to_string(), false),
                    Err(e) => set_note(app, e, true),
                },
                None => set_note(app, "no answer to copy".to_string(), true),
            }
            return true;
        }
        Keysym::Page_Up => {
            p.ai_scroll.set((sc + page).min(max));
            return true;
        }
        Keysym::Page_Down => {
            p.ai_scroll.set(sc.saturating_sub(page));
            return true;
        }
        Keysym::Home if empty && p.ai_find.is_none() => {
            p.ai_scroll.set(max);
            return true;
        }
        Keysym::End if empty && p.ai_find.is_none() => {
            p.ai_scroll.set(0);
            return true;
        }
        _ => {}
    }
    let Some((q, hit)) = p.ai_find.as_mut() else { return false };
    match k.sym {
        Keysym::Escape => p.ai_find = None,
        Keysym::BackSpace => {
            q.pop();
            *hit = 0;
        }
        Keysym::Return | Keysym::KP_Enter | Keysym::Up | Keysym::Down if hits > 0 => {
            let back = k.sym == Keysym::Up || k.shift;
            *hit = if back { (*hit + hits - 1) % hits } else { (*hit + 1) % hits };
        }
        Keysym::Return | Keysym::KP_Enter | Keysym::Up | Keysym::Down => {}
        _ => match k.text.as_deref().filter(|t| !k.ctrl && !k.alt && !t.chars().any(char::is_control)) {
            Some(t) => {
                q.push_str(t);
                *hit = 0;
            }
            None => return false,
        },
    }
    true
}

/// Mouse wheel: scrolls the AI view by lines, the list by rows.
pub fn scroll(app: &mut App, dy: f32) {
    let lh = (app.theme.fs_body * 1.5).round();
    let ai = ai_view(app);
    let Some(p) = app.ui.pal.open.as_mut() else { return };
    p.wheel += dy;
    let unit = if ai { lh } else { ROW_H };
    let steps = (p.wheel / unit).trunc() as i32;
    if steps == 0 {
        return;
    }
    p.wheel -= steps as f32 * unit;
    if ai {
        let (total, fit, _) = p.ai_lines.get();
        let sc = p.ai_scroll.get() as i32 - steps;
        p.ai_scroll.set((sc.max(0) as usize).min(total.saturating_sub(fit)));
    } else {
        move_sel(app, (steps.signum() * steps.abs().min(3)) as i64);
    }
    draw(app, ui::panel_vis(app));
}

/// Ctrl+A selects the whole query; while selected, typing replaces it, Backspace / Delete
/// clear it, Ctrl+C copies it and Ctrl+V replaces it. Other keys drop the selection and go on
/// as usual. True: handled.
fn select_all_key(app: &mut App, k: &KeyIn) -> bool {
    let Some(p) = app.ui.pal.open.as_mut() else { return false };
    if p.secret.is_some() || p.sub.is_some() {
        p.all = false;
        return false;
    }
    let modifier = matches!(
        k.sym,
        Keysym::Control_L | Keysym::Control_R | Keysym::Shift_L | Keysym::Shift_R | Keysym::Alt_L | Keysym::Alt_R
    );
    if modifier {
        return false;
    }
    if k.ctrl && matches!(k.sym, Keysym::a | Keysym::A) {
        // The AI view's bare "<" counts as empty.
        let empty = selected_text(&p.query).trim().is_empty();
        p.all = !empty;
        return true;
    }
    if !p.all {
        return false;
    }
    p.all = false;
    match k.sym {
        Keysym::c | Keysym::C if k.ctrl => {
            let q = selected_text(&p.query).to_string();
            p.all = true;
            match crate::clipboard::copy_text(app, &q) {
                Ok(_) => set_note(app, "input copied".to_string(), false),
                Err(e) => set_note(app, e, true),
            }
            true
        }
        Keysym::BackSpace | Keysym::Delete => {
            edit(app, |q| *q = keep_prefix(q).to_string());
            sync_preview(app);
            true
        }
        Keysym::v | Keysym::V if k.ctrl => {
            edit(app, |q| *q = keep_prefix(q).to_string());
            crate::clipboard::read_text(app, pasted);
            true
        }
        _ => match k.text.as_deref().filter(|t| !k.ctrl && !k.alt && !t.chars().any(char::is_control)) {
            Some(t) => {
                let t = t.to_string();
                edit(app, |q| *q = format!("{}{t}", keep_prefix(q)));
                sync_preview(app);
                true
            }
            None => false,
        },
    }
}

/// The AI prefix stays when a selected query is replaced (the AI view stays open).
fn keep_prefix(q: &str) -> &'static str {
    if q.trim_start().starts_with('<') { "<" } else { "" }
}

/// What Ctrl+A selects: the query without the AI prefix (shown as a label).
fn selected_text(q: &str) -> &str {
    q.trim_start().strip_prefix('<').map_or(q, str::trim_start)
}

/// Keys while an API key is typed. True: handled.
fn secret_key(app: &mut App, k: &KeyIn) -> bool {
    let Some(provider) = app.ui.pal.open.as_ref().and_then(|p| p.secret.clone()) else { return false };
    let Some(p) = app.ui.pal.open.as_mut() else { return false };
    match k.sym {
        Keysym::Escape => {
            p.secret = None;
            p.query.clear();
            p.note = None;
            search(app);
        }
        Keysym::Return | Keysym::KP_Enter => {
            let key = std::mem::take(&mut p.query).trim().to_string();
            p.secret = None;
            if key.is_empty() {
                p.note = None;
            } else {
                p.note = Some(("storing the key …".into(), false));
                if let Err(e) = crate::ai::store_key(app, &provider, key) {
                    set_note(app, e, true);
                }
            }
            search(app);
        }
        Keysym::BackSpace => {
            p.query.pop();
        }
        Keysym::u if k.ctrl => p.query.clear(),
        Keysym::v if k.ctrl => crate::clipboard::read_text(app, pasted),
        _ => {
            if let Some(text) = k.text.as_ref().filter(|s| !k.ctrl && !k.alt && !s.chars().any(char::is_control)) {
                p.query.push_str(text);
            }
        }
    }
    true
}

pub fn key(app: &mut App, k: KeyIn) {
    let t0 = Instant::now();
    let k_sym = k.sym;
    if select_all_key(app, &k) {
        draw(app, ui::panel_vis(app));
        return;
    }
    if secret_key(app, &k) || ai_key(app, &k) {
        if is_open(app) {
            draw(app, ui::panel_vis(app));
        }
        return;
    }
    let Some(p) = app.ui.pal.open.as_mut() else { return };
    let in_sub = p.sub.is_some();
    match k.sym {
        Keysym::Escape => {
            if p.confirm.is_some() || p.note.is_some() {
                p.confirm = None;
                p.note = None;
            } else if in_sub {
                p.sub = None;
            } else {
                close(app);
                return;
            }
        }
        Keysym::Down => move_sel(app, 1),
        Keysym::Up => move_sel(app, -1),
        Keysym::Page_Down => move_sel(app, ROWS as i64),
        Keysym::Page_Up => move_sel(app, -(ROWS as i64)),
        Keysym::n | Keysym::j if k.ctrl => move_sel(app, 1),
        Keysym::p | Keysym::k if k.ctrl => move_sel(app, -1),
        Keysym::Tab | Keysym::ISO_Left_Tab => {
            if in_sub {
                p.sub = None;
            } else if let Some(e) = p.results.get(p.sel).cloned() {
                let items = sub_actions(&e, app);
                if let Some(p) = app.ui.pal.open.as_mut()
                    && !items.is_empty()
                {
                    p.sub = Some(Sub { title: e.title.clone(), items, sel: 0, scroll: 0 });
                    p.confirm = None;
                    p.note = None;
                }
            }
        }
        Keysym::Return | Keysym::KP_Enter => {
            let Some(e) = selected(p).cloned() else { return };
            // Sub-actions count for their parent entry's frecency.
            let e = if in_sub {
                let parent = p.results.get(p.sel).map(|x| x.key.clone()).unwrap_or_default();
                Entry { key: parent, ..e }
            } else {
                e
            };
            if run(app, &e, k.shift) {
                close(app);
                return;
            }
        }
        Keysym::BackSpace if k.ctrl || k.alt => edit(app, delete_word),
        Keysym::BackSpace => edit(app, |q| {
            q.pop();
        }),
        Keysym::Delete if p.mode == Mode::Clipboard && !in_sub => {
            if let Some(Run::Clip(id)) = selected(p).map(|e| e.run.clone()) {
                let sel = p.sel;
                app.clip.remove(id);
                let base = build_base(app);
                if let Some(p) = app.ui.pal.open.as_mut() {
                    p.base = base;
                }
                search(app);
                if let Some(p) = app.ui.pal.open.as_mut() {
                    p.sel = sel.min(p.results.len().saturating_sub(1));
                    p.scroll = p.sel.saturating_sub(ROWS - 1).min(p.scroll.max(p.sel.saturating_sub(ROWS - 1)));
                }
            }
        }
        Keysym::u if k.ctrl => edit(app, String::clear),
        Keysym::v if k.ctrl => crate::clipboard::read_text(app, pasted),
        Keysym::w if k.ctrl => edit(app, delete_word),
        _ => {
            if let Some(text) = k.text.filter(|s| !k.ctrl && !k.alt && !s.chars().any(char::is_control)) {
                edit(app, |q| q.push_str(&text));
            } else {
                return;
            }
        }
    }
    let t1 = Instant::now();
    sync_preview(app);
    let t2 = Instant::now();
    let drew = draw(app, ui::panel_vis(app));
    if std::env::var_os("LUNEO_DEBUG").is_some() {
        eprintln!("luneod: key {:?}: input+search {:?}, preview {:?}, draw {:?}", k_sym, t1 - t0, t2 - t1, t2.elapsed());
    }
    if drew
        && let Some(p) = app.ui.pal.open.as_mut()
    {
        let us = t0.elapsed().as_micros() as u64;
        p.key_us = (us, p.key_us.1.max(us));
    }
}

pub fn click(app: &mut App, x: f32, y: f32) {
    match app.hits(&Role::Palette).and_then(|h| h.at(x, y)).cloned() {
        Some(Hit::Row(i)) if ai_view(app) => {
            if let Some(p) = app.ui.pal.open.as_mut() {
                p.ai_sel = i;
                p.query = "<".into();
            }
            key(app, KeyIn { sym: Keysym::Return, text: None, ctrl: false, shift: false, alt: false });
        }
        Some(Hit::Row(i)) => {
            let Some(p) = app.ui.pal.open.as_mut() else { return };
            match &mut p.sub {
                Some(s) => s.sel = i,
                None => p.sel = i,
            }
            key(app, KeyIn { sym: Keysym::Return, text: None, ctrl: false, shift: false, alt: false });
        }
        Some(_) => {}
        // Transparent part of the surface: outside the box.
        None => close(app),
    }
}

// ---------------------------------------------------------------------------------------------
// Drawing

/// What the AI view shows (copied out of the session for painting).
pub struct AiView {
    pub turns: Vec<crate::ai::Turn>,
    pub busy: bool,
    rows: Vec<AiRow>,
    sel: usize,
    pub provider: String,
}

fn ai_view_model(app: &App) -> Option<AiView> {
    if !ai_view(app) {
        return None;
    }
    let s = app.core.ai.session.as_ref()?;
    let n = s.turns.len();
    Some(AiView {
        turns: s.turns[n.saturating_sub(MAX_TURNS)..].to_vec(),
        busy: s.busy.is_some(),
        rows: ai_rows(app),
        sel: app.ui.pal.open.as_ref().map_or(0, |p| p.ai_sel),
        provider: format!("{} · {}", s.provider, s.model),
    })
}

pub fn draw(app: &mut App, vis: f32) -> bool {
    if !is_open(app) {
        return false;
    }
    let t = app.theme;
    let view = ai_view_model(app);
    app.present(&Role::Palette, |app, c, _, _| match app.ui.pal.open.as_deref() {
        Some(p) => paint(c, &t, p, vis, view.as_ref()),
        None => Hits::default(),
    })
}

/// Splits `text` into lines that fit `w` (words; long words are cut).
fn wrap(c: &mut Canvas, text: &str, f: Font, w: f32) -> Vec<String> {
    let mut out = Vec::new();
    for para in text.split('\n') {
        let mut line = String::new();
        for word in para.split_whitespace() {
            let cand = if line.is_empty() { word.to_string() } else { format!("{line} {word}") };
            if c.measure(&cand, f) <= w || line.is_empty() && c.measure(word, f) <= w {
                line = cand;
                continue;
            }
            if !line.is_empty() {
                out.push(std::mem::take(&mut line));
            }
            if c.measure(word, f) <= w {
                line = word.to_string();
            } else {
                out.push(fit(c, word, f, w));
            }
        }
        out.push(line);
    }
    while out.last().is_some_and(|l| l.is_empty()) {
        out.pop();
    }
    out
}

/// The conversation, bottom-anchored in the list area, with the confirm/undo rows below.
/// Turns kept in the AI view (scrollable).
const MAX_TURNS: usize = 30;

#[allow(clippy::too_many_arguments)]
fn paint_ai(c: &mut Canvas, t: &Theme, p: &Palette, v: &AiView, x: f32, y: f32, w: f32, h: f32, hits: &mut Hits) {
    let pad = t.pad + 6.0;
    let bf = ui_font(t, t.fs_body, false);
    let af = ui_font(t, t.fs_body, false);
    let sf = Font { family: t.font_num, size: t.fs_small, weight: 400 };
    let lh = (t.fs_body * 1.5).round();
    let rows_h = v.rows.len() as f32 * ROW_H;
    let tw = w - 2.0 * pad;
    // (text, font, colour, indent)
    let mut lines: Vec<(String, Font, luneo_render::Rgba, f32)> = Vec::new();
    for (i, turn) in v.turns.iter().enumerate() {
        if i > 0 {
            lines.push((String::new(), bf, t.muted, 0.0));
        }
        for l in wrap(c, &turn.ask, bf, tw - 16.0) {
            lines.push((l, bf, t.muted, 0.0));
        }
        for step in &turn.steps {
            let (mark, col) = match (step.ok, step.irreversible) {
                (false, _) => ("×", t.warn),
                (true, false) => ("•", t.accent),
                (true, true) => ("•", t.muted),
            };
            let effect =
                if step.irreversible { format!("{} · not undoable", step.effect) } else { step.effect.clone() };
            for (j, l) in wrap(c, &effect, sf, tw - 32.0).into_iter().enumerate() {
                lines.push((if j == 0 { format!("{mark} {l}") } else { format!("  {l}") }, sf, col, 16.0));
            }
        }
        let answer = turn.answer.trim();
        if !answer.is_empty() {
            for l in wrap(c, answer, af, tw - 16.0) {
                lines.push((l, af, t.text, 16.0));
            }
        }
        if let Some(e) = &turn.error {
            for l in wrap(c, e, sf, tw - 16.0) {
                lines.push((l, sf, t.warn, 16.0));
            }
        }
        if !turn.done && answer.is_empty() && turn.steps.is_empty() {
            lines.push(("…".into(), af, t.faint, 16.0));
        }
    }
    let find = p.ai_find.as_ref();
    let mut fit_n = (((h - rows_h - 8.0) / lh).floor().max(1.0)) as usize;
    let mut cy = y + 6.0 + lh / 2.0;
    if find.is_some() {
        fit_n = fit_n.saturating_sub(1).max(1);
        cy += lh;
    }
    let total = lines.len();
    let (prev_total, _, _) = p.ai_lines.get();
    let mut sc = p.ai_scroll.get();
    if sc > 0 && total > prev_total {
        sc += total - prev_total; // keep the view still while output grows below it
    }
    sc = sc.min(total.saturating_sub(fit_n));
    // Search: lines containing the text (case-insensitive); the current one is scrolled into view.
    let needle = find.map(|(q, _)| q.to_lowercase()).filter(|q| !q.is_empty());
    let matches: Vec<usize> = match &needle {
        Some(q) => lines.iter().enumerate().filter(|(_, l)| l.0.to_lowercase().contains(q)).map(|(i, _)| i).collect(),
        None => Vec::new(),
    };
    let cur = find.and_then(|(_, hit)| matches.get(hit % matches.len().max(1)).copied());
    if let Some(target) = cur {
        let end = total - sc;
        if target < end.saturating_sub(fit_n) || target >= end {
            let end = (target.saturating_sub(fit_n / 2) + fit_n).min(total);
            sc = total - end;
        }
    }
    p.ai_scroll.set(sc);
    p.ai_lines.set((total, fit_n, matches.len()));
    let end = total - sc;
    let start = end.saturating_sub(fit_n);
    if let Some((q, hit)) = find {
        let count = if matches.is_empty() {
            if q.is_empty() { String::new() } else { "no match".into() }
        } else {
            format!("{}/{}", hit % matches.len() + 1, matches.len())
        };
        let bar = format!("Find: {q}▏ {count}");
        c.rrect(x + pad - 6.0, y + 6.0, tw + 12.0, lh, 6.0, t.accent.with_alpha(0.12));
        c.text(x + pad, y + 6.0 + lh / 2.0, &bar, sf, t.text);
        let hint_w = c.measure("enter next · esc ends", sf);
        c.text(x + pad + tw - hint_w, y + 6.0 + lh / 2.0, "enter next · esc ends", sf, t.faint);
    }
    for (i, (text, f, col, indent)) in lines.into_iter().enumerate().skip(start).take(end - start) {
        if matches.binary_search(&i).is_ok() {
            let a = if Some(i) == cur { 0.30 } else { 0.12 };
            c.rrect(x + pad + indent - 4.0, cy - lh / 2.0, tw - indent + 8.0, lh, 4.0, t.accent.with_alpha(a));
        }
        if !text.is_empty() {
            c.text(x + pad + indent, cy, &text, f, col);
        }
        cy += lh;
    }
    // Scroll hints at the right edge.
    if start > 0 {
        let s = format!("↑ {start}");
        let sw = c.measure(&s, sf);
        c.text(x + w - pad - sw, y + 6.0 + lh / 2.0 + if find.is_some() { lh } else { 0.0 }, &s, sf, t.faint);
    }
    if sc > 0 {
        let s = format!("↓ {sc}");
        let sw = c.measure(&s, sf);
        c.text(
            x + w - pad - sw,
            y + 6.0 + lh / 2.0 + (fit_n as f32 - 1.0) * lh + if find.is_some() { lh } else { 0.0 },
            &s,
            sf,
            t.faint,
        );
    }
    let mut ry = y + h - rows_h;
    for (i, r) in v.rows.iter().enumerate() {
        let (title, detail, warn) = match r {
            AiRow::Confirm(effect, detail) => (format!("Confirm: {effect}"), detail.clone(), true),
            AiRow::Undo => ("Undo this request".to_string(), "reverts all its changes".to_string(), false),
        };
        let mut e = Entry::new(Kind::Undo, "", title, detail, Run::None);
        e.warn = warn;
        row(c, t, &e, x, ry, w, i == v.sel);
        hits.push(x, ry, w, ROW_H, Hit::Row(i));
        ry += ROW_H;
    }
}

fn ui_font(t: &Theme, size: f32, strong: bool) -> Font {
    Font { family: t.font_ui, size, weight: if strong { t.weight_strong } else { 400 } }
}

/// `s` cut with an ellipsis to fit `max_w`.
fn fit(c: &mut Canvas, s: &str, f: Font, max_w: f32) -> String {
    if max_w <= 0.0 {
        return String::new();
    }
    if c.measure(s, f) <= max_w {
        return s.to_string();
    }
    let chars: Vec<char> = s.chars().collect();
    let (mut lo, mut hi) = (0usize, chars.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let cand: String = chars[..mid].iter().collect::<String>() + "…";
        if c.measure(&cand, f) <= max_w { lo = mid } else { hi = mid - 1 }
    }
    chars[..lo].iter().collect::<String>().trim_end().to_string() + "…"
}

fn label(t: &Theme, s: &str) -> String {
    if t.label_upper { s.to_uppercase() } else { s.to_string() }
}

#[allow(clippy::too_many_arguments)]
fn row(c: &mut Canvas, t: &Theme, e: &Entry, x: f32, y: f32, w: f32, selected: bool) {
    let pad = t.pad + 6.0;
    let cy = y + ROW_H / 2.0;
    if selected {
        if t.selection_edge {
            c.rect(x, y, 2.0, ROW_H, t.accent);
            c.rect(x + 2.0, y, w - 2.0 - t.border, ROW_H, t.surface_2);
        } else {
            c.rrect(x + 6.0, y + 2.0, w - 12.0, ROW_H - 4.0, (t.radius * 0.7).min(10.0), t.surface_hi);
        }
    }
    let mut right = x + w - pad;
    let tag = e.kind.tag();
    if !tag.is_empty() {
        let lf = ui_font(t, t.fs_label, false);
        let s = label(t, tag);
        let tw = c.measure(&s, lf);
        c.text(right - tw, cy, &s, lf, t.faint);
        right -= 64.0f32.max(tw + 12.0);
    }
    let tf = ui_font(t, t.fs_body, selected);
    let df = Font { family: t.font_num, size: t.fs_small, weight: 400 };
    let mut lx = x + pad;
    if e.kind != Kind::Sub {
        let glyph = match e.kind {
            Kind::App | Kind::Window => None,
            Kind::Background if e.icon.is_none() => Some("\u{f03e}"),
            Kind::Background => None,
            Kind::Theme => Some("\u{f1fc}"),
            Kind::Clip if e.icon.is_none() => Some("\u{f0ea}"),
            Kind::Clip | Kind::Emoji => None,
            Kind::Action => Some("\u{f0e7}"),
            Kind::Setting => Some("\u{f013}"),
            Kind::Undo => Some("\u{f0e2}"),
            Kind::Calc => Some("\u{f1ec}"),
            Kind::Shell => Some("\u{f120}"),
            Kind::Web => Some("\u{f0ac}"),
            Kind::Ai | Kind::Sub => Some("\u{f06a9}"),
            Kind::Menu | Kind::System => Some(menu_glyph(&e.key)),
        };
        match glyph {
            Some(g) => {
                let f = Font { family: crate::theme::ICON_FONT, size: 15.0, weight: 400 };
                let gw = c.measure(g, f);
                c.text(lx + (ICON - gw) / 2.0, cy, g, f, if selected { t.accent } else { t.muted });
            }
            None if e.kind == Kind::Emoji => {
                if let Run::Emoji(em) = &e.run {
                    let f = Font { family: t.font_ui, size: 18.0, weight: 400 };
                    let gw = c.measure(em, f);
                    c.text(lx + (ICON - gw) / 2.0, cy, em, f, t.text);
                }
            }
            None if e.kind == Kind::Clip => {
                if let Some(k) = e.icon {
                    let r = (t.radius * 0.3).min(4.0);
                    c.rrect(lx, cy - ICON / 2.0, ICON, ICON, r, t.surface_2);
                    c.image(lx, cy - ICON / 2.0, ICON, ICON, r, k);
                }
            }
            None => panel::app_icon(c, t, lx, cy - ICON / 2.0, ICON, e.icon, &e.title),
        }
        lx += ICON + 12.0;
    }
    let avail = right - lx;
    let title = fit(c, &e.title, tf, avail * if e.detail.is_empty() { 1.0 } else { 0.62 });
    let tw = c.text(lx, cy, &title, tf, t.text);
    if !e.detail.is_empty() {
        let dx = lx + tw + 14.0;
        let d = fit(c, &e.detail, df, right - dx);
        if !d.is_empty() {
            let dw = c.measure(&d, df);
            c.text((right - dw).max(dx), cy, &d, df, if e.warn { t.warn } else { t.muted });
        }
    }
}

pub fn paint(c: &mut Canvas, t: &Theme, p: &Palette, vis: f32, ai: Option<&AiView>) -> Hits {
    let mut hits = Hits::default();
    let (side, top, _) = panel::shadow_room(t);
    let (x, y, w) = (side, top, W);
    c.set_alpha(vis);
    c.set_offset(0.0, -(1.0 - vis) * t.motion.enter_y);
    let start = c.mark();

    // Input line.
    let qf = ui_font(t, t.fs_large, false);
    let pad = t.pad + 6.0;
    let cy = y + INPUT_H / 2.0;
    let mut tx = x + pad;
    if t.accent_figures || t.label_upper {
        // Ember: a prompt glyph.
        tx += c.text(tx, cy, ">", qf, t.accent) + 10.0;
    }
    match &p.sub {
        _ if p.secret.is_some() => {
            let label = format!("API key for {}: ", p.secret.as_deref().unwrap_or(""));
            let lw = c.text(tx, cy, &label, qf, t.muted);
            let dots: String = "•".repeat(p.query.chars().count().min(40));
            let dw = c.text(tx + lw, cy, &dots, qf, t.text);
            c.rect(tx + lw + dw + 2.0, cy - t.fs_large * 0.65, 2.0, t.fs_large * 1.3, t.accent);
        }
        Some(s) => {
            let crumb = fit(c, &s.title, qf, w - 2.0 * pad - 40.0);
            let cw = c.text(tx, cy, &crumb, qf, t.muted);
            c.text(tx + cw + 8.0, cy, "›", qf, t.accent);
        }
        None if p.query.is_empty() => {
            c.rect(tx, cy - t.fs_large * 0.65, 2.0, t.fs_large * 1.3, t.accent);
            let hint = match p.mode {
                Mode::All => "Search apps, windows, actions, settings",
                Mode::Themes => "Pick a theme",
                Mode::Backgrounds => "Pick a background",
                Mode::Clipboard => "Search the clipboard history",
                Mode::Emoji => "Search emoji (english or german)",
                Mode::Menu => "System: power, toggles, audio, displays",
            };
            c.text(tx + 6.0, cy, hint, qf, t.faint);
        }
        None => {
            let mut tx = tx;
            let mut q = p.query.as_str();
            if let Some(rest) = q.trim_start().strip_prefix('<') {
                // AI mode: a label instead of the raw prefix.
                let lf = ui_font(t, t.fs_label, true);
                let lw = c.measure("AI", lf);
                c.rrect(tx - 4.0, cy - t.fs_label, lw + 8.0, t.fs_label * 2.0, (t.radius * 0.4).min(5.0), t.surface_2);
                c.text(tx, cy, "AI", lf, t.accent);
                tx += lw + 14.0;
                q = rest.trim_start();
            }
            let shown = fit_tail(c, q, qf, w - (tx - x) - pad - 8.0);
            if p.all && !shown.is_empty() {
                let sw = c.measure(&shown, qf);
                c.rrect(tx - 3.0, cy - t.fs_large * 0.75, sw + 6.0, t.fs_large * 1.5, 3.0, t.accent.with_alpha(0.28));
            }
            let qw = c.text(tx, cy, &shown, qf, t.text);
            c.rect(tx + qw + 2.0, cy - t.fs_large * 0.65, 2.0, t.fs_large * 1.3, t.accent);
        }
    }
    let mut cy = y + INPUT_H;
    c.rect(x, cy, w, t.border, t.line);
    cy += 4.0;

    // List.
    let (items, sel, scroll) = match &p.sub {
        Some(s) => (&s.items, s.sel, s.scroll),
        None => (&p.results, p.sel, p.scroll),
    };
    if let Some(v) = ai {
        let h = ROWS as f32 * ROW_H;
        paint_ai(c, t, p, v, x, cy, w, h, &mut hits);
        cy += h;
    } else {
        if items.is_empty() {
            c.text(x + pad, cy + ROW_H / 2.0, "No matches", ui_font(t, t.fs_body, false), t.muted);
            cy += ROW_H;
        }
        let lw = match p.mode {
            Mode::All | Mode::Menu => w,
            Mode::Clipboard => CLIP_LIST_W,
            _ => PICK_LIST_W,
        };
        let list_top = cy;
        for (i, e) in items.iter().enumerate().skip(scroll).take(ROWS) {
            row(c, t, e, x, cy, lw, i == sel);
            hits.push(x, cy, lw, ROW_H, Hit::Row(i));
            cy += ROW_H;
        }
        if !matches!(p.mode, Mode::All | Mode::Menu) {
            cy = list_top + ROWS as f32 * ROW_H;
            if let Some((pv, sw)) = items.get(sel).and_then(|e| e.preview.as_ref()) {
                paint_preview(c, t, pv, sw, x + lw, list_top, w - lw, ROWS as f32 * ROW_H);
            }
        }
    }
    cy += 4.0;

    // Footer: note, confirmation, or hints.
    c.rect(x, cy, w, t.border, t.line);
    let ff = ui_font(t, t.fs_small, false);
    let fy = cy + FOOT_H / 2.0;
    let (text, col) = match &p.note {
        Some((s, err)) => (s.clone(), if *err { t.warn } else { t.accent }),
        None if ai.is_some() => {
            let v = ai.expect("checked");
            let pw = c.measure(&v.provider, ff);
            c.text(x + w - pad - pw, fy, &v.provider, ff, t.faint);
            let hint = if v.busy {
                "thinking … · esc cancel"
            } else if p.ai_find.is_some() {
                "type to find · enter/↓ next · ↑ previous · esc ends"
            } else if v.rows.is_empty() {
                "follow-up + enter · pgup/pgdn scroll · ctrl+f find · ctrl+c copy"
            } else {
                "enter on a row runs it · pgup/pgdn scroll · ctrl+f find · esc close"
            };
            (hint.to_string(), t.muted)
        }
        None if p.secret.is_some() => ("enter store · ctrl+v paste · esc cancel".to_string(), t.muted),
        None => {
            let n = items.len();
            let count = if n > ROWS { format!("{}–{} of {n}", scroll + 1, (scroll + ROWS).min(n)) } else { String::new() };
            let cw = c.measure(&count, ff);
            c.text(x + w - pad - cw, fy, &count, ff, t.faint);
            if p.mode == Mode::Clipboard {
                ("enter paste · shift+enter copy · del delete · type to filter".to_string(), t.muted)
            } else if p.mode == Mode::Emoji {
                ("enter insert · shift+enter copy · type to filter".to_string(), t.muted)
            } else if p.mode == Mode::Menu {
                let hint = if p.sub.is_some() { "enter choose · esc back" } else { "enter run · type to filter · esc close" };
                (hint.to_string(), t.muted)
            } else if p.mode != Mode::All {
                ("↑↓ preview · enter apply · esc revert · type to filter".to_string(), t.muted)
            } else {
                let hint = if p.sub.is_some() { "enter run · esc back" } else { "enter run · tab actions · esc close" };
                (format!("{hint}   = calc · > shell · ? web · < ai"), t.muted)
            }
        }
    };
    let s = fit(c, &text, ff, w - 2.0 * pad - 70.0);
    c.text(x + pad, fy, &s, ff, col);
    cy += FOOT_H;

    let h = cy - y;
    c.under(start, |c| {
        if let Some(s) = t.shadow {
            c.shadow(x, y + s.dy, w, h, t.radius, s.blur * 0.5, s.color);
        }
        c.rrect(x, y, w, h, t.radius, t.surface);
        c.border(x, y, w, h, t.radius, t.border, t.line_strong);
    });
    // The box itself is a hit region (clicks inside but not on a row do nothing).
    hits.push_under(x, y, w, h, Hit::Open);
    c.set_alpha(1.0);
    c.set_offset(0.0, 0.0);
    hits
}

/// List width in the pickers; the preview takes the rest.
const PICK_LIST_W: f32 = 250.0;
/// Clipboard entries are text: a wider list.
const CLIP_LIST_W: f32 = 330.0;

/// Picker preview: the background (cover, 16:10) with the theme's colours below.
#[allow(clippy::too_many_arguments)]
fn paint_preview(c: &mut Canvas, t: &Theme, pv: &Preview, sw: &[luneo_render::Rgba], x: f32, y: f32, w: f32, h: f32) {
    let m = 14.0;
    let (bx, bw) = (x + m * 0.5, w - m * 1.5);
    let by = y + m * 0.5;
    let r = (t.radius * 0.6).min(10.0);
    match pv {
        Preview::Text(s) => {
            let bh = h - m;
            c.rrect(bx, by, bw, bh, r, t.surface_2);
            let f = Font { family: t.font_num, size: t.fs_small, weight: 400 };
            let lh = (t.fs_small * 1.45).round();
            let max = ((bh - 20.0) / lh).floor().max(1.0) as usize;
            let mut lines = Vec::new();
            for para in s.lines() {
                lines.extend(if para.trim().is_empty() { vec![String::new()] } else { wrap(c, para, f, bw - 24.0) });
                if lines.len() > max {
                    break;
                }
            }
            let cut = lines.len() > max;
            lines.truncate(max);
            if cut && let Some(l) = lines.last_mut() {
                *l = fit(c, &format!("{l} …"), f, bw - 24.0);
            }
            for (i, l) in lines.iter().enumerate() {
                c.text(bx + 12.0, by + 10.0 + lh * (i as f32 + 0.5), l, f, t.text);
            }
            return;
        }
        Preview::Contain(k) => {
            let bh = h - m;
            c.rrect(bx, by, bw, bh, r, t.surface_2);
            c.image(bx + 8.0, by + 8.0, bw - 16.0, bh - 16.0, 0.0, *k);
            return;
        }
        Preview::Emoji(em, name, group) => {
            let bh = h - m;
            c.rrect(bx, by, bw, bh, r, t.surface_2);
            let f = Font { family: t.font_ui, size: 96.0, weight: 400 };
            let ew = c.measure(em, f);
            let cy = by + bh * 0.42;
            c.text(bx + (bw - ew) / 2.0, cy, em, f, t.text);
            let nf = ui_font(t, t.fs_body, true);
            let n = fit(c, name, nf, bw - 24.0);
            let nw = c.measure(&n, nf);
            c.text(bx + (bw - nw) / 2.0, cy + 80.0, &n, nf, t.text);
            let gf = ui_font(t, t.fs_small, false);
            let g = label(t, group);
            let gw = c.measure(&g, gf);
            c.text(bx + (bw - gw) / 2.0, cy + 104.0, &g, gf, t.faint);
            return;
        }
        _ => {}
    }
    let bh = (bw * 10.0 / 16.0).min(h - m - if sw.is_empty() { 0.0 } else { 34.0 }).round();
    c.rrect(bx, by, bw, bh, r, luneo_render::Rgba(0, 0, 0, 255));
    match pv {
        Preview::Image(k) => {
            c.image(bx, by, bw, bh, r, *k);
        }
        Preview::Procedural(pr) => {
            // The backdrop has no rounding: draw it a corner radius inside.
            c.backdrop(bx + r * 0.3, by + r * 0.3, bw - r * 0.6, bh - r * 0.6, pr.top, pr.bottom, pr.glow);
        }
        _ => {}
    }
    c.border(bx, by, bw, bh, r, t.border.max(1.0), t.line);
    if sw.is_empty() {
        return;
    }
    let n = sw.len() as f32;
    let gap = 6.0;
    let s = ((bw - gap * (n - 1.0)) / n).min(28.0);
    let sy = by + bh + 12.0;
    for (i, col) in sw.iter().enumerate() {
        let sx = bx + i as f32 * (s + gap);
        c.rrect(sx, sy, s, 18.0, (t.radius * 0.4).min(5.0), *col);
        c.border(sx, sy, s, 18.0, (t.radius * 0.4).min(5.0), 1.0, t.line);
    }
}

/// End of `s` (with a leading ellipsis) that fits `max_w`: the input shows what is typed last.
fn fit_tail(c: &mut Canvas, s: &str, f: Font, max_w: f32) -> String {
    if c.measure(s, f) <= max_w {
        return s.to_string();
    }
    let chars: Vec<char> = s.chars().collect();
    let (mut lo, mut hi) = (0usize, chars.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let cand: String = "…".to_string() + &chars[chars.len() - mid..].iter().collect::<String>();
        if c.measure(&cand, f) <= max_w { lo = mid } else { hi = mid - 1 }
    }
    "…".to_string() + &chars[chars.len() - lo..].iter().collect::<String>()
}

/// State for `introspect`.
pub fn state(app: &App) -> Json {
    match app.ui.pal.open.as_deref() {
        None => json!({ "open": false, "apps": app.ui.pal.apps.apps.len() }),
        Some(p) => json!({
            "open": true,
            "query": p.query,
            "mode": format!("{:?}", p.mode).to_lowercase(),
            "selected_all": p.all,
            "results": p.results.iter().take(12).map(|e| json!({ "kind": e.kind.tag(), "title": e.title, "detail": e.detail })).collect::<Vec<_>>(),
            "count": p.results.len(),
            "selected": p.sel,
            "sub": p.sub.as_ref().map(|s| s.items.iter().map(|e| e.title.clone()).collect::<Vec<_>>()),
            "note": p.note.as_ref().map(|n| &n.0),
            "preview": p.preview_from.is_some(),
            "apps": app.ui.pal.apps.apps.len(),
            "key_us": { "last": p.key_us.0, "max": p.key_us.1 },
            "secret_input": p.secret,
            "ai_view": ai_view(app),
            "ai_rows": ai_rows(app).iter().map(|r| format!("{r:?}")).collect::<Vec<_>>(),
        }),
    }
}

/// Feeds keys to the open palette (IPC `palette.type`, tests): text, or `<down>` style names
/// (`<lt>` types a literal `<`).
pub fn type_keys(app: &mut App, keys: &str) -> Result<(), String> {
    if !is_open(app) {
        return Err("palette is not open".into());
    }
    let mut rest = keys;
    while !rest.is_empty() {
        if let Some(r) = rest.strip_prefix('<')
            && let Some(end) = r.find('>')
        {
            let name = &r[..end];
            rest = &r[end + 1..];
            let (mods, base) = name.rsplit_once('-').map_or(("", name), |(m, b)| (m, b));
            let sym = match base {
                "down" => Keysym::Down,
                "up" => Keysym::Up,
                "tab" => Keysym::Tab,
                "enter" => Keysym::Return,
                "esc" => Keysym::Escape,
                "bs" => Keysym::BackSpace,
                "pgdn" => Keysym::Page_Down,
                "pgup" => Keysym::Page_Up,
                "u" => Keysym::u,
                "w" => Keysym::w,
                "v" => Keysym::v,
                "a" => Keysym::a,
                "c" => Keysym::c,
                "del" => Keysym::Delete,
                "lt" => {
                    key(app, KeyIn { sym: Keysym::less, text: Some("<".into()), ctrl: false, shift: false, alt: false });
                    continue;
                }
                _ => return Err(format!("unknown key <{name}>")),
            };
            key(app, KeyIn { sym, text: None, ctrl: mods.contains('C'), shift: mods.contains('S'), alt: mods.contains('A') });
            if !is_open(app) {
                return Ok(());
            }
            continue;
        }
        let ch = rest.chars().next().unwrap_or(' ');
        rest = &rest[ch.len_utf8()..];
        key(app, KeyIn { sym: Keysym::new(ch as u32), text: Some(ch.to_string()), ctrl: false, shift: false, alt: false });
    }
    Ok(())
}

#[cfg(test)]
mod tests {

    #[test]
    fn select_all_keeps_the_ai_prefix() {
        assert_eq!(selected_text("< make it dark"), "make it dark");
        assert_eq!(selected_text("firefox"), "firefox");
        assert_eq!(keep_prefix("< x"), "<");
        assert_eq!(keep_prefix("x"), "");
    }

    use super::*;

    #[test]
    fn sink_names_are_shortened() {
        let hdmi = "Radeon High Definition Audio Controller HDMI / DisplayPort 4 Output [PL3493WQ] (Stereo)";
        assert_eq!(short_desc(hdmi), "PL3493WQ (HDMI / DisplayPort 4)");
        assert_eq!(short_desc("Ryzen HD Audio Controller Speaker"), "Speaker");
        assert_eq!(short_desc("USB-C Audio Analog Stereo"), "USB-C Audio Analog Stereo");
        assert_eq!(short_desc("AirPods"), "AirPods");
    }

    #[test]
    fn whole_words_win() {
        let heart = "red heart emotion love rotes herz";
        let bosnia = "flag: Bosnia & Herzegovina flag bosnia herzegowina";
        assert!(word_bonus(heart, "herz") > word_bonus(bosnia, "herz"));
        assert_eq!(word_bonus("cat face", "dog"), 0.0);
    }

    #[test]
    fn words_are_deleted() {
        let mut s = String::from("osd.timeout_ms 20");
        delete_word(&mut s);
        assert_eq!(s, "osd.timeout_ms ");
        delete_word(&mut s);
        assert_eq!(s, "osd.");
    }

    #[test]
    fn urls_are_encoded() {
        assert_eq!(url_encode("rust & wayland?"), "rust+%26+wayland%3F");
    }

    #[test]
    fn required_params_detected() {
        assert!(requires_params(&json!({ "required": ["id"] })));
        assert!(!requires_params(&json!({ "properties": {} })));
    }
}
