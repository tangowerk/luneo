//! Search and modes of the panel card (M11a; the former command palette): one search-first
//! list over apps, windows, key binds, actions and settings, plus the prefixes `=`
//! (calculator), `>` (shell command: Enter in a terminal, Ctrl+Enter in the background with
//! failures as a notice), `?` (web search) and `<` (ask the AI: the main area becomes the
//! conversation, see [`crate::ai`]).
//!
//! The card ([`crate::card`]) owns the surface and the layout; this module owns the query
//! (with a cursor), the entries and the main area's list. Enter runs the default of the
//! selected entry, Tab opens its sub-actions, irreversible actions need a second Enter. Theme
//! entries preview live while selected. Ranking: fuzzy score (nucleo) plus frecency; matched
//! title characters are highlighted.

use std::cell::Cell;
use std::time::Instant;

use luneo_proto::{Call, Class};
use luneo_render::{Canvas, Font};
use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Matcher, Utf32Str};
use serde_json::{Value as Json, json};
use smithay_client_toolkit::seat::keyboard::Keysym;

use crate::app::{App, KeyIn};
use crate::frecency::{self, Frecency};
use crate::items::{Item, Kind as ItemKind, Urgency};
use crate::panel::{self, Hit, Hits};
use crate::theme::Theme;
use crate::{actions, apps, calc, spawn, ui};

pub mod chatctx;
mod chatpick;
mod dirs;
pub use dirs::{DirFor, open_folders};

pub const ROW_H: f32 = 40.0;
/// Icon column of the list.
const ICON: f32 = 24.0;
/// Visible list rows before the first paint measured the main area.
const ROWS: usize = 8;
/// Entries kept after ranking.
const MAX_RESULTS: usize = 60;
/// File hits shown in the full search (B-126).
const FILE_ROWS: usize = 6;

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
    /// A theme in the theme picker.
    Theme,
    /// A clipboard history entry.
    Clip,
    Emoji,
    /// System menu entry (power, toggles, audio output, displays).
    Menu,
    /// A Bluetooth device (M11c).
    Device,
    /// An audio output, input or app stream (M11c audio mode).
    Sound,
    /// A network connection or Wi-Fi in range (M11c network mode).
    Net,
    /// The same entry in the full palette (tagged).
    System,
    /// A described key bind (Enter replays it); lookup rows without a bind (prefixes,
    /// overlay keys) only inform.
    Key,
    /// A chat (B-116): Enter opens it in the Chats mode.
    Chat,
    /// A file or folder (B-126): Enter opens it, Ctrl+Enter its folder.
    File,
    /// A browser bookmark (B-199 step 4b): Enter opens it (in the browser app whose address is
    /// being edited, else as an app of its own).
    Bookmark,
    /// A page from the browser's history.
    History,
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
            Kind::Key => "keys",
            Kind::Chat => "chat",
            Kind::File => "file",
            Kind::Bookmark => "bookmark",
            Kind::History => "history",
            Kind::Device => "bluetooth",
            Kind::Sound => "audio",
            Kind::Net => "network",
            Kind::Sub | Kind::Theme | Kind::Clip | Kind::Emoji | Kind::Menu => "",
        }
    }

    /// Heading of the kind's group in the full palette's search results (B-079); empty: no
    /// heading (calculator, shell, web, AI lines stay on top as they are).
    fn group(self) -> &'static str {
        match self {
            Kind::App => "Apps",
            Kind::Window => "Windows",
            Kind::Key => "Keys",
            Kind::Action => "Actions",
            Kind::Setting => "Settings",
            Kind::System | Kind::Menu => "System",
            Kind::Device => "Bluetooth",
            Kind::Sound => "Audio",
            Kind::Net => "Network",
            Kind::Undo => "Undo",
            Kind::Chat => "Chats",
            Kind::File => "Files",
            Kind::Bookmark => "Bookmarks",
            Kind::History => "History",
            _ => "",
        }
    }

    /// Ranking bias for equal fuzzy scores.
    fn bias(self) -> f32 {
        match self {
            Kind::App => 12.0,
            Kind::Window => 10.0,
            Kind::Key => 8.0,
            Kind::Setting => 4.0,
            Kind::Bookmark => 2.0,
            // Thousands of pages: a page beats an app only by fitting clearly better.
            Kind::History => -8.0,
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
    /// Opens an address as a browser app (browser.rs).
    Url(String),
    /// Opens an address in this browser app's tab (the address in the status line, Ctrl+L).
    Navigate(u32, String),
    /// Shows a dry run's effect in the footer.
    DryRun(Call),
    /// Sends the text to the AI.
    Ai(String),
    /// Masked input of the API key for a provider.
    SecretInput(String),
    /// Masked input of the password for a Wi-Fi network in range (SSID).
    WifiPassword(String),
    /// Picks a background for the shown theme.
    /// Pastes a clipboard history entry (Ctrl+Enter or Ctrl+C: copies it only).
    Clip(u64),
    /// Inserts an emoji (Ctrl+Enter or Ctrl+C: copies it only).
    Emoji(String),
    /// Opens a system menu list (`audio`, `mirror`, `scale:<monitor>`) as the sub-menu.
    Menu(String),
    /// Replays a key combination (`SUPER+Return`) once the card has let go of the keyboard.
    Bind(String),
    /// A choice for a portal request (question id, row): the user's approval, never an action.
    Portal(u64, usize),
    /// Continues a stored conversation (History).
    Chat(String),
    /// Makes a provider's model the default (Models).
    Model(String, String),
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
    /// Clipboard history.
    Clipboard,
    Emoji,
    /// System menu: power, toggles, audio output, displays.
    Menu,
    /// Every key bind, palette prefix and overlay key (F1).
    Keys,
    /// Setup (M12b, crate::setup).
    Setup,
    /// Bluetooth devices (M11c, crate::bluetooth).
    Bluetooth,
    /// Outputs, inputs and apps with volume (M11c).
    Audio,
    /// Wi-Fi, wired and VPN connections (M11c, crate::network).
    Network,
    /// YouTube music search and player (B-100, crate::music).
    Music,
    /// WhatsApp chats (B-116, crate::chats): list left, the chat right.
    Chats,
    /// A folder for a workspace or a window (B-159, palette/dirs.rs): workspaces, recent folders,
    /// repositories, a typed path.
    Folder,
    /// The Agents app (B-189): every agent session, today's ended ones, a new one.
    Agents,
    /// The start page chat's stored conversations (B-208 step 3b).
    History,
    /// The start page chat's model switcher: every provider's models (B-208 step 3b).
    Models,
}

impl Mode {
    /// Modes whose rows show live state: Enter keeps them open.
    fn live(self) -> bool {
        matches!(self, Mode::Bluetooth | Mode::Audio | Mode::Network | Mode::Music | Mode::Agents)
    }

    pub fn parse(s: &str) -> Option<Mode> {
        match s {
            "all" => Some(Mode::All),
            "keys" | "shortcuts" => Some(Mode::Keys),
            "themes" | "theme" => Some(Mode::Themes),
            "clipboard" | "clip" => Some(Mode::Clipboard),
            "emoji" | "emojis" => Some(Mode::Emoji),
            "menu" | "system" => Some(Mode::Menu),
            "setup" | "settings" => Some(Mode::Setup),
            "bluetooth" | "bt" => Some(Mode::Bluetooth),
            "audio" | "sound" | "volume" => Some(Mode::Audio),
            "network" | "net" | "wifi" | "wlan" => Some(Mode::Network),
            "music" | "musik" | "youtube" | "yt" => Some(Mode::Music),
            "chats" | "chat" | "whatsapp" | "wa" => Some(Mode::Chats),
            "folder" | "folders" | "dir" => Some(Mode::Folder),
            "agents" | "agent" | "agenten" | "sessions" => Some(Mode::Agents),
            "history" | "chathistory" | "verlauf" => Some(Mode::History),
            "models" | "model" | "modelle" => Some(Mode::Models),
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
    /// An agent session (B-189): its test monitor's picture (image key, w, h) with a caption above
    /// the text. With a monitor name luneo-wm draws the picture live (key unused, w × h the
    /// monitor's size; PiP step 3).
    Session(String, Option<(u64, u32, u32)>, String, Option<String>),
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
    /// Ctrl+Enter alternative (shell: in a terminal).
    pub alt: Option<Run>,
    /// Detail in the warn colour (invalid input).
    pub warn: bool,
    /// Ordering for an empty query among unused entries (windows: focus history).
    order: i64,
    /// App icon (image key) of apps and windows; thumbnail of pictures.
    pub icon: Option<u64>,
    /// Picker preview: background plus theme colour swatches.
    pub preview: Option<(Preview, Vec<luneo_render::Rgba>)>,
    /// Title characters (char indices) matching the query, highlighted.
    pub hl: Vec<u32>,
    /// Row glyph and tag overriding the kind's (Bluetooth devices).
    pub glyph: Option<&'static str>,
    pub tag: Option<&'static str>,
    /// Section heading in modes that group their rows (Bluetooth, audio, network).
    pub group: String,
    /// Volume bar on the right: (percent, muted) (audio mode).
    pub level: Option<(u8, bool)>,
    /// Quick settings tile drawn as switched on.
    pub on: bool,
    /// Emoji mode: German name and skin tones (B-011).
    emoji: Option<Box<EmojiExtra>>,
}

#[derive(Clone, Debug)]
struct EmojiExtra {
    name_de: String,
    words_de: String,
    words_en: String,
    tones: Vec<String>,
}

impl Entry {
    fn new(kind: Kind, key: impl Into<String>, title: impl Into<String>, detail: impl Into<String>, run: Run) -> Entry {
        let (title, detail) = (title.into(), detail.into());
        Entry { kind, key: key.into(), hay: format!("{title} {detail}"), title, detail, run, alt: None, warn: false, order: i64::MAX, icon: None, preview: None, hl: Vec::new(), glyph: None, tag: None, group: String::new(), level: None, on: false, emoji: None }
    }

    fn hay(mut self, h: impl Into<String>) -> Entry {
        self.hay = h.into();
        self
    }
}

/// Masked input in the search field.
#[derive(Clone, Debug, PartialEq)]
enum Secret {
    /// API key for an AI provider.
    ApiKey(String),
    /// Password of a Wi-Fi network in range.
    Wifi(crate::network::Wifi),
    /// A model name typed by hand (Setup → AI, when the provider gives no list). Shown in clear.
    Model(String),
    /// The PIN a Moonlight device shows while it pairs (device name). Shown in clear.
    StreamPin(String),
}

impl Secret {
    fn label(&self) -> String {
        match self {
            Secret::ApiKey(p) => format!("API key for {p}: "),
            Secret::Wifi(w) => format!("Password for {}: ", w.ssid),
            Secret::Model(p) => format!("Model for {p}: "),
            Secret::StreamPin(d) => format!("PIN shown on {d}: "),
        }
    }
}

struct Sub {
    title: String,
    items: Vec<Entry>,
    sel: usize,
    scroll: usize,
}

/// Where the card's keyboard selection is (M11a).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Area {
    /// The main list (results, modes, the dashboard's recent list).
    #[default]
    Main,
    /// The dashboard's workspace row.
    Ws,
    /// Quick settings.
    Left,
    /// The feed: needs and notifications.
    Right,
}

/// The open card's search and main area (the card is open exactly while this exists).
impl Palette {
    /// Footer message (text, is error); None clears it.
    pub fn set_note(&mut self, n: Option<(String, bool)>) {
        self.note = n;
    }
}

pub struct Palette {
    pub query: String,
    /// Cursor in the query (byte offset on a char boundary).
    pub cursor: usize,
    pub area: Area,
    /// A still start page's copy (crate::card::shadow): no caret, nothing selected.
    pub still: bool,
    /// Selected quick setting tile.
    pub left_sel: usize,
    /// List rows that fit the main area (set while painting).
    pub rows: Cell<usize>,
    /// The live picture the painted preview wants (set while painting): test monitor and its
    /// rectangle (surface-local logical px).
    pub live_pic: std::cell::RefCell<Option<(String, [f32; 4])>>,
    /// The mode was entered from inside the card (F1, a menu entry): Esc returns to the search.
    back: bool,
    /// Keys mode opened with F1 from this view: its keys come first, Esc goes back to it.
    help_from: Option<(Mode, crate::viewkeys::ViewKeys)>,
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
    pub mode: Mode,
    matcher: Matcher,
    pub output: Option<String>,
    /// Key press → frame committed, last and worst (µs).
    pub key_us: (u64, u64),
    /// Provider whose API key is being typed (the query is masked).
    secret: Option<Secret>,
    /// Selected row of the AI view (confirm / undo).
    ai_sel: usize,
    /// AI view: lines scrolled up from the end (0: follows new output). Painting clamps it and
    /// keeps the view still while output grows.
    ai_scroll: Cell<usize>,
    /// AI view at the last paint: (lines, visible lines, search hits).
    ai_lines: Cell<(usize, usize, usize)>,
    /// Wheel pixels not yet turned into lines/rows.
    pub(crate) wheel: f32,
    /// Audio view: a volume bar being dragged (row, bar x, bar width).
    level_drag: Option<(usize, f32, f32)>,
    /// Search in the AI view (Ctrl+F): text and current hit (wraps at the hit count).
    ai_find: Option<(String, usize)>,
    /// Picked lines of the AI view (anchor, head; indices into all its lines): Ctrl+C copies them.
    ai_pick: Option<(usize, usize)>,
    /// Unfolded tool outputs: (turn index in the session, step index).
    ai_unfold: std::collections::HashSet<(usize, usize)>,
    /// AI view at the last paint: each line's text and, for a fold line, the output it opens.
    ai_text: std::cell::RefCell<Vec<(String, Option<(usize, usize)>)>>,
    /// Ctrl+A: the whole query is selected (typing replaces it, Backspace clears it).
    pub(crate) all: bool,
    /// The browser app whose address is being edited (Ctrl+L, a click on the address): an
    /// address opens there first.
    pub nav: Option<u32>,
    /// Folder mode: what is being placed ("Folder of workspace luneo", "Move kitty to …").
    dir_hint: String,
    /// The start page's keyboard is in the chat (right) instead of the launcher (left): Tab
    /// switches, the typed text moves along (B-208, KC 2026-12-20).
    pub chat: bool,
    /// Opened after ≥ 15 min away from the conversation: when the start page last closed (the
    /// "since you left" card under it, gone once something is typed; B-208 step 3).
    pub brief: Option<std::time::Instant>,
    /// The chat's context chips (B-208 step 4).
    pub ctx: chatctx::Ctx,
    /// Super+I over a focused app: only the chat, as a popup over it ("Big" makes it the start
    /// page; B-208 step 4).
    pub popup: bool,
}

impl Palette {
    /// Selected row of the shown list.
    pub fn sel(&self) -> usize {
        self.sub.as_ref().map_or(self.sel, |s| s.sel)
    }

    pub(crate) fn new(output: Option<String>) -> Palette {
        Palette {
            query: String::new(),
            cursor: 0,
            area: Area::Main,
            still: false,
            left_sel: 0,
            rows: Cell::new(ROWS),
            live_pic: Default::default(),
            back: false,
            help_from: None,
            base: Vec::new(),
            results: Vec::new(),
            sel: 0,
            scroll: 0,
            sub: None,
            confirm: None,
            note: None,
            preview_from: None,
            mode: Mode::All,
            matcher: Matcher::new(nucleo_matcher::Config::DEFAULT),
            output,
            key_us: (0, 0),
            secret: None,
            ai_sel: 0,
            ai_scroll: Cell::new(0),
            ai_lines: Cell::new((0, 0, 0)),
            wheel: 0.0,
            level_drag: None,
            ai_find: None,
            ai_pick: None,
            ai_unfold: std::collections::HashSet::new(),
            ai_text: std::cell::RefCell::new(Vec::new()),
            chat: false,
            brief: None,
            ctx: chatctx::Ctx::default(),
            popup: false,
            all: false,
            nav: None,
            dir_hint: String::new(),
        }
    }
}

/// Builds the palette state for `mode` and `query` without showing the card (offscreen
/// snapshots); [`snapshot_end`] drops it again.
/// The open panel's search text.
pub fn query_of(app: &App) -> String {
    app.ui.pal.open.as_ref().map(|p| p.query.clone()).unwrap_or_default()
}

pub fn snapshot_begin(app: &mut App, mode: Mode, query: &str) {
    if app.ui.pal.frecency.is_none() {
        app.ui.pal.frecency = Some(Frecency::open(frecency::default_path()));
    }
    app.ui.pal.apps.refresh();
    app.refresh_icon_theme();
    let mut pal = Palette::new(None);
    pal.mode = mode;
    app.ui.pal.open = Some(Box::new(pal));
    if mode == Mode::Setup {
        crate::setup::enter(app);
    }
    let base = build_base(app);
    if let Some(p) = app.ui.pal.open.as_mut() {
        p.base = base;
        p.query = query.into();
        p.cursor = p.query.len();
    }
    search(app);
}

pub fn snapshot_end(app: &mut App) {
    let big = app.ui.pal.open.take().is_some_and(|p| matches!(p.mode, Mode::Clipboard | Mode::Emoji));
    if big {
        app.clip.unload();
        // SAFETY: malloc_trim only releases free heap memory.
        unsafe { libc::malloc_trim(0) };
    }
}

/// Palette state that outlives one opening.
#[derive(Default)]
pub struct State {
    pub open: Option<Box<Palette>>,
    pub(crate) apps: apps::Index,
    pub(crate) frecency: Option<Frecency>,
    /// What the folder mode places (B-159): set before it opens.
    dir_for: Option<DirFor>,
    /// The next opening is the chat popup over the focused app (B-208 step 4).
    popup_next: bool,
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

/// Open windows: the focused one first, then by age. A hidden app comes onto the active monitor.
fn windows(app: &App) -> Vec<Entry> {
    let st = &app.core.wm;
    st.windows
        .iter()
        .filter(|w| !w.app_id.is_empty() || !w.title.is_empty())
        .enumerate()
        .map(|(n, w)| {
            let place = match st.workspaces.iter().find(|i| i.id == w.workspace && !w.hidden) {
                Some(v) => format!("on {}", v.output),
                None => "hidden".to_string(),
            };
            let title = if w.title.is_empty() { w.app_id.clone() } else { w.title.clone() };
            let addr = format!("0x{:x}", w.id);
            let ident = app.ui.ov.ident(&addr).map(str::to_string);
            // A browser app by its site, not by Chrome's app id for luneo's extension.
            let class = crate::browser::site(app, w).unwrap_or_else(|| w.app_id.clone());
            let detail = match &ident {
                Some(i) => format!("{class} · {place} · {i}"),
                None => format!("{class} · {place}"),
            };
            let name = if w.hidden { "app.show" } else { "window.focus" };
            let run = Run::Call(Call { name: name.into(), params: json!({ "address": addr }) });
            let mut e = Entry::new(Kind::Window, format!("win:{}", w.app_id), title, detail, run)
                .hay(format!("{} {} {place} {}", w.app_id, w.title, ident.unwrap_or_default()));
            e.order = if w.id == st.focus.0 { 0 } else { n as i64 + 1 };
            let icon = app.ui.pal.apps.for_class(&w.app_id).map(|a| a.icon.clone()).filter(|i| !i.is_empty());
            e.icon = Some(app.images.icon(icon.as_deref().unwrap_or(&w.app_id.to_lowercase())));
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
            let mut e = Entry::new(Kind::App, format!("app:{}", a.id), a.name.clone(), detail, Run::Call(launch(&a.id, None, true)))
                .hay(format!("{} {} {} {bin}", a.name, a.generic, a.keywords));
            e.icon = (!a.icon.is_empty()).then(|| images.icon(&a.icon));
            e
        })
        .collect()
}

/// `focus`: Enter on an app focuses its most recent window if it has one (launch-or-focus).
fn launch(id: &str, action: Option<&str>, focus: bool) -> Call {
    let mut p = json!({ "id": id });
    if focus {
        p["focus"] = json!(true);
    }
    if let Some(a) = action {
        p["action"] = json!(a);
    }
    Call { name: "app.launch".into(), params: p }
}

fn requires_params(schema: &Json) -> bool {
    schema.get("required").and_then(Json::as_array).is_some_and(|r| !r.is_empty())
}

/// Actions the system menu lists with their state (not repeated as plain action entries).
const MENU_ACTIONS: &[&str] = &[
    "lock",
    "screensaver.show",
    "system.suspend",
    "system.hibernate",
    "system.logout",
    "system.restart_wm",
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
    add("saver", "Screensaver".into(), String::new(), call("screensaver.show", json!({})), "screen saver idle clock particles bildschirmschoner");
    add("suspend", "Suspend".into(), String::new(), call("system.suspend", json!({})), "sleep standby");
    if crate::lock::can(app, "CanHibernate").is_some_and(|c| c != "na" && c != "no") {
        add("hibernate", "Hibernate".into(), String::new(), call("system.hibernate", json!({})), "disk");
    }
    add("logout", "Log out".into(), String::new(), call("system.logout", json!({})), "logout exit session");
    add("restartwm", "Restart luneo-wm".into(), "Without logging out; closes every app".into(), call("system.restart_wm", json!({})), "restart reload compositor window manager wm session neu starten");
    add("reboot", "Restart".into(), String::new(), call("system.reboot", json!({})), "reboot");
    add("shutdown", "Shut down".into(), String::new(), call("system.shutdown", json!({})), "power off poweroff");
    let windows = app.core.wm.windows.len();
    add("setup", "Setup".into(), "All settings".into(), call("panel.show", json!({ "mode": "setup" })), "settings preferences configure options config");
    add("closeall", "Close all windows".into(), format!("{windows} open"), call("window.close_all", json!({})), "quit kill everything apps");
    if app.cap.wl.available() {
        let cap = |mode: &str, target: &str, delay: u32| call("capture.start", json!({ "mode": mode, "target": target, "delay": delay }));
        add("shot", "Screenshot".into(), "select".into(), cap("screenshot", "select", 0), "capture screen region window print");
        add("shot3", "Screenshot in 3 s".into(), "monitor".into(), cap("screenshot", "monitor", 3), "capture delay timer");
        add("shot5", "Screenshot in 5 s".into(), "monitor".into(), cap("screenshot", "monitor", 5), "capture delay timer");
        add("edit", "Edit last screenshot".into(), String::new(), call("capture.edit", json!({})), "annotate draw arrow markup pixelate crop");
        add("text", "Recognise text".into(), "select".into(), cap("text", "select", 0), "ocr text read copy capture");
        add("color", "Colour picker".into(), String::new(), cap("color", "select", 0), "color colour pick eyedropper hex");
        add("explain", "Explain screen region".into(), "select".into(), cap("explain", "select", 0), "ai what is this erklären explain capture");
        add("translate", "Translate screen region".into(), "select".into(), cap("translate", "select", 0), "ai übersetzen translate language capture");
    }
    let dnd = app.core.config.notify.dnd;
    add("dnd", "Do not disturb".into(), on_off(dnd).into(), call("notify.dnd", json!({ "on": !dnd })), "dnd notifications quiet");
    let awake = app.core.idle.stay_awake;
    add("awake", "Stay awake".into(), on_off(awake).into(), call("idle.stay_awake", json!({ "on": !awake })), "idle caffeine");
    if crate::system::nightlight_available(app) {
        let n = app.core.config.display.nightlight;
        add("nightlight", "Nightlight".into(), on_off(n).into(), call("display.nightlight", json!({ "on": !n })), "night light warm sunset");
    }
    if let Some(a) = &app.core.audio {
        let outs = a.outputs();
        let cur = outs.iter().find(|o| o.default).map_or_else(|| "none".to_string(), |o| short_desc(&o.desc));
        add("audio", "Audio output".into(), cur, Run::Menu("audio".into()), "sound speaker headphones sink device");
    }
    if let Some(b) = app.core.bluetooth.as_ref().filter(|b| b.adapter.is_some()) {
        add("bluetooth", "Bluetooth".into(), b.summary(), call("panel.show", json!({ "mode": "bluetooth" })), "bt devices headphones pair connect");
    }
    // Mirroring (B-156): with two monitors or more; the detail says what mirrors now.
    let all = crate::monitors::list(app);
    if all.iter().filter(|m| m.connected() && (m.placed() || !m.mirror.is_empty())).count() > 1 {
        let now: Vec<String> = all
            .iter()
            .filter(|m| !m.mirror.is_empty())
            .map(|m| format!("{} shows {}", m.name.as_deref().unwrap_or(""), m.mirror))
            .collect();
        let detail = if now.is_empty() { "off".to_string() } else { now.join(", ") };
        add("mirror", "Mirror displays".into(), detail, Run::Menu("mirror".into()), "mirror duplicate clone beamer projector presentation spiegeln monitor screen");
    }
    let mons = crate::system::monitors(app);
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
        "music" => "\u{f075a}",
        "lock" => "\u{f023}",
        "saver" => "\u{f017}",
        "suspend" => "\u{f186}",
        "hibernate" => "\u{f2dc}",
        "logout" => "\u{f08b}",
        "restartwm" => "\u{f2d2}",
        "reboot" => "\u{f021}",
        "shutdown" => "\u{f011}",
        "dnd" => "\u{f1f6}",
        "awake" => "\u{f0f4}",
        "nightlight" => "\u{f0eb}",
        "shot" | "shot3" | "shot5" => "\u{f030}",
        "text" => "\u{f031}",
        "color" => "\u{f1fb}",
        "audio" => "\u{f028}",
        "bluetooth" => "\u{f00af}",
        "btsearch" => "\u{f0349}",
        "network" => "\u{f05a9}",
        "agents" => "\u{f06a9}",
        "wifi" => "\u{f05a9}",
        "wifioff" => "\u{f05aa}",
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
        let mons: Vec<crate::monitors::Mon> =
            crate::monitors::list(app).into_iter().filter(|m| m.placed() || !m.mirror.is_empty()).collect();
        for m in &mons {
            let Some(name) = &m.name else { continue };
            for of in mons.iter().filter(|o| o.name != m.name && o.placed()) {
                let Some(of) = &of.name else { continue };
                let on = m.mirror == *of;
                v.push(sub(format!("{name} shows {of}"), if on { "current" } else { "" }, call("display.mirror", json!({ "output": name, "of": of }))));
            }
        }
        for m in mons.iter().filter(|m| !m.mirror.is_empty()) {
            let Some(name) = &m.name else { continue };
            v.push(sub(format!("Stop mirroring on {name}"), "", call("display.mirror", json!({ "output": name }))));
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
            Entry::new(Kind::Action, format!("act:{}", a.name), action_title(&a.summary), a.name.clone(), run)
                .hay(format!("{} {}", a.name.replace(['.', '_'], " "), a.summary))
        })
        .collect()
}

/// A row title from an action's summary, which is written for agents ("Open the panel; mode: all
/// (default), themes, …" → "Open the panel"): its first clause, at most 72 characters (Take 9 #46).
fn action_title(summary: &str) -> String {
    let cut = [": ", "; ", " (", ". ", " – ", ", or "].iter().filter_map(|p| summary.find(p)).min().unwrap_or(summary.len());
    let t = summary[..cut].trim_end_matches(['.', ',', ':']).trim();
    if t.chars().count() <= 72 { t.to_string() } else { format!("{}…", t.chars().take(71).collect::<String>().trim_end()) }
}

/// Kinds whose haystack is long or not the user's own words (action summaries, thousands of browser
/// pages): a fuzzy hit spread over it is noise, so every query word must occur in it (Take 9 #46,
/// #66: "music Moebius FM" listed shopping pages and raw action texts).
fn words_only(kind: Kind) -> bool {
    matches!(kind, Kind::Action | Kind::Bookmark | Kind::History)
}

/// Every word of `ql` (lowercase query) occurs in `hay` (any case).
fn has_words(hay: &str, ql: &str) -> bool {
    let h = hay.to_lowercase();
    ql.split_whitespace().all(|w| h.contains(w))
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
        Mode::Clipboard => return clip_entries(app),
        Mode::Emoji => return emoji_entries(app),
        Mode::Menu => return menu_entries(app),
        Mode::History => return chatpick::history_entries(app),
        Mode::Models => return chatpick::model_entries(app),
        Mode::Keys => {
            let mut v = Vec::new();
            if let Some((_, (name, keys))) = app.ui.pal.open.as_ref().and_then(|p| p.help_from) {
                for (i, (k, what)) in keys.iter().enumerate() {
                    let mut e = Entry::new(Kind::Key, format!("view:{i}"), what.to_string(), k.to_string(), Run::None)
                        .hay(format!("{what} {k}"));
                    e.order = i as i64;
                    e.group = format!("In {name}");
                    v.push(e);
                }
            }
            let n = v.len() as i64;
            v.extend(key_entries(app, true).into_iter().map(|mut e| {
                e.order += n;
                if n > 0 {
                    e.group = "Everywhere".into();
                }
                e
            }));
            return v;
        }
        Mode::Setup => return Vec::new(),
        Mode::Bluetooth => return bt_entries(app),
        Mode::Audio => return audio_entries(app),
        Mode::Network => return net_entries(app, true),
        Mode::Music => return music_entries(app),
        // Painted by crate::chats.
        Mode::Chats => return Vec::new(),
        Mode::Folder => return dirs::entries(app),
        Mode::Agents => {
            crate::agents::refresh_details(app);
            crate::agents::page_tick(app);
            return agent_app_entries(app);
        }
    }
    let mut v = windows(app);
    v.push(
        Entry::new(Kind::System, "menu:music", "Music", "search YouTube and play", call("panel.show", json!({ "mode": "music" })))
            .hay("music musik youtube player song lied"),
    );
    // The panel's own views, findable by name (they were only reachable by tile or key).
    for (mode, title, detail, hay) in [
        ("network", "Network", "Wi-Fi, wired, VPN: join, connect, forget", "network net wifi wlan wi-fi vpn netzwerk"),
        ("chats", "Chats", "WhatsApp: your chats, read and answer", "chats chat whatsapp messages nachrichten"),
        ("audio", "Audio", "outputs, inputs and the volume of each app", "audio sound volume mixer lautstärke ton"),
        ("clipboard", "Clipboard", "history of copied text and images", "clipboard clip history zwischenablage"),
        ("emoji", "Emoji", "pick and copy an emoji", "emoji emojis smiley"),
        ("keys", "Key binds", "every shortcut, Enter runs it", "keys shortcuts binds tasten kürzel"),
        ("agents", "Agents", "coding-agent sessions: who waits, jump in, a new one", "agents agent agenten sessions sitzungen claude opencode agy codex"),
    ] {
        v.push(Entry::new(Kind::System, format!("mode:{mode}"), title, detail, call("panel.show", json!({ "mode": mode }))).hay(hay));
    }
    v.extend(dirs::palette_entries(app));
    // Every Setup page by its name ("Keyboard layout", "Default apps"): a name typed in the
    // search must reach the page, not an action with a similar summary.
    let mut i = 0;
    while let Some((id, label)) = crate::setup::nav_info(i) {
        i += 1;
        v.push(
            Entry::new(Kind::System, format!("setup:{id}"), label, "Setup page", call("panel.show", json!({ "mode": "setup", "page": id })))
                .hay(format!("{label} setup settings einstellungen")),
        );
    }
    v.extend(chat_entries(app));
    v.extend(page_entries(app));
    v.extend(app_entries(&app.ui.pal, &app.images));
    v.extend(action_entries());
    v.extend(menu_entries(app).into_iter().map(|e| Entry { kind: Kind::System, ..e }));
    v.extend(setting_entries(app));
    v.extend(undo_entry(app));
    v.extend(key_entries(app, false));
    v.extend(bt_devices(app, false));
    v.extend(drive_entries(app));
    v.extend(net_entries(app, false));
    v
}

/// Lookup rows as entries: described binds (Enter replays them) and, with `all`, the palette
/// prefixes and overlay keys too.
fn key_entries(app: &App, all: bool) -> Vec<Entry> {
    let mut v = Vec::new();
    for g in &app.ui.card.lookup {
        for r in &g.rows {
            if r.combo.is_none() && !all {
                continue;
            }
            let keys = r.keys.join(" ");
            let run = r.combo.clone().map_or(Run::None, Run::Bind);
            let mut e = Entry::new(Kind::Key, format!("key:{}", r.name), r.name.clone(), keys.clone(), run)
                .hay(format!("{} {} {keys}", r.name, g.name));
            e.order = v.len() as i64;
            if all {
                e.detail = format!("{keys} · {}", g.name);
            }
            v.push(e);
        }
    }
    v
}

/// Bluetooth devices as entries: in the Bluetooth mode (`mode`) paired and nearby ones grouped,
/// in the full palette only paired ones.
fn bt_devices(app: &App, mode: bool) -> Vec<Entry> {
    let Some(b) = app.core.bluetooth.as_ref().filter(|b| b.adapter.as_ref().is_some_and(|a| a.powered)) else { return Vec::new() };
    let mut v = Vec::new();
    let searching = b.discovering();
    for d in &b.devices {
        // Nearby: only devices that tell a name (the rest are mostly anonymous LE beacons).
        if !d.paired && (!mode || d.rssi.is_none() || !d.named) {
            continue;
        }
        let p = json!({ "device": d.address });
        let (run, verb) = match (d.paired, d.connected) {
            (true, true) => (call("bluetooth.disconnect", p), "disconnect"),
            (true, false) => (call("bluetooth.connect", p), "connect"),
            (false, _) => (call("bluetooth.pair", p), "pair"),
        };
        let detail = match b.busy.get(&d.address) {
            Some(s) => format!("{s} …"),
            None if d.connected => match d.battery {
                Some(p) => format!("connected · {p} %"),
                None => "connected".into(),
            },
            None if d.paired => "not connected".into(),
            None => signal(d.rssi),
        };
        let title = if d.named { d.name.clone() } else { d.address.clone() };
        let mut e = Entry::new(Kind::Device, format!("bt:{}", d.address), title.clone(), detail, run)
            .hay(format!("{title} {} bluetooth {verb} {}", d.kind(), d.address));
        e.glyph = Some(d.glyph());
        if mode {
            e.tag = Some(d.kind());
            e.group = if d.paired {
                "Paired".into()
            } else if searching {
                "Nearby · searching …".into()
            } else {
                "Nearby".into()
            };
        }
        e.order = v.len() as i64;
        v.push(e);
    }
    v
}

fn signal(rssi: Option<i16>) -> String {
    let n = match rssi.unwrap_or(-100) {
        r if r >= -60 => 4,
        r if r >= -70 => 3,
        r if r >= -80 => 2,
        _ => 1,
    };
    let bars = ["▂", "▄", "▆", "█"];
    (0..4).map(|i| if i < n { bars[i] } else { "·" }).collect()
}

/// The Bluetooth mode: the power row, devices, and "search again" when discovery ended.
/// Mounted removable drives: Enter ejects, the alt run opens the folder.
fn drive_entries(app: &App) -> Vec<Entry> {
    app.core
        .drives
        .list
        .iter()
        .filter_map(|d| {
            let m = d.mount.as_ref()?;
            let detail = format!("{} · {} · {}", d.device, crate::drives::size_text(d.size), m);
            let e = Entry::new(Kind::Action, format!("drive:{}", d.device), format!("Eject {}", d.label), detail, call("drive.eject", json!({ "drive": d.device })))
                .hay(format!("eject unmount remove drive usb stick sd card {} {}", d.label, d.device));
            Some(e)
        })
        .collect()
}

fn bt_entries(app: &App) -> Vec<Entry> {
    let mut v = Vec::new();
    let Some(b) = app.core.bluetooth.as_ref() else { return v };
    let Some(a) = &b.adapter else {
        let detail = if b.error.is_some() || app.core.bluetooth.as_ref().is_some_and(|b| b.devices.is_empty()) { "no adapter (is bluetoothd running?)" } else { "" };
        v.push(Entry::new(Kind::Menu, "menu:bluetooth", "Bluetooth", detail, Run::None));
        return v;
    };
    let detail = if a.powered { format!("on · {}", a.name) } else { "off".into() };
    let mut e = Entry::new(Kind::Menu, "menu:bluetooth", "Bluetooth", detail, call("bluetooth.power", json!({ "on": !a.powered })))
        .hay("bluetooth power on off");
    e.order = 0;
    v.push(e);
    let devs = bt_devices(app, true);
    let nearby = devs.iter().any(|e| e.group.starts_with("Nearby"));
    v.extend(devs);
    if a.powered && !b.discovering() {
        let mut s = Entry::new(Kind::Menu, "menu:btsearch", "Search for devices", if nearby { "" } else { "none found nearby" }, call("bluetooth.discover", json!({ "on": true })))
            .hay("search scan discover nearby new device");
        s.group = "Nearby".into();
        v.push(s);
    }
    for (i, e) in v.iter_mut().enumerate() {
        e.order = i as i64;
    }
    v
}

/// Short sink/source name with its kind for the audio mode.
fn device_title(desc: &str) -> String {
    short_desc(desc)
}

/// The audio mode: outputs, inputs, apps playing sound, each with its volume.
fn audio_entries(app: &App) -> Vec<Entry> {
    let mut v = Vec::new();
    let Some(a) = &app.core.audio else {
        v.push(Entry::new(Kind::Menu, "menu:audio", "Audio", "no PipeWire connection", Run::None));
        return v;
    };
    for (input, list) in [(false, a.outputs()), (true, a.inputs())] {
        let target = if input { "input" } else { "output" };
        for o in list {
            let p = json!({ "target": target, "device": o.name });
            let run = if o.default {
                let mut m = p.clone();
                m["mute"] = json!(!o.muted);
                call("audio.mute", m)
            } else {
                call(if input { "audio.input" } else { "audio.output" }, json!({ "name": o.name }))
            };
            let title = device_title(&o.desc);
            let mut e = Entry::new(Kind::Sound, format!("snd:{target}:{}", o.name), title.clone(), "", run)
                .hay(format!("{title} {} {target} {}", o.desc, if input { "microphone mic source record" } else { "speaker headphones sink" }));
            e.glyph = Some(if input { "\u{f036c}" } else if o.desc.to_lowercase().contains("headphone") || o.name.starts_with("bluez") { "\u{f02cb}" } else { "\u{f04c3}" });
            e.tag = Some(if o.default { "default" } else { "" });
            e.group = if input { "Inputs".into() } else { "Outputs".into() };
            e.level = o.percent.map(|p| (p, o.muted));
            v.push(e);
        }
    }
    let outs = a.outputs();
    for st in a.streams() {
        let mut detail = st.media.clone();
        if st.pinned
            && let Some(o) = outs.iter().find(|o| Some(&o.name) == st.output.as_ref())
        {
            let d = format!("→ {}", device_title(&o.desc));
            detail = if detail.is_empty() { d } else { format!("{detail} {d}") };
        }
        let mut e = Entry::new(Kind::Sound, format!("snd:app:{}", st.id), st.app.clone(), detail, call("audio.mute", json!({ "app": st.id.to_string(), "mute": !st.muted })))
            .hay(format!("{} {} app stream playing", st.app, st.media));
        let icon = if st.icon.is_empty() { st.app.to_lowercase().replace(' ', "-") } else { st.icon.clone() };
        e.icon = Some(app.images.icon(&icon));
        e.tag = Some("");
        e.group = "Apps".into();
        e.level = st.percent.map(|p| (p, st.muted));
        v.push(e);
    }
    for (i, e) in v.iter_mut().enumerate() {
        e.order = i as i64;
    }
    v
}

/// audio.volume / audio.mute parameters naming an audio mode row.
fn sound_params(e: &Entry) -> Option<serde_json::Value> {
    let rest = e.key.strip_prefix("snd:")?;
    let (kind, name) = rest.split_once(':')?;
    match kind {
        "app" => Some(json!({ "app": name })),
        "output" | "input" => Some(json!({ "target": kind, "device": name })),
        _ => None,
    }
}

fn wifi_bars(strength: u8) -> String {
    let n = match strength {
        s if s >= 75 => 4,
        s if s >= 50 => 3,
        s if s >= 25 => 2,
        _ => 1,
    };
    let bars = ["▂", "▄", "▆", "█"];
    (0..4).map(|i| if i < n { bars[i] } else { "·" }).collect()
}

/// The network mode (`mode`): the Wi-Fi row, active connections, saved ones, networks in
/// range. In the full palette (`!mode`) saved connections only (Enter connects/disconnects).
fn net_entries(app: &App, mode: bool) -> Vec<Entry> {
    let mut v = Vec::new();
    let Some(n) = &app.core.network else {
        if mode {
            v.push(Entry::new(Kind::Menu, "menu:network", "Network", "NetworkManager not reachable", Run::None));
        }
        return v;
    };
    if mode && n.radio.iface.is_some() {
        let detail = match (n.radio.enabled, n.radio.hw_enabled) {
            (_, false) => "off (hardware switch)".to_string(),
            (true, _) => format!("on · {}", n.radio.iface.as_deref().unwrap_or("")),
            (false, _) => "off".to_string(),
        };
        let mut e = Entry::new(Kind::Menu, "menu:wifi", "Wi-Fi", detail, call("network.wifi", json!({ "on": !n.radio.enabled })))
            .hay("wifi wlan wireless power on off");
        e.key = if n.radio.enabled { "menu:wifi".into() } else { "menu:wifioff".into() };
        v.push(e);
    }
    let glyph = |kind: &str, strength: Option<u8>| -> &'static str {
        match kind {
            "wifi" => match strength {
                Some(s) if s >= 67 => "\u{f0928}",
                Some(s) if s >= 34 => "\u{f0925}",
                Some(_) => "\u{f0922}",
                None => "\u{f05a9}",
            },
            "ethernet" => "\u{f0200}",
            "vpn" | "wireguard" => "\u{f0582}",
            _ => "\u{f06f3}",
        }
    };
    let strength_of = |ssid: Option<&str>| ssid.and_then(|s| n.wifis.iter().find(|w| w.ssid == s)).map(|w| w.strength);
    // Saved connections: active ones first.
    let mut saved: Vec<&crate::network::Saved> = n.saved.iter().collect();
    saved.sort_by_key(|s| (n.active_of(&s.uuid).is_none(), s.kind != "ethernet", s.id.to_lowercase()));
    for s in saved {
        let active = n.active_of(&s.uuid);
        let in_range = strength_of(s.ssid.as_deref());
        // Wi-Fi that is neither up nor in range: only in the mode, and only when searched.
        let p = json!({ "network": s.uuid });
        // A connection still coming up: Enter tries again instead of cutting it off.
        let radio_off = s.kind == "wifi" && !n.radio.enabled && n.radio.iface.is_some();
        let run = match active {
            Some(a) if a.state == 2 => call("network.disconnect", p),
            // Wi-Fi switched off: Enter switches it on (NetworkManager then joins by itself).
            _ if radio_off => call("network.wifi", json!({ "on": true })),
            _ => call("network.connect", p),
        };
        let wired_wait = s.kind == "ethernet" && n.radio.wired_state == 70;
        let detail = match (n.busy.get(&s.uuid), active) {
            (Some(b), _) => format!("{b} …"),
            (None, Some(a)) if a.state == 1 && wired_wait => "waiting for an address … · Enter tries again".into(),
            (None, Some(a)) if a.state == 1 => "connecting … · Enter tries again".into(),
            (None, Some(_)) => match in_range {
                Some(st) => format!("connected · {}", wifi_bars(st)),
                None => "connected".into(),
            },
            (None, None) if s.kind == "ethernet" && n.radio.wired_iface.is_none() => {
                "no adapter yet · a dock can take a minute".into()
            }
            (None, None) => match (s.kind.as_str(), in_range) {
                ("wifi", _) if radio_off => "Wi-Fi is off · Enter turns it on".into(),
                ("wifi", Some(st)) => wifi_bars(st),
                ("wifi", None) => "not in range".into(),
                _ if !s.autoconnect => "manual".into(),
                _ => String::new(),
            },
        };
        if !mode && active.is_none() && s.kind == "wifi" && in_range.is_none() {
            continue;
        }
        let mut e = Entry::new(Kind::Net, format!("net:{}", s.uuid), s.id.clone(), detail, run)
            .hay(format!("{} {} {} network connect disconnect", s.id, s.kind, s.ssid.as_deref().unwrap_or("")));
        e.glyph = Some(glyph(&s.kind, in_range));
        e.tag = Some(match s.kind.as_str() {
            "wifi" => "wi-fi",
            "ethernet" => "wired",
            "vpn" | "wireguard" => "vpn",
            _ => "network",
        });
        if mode {
            e.group = if active.is_some() { "Connected".into() } else { "Saved".into() };
        }
        v.push(e);
    }
    // Tailscale (installed): Enter starts or stops it, or opens the sign-in page.
    if crate::tailscale::present() {
        let (detail, running) = crate::tailscale::detail(app);
        let mut e = Entry::new(Kind::Net, "net:tailscale", "Tailscale", detail, call("network.tailscale", json!({ "on": !running })))
            .hay("tailscale vpn tailnet start stop on off connect disconnect");
        e.glyph = Some(glyph("vpn", None));
        e.tag = Some("vpn");
        if mode {
            e.group = if running { "Connected".into() } else { "Saved".into() };
        }
        v.push(e);
    }
    // Reset for a USB Ethernet adapter (dock, dongle): in the mode, and searchable.
    if let Some(iface) = n.radio.wired_iface.as_deref().filter(|i| crate::wired::is_usb(i)) {
        let mut e = Entry::new(
            Kind::Action,
            "net:reset",
            "Reset wired adapter",
            format!("{iface} · like replugging it, asks for your password"),
            call("network.reset_adapter", json!({ "interface": iface })),
        )
        .hay("reset restart wired ethernet lan adapter dock usb network");
        e.glyph = Some("\u{f0200}");
        if mode {
            e.group = "Saved".into();
        }
        v.push(e);
    }
    if mode && n.radio.enabled {
        for w in n.wifis.iter().filter(|w| n.saved_wifi(&w.ssid).is_none()) {
            let busy = n.busy.get(&w.ssid);
            let lock = if w.secured() { "\u{f033e}  " } else { "" };
            let detail = match busy {
                Some(b) => format!("{b} …"),
                None => format!("{lock}{}", wifi_bars(w.strength)),
            };
            let run = if w.secured() { Run::WifiPassword(w.ssid.clone()) } else { call("network.connect", json!({ "network": w.ssid })) };
            let mut e = Entry::new(Kind::Net, format!("wifi:{}", w.ssid), w.ssid.clone(), detail, run)
                .hay(format!("{} wifi wlan join {}", w.ssid, w.security));
            e.glyph = Some(glyph("wifi", Some(w.strength)));
            e.tag = Some(if w.freq >= 5900 { "6 ghz" } else if w.freq >= 4900 { "5 ghz" } else { "2.4 ghz" });
            e.group = "In range".into();
            v.push(e);
        }
    }
    for (i, e) in v.iter_mut().enumerate() {
        e.order = i as i64;
    }
    v
}

/// Music rows: what plays (Enter stops it), the search state, then the results (Enter plays from
/// there on). The rows above the results never come and go (a result under the pointer stays
/// under it, B-demo #8): the player row is always there, and a search running over shown
/// results is told in their group title.
fn music_entries(app: &App) -> Vec<Entry> {
    let m = &app.ui.music;
    let mut v = Vec::new();
    let starting = crate::music::starting(app);
    let mut e = match &m.player {
        _ if starting.is_some() => {
            let now = starting.unwrap_or_default();
            let mut e = Entry::new(Kind::System, "music:stop", "Stop", format!("starting: {now} …"), call("music.stop", json!({})));
            e.tag = Some("starting");
            e
        }
        Some((_, tracks)) => {
            let now = tracks.first().map_or(String::new(), |t| t.title.clone());
            let mut e = Entry::new(Kind::System, "music:stop", "Stop", format!("playing: {now}"), call("music.stop", json!({})));
            e.tag = Some("playing");
            e
        }
        // Another player (a browser tab, Spotify …) has a title, as the frame shows it: Enter
        // plays or pauses it (Take 9: the app said "Nothing playing" next to a paused title).
        None if let Some(v) = crate::media::view(app) => {
            let what = if v.artist.is_empty() { v.title.clone() } else { format!("{} · {}", v.title, v.artist) };
            let (title, tag) = if v.playing { ("Pause", "playing") } else { ("Play", "paused") };
            let detail = format!("{tag} in {}: {what}", v.player);
            let mut e = Entry::new(Kind::System, "music:other", title, detail, call("media.control", json!({ "cmd": "play-pause" })));
            e.tag = Some(tag);
            e
        }
        None => {
            let mut e = Entry::new(Kind::System, "music:idle", "Nothing playing", "a result plays from there on", Run::None);
            e.tag = Some("");
            e
        }
    };
    e.glyph = Some("\u{f04db}");
    e.group = "Playing".into();
    v.push(e);
    let q = app.ui.pal.open.as_ref().map_or(String::new(), |p| p.query.trim().to_string());
    if let Some(s) = m.searching.as_ref().filter(|_| m.results.is_empty()) {
        let mut e = Entry::new(Kind::System, "music:searching", format!("Searching YouTube for \"{s}\" …"), "", Run::None);
        e.glyph = Some("\u{f0349}");
        e.tag = Some("");
        e.group = "YouTube".into();
        v.push(e);
    } else if let Some(err) = &m.error {
        let mut e = Entry::new(Kind::System, "music:error", "Search failed", err.clone(), Run::None);
        e.warn = true;
        e.tag = Some("");
        e.group = "YouTube".into();
        v.push(e);
    } else if m.results.is_empty() || q.is_empty() && m.query.is_empty() {
        let mut e = Entry::new(Kind::System, "music:hint", "Type to search YouTube", "Enter plays a result and the ones after it", Run::None);
        e.glyph = Some("\u{f075a}");
        e.tag = Some("");
        e.group = "YouTube".into();
        v.push(e);
    }
    for (i, t) in m.results.iter().enumerate() {
        let rest: Vec<&crate::music::Track> = m.results[i..].iter().collect();
        let mut e = Entry::new(Kind::System, format!("music:{}", t.id), t.title.clone(), t.detail(), call("music.play", json!({ "tracks": rest })));
        e.glyph = Some("\u{f075a}");
        e.tag = Some("youtube");
        e.group = match &m.searching {
            Some(s) => format!("Searching YouTube for \"{s}\" …"),
            None if m.query.is_empty() => "Results".into(),
            None => format!("Results for \"{}\"", m.query),
        };
        v.push(e);
    }
    v
}

/// Search results arrived or the player started / stopped: refresh an open music mode.
/// Chats by name (B-116); Enter opens the chat. Message texts are not searched.
fn chat_entries(app: &App) -> Vec<Entry> {
    let w = &app.core.whatsapp;
    w.chats
        .iter()
        .filter(|c| !c.name.is_empty())
        .take(400)
        .map(|c| {
            let name = if c.own { "You · notes to yourself".to_string() } else { c.name.clone() };
            let detail = match (c.unread, c.group) {
                (0, false) => "WhatsApp chat".to_string(),
                (0, true) => "WhatsApp group".to_string(),
                (n, _) => format!("WhatsApp · {n} unread"),
            };
            Entry::new(Kind::Chat, format!("chat:{}", c.id), name.clone(), detail, call("whatsapp.open", json!({ "chat": c.id })))
                .hay(format!("{name} whatsapp chat"))
        })
        .collect()
}

/// WhatsApp's chat list changed: the Chats mode keeps its selection.
pub fn whatsapp_changed(app: &mut App) {
    crate::pages::also(app, Mode::Chats, whatsapp_changed_here);
    whatsapp_changed_here(app);
}

fn whatsapp_changed_here(app: &mut App) {
    if app.ui.pal.open.as_ref().is_some_and(|p| p.mode == Mode::Chats) {
        crate::chats::list_changed(app);
        crate::card::refresh_soon(app);
    }
}

/// Opens the Chats mode on a chat, focused (a toast's Open).
pub fn open_chat(app: &mut App, chat: &str) {
    open_mode(app, None, Mode::Chats);
    let chat = chat.to_string();
    crate::pages::with(app, Mode::Chats, |app| {
        crate::chats::focus_chat(app, &chat);
        crate::card::refresh(app);
    });
}

pub fn music_changed(app: &mut App) {
    crate::pages::also(app, Mode::Music, music_changed_here);
    music_changed_here(app);
}

fn music_changed_here(app: &mut App) {
    if app.ui.pal.open.as_ref().is_some_and(|p| p.mode == Mode::Music) {
        mode_changed(app);
        crate::card::refresh_soon(app);
    }
}

/// Audio changed (PipeWire): refresh an open audio mode or the card's tile.
pub fn audio_changed(app: &mut App) {
    crate::pages::also(app, Mode::Audio, audio_changed_here);
    audio_changed_here(app);
}

fn audio_changed_here(app: &mut App) {
    if !is_open(app) {
        return;
    }
    if app.ui.pal.open.as_ref().is_some_and(|p| p.mode == Mode::Audio) {
        mode_changed(app);
    }
    crate::card::refresh_soon(app);
}

/// Network changed: refresh an open network mode.
pub fn network_changed(app: &mut App) {
    crate::pages::also(app, Mode::Network, network_changed_here);
    network_changed_here(app);
}

fn network_changed_here(app: &mut App) {
    if app.ui.pal.open.as_ref().is_some_and(|p| p.mode == Mode::Network) {
        mode_changed(app);
        crate::card::refresh_soon(app);
    }
}

/// Agent sessions changed (B-189): refresh an open Agents app.
pub fn agents_changed(app: &mut App) {
    crate::pages::also(app, Mode::Agents, agents_changed_here);
    agents_changed_here(app);
}

fn agents_changed_here(app: &mut App) {
    if app.ui.pal.open.as_ref().is_some_and(|p| p.mode == Mode::Agents) {
        mode_changed(app);
        crate::card::refresh_soon(app);
    }
}

/// Rebuilds the rows of an open live mode, keeping the selection on the same entry.
fn mode_changed(app: &mut App) {
    let Some(p) = app.ui.pal.open.as_ref() else { return };
    if !p.mode.live() || p.sub.is_some() || p.secret.is_some() {
        return;
    }
    let sel_key = selected(p).map(|e| e.key.clone());
    let base = build_base(app);
    if let Some(p) = app.ui.pal.open.as_mut() {
        p.base = base;
    }
    search(app);
    if let (Some(k), Some(p)) = (sel_key, app.ui.pal.open.as_mut())
        && let Some(i) = p.results.iter().position(|e| e.key == k)
    {
        p.sel = i;
        skip_idle(p);
    }
}

/// The browser's bookmarks or history arrived (B-199 step 4b): an open search has them too,
/// keeping the selected row.
pub fn pages_changed(app: &mut App) {
    let Some(p) = app.ui.pal.open.as_ref() else { return };
    if p.mode != Mode::All || p.sub.is_some() || p.secret.is_some() {
        return;
    }
    let sel_key = selected(p).map(|e| e.key.clone());
    let base = build_base(app);
    if let Some(p) = app.ui.pal.open.as_mut() {
        p.base = base;
    }
    search(app);
    if let (Some(k), Some(p)) = (sel_key, app.ui.pal.open.as_mut())
        && let Some(i) = p.results.iter().position(|e| e.key == k)
    {
        p.sel = i;
    }
    draw(app);
}

/// Bluetooth state changed: refresh an open Bluetooth mode (keeping the selection) or the
/// dashboard's tile.
pub fn bluetooth_changed(app: &mut App) {
    crate::pages::also(app, Mode::Bluetooth, bluetooth_changed_here);
    bluetooth_changed_here(app);
}

fn bluetooth_changed_here(app: &mut App) {
    let Some(mode) = app.ui.pal.open.as_ref().map(|p| p.mode) else { return };
    if mode == Mode::Bluetooth && app.ui.pal.open.as_ref().is_some_and(|p| p.sub.is_none()) {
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
        }
    }
    crate::card::refresh_soon(app);
}

/// Tile text of the network: "Wired", "Home · ▂▄▆·", "Wi-Fi off", "disconnected" (+ VPN).
fn network_summary(app: &App) -> (String, bool) {
    let Some(s) = app.core.sysbus.as_ref().map(|s| &s.state) else { return ("unknown".into(), false) };
    let wifi_off = app.core.network.as_ref().is_some_and(|n| n.radio.iface.is_some() && !n.radio.enabled);
    let vpn = s.vpns.iter().any(|v| v.up);
    let (mut text, on) = match &s.net {
        Some(n) if n.connected() => match n.kind {
            crate::sysbus::NetKind::Wifi => (match n.strength {
                Some(st) => format!("{} · {}", n.name, wifi_bars(st)),
                None => n.name.clone(),
            }, true),
            crate::sysbus::NetKind::Wired => ("Wired".to_string(), true),
            _ => (n.name.clone(), true),
        },
        _ if wifi_off => ("Wi-Fi off".to_string(), false),
        _ => ("disconnected".to_string(), false),
    };
    if vpn {
        text.push_str(" · VPN");
    }
    (text, on)
}

/// The quick settings of the card: toggles, audio, network, Bluetooth. Enter runs a tile (the
/// audio, network and Bluetooth tiles open their mode); Space runs `alt` when there is one
/// (mute, Wi-Fi, Bluetooth power).
pub fn quick_entries(app: &App) -> Vec<Entry> {
    let order = ["menu:dnd", "menu:awake", "menu:nightlight", "menu:audio", "menu:network", "menu:bluetooth"];
    let mut v: Vec<Entry> = menu_entries(app).into_iter().filter(|e| order.contains(&e.key.as_str())).collect();
    if app.core.network.is_some() && app.core.sysbus.is_some() {
        let (detail, on) = network_summary(app);
        let mut e = Entry::new(Kind::Menu, "menu:network", "Network", detail, call("panel.show", json!({ "mode": "network" })));
        e.on = on;
        if let Some(n) = app.core.network.as_ref().filter(|n| n.radio.iface.is_some()) {
            e.alt = Some(call("network.wifi", json!({ "on": !n.radio.enabled })));
        }
        v.push(e);
    }
    v.sort_by_key(|e| order.iter().position(|k| *k == e.key));
    for e in &mut v {
        if e.detail == "on" {
            e.on = true;
        }
        match e.key.as_str() {
            "menu:audio" => {
                e.title = "Audio".into();
                if let Some(l) = app.core.audio.as_ref().and_then(|a| a.level(crate::audio::Target::Output)) {
                    e.detail = if l.muted { format!("muted · {}", e.detail) } else { format!("{} % · {}", l.percent, e.detail) };
                    e.alt = Some(call("audio.mute", json!({ "mute": !l.muted })));
                }
                e.run = call("panel.show", json!({ "mode": "audio" }));
            }
            "menu:bluetooth" => {
                if let Some(a) = app.core.bluetooth.as_ref().and_then(|b| b.adapter.as_ref()) {
                    e.alt = Some(call("bluetooth.power", json!({ "on": !a.powered })));
                    // Shows the connected device instead of "on".
                    e.on = a.powered;
                }
            }
            _ => {}
        }
    }
    v
}

/// Entry `i` of the shown list (sub-menu or results).
fn entry_at(app: &App, i: usize) -> Option<Entry> {
    let p = app.ui.pal.open.as_ref()?;
    match &p.sub {
        Some(s) => s.items.get(i).cloned(),
        None => p.results.get(i).cloned(),
    }
}

/// Whether row `i` of the audio view has a volume.
pub fn has_level(app: &App, i: usize) -> bool {
    entry_at(app, i).is_some_and(|e| e.level.is_some())
}

/// Runs audio.volume for row `i` (`value` or `delta` in params). True: it changed.
fn set_level(app: &mut App, i: usize, set: impl FnOnce(&Entry, &mut serde_json::Value) -> bool) -> bool {
    let Some(e) = entry_at(app, i) else { return false };
    let Some(mut params) = sound_params(&e) else { return false };
    if !set(&e, &mut params) {
        return false;
    }
    let c = Call { name: "audio.volume".into(), params };
    if let Err(err) = actions::run(app, c, false, false, true) {
        set_note(app, err.message, true);
    }
    mode_changed(app);
    true
}

/// Sets row `i`'s volume to the bar position `x` (bar at `bx`, `bw` wide).
fn level_at(app: &mut App, i: usize, x: f32, bx: f32, bw: f32) -> bool {
    let pct = (((x - bx) / bw.max(1.0)).clamp(0.0, 1.0) * 100.0).round() as u8;
    set_level(app, i, |e, p| {
        if e.level.is_some_and(|l| l.0 == pct) {
            return false;
        }
        p["value"] = json!(pct);
        true
    })
}

/// A press on a volume bar: selects the row, sets the level there and starts a drag.
pub fn level_press(app: &mut App, i: usize, x: f32, bx: f32, bw: f32) {
    if let Some(p) = app.ui.pal.open.as_mut() {
        p.area = Area::Main;
        match &mut p.sub {
            Some(s) => s.sel = i,
            None => p.sel = i,
        }
        p.level_drag = Some((i, bx, bw));
    }
    level_at(app, i, x, bx, bw);
    draw(app);
}

pub fn level_dragging(app: &App) -> bool {
    app.ui.pal.open.as_ref().is_some_and(|p| p.level_drag.is_some())
}

/// Pointer moved while a bar is held (the caller repaints, coalesced).
pub fn level_drag_motion(app: &mut App, x: f32) {
    let Some((i, bx, bw)) = app.ui.pal.open.as_ref().and_then(|p| p.level_drag) else { return };
    level_at(app, i, x, bx, bw);
}

pub fn level_drag_end(app: &mut App) {
    if let Some(p) = app.ui.pal.open.as_mut() {
        p.level_drag = None;
    }
    draw(app);
}

/// Mouse wheel over an audio row: `steps` volume steps up (negative: down).
pub fn level_step(app: &mut App, i: usize, steps: i32) {
    let step = app.core.config.osd.volume_step.max(1) as i32;
    if set_level(app, i, |_, p| {
        p["delta"] = json!(steps * step);
        true
    }) {
        draw(app);
    }
}

/// Whether a quick setting opens a view of its own (drawn as a split button with ▾).
pub fn quick_opens(e: &Entry) -> bool {
    matches!(&e.run, Run::Menu(_)) || matches!(&e.run, Run::Call(c) if c.name == "panel.show")
}

/// Runs quick setting `i` (toggles stay in the card; audio, network and Bluetooth open their
/// mode in the main area). `toggle` (Space): the tile's quick toggle when it has one.
pub fn run_quick(app: &mut App, i: usize, toggle: bool) {
    let Some(mut e) = quick_entries(app).into_iter().nth(i) else { return };
    if toggle && let Some(alt) = e.alt.take() {
        e.run = alt;
    } else if (matches!(&e.run, Run::Menu(_)) || matches!(&e.run, Run::Call(c) if c.name == "panel.show"))
        && let Some(p) = app.ui.pal.open.as_mut()
    {
        p.area = Area::Main;
    }
    run(app, &e, false);
    draw(app);
}

/// Nerd Font glyph of a system menu entry (quick setting tiles).
pub fn entry_glyph(e: &Entry) -> &'static str {
    menu_glyph(&e.key)
}

fn swatches(t: &Theme) -> Vec<luneo_render::Rgba> {
    let o = |c: luneo_render::Rgba| luneo_render::Rgba(c.0, c.1, c.2, 255);
    vec![o(t.surface), o(t.surface_hi), t.text, t.muted, t.accent, t.active, t.warn, t.ok]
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
        // No wallpapers any more (B-199): a theme shows as the luneo surface in its colours.
        e.preview = Some((Preview::Procedural(crate::background::procedural(&t)), swatches(&t)));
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
            e.emoji = Some(Box::new(EmojiExtra { name_de: em.name_de, words_de: em.words_de, words_en: em.words_en, tones: em.tones }));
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
        p.scroll = i.saturating_sub(p.rows.get().saturating_sub(1));
    }
    draw(app);
}

/// `@name`: the agent sessions whose name starts with it (`@` alone: all); Enter jumps into one
/// (B-189: luneo accompanies sessions, answers are given in the session itself).
fn agent_entries(app: &App, rest: &str) -> Vec<Entry> {
    let name = rest.split_whitespace().next().unwrap_or("").to_lowercase();
    if app.core.agents.list.is_empty() {
        return vec![Entry::new(Kind::Action, "agent:none", "No agent session runs", "claude <project> opens one", Run::None)];
    }
    let out: Vec<Entry> = app
        .core
        .agents
        .list
        .iter()
        .filter(|s| s.name.to_lowercase().starts_with(&name) || crate::agents::project_of(s).to_lowercase().starts_with(&name))
        .enumerate()
        .map(|(i, s)| {
            let key = format!("agent:{}", s.pid);
            let call = Call { name: "session.jump".into(), params: json!({ "pid": s.pid }) };
            let sub = format!("{} · {} · {} · enter jumps in", s.agent.label(), s.phase.label(), s.dir);
            let mut e = Entry::new(Kind::Action, &key, s.name.clone(), sub, Run::Call(call));
            e.order = i as i64;
            e
        })
        .collect();
    if out.is_empty() {
        return vec![Entry::new(Kind::Action, "agent:none", format!("No session named {name}…"), "@ alone lists them", Run::None)];
    }
    out
}

/// The Agents app (B-189): running sessions (waiting first), today's ended ones, and a new
/// session per installed agent. Enter jumps in; the preview tells the details.
fn agent_app_entries(app: &App) -> Vec<Entry> {
    use crate::agents::Phase;
    let now = crate::journal::now_ms();
    let ago = |ms: u64| {
        let s = now.saturating_sub(ms) / 1000;
        match s {
            0..60 => "under a minute".to_string(),
            60..3600 => format!("{} min", s / 60),
            _ => format!("{} h {} min", s / 3600, s / 60 % 60),
        }
    };
    let clock = |ms: u64| crate::panel::local_hm((ms / 1000) as i64, false);
    let mut v = Vec::new();
    let list = &app.core.agents.list;
    for (i, s) in list.iter().enumerate() {
        let state = match s.phase {
            Phase::NeedsYou => format!("waiting for you for {}", ago(s.since)),
            Phase::Working => format!("working for {}", ago(s.since)),
            Phase::Done => format!("done for {}", ago(s.since)),
            Phase::Background => format!("done for {}, a background job still runs", ago(s.since)),
            Phase::Other => "running".to_string(),
        };
        let step = match (&s.detail.activity, s.phase) {
            (Some((tool, target)), Phase::NeedsYou) => format!("asks: {tool} {target}"),
            (Some((tool, target)), _) => format!("{tool} {target}"),
            (None, _) => crate::agents::first_lines(&s.detail.last, 120).lines().next().unwrap_or("").to_string(),
        };
        let mon = crate::agents::monitor(app, s);
        let topic = crate::agents::topic(app, s);
        let mut lines = vec![
            format!("{}  ·  {}", s.agent.label(), state),
            format!("Folder: {}", s.dir),
            format!("Terminal: {}", if s.window.is_some() { "open (enter jumps in)" } else { "not found" }),
        ];
        if s.started > 0 {
            lines.push(format!("Started: {}", clock(s.started)));
        }
        if s.detail.context > 0 {
            lines.push(format!("Context: {}k tokens", s.detail.context / 1000));
        }
        if !s.detail.branch.is_empty() {
            lines.push(format!("Branch: {}", s.detail.branch));
        }
        lines.push(format!("Test monitor: {}", mon.clone().unwrap_or_else(|| "none".into())));
        if let Some((tool, target)) = &s.detail.activity {
            lines.push(String::new());
            lines.push(format!("{} {tool} {target}", if s.phase == Phase::NeedsYou { "Asks:" } else { "Now: " }));
        }
        if !s.detail.last.is_empty() {
            lines.push(String::new());
            lines.push(s.detail.last.clone());
        }
        let call = Call { name: "session.jump".into(), params: json!({ "pid": s.pid }) };
        let mut e = Entry::new(
            Kind::Action,
            format!("agent:{}", s.pid),
            match &topic {
                Some(t) => format!("{}  ·  {}  ·  {t}", crate::agents::project_of(s), s.agent.label()),
                None => format!("{}  ·  {}", crate::agents::project_of(s), s.agent.label()),
            },
            format!("{state}{}{step}", if step.is_empty() { "" } else { " · " }),
            Run::Call(call),
        );
        // The filter finds a session by what names it (project, folder, agent, its title), not by
        // what it last wrote (Take 10 #87).
        e = e.hay(format!("{} {} {} {} {}", crate::agents::project_of(s), s.dir, s.agent.label(), s.agent.command(), topic.as_deref().unwrap_or("")));
        e.warn = s.phase == Phase::NeedsYou;
        e.tag = Some("");
        e.glyph = Some(match s.phase {
            Phase::NeedsYou => "\u{f0026}",
            Phase::Working => "\u{f0954}",
            Phase::Done | Phase::Background => "\u{f012c}",
            Phase::Other => "\u{f0a7a}",
        });
        e.group = format!("Running · {}", list.len());
        let live = mon.as_deref().and_then(|m| crate::agents::thumb::live_size(app, m));
        let pic = match live {
            Some((w, h)) => Some((0, w, h)),
            None => mon.as_deref().and_then(|m| crate::agents::thumb::image(app, m)),
        };
        let live = live.and(mon.clone());
        let cap = format!("{} · live · tab: watch it", mon.unwrap_or_default());
        e.preview = Some((Preview::Session(lines.join("\n"), pic, cap, live), Vec::new()));
        e.order = i as i64;
        v.push(e);
    }
    let day = crate::panel::day_start_ms();
    // An agent that restarted itself in the same folder (agy after "trust this folder?") is one
    // session, not an ended one and a new one (Take 10 #94).
    let replaced = |e: &crate::agents::Ended| list.iter().any(|s| s.agent == e.agent && s.dir == e.dir && s.started + 60_000 >= e.at && s.started <= e.at + 60_000);
    let ended: Vec<&crate::agents::Ended> = app.core.agents.ended.iter().rev().filter(|e| e.at >= day && !replaced(e)).collect();
    let n0 = v.len();
    for (i, x) in ended.iter().enumerate() {
        let proj = x.dir.trim_end_matches('/').rsplit('/').next().unwrap_or(&x.dir).to_string();
        let ran = if x.started > 0 && x.at > x.started {
            let m = (x.at - x.started) / 60_000;
            if m < 60 { format!(" · ran {m} min") } else { format!(" · ran {} h {} min", m / 60, m % 60) }
        } else {
            String::new()
        };
        let mut lines = vec![format!("{} · ended {}{ran}", x.agent.label(), clock(x.at)), format!("Folder: {}", x.dir)];
        if !x.last.is_empty() {
            lines.push(String::new());
            lines.push(x.last.clone());
        }
        let mut e = Entry::new(Kind::Action, format!("ended:{i}"), format!("{proj}  ·  {}", x.agent.label()), format!("ended {}", clock(x.at)), Run::None);
        e.glyph = Some("\u{f0e1e}");
        e.tag = Some("");
        e.group = format!("Ended today · {}", ended.len());
        e.preview = Some((Preview::Text(lines.join("\n")), Vec::new()));
        e.order = (n0 + i) as i64;
        v.push(e);
    }
    // A new session: one row per installed agent, in the focused app's folder or the newest project.
    let dir = crate::agents::project_dirs(app).into_iter().next();
    let n1 = v.len();
    for (i, a) in crate::agents::Agent::ALL.into_iter().filter(|a| a.program().is_some()).enumerate() {
        let Some(d) = &dir else { break };
        let name = d.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let call = Call { name: "session.new".into(), params: json!({ "agent": a.command(), "dir": crate::wsdir::tilde(d) }) };
        let mut e = Entry::new(
            Kind::Action,
            format!("session:new:{}", a.command()),
            format!("New {} session in {name}", a.label()),
            format!("opens your terminal there · or type {} <project>", a.command()),
            Run::Call(call),
        );
        e.glyph = Some("\u{f0415}");
        e.tag = Some("");
        e.group = "New session".into();
        e.order = (n1 + i) as i64;
        v.push(e);
    }
    if v.is_empty() {
        v.push(Entry::new(Kind::Action, "agent:none", "No agent session runs", "no coding agent is installed", Run::None));
    }
    v
}

/// `claude [project]` / `opencode [project]` …: a new session of that agent in a project folder,
/// opened in the user's terminal (B-189).
fn new_session_entries(app: &App, agent: crate::agents::Agent, rest: &[&str]) -> Vec<Entry> {
    if agent.program().is_none() {
        return Vec::new();
    }
    let want = rest.join(" ").to_lowercase();
    let dirs = crate::agents::project_dirs(app);
    dirs.iter()
        .filter(|d| want.is_empty() || d.file_name().is_some_and(|n| n.to_string_lossy().to_lowercase().starts_with(&want)))
        .take(if want.is_empty() { 3 } else { 6 })
        .enumerate()
        .map(|(i, d)| {
            let name = d.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let call = Call { name: "session.new".into(), params: json!({ "agent": agent.command(), "dir": crate::wsdir::tilde(d) }) };
            let mut e = Entry::new(
                Kind::Action,
                &format!("session:new:{}:{name}", agent.command()),
                format!("New {} session in {name}", agent.label()),
                format!("{} · opens your terminal there", crate::wsdir::tilde(d)),
                Run::Call(call),
            );
            e.order = i as i64;
            e
        })
        .collect()
}

/// `+ text`: a note pinned on the focused app (B-131, B-199 S4); `+` alone lists the app's
/// notes, Enter on one removes it (`luneo undo` brings it back).
fn note_entries(app: &mut App, text: &str) -> Vec<Entry> {
    let key = crate::appinfo::focused_key(app);
    let Some(key) = key else {
        let mut e = Entry::new(Kind::Action, "note:off", "App notes", "no app to pin it on", Run::None);
        e.warn = true;
        return vec![e];
    };
    if !text.is_empty() {
        let call = Call { name: "app.note".into(), params: json!({ "text": text, "app": key }) };
        return vec![Entry::new(Kind::Action, "note:new", format!("Note: {text}"), format!("enter pins it on {key}"), Run::Call(call))];
    }
    let mut out =
        vec![Entry::new(Kind::Action, "note:new", format!("Pin a note on {key}"), "type the note after +, enter pins it", Run::None)];
    for (i, n) in crate::appinfo::notes::notes_of(app, &key).notes.iter().enumerate() {
        let call = Call { name: "app.unnote".into(), params: json!({ "id": n.id, "app": key }) };
        let mut e = Entry::new(Kind::Action, &format!("note:{}", n.id), n.text.clone(), "enter removes the note (luneo undo brings it back)", Run::Call(call));
        e.order = i as i64 + 1;
        out.push(e);
    }
    out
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
            return vec![Entry::new(Kind::Shell, "shell", "Run a shell command", "enter: terminal · ctrl+enter: background", Run::None)];
        }
        let mut e = Entry::new(Kind::Shell, "shell", cmd.clone(), "enter: terminal · ctrl+enter: background", Run::Terminal(cmd.clone()));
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
    if let Some(rest) = qt.strip_prefix('@') {
        return agent_entries(app, rest);
    }
    if let Some(rest) = qt.strip_prefix('+') {
        return note_entries(app, rest.trim());
    }
    if let Some(s) = qt.strip_prefix('?') {
        let s = s.trim().to_string();
        let run = if s.is_empty() { Run::None } else { Run::Web(s.clone()) };
        return vec![Entry::new(Kind::Web, "web", if s.is_empty() { "Search the web".into() } else { s.clone() }, "web search", run)];
    }
    // An address opens as an app of its own (B-199 step 4); editing a browser app's address, it
    // opens in that app first.
    if let Some(u) = crate::browser::address(qt) {
        if let Some(win) = app.ui.pal.open.as_ref().and_then(|p| p.nav) {
            let mut e = Entry::new(Kind::Web, "web:here", u.clone(), "open here", Run::Navigate(win, u.clone()));
            e.order = 0;
            out.push(e);
        }
        let mut e = Entry::new(Kind::Web, "web", u.clone(), "open as new app", Run::Url(u));
        e.order = 0;
        out.push(e);
    }

    let words: Vec<&str> = qt.split_whitespace().collect();
    // `claude luneo`: a new agent session in a project (B-189).
    if let Some(agent) = words.first().and_then(|w| crate::agents::Agent::parse(w)) {
        out.extend(new_session_entries(app, agent, &words[1..]));
    }
    if words.len() < 2 {
        return out;
    }
    let rest = &words[1..];
    // `music <words>` / `play <words>`: the music mode, searching YouTube for them.
    if matches!(words[0], "music" | "musik" | "play" | "yt" | "youtube") {
        let q = rest.join(" ");
        let mut e = Entry::new(
            Kind::System,
            "music:go",
            format!("Search music: {q}"),
            "enter opens the music mode with these results",
            call("panel.show", json!({ "mode": "music", "query": q })),
        );
        e.order = 0;
        out.push(e);
    }
    // Shortcuts shared with the CLI.
    let shortcut = match words[0] {
        "volume" => Some(luneo_proto::level(Some("output"), rest[0])),
        "mic" => Some(luneo_proto::level(Some("input"), rest[0])),
        "brightness" => Some(luneo_proto::level(None, rest[0])),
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
        let e = checked(app, Kind::Setting, &format!("set:{key}"), &format!("{key} = {}", words[words.len() - 1]), Ok(call));
        // A guessed key the value doesn't fit is noise ("log out" → look.gap = out, os-tester 0.5.0
        // F2); named exactly, its error helps.
        if !e.warn || names_key(&head, &key) {
            out.push(e);
        }
    }
    out
}

/// The words name the config key itself (`look gap`, `look.gap`), not just fuzzily.
fn names_key(head: &str, key: &str) -> bool {
    let norm = |s: &str| s.to_lowercase().replace(['.', '_'], " ").split_whitespace().collect::<Vec<_>>().join(" ");
    norm(head) == norm(key)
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
    let all = p.mode == Mode::All;
    if p.mode == Mode::Music {
        crate::music::query_changed(app, &q);
    }
    crate::files::query_changed(app, if all { &q } else { "" });
    let Some(p) = app.ui.pal.open.as_ref() else { return };
    let picker = p.mode != Mode::All;
    // Folder mode: a typed path lists that folder's folders instead of filtering.
    let typed = if p.mode == Mode::Folder { dirs::typed(app, &q) } else { None };
    let path = typed.is_some();
    let dynamic = match typed {
        Some(v) => v,
        None if picker => Vec::new(),
        None => dynamic(app, &q),
    };
    let prefixed = path
        || (!picker && (matches!(q.trim_start().chars().next(), Some('=' | '>' | '?' | '<' | '@' | '+'))));
    // The AI provider for "Ask luneo" (B-208 step 2), read before the palette is borrowed.
    let fr = app.ui.pal.frecency.as_ref();
    let Some(p) = app.ui.pal.open.as_mut() else { return };
    if !q.is_empty() {
        p.brief = None;
    }
    // The chat's field: its text is a question, not a search.
    if p.chat && p.mode == Mode::All && p.sub.is_none() {
        p.results.clear();
        p.sel = 0;
        p.scroll = 0;
        return;
    }
    let mut scored: Vec<(f32, usize)> = Vec::new();
    if prefixed {
        // Only the prefix entry.
    } else if picker && (q.trim().is_empty() || p.mode == Mode::Music) {
        // Emoji: recently used first.
        let recent = |e: &Entry| if p.mode == Mode::Emoji || dirs::recent(p.mode) { fr.map_or(0.0, |f| f.score(&e.key)) } else { 0.0 };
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
        let ql = q.trim().to_lowercase();
        let mut buf = Vec::new();
        for (i, e) in p.base.iter().enumerate() {
            if words_only(e.kind) && !has_words(&e.hay, &ql) {
                continue;
            }
            if let Some(s) = pat.score(Utf32Str::new(&e.hay, &mut buf), &mut p.matcher) {
                // A match in the title counts more than one spread over the other words.
                let st = pat.score(Utf32Str::new(&e.title, &mut buf), &mut p.matcher).unwrap_or(0);
                let f = fr.map_or(0.0, |f| f.score(&e.key));
                let mut score = s.max(st * 3 / 2) as f32 + e.kind.bias() + 6.0 * f.min(40.0);
                // A title that starts with the query ("term" → Terminal) beats a hit deep inside a long
                // action summary.
                // A German search ranks by the German name (B-011).
                let title = match &e.emoji {
                    Some(x) if crate::emoji::german_query(q.trim(), &x.words_de, &x.words_en) => &x.name_de,
                    _ => &e.title,
                };
                let tl = title.to_lowercase();
                if tl.starts_with(&ql) {
                    score += 40.0;
                }
                // The whole title ("screensaver" → Screensaver) beats its settings (screensaver.fps).
                if tl == ql {
                    score += 60.0;
                }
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
    let fuzzy = !prefixed && !q.trim().is_empty();
    let pat = Pattern::parse(q.trim(), CaseMatching::Ignore, Normalization::Smart);
    let mut buf = Vec::new();
    // Browser pages are many: a few of each, the best ones, so they don't push the rest out (B-199).
    let (mut nb, mut nh) = (0, 0);
    let capped = scored.into_iter().filter(|(_, i)| match p.base[*i].kind {
        Kind::Bookmark => {
            nb += 1;
            nb <= BOOKMARK_ROWS
        }
        Kind::History => {
            nh += 1;
            nh <= HISTORY_ROWS
        }
        _ => true,
    });
    for (_, i) in capped.take(MAX_RESULTS) {
        let mut e = p.base[i].clone();
        // A German search shows the German name (B-011).
        if let Some(x) = &e.emoji
            && crate::emoji::german_query(q.trim(), &x.words_de, &x.words_en)
        {
            e.title = x.name_de.clone();
            if let Some((Preview::Emoji(_, name, _), _)) = &mut e.preview {
                *name = x.name_de.clone();
            }
        }
        if fuzzy {
            let mut idx = Vec::new();
            pat.indices(Utf32Str::new(&e.title, &mut buf), &mut p.matcher, &mut idx);
            idx.sort_unstable();
            idx.dedup();
            e.hl = idx;
        }
        results.push(e);
    }
    // Files found for this query (B-126), after everything else.
    if fuzzy && !picker && !app.ui.files.hits.is_empty() {
        for h in app.ui.files.hits.iter().take(FILE_ROWS) {
            let path = h.path.to_string_lossy().into_owned();
            let mut e = Entry::new(Kind::File, format!("file:{path}"), h.name.clone(), h.dir.clone(), call("file.open", json!({ "path": path })));
            e.alt = Some(call("file.open", json!({ "path": path, "folder": true })));
            if h.is_dir {
                e.glyph = Some("\u{f024b}");
            }
            e.hl = word_hl(&h.name, q.split_whitespace().last().unwrap_or_default());
            results.push(e);
        }
    }
    if fuzzy && !picker {
        results = grouped(results);
        files_up(&mut results, &q, app.ui.files.hits.first().map_or(0, |h| h.score));
    }
    let sel = 0;
    p.results = results;
    p.sel = sel;
    p.scroll = 0;
    skip_idle(p);
}

/// Opens the start page with the keyboard in the chat (Super+I, `panel.ask`).
pub fn open_ask(app: &mut App, output: Option<String>) {
    // Over a focused app the chat opens as a popup over it, its app chip on; on an empty
    // desktop (or with the start page already up) it is the start page's chat (B-208 step 4).
    let start_up = app.ui.pal.open.as_ref().is_some_and(|p| p.mode == Mode::All && !p.popup);
    let focused = app.core.wm.focus.0;
    let over = (!start_up && focused != 0)
        .then(|| app.core.wm.windows.iter().find(|w| w.id == focused))
        .flatten()
        .map(|w| (crate::wmc::addr(w.id), if w.app_id.is_empty() { w.title.clone() } else { w.app_id.clone() }));
    app.ui.pal.popup_next = over.is_some();
    open_mode(app, output, Mode::All);
    app.ui.pal.popup_next = false;
    if let Some(p) = app.ui.pal.open.as_mut().filter(|p| p.mode == Mode::All) {
        p.chat = true;
        p.area = Area::Main;
        if p.popup
            && let Some(o) = over
        {
            p.ctx.app = Some(o);
            p.ctx.on[chatctx::APP] = true;
        }
    }
    search(app);
    draw(app);
}

/// The chat popup becomes the start page ("Big", Ctrl+B): the conversation, the field's text and
/// the chips go along.
pub fn go_big(app: &mut App) {
    let Some(p) = app.ui.pal.open.as_mut().filter(|p| p.popup) else { return };
    p.popup = false;
    let output = app.ui.card.output.clone();
    crate::card::open(app, output);
    search(app);
    draw(app);
}

/// Rows of bookmarks and of history pages a search shows at most.
const BOOKMARK_ROWS: usize = 6;
const HISTORY_ROWS: usize = 5;

/// Browser bookmarks and history (B-199 step 4b): searched by title, host and path.
fn page_entries(app: &App) -> Vec<Entry> {
    use crate::browser::pages::short_url;
    let (bm, hist) = crate::browser::pages::rows(app);
    let row = |kind: Kind, p: &crate::browser::pages::Page| {
        let short = short_url(&p.url);
        let title = if p.title.trim().is_empty() { short.clone() } else { p.title.clone() };
        let detail = if p.folder.is_empty() { short.clone() } else { format!("{short} · {}", p.folder) };
        let key = format!("{}:{}", kind.tag(), p.url);
        let mut e = Entry::new(kind, key, title.clone(), detail, Run::Url(p.url.clone())).hay(format!("{title} {short}"));
        e.order = 0;
        e
    };
    let mut v: Vec<Entry> = bm.into_iter().map(|p| row(Kind::Bookmark, p)).collect();
    v.extend(hist.into_iter().map(|p| row(Kind::History, p)));
    v
}

/// Files come last unless they fit well: a query that looks like a file name (a dot or a slash)
/// puts them before every group, a whole or leading name match before the first group whose best
/// hit doesn't hold all the query's words, so they are not buried under weak hits spread over long
/// action summaries.
fn files_up(results: &mut Vec<Entry>, q: &str, best: i32) {
    let looks_like_path = q.contains('.') || q.contains('/');
    if !looks_like_path && best < 60 {
        return;
    }
    let files: Vec<Entry> = results.iter().filter(|e| e.kind == Kind::File).cloned().collect();
    if files.is_empty() {
        return;
    }
    results.retain(|e| e.kind != Kind::File);
    let words: Vec<String> = q.to_lowercase().split_whitespace().map(str::to_string).collect();
    let strong = |e: &Entry| {
        let hay = e.hay.to_lowercase();
        words.iter().all(|w| hay.contains(w.as_str()))
    };
    // Before the first group that leads with a weak (spread out) hit; a path-like query before all.
    let mut at = results.len();
    let mut last = None;
    for (i, e) in results.iter().enumerate() {
        if e.group.is_empty() || last.as_ref() == Some(&e.group) {
            continue;
        }
        last = Some(e.group.clone());
        if looks_like_path || !strong(e) {
            at = i;
            break;
        }
    }
    results.splice(at..at, files);
}

/// Char indices of `word` in `title` (case ignored), for highlighting.
fn word_hl(title: &str, word: &str) -> Vec<u32> {
    let t: Vec<char> = title.chars().flat_map(char::to_lowercase).collect();
    let w: Vec<char> = word.chars().flat_map(char::to_lowercase).collect();
    if w.is_empty() || t.len() != title.chars().count() {
        return Vec::new();
    }
    t.windows(w.len()).position(|x| x == w.as_slice()).map(|at| (at as u32..(at + w.len()) as u32).collect()).unwrap_or_default()
}

/// Files found for the current query arrived: show them, keeping the selected row.
pub fn files_ready(app: &mut App) {
    let Some(p) = app.ui.pal.open.as_ref().filter(|p| p.mode == Mode::All) else { return };
    let (key, sel) = (p.results.get(p.sel).map(|e| e.key.clone()), p.sel);
    search(app);
    if let Some(p) = app.ui.pal.open.as_mut()
        && sel > 0
        && let Some(i) = key.and_then(|k| p.results.iter().position(|e| e.key == k))
    {
        p.sel = i;
    }
    draw(app);
}

/// Music mode: the "Nothing playing" row is never the selection while results follow it (Enter
/// after typing plays the first result).
fn skip_idle(p: &mut Palette) {
    if p.results.get(p.sel).is_some_and(|e| e.key == "music:idle")
        && let Some(i) = p.results.iter().position(|e| e.tag == Some("youtube"))
    {
        p.sel = i;
    }
}

/// Search results of the full palette under group headings (Apps, Windows, Keys …): groups in the
/// order of their best hit, ranking kept inside each; entries without a group stay first.
fn grouped(results: Vec<Entry>) -> Vec<Entry> {
    let mut order: Vec<&'static str> = Vec::new();
    for e in &results {
        let g = e.kind.group();
        if !g.is_empty() && !order.contains(&g) {
            order.push(g);
        }
    }
    let (mut out, rest): (Vec<Entry>, Vec<Entry>) = results.into_iter().partition(|e| e.kind.group().is_empty());
    for g in order {
        for e in rest.iter().filter(|e| e.kind.group() == g) {
            let mut e = e.clone();
            e.group = g.to_string();
            // The heading names the kind: no tag on the right.
            e.tag = Some("");
            out.push(e);
        }
    }
    out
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
        // An agent session (B-189): jump in, its test monitor, its folder, a new session there.
        (Kind::Action, Run::Call(c)) if c.name == "session.jump" => {
            let pid = c.params["pid"].as_i64().unwrap_or(0);
            v.push(sub("Jump in", e.run.clone()));
            if let Some(s) = app.core.agents.list.iter().find(|s| s.pid == pid) {
                if crate::agents::monitor(app, s).is_some() {
                    v.push(sub("Watch its test monitor", Run::Call(Call { name: "session.mirror".into(), params: json!({ "pid": pid }) })));
                }
                let dir = crate::wsdir::expand(&s.dir);
                v.push(sub("Open its folder", Run::Call(Call { name: "file.open".into(), params: json!({ "path": dir, "folder": true }) })));
                for a in crate::agents::Agent::ALL.into_iter().filter(|a| a.program().is_some()) {
                    let call = Call { name: "session.new".into(), params: json!({ "agent": a.command(), "dir": s.dir }) };
                    v.push(sub(&format!("New {} session here", a.label()), Run::Call(call)));
                }
            }
        }
        (Kind::App, Run::Call(c)) => {
            let id = c.params["id"].as_str().unwrap_or_default().to_string();
            v.push(sub("Open or focus", e.run.clone()));
            v.push(sub("Open a new window", Run::Call(launch(&id, None, false))));
            if let Some(a) = app.ui.pal.apps.get(&id) {
                for (aid, name) in &a.actions {
                    v.push(sub(name, Run::Call(launch(&id, Some(aid), false))));
                }
            }
        }
        (Kind::File, Run::Call(c)) => {
            let path = c.params["path"].as_str().unwrap_or_default().to_string();
            v.push(sub("Open", e.run.clone()));
            v.push(sub("Show in its folder", call("file.open", json!({ "path": path, "folder": true }))));
            v.push(sub("Copy the path", Run::Copy(path)));
        }
        (Kind::Window, Run::Call(c)) => {
            let addr = c.params["address"].clone();
            v.push(sub("Show", e.run.clone()));
            v.push(sub("Show beside the focused app", call("app.show", json!({ "address": addr, "beside": true }))));
            v.push(sub("Project folder …", call("panel.show", json!({ "mode": "folder", "window": addr }))));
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
        (Kind::Emoji, Run::Emoji(base)) => {
            if let Some(x) = e.emoji.as_ref().filter(|x| x.tones.len() == 5) {
                v.push(sub(&format!("{base}  {}", e.title), e.run.clone()));
                for (t, name) in x.tones.iter().zip(crate::emoji::TONE_NAMES) {
                    v.push(sub(&format!("{t}  {name} skin tone"), Run::Emoji(t.clone())));
                }
            }
        }
        (Kind::Menu | Kind::System, Run::Menu(id)) => v = menu_sub(app, id),
        (Kind::Device, _) => {
            let addr = e.key.trim_start_matches("bt:");
            if let Ok(d) = crate::bluetooth::find(app, addr) {
                let p = json!({ "device": d.address });
                if d.paired {
                    if d.connected {
                        v.push(sub("Disconnect", call("bluetooth.disconnect", p.clone())));
                    } else {
                        v.push(sub("Connect", call("bluetooth.connect", p.clone())));
                    }
                    let t = if d.trusted { "Trusted: on (reconnects by itself)" } else { "Trusted: off" };
                    v.push(sub(t, call("bluetooth.trust", json!({ "device": d.address, "on": !d.trusted }))));
                    v.push(sub("Forget device", call("bluetooth.forget", p)));
                } else {
                    v.push(sub("Pair and connect", call("bluetooth.pair", p)));
                }
            }
        }
        (Kind::Sound, _) => {
            let Some(a) = &app.core.audio else { return v };
            let Some(params) = sound_params(e) else { return v };
            let muted = e.level.is_some_and(|l| l.1);
            let mut m = params.clone();
            m["mute"] = json!(!muted);
            if let Some(id) = e.key.strip_prefix("snd:app:") {
                v.push(sub(if muted { "Unmute" } else { "Mute" }, call("audio.mute", m)));
                let st = a.streams().into_iter().find(|s| s.id.to_string() == id);
                for o in a.outputs() {
                    if st.as_ref().is_some_and(|s| s.output.as_ref() == Some(&o.name) && s.pinned) {
                        continue;
                    }
                    v.push(sub(&format!("Play on {}", device_title(&o.desc)), call("audio.move", json!({ "app": id, "output": o.name }))));
                }
                if st.is_some_and(|s| s.pinned) {
                    v.push(sub("Follow the default output", call("audio.move", json!({ "app": id }))));
                }
            } else {
                let input = e.key.starts_with("snd:input:");
                let name = params["device"].as_str().unwrap_or("").to_string();
                let is_default = if input { a.default_input() } else { a.default_output() }.as_deref() == Some(name.as_str());
                if !is_default {
                    v.push(sub("Make default", call(if input { "audio.input" } else { "audio.output" }, json!({ "name": name }))));
                }
                v.push(sub(if muted { "Unmute" } else { "Mute" }, call("audio.mute", m)));
                for pct in [100, 50] {
                    let mut p = params.clone();
                    p["value"] = json!(pct);
                    v.push(sub(&format!("Volume {pct} %"), call("audio.volume", p)));
                }
            }
        }
        (Kind::Net, _) => {
            let Some(n) = &app.core.network else { return v };
            if let Some(uuid) = e.key.strip_prefix("net:") {
                let Some(s) = n.saved.iter().find(|s| s.uuid == uuid) else { return v };
                let p = json!({ "network": s.uuid });
                if n.active_of(&s.uuid).is_some() {
                    v.push(sub("Disconnect", call("network.disconnect", p.clone())));
                } else {
                    v.push(sub("Connect", call("network.connect", p.clone())));
                }
                let t = if s.autoconnect { "Connects by itself: on" } else { "Connects by itself: off" };
                v.push(sub(t, call("network.autoconnect", json!({ "network": s.uuid, "on": !s.autoconnect }))));
                v.push(sub("Forget (deletes its password)", call("network.forget", p)));
            } else if e.key.starts_with("wifi:") {
                v.push(sub(if matches!(e.run, Run::WifiPassword(_)) { "Join (asks for the password)" } else { "Join" }, e.run.clone()));
            }
        }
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

/// Whether the panel waits for "Enter again to confirm" (agent and remote input may not answer).
pub fn confirming(app: &App) -> bool {
    app.ui.pal.open.as_ref().is_some_and(|p| p.confirm.is_some())
}

pub fn open(app: &mut App, output: Option<String>) {
    open_mode(app, output, Mode::All);
}

/// The entry the pickers start on: what is shown now.
fn select_current(app: &mut App) {
    let Some(mode) = app.ui.pal.open.as_ref().map(|p| p.mode) else { return };
    let cur = match mode {
        Mode::Themes => Some(format!("theme:{}", app.theme_id)),
        _ => None,
    };
    if let (Some(cur), Some(p)) = (cur, app.ui.pal.open.as_mut())
        && let Some(i) = p.results.iter().position(|e| e.key == cur)
    {
        p.sel = i;
        p.scroll = i.saturating_sub(p.rows.get().saturating_sub(1));
    }
}

/// Opens the card in `mode` (an open card switches to it, on its output).
pub fn open_mode(app: &mut App, output: Option<String>, mode: Mode) {
    crate::capture::portal::palette_closed(app);
    let output = output.or_else(|| app.output.clone());
    // B-199 2b: pages are luneo apps of their own; the System menu is a popup (B-208).
    if crate::pages::is_page(mode) {
        return crate::pages::open(app, mode, output);
    }
    if crate::pages::hosting(app).is_some() {
        // Asked from inside a luneo app (its palette is in `pal.open`): the start page opens
        // once the page's event is done.
        let _ = app.handle().insert_idle(move |app| open_mode(app, output, mode));
        return;
    }
    if let Some(p) = app.ui.pal.open.as_ref() {
        if p.output == output {
            if p.mode != mode {
                switch_mode(app, mode, false);
            }
            crate::card::wake_if_quiet(app);
            return;
        }
        // Another output: close here, open there.
        hide(app);
    }
    let t0 = Instant::now();
    if app.ui.pal.frecency.is_none() {
        app.ui.pal.frecency = Some(Frecency::open(frecency::default_path()));
    }
    app.ui.pal.apps.refresh();
    app.refresh_icon_theme();
    crate::card::load_lookup(app);
    app.ui.pal.open = Some(Box::new(Palette::new(output.clone())));
    let popup = std::mem::take(&mut app.ui.pal.popup_next) && mode == Mode::All;
    if let Some(p) = app.ui.pal.open.as_mut() {
        p.popup = popup;
    }
    if mode == Mode::All {
        crate::ai::restore(app);
        // The toast about the conversation has done its job once the start page shows it.
        if app.core.items.remove("luneo-chat").is_some() {
            app.items_changed(None);
        }
        let left = app.core.ai.left.filter(|l| l.elapsed() >= BRIEF_AFTER);
        let ctx = chatctx::Ctx::for_opening(app);
        if let Some(p) = app.ui.pal.open.as_mut() {
            p.brief = left;
            p.ctx = ctx;
        }
    }
    init_page(app, mode);
    crate::card::open(app, output);
    if std::env::var_os("LUNEO_DEBUG").is_some() {
        eprintln!("luneod: card open in {:?}", t0.elapsed());
    }
}

/// Away this long, the start page's conversation gets a "since you left" card.
const BRIEF_AFTER: std::time::Duration = std::time::Duration::from_secs(15 * 60);

/// Fills the fresh palette in `pal.open` for `mode` (the start page, a picker or a luneo app).
pub fn init_page(app: &mut App, mode: Mode) {
    if app.ui.pal.frecency.is_none() {
        app.ui.pal.frecency = Some(Frecency::open(frecency::default_path()));
    }
    app.ui.pal.apps.refresh();
    app.refresh_icon_theme();
    if let Some(p) = app.ui.pal.open.as_mut() {
        p.mode = mode;
    }
    if mode == Mode::Keys {
        crate::card::load_lookup(app);
    }
    if mode == Mode::Setup {
        crate::setup::enter(app);
    }
    if mode == Mode::Chats {
        crate::chats::enter(app);
    }
    if mode == Mode::Bluetooth {
        crate::bluetooth::discover(app, true, true);
    }
    if mode == Mode::Network {
        crate::network::mode(app, true);
    }
    let base = build_base(app);
    if let Some(p) = app.ui.pal.open.as_mut() {
        p.base = base;
    }
    search(app);
    select_current(app);
}

/// Switches the open card to `mode` in place (`back`: Esc returns to the full search).
/// F1: the Keys list, led by the keys of the view it was pressed in; Esc returns there.
pub fn show_keys(app: &mut App) {
    let Some(p) = app.ui.pal.open.as_ref() else { return };
    if p.mode == Mode::Keys {
        return;
    }
    let (mode, area) = (p.mode, p.area);
    let from = crate::viewkeys::current(app, mode, area, ai_view(app)).map(|v| (mode, v));
    switch_mode(app, Mode::Keys, true);
    if let Some(p) = app.ui.pal.open.as_mut() {
        p.help_from = from;
    }
    // The entries were built before help_from was set.
    let base = build_base(app);
    if let Some(p) = app.ui.pal.open.as_mut() {
        p.base = base;
    }
    search(app);
    draw(app);
}

fn switch_mode(app: &mut App, mode: Mode, back: bool) {
    restore_previews(app);
    let was_clip = app.ui.pal.open.as_ref().is_some_and(|p| p.mode == Mode::Clipboard);
    let was_setup = app.ui.pal.open.as_ref().is_some_and(|p| p.mode == Mode::Setup);
    if was_clip && mode != Mode::Clipboard {
        app.clip.unload();
    }
    if let Some(p) = app.ui.pal.open.as_mut() {
        p.mode = mode;
        p.help_from = None;
        p.back = back && mode != Mode::All;
        p.query.clear();
        p.cursor = 0;
        p.sub = None;
        p.confirm = None;
        p.note = None;
        p.all = false;
        p.area = Area::Main;
        p.secret = None;
    }
    app.ui.sel = None;
    // Leaving Setup ends a key recording (luneo-wm's capture) and its form.
    if was_setup && mode != Mode::Setup {
        crate::setup_keys::closed(app);
    }
    if mode == Mode::Setup {
        crate::setup::enter(app);
    }
    if mode == Mode::Chats {
        crate::chats::enter(app);
    }
    if mode == Mode::Bluetooth {
        crate::bluetooth::discover(app, true, true);
    }
    crate::network::mode(app, mode == Mode::Network);
    let base = build_base(app);
    if let Some(p) = app.ui.pal.open.as_mut() {
        p.base = base;
    }
    search(app);
    select_current(app);
    sync_preview(app);
    draw(app);
}

/// Closes the card.
pub fn close(app: &mut App) {
    hide(app);
}

/// Puts back the theme the open palette previewed.
fn restore_previews(app: &mut App) {
    let Some(p) = app.ui.pal.open.as_mut() else { return };
    let from = p.preview_from.take();
    if let Some((t, id)) = from {
        app.theme_id = id;
        app.set_theme(t);
    }
}

/// Drops the palette state (restoring a previewed theme) and lets the card fade out.
pub fn hide(app: &mut App) {
    if app.ui.pal.open.is_none() {
        return;
    }
    crate::capture::portal::palette_closed(app);
    restore_previews(app);
    let Some(mut p) = app.ui.pal.open.take() else { return };
    if p.mode == Mode::Network || crate::pages::hosting(app) == Some(Mode::Network) {
        crate::network::mode(app, false);
    }
    if let Some(page) = crate::pages::hosting(app) {
        return crate::pages::closed(app, page);
    }
    if p.mode == Mode::Clipboard {
        app.clip.unload();
    }
    app.ui.pal.dir_for = None;
    let big_list = matches!(p.mode, Mode::Clipboard | Mode::Emoji);
    crate::ai::end(app);
    // Only what the fade-out shows is kept.
    p.base = Vec::new();
    let keep = p.rows.get().max(1) + p.scroll;
    p.results.truncate(keep);
    if big_list {
        // The emoji / clipboard lists are gone: give the freed heap back.
        // SAFETY: malloc_trim only releases free heap memory.
        unsafe { libc::malloc_trim(0) };
    }
    crate::card::closed(app, p);
}

/// The search with a browser app's address, all of it selected (Ctrl+L, a click on the address):
/// typing replaces it, an address opens in that app first.
pub fn edit_address(app: &mut App, output: Option<String>, win: u32, url: &str) {
    open_mode(app, output, Mode::All);
    if let Some(p) = app.ui.pal.open.as_mut() {
        p.nav = Some(win);
    }
    set_query(app, url);
    if let Some(p) = app.ui.pal.open.as_mut() {
        p.all = true;
    }
    draw(app);
}

/// Replaces the query (MCP `panel_show` with `query`).
pub fn set_query(app: &mut App, q: &str) {
    crate::capture::portal::palette_closed(app);
    if let Some(p) = app.ui.pal.open.as_mut() {
        p.all = false;
    }
    let q = q.to_string();
    edit(app, |s| *s = q);
    sync_preview(app);
    draw(app);
}

/// Sends the query's AI request (`< …`) like Enter would.
pub fn submit_ai(app: &mut App) -> Result<(), String> {
    let q = app.ui.pal.open.as_ref().map(|p| p.query.clone()).ok_or("the panel is not open")?;
    let text = q.trim_start().strip_prefix('<').map(str::trim).filter(|t| !t.is_empty()).ok_or("no AI request in the input")?;
    let text = text.to_string();
    crate::ai::ask(app, &text, false, false, false)?;
    if let Some(p) = app.ui.pal.open.as_mut() {
        p.query = "<".into();
        p.cursor = 1;
        p.ai_sel = 0;
        p.ai_scroll.set(0);
        p.ai_find = None;
    }
    search(app);
    draw(app);
    Ok(())
}

/// Runs the query's shell command (`> …`) like Enter (terminal) or Ctrl+Enter (`background`)
/// would; the card closes like after the key.
pub fn submit_shell(app: &mut App, background: bool) -> Result<(), String> {
    let p = app.ui.pal.open.as_ref().ok_or("the panel is not open")?;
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
    // A failure is shown as the card's note.
    Err(app.ui.pal.open.as_ref().and_then(|p| p.note.as_ref().map(|n| n.0.clone())).unwrap_or_else(|| "not run".into()))
}

/// Opens the card (if needed) on the AI view of the current session.
pub fn open_ai(app: &mut App) {
    if !is_open(app) {
        open(app, None);
    } else if app.ui.pal.open.as_ref().is_some_and(|p| p.mode != Mode::All) {
        switch_mode(app, Mode::All, false);
    }
    // The start page's chat takes it (B-208); the field stays as typed.
    if let Some(p) = app.ui.pal.open.as_mut() {
        p.chat = true;
        if p.query.starts_with('<') {
            p.query.clear();
            p.cursor = 0;
        }
    }
    search(app);
    if let Some(p) = app.ui.pal.open.as_mut() {
        p.ai_sel = 0;
        p.area = Area::Main;
    }
    draw(app);
}

pub fn toggle(app: &mut App, output: Option<String>) {
    if crate::card::wants_keyboard(app) {
        // Shared mode, a window has the keyboard: the hotkey brings the panel back into focus.
        crate::card::take_keyboard(app);
    } else if is_open(app) && !crate::card::quiet(app) {
        let t = std::time::Instant::now();
        close(app);
        if crate::audit::on() {
            eprintln!("luneod: audit palette close {:?}", t.elapsed());
        }
    } else {
        let t = std::time::Instant::now();
        open(app, output);
        if crate::audit::on() {
            eprintln!("luneod: audit palette open {:?}", t.elapsed());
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

pub(crate) fn set_note(app: &mut App, text: impl Into<String>, error: bool) {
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
        let argv = spawn::session_argv(&spawn::terminal_argv(&["sh".into(), "-c".into(), inner]));
        spawn::spawn_launch(app, &argv, None)?;
        return Ok(());
    }
    let argv = spawn::session_argv(&["sh".into(), "-c".into(), cmd.into()]);
    let shown = cmd.to_string();
    spawn::spawn_launch(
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

/// Whether a sub menu is open.
pub fn sub_open(app: &App) -> bool {
    app.ui.pal.open.as_ref().is_some_and(|p| p.sub.is_some())
}

/// Shows a portal request's choices (screen-sharing, screenshot) in the main area.
pub fn open_portal(app: &mut App, title: &str, items: Vec<(String, String)>, id: u64, sel: usize) {
    let items: Vec<Entry> =
        items.into_iter().enumerate().map(|(i, (t, d))| Entry::new(Kind::Sub, "", &t, &d, Run::Portal(id, i))).collect();
    if let Some(p) = app.ui.pal.open.as_mut() {
        p.area = Area::Main;
        let scroll = sel.saturating_sub(p.rows.get().max(1) - 1);
        p.sub = Some(Sub { title: title.to_string(), items, sel, scroll });
        p.confirm = None;
        p.note = None;
    }
}

/// Opens a menu of calls in the main area (the overview's window menu).
pub fn open_sub(app: &mut App, title: &str, items: Vec<(String, Call)>) {
    let items: Vec<Entry> = items.into_iter().map(|(t, c)| Entry::new(Kind::Sub, "", &t, "", Run::Call(c))).collect();
    if let Some(p) = app.ui.pal.open.as_mut() {
        p.area = Area::Main;
        p.sub = Some(Sub { title: title.to_string(), items, sel: 0, scroll: 0 });
        p.confirm = None;
        p.note = None;
    }
}

/// Runs an entry. Returns whether the palette should close.
fn run(app: &mut App, e: &Entry, alt: bool) -> bool {
    let run = if alt && e.kind == Kind::Shell { e.alt.clone().unwrap_or(e.run.clone()) } else { e.run.clone() };
    let result: Result<bool, String> = match run {
        Run::None => {
            // Music: Enter searches at once instead of waiting for the pause.
            if let Some(q) = app.ui.pal.open.as_ref().filter(|p| p.mode == Mode::Music).map(|p| p.query.clone()) {
                crate::music::search_now(app, &q);
                music_changed(app);
            }
            Ok(false)
        }
        Run::Clip(id) => crate::clipboard::use_entry(app, id, !alt).map(|_| true),
        Run::Menu(_) => {
            let items = sub_actions(e, app);
            if let Some(p) = app.ui.pal.open.as_mut() {
                p.area = Area::Main;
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
        Run::Portal(id, i) => Ok(crate::capture::portal::picked(app, id, i)),
        Run::Bind(combo) => {
            // Replayed once the card has closed and the keyboard focus is back.
            crate::card::replay_bind(app, combo);
            Ok(true)
        }
        Run::Complete(s) => {
            if let Some(p) = app.ui.pal.open.as_mut() {
                p.cursor = s.len();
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
                // The start page shows the conversation under an empty field (B-208 step 3).
                let all = p.mode == Mode::All;
                p.query = if all { String::new() } else { "<".into() };
                p.chat |= all;
                p.cursor = p.query.len();
                p.ai_sel = 0;
                p.ai_scroll.set(0);
                p.ai_find = None;
            }
            search(app);
            return false;
        }
        Run::Chat(id) => {
            if let Err(e) = crate::ai::open_chat(app, &id) {
                set_note(app, e, true);
                return false;
            }
            back_to_chat(app);
            return false;
        }
        Run::Model(provider, model) => {
            if let Err(e) = crate::setup_ai::choose_model(app, &provider, &model) {
                set_note(app, e, true);
                return false;
            }
            back_to_chat(app);
            set_note(app, format!("luneo answers with {provider} · {model} now"), false);
            return false;
        }
        Run::SecretInput(provider) => {
            if let Some(p) = app.ui.pal.open.as_mut() {
                p.query.clear();
                p.cursor = 0;
                p.sub = None;
                p.secret = Some(Secret::ApiKey(provider.clone()));
                p.note = Some((format!("Type or paste the API key for {provider}, Enter stores it in the keyring"), false));
            }
            return false;
        }
        Run::WifiPassword(ssid) => {
            let w = app.core.network.as_ref().and_then(|n| n.wifis.iter().find(|w| w.ssid == ssid).cloned());
            if let (Some(w), Some(p)) = (w, app.ui.pal.open.as_mut()) {
                p.query.clear();
                p.cursor = 0;
                p.sub = None;
                p.note = Some((format!("Type the password for {}, Enter connects", w.ssid), false));
                p.secret = Some(Secret::Wifi(w));
            }
            return false;
        }
        Run::Undo => actions::undo(app, false).map(|_| true).map_err(|e| e.message),
        Run::Copy(s) => crate::clipboard::copy_text(app, &s).map(|_| true),
        Run::Shell(cmd) => shell(app, &cmd, false).map(|_| true),
        Run::Terminal(cmd) => shell(app, &cmd, true).map(|_| true),
        Run::Web(q) => {
            let url = app.core.config.palette.web_search.replace("{q}", &url_encode(&q));
            crate::browser::open(app, &url).map(|_| true)
        }
        // A bookmark or history page opens in the browser app whose address is being edited
        // (Ctrl+Enter: as an app of its own).
        Run::Url(url) => match app.ui.pal.open.as_ref().and_then(|p| p.nav) {
            Some(win) if !alt && matches!(e.kind, Kind::Bookmark | Kind::History) && crate::browser::navigate(app, win, &url) => {
                crate::wmc::focus_window(app, win);
                Ok(true)
            }
            _ => crate::browser::open(app, &url).map(|_| true),
        },
        Run::Navigate(win, url) => {
            if crate::browser::navigate(app, win, &url) {
                crate::wmc::focus_window(app, win);
                Ok(true)
            } else {
                crate::browser::open(app, &url).map(|_| true)
            }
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
            // Focusing a window needs the keyboard back from the card first.
            if matches!(c.name.as_str(), "window.focus" | "app.show") {
                if let Err(e) = actions::run(app, c.clone(), true, false, false) {
                    set_note(app, e.message, true);
                    return false;
                }
                bump(app, &e.key);
                crate::card::close_then(app, c);
                return false;
            }
            // A capture from the panel must not show the panel: close it first.
            if matches!(c.name.as_str(), "capture.start" | "capture.edit") {
                close(app);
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
    let rows = p.rows.get().max(1);
    let (sel, scroll, n) = match &mut p.sub {
        Some(s) => (&mut s.sel, &mut s.scroll, s.items.len()),
        None => (&mut p.sel, &mut p.scroll, p.results.len()),
    };
    if n == 0 {
        return;
    }
    *sel = ((*sel as i64 + d).rem_euclid(n as i64)) as usize;
    follow(sel, scroll, rows);
    p.confirm = None;
    p.note = None;
    // Music: resolve the selected track's stream while it is looked at (Enter then plays at once).
    if p.mode == Mode::Music
        && let Some(id) = selected(p).and_then(|e| e.key.strip_prefix("music:")).map(str::to_string)
    {
        crate::music::prefetch_id(app, &id);
    }
}

/// Keeps `sel` inside the `rows` shown from `scroll`.
fn follow(sel: &usize, scroll: &mut usize, rows: usize) {
    if *sel < *scroll {
        *scroll = *sel;
    } else if *sel >= *scroll + rows {
        *scroll = *sel + 1 - rows;
    }
}

/// Replaces the query wholesale (the cursor goes to its end).
fn edit(app: &mut App, f: impl FnOnce(&mut String)) {
    edit_at(app, |q, c| {
        f(q);
        *c = q.len();
    });
}

/// Changes query and cursor together; a changed query searches again.
fn edit_at(app: &mut App, f: impl FnOnce(&mut String, &mut usize)) {
    let Some(p) = app.ui.pal.open.as_mut() else { return };
    let before = p.query.clone();
    let mut cur = p.cursor.min(p.query.len());
    f(&mut p.query, &mut cur);
    while cur > 0 && !p.query.is_char_boundary(cur.min(p.query.len())) {
        cur -= 1;
    }
    p.cursor = cur.min(p.query.len());
    if p.query != before {
        p.sub = None;
        p.confirm = None;
        p.note = None;
        search(app);
    }
}

/// Inserts dictated text at the cursor of the open panel's input.
pub fn insert_text(app: &mut App, text: &str) {
    insert(app, text);
    draw(app);
}

/// Opens the panel's hidden input for `provider`'s API key (Setup → AI); Enter stores it in the keyring.
pub fn ask_secret_key(app: &mut App, provider: &str) {
    if let Some(p) = app.ui.pal.open.as_mut() {
        p.query.clear();
        p.cursor = 0;
        p.sub = None;
        p.secret = Some(Secret::ApiKey(provider.to_string()));
        p.note = Some((format!("Type or paste the API key for {provider}, Enter stores it in the keyring"), false));
    }
    draw(app);
}

/// Opens the panel's input for a model name of `provider`, prefilled with `current`.
pub fn ask_model(app: &mut App, provider: &str, current: &str) {
    if let Some(p) = app.ui.pal.open.as_mut() {
        p.query = current.to_string();
        p.cursor = p.query.len();
        p.sub = None;
        p.secret = Some(Secret::Model(provider.to_string()));
        p.note = Some((format!("Type the model name for {provider}, Enter sets it"), false));
    }
    draw(app);
}

/// Opens the panel's input for the PIN a pairing Moonlight device shows.
pub fn ask_stream_pin(app: &mut App, device: &str) {
    if let Some(p) = app.ui.pal.open.as_mut() {
        p.query.clear();
        p.cursor = 0;
        p.sub = None;
        p.secret = Some(Secret::StreamPin(device.to_string()));
        p.note = Some((format!("{device} wants to show this desktop: type the PIN it shows, Enter pairs, Esc refuses"), false));
    }
    draw(app);
}

/// The pairing ended elsewhere (cancelled on the device): the PIN input goes.
pub fn stream_pin_gone(app: &mut App) {
    if let Some(p) = app.ui.pal.open.as_mut()
        && matches!(p.secret, Some(Secret::StreamPin(_)))
    {
        p.secret = None;
        p.query.clear();
        p.note = None;
    }
    if is_open(app) {
        draw(app);
    }
}

/// Whether the panel asks for a password (dictation stays out of it).
pub fn secret_open(app: &App) -> bool {
    app.ui.pal.open.as_ref().is_some_and(|p| p.secret.is_some())
}

/// Dictated text into the open panel, by where the panel is:
/// - a notification's inline reply is open: appended to the reply;
/// - an empty search field on the start page: an AI request (`< ` in front);
/// - a search (a mode such as Music or Emoji, or a plain search term): at the cursor without
///   the closing full stop Whisper adds;
/// - otherwise (an AI request or an `@session` reply being written): at the cursor as spoken.
pub fn dictate_into(app: &mut App, text: &str) {
    if crate::ui::dictate_reply(app, text) || crate::chats::dictate(app, text) {
        return;
    }
    let Some(p) = app.ui.pal.open.as_ref() else { return };
    if p.secret.is_some() {
        return;
    }
    let q = p.query.trim();
    let ai_start = p.mode == Mode::All && q.is_empty() && p.sub.is_none();
    let search = !ai_start && (p.mode != Mode::All || !(q.starts_with('<') || q.starts_with('@')));
    // A space in front only after a word (not at the start, not after a space).
    let after_word = p.query.get(..p.cursor.min(p.query.len())).unwrap_or("").chars().next_back().is_some_and(|c| !c.is_whitespace());
    let mut t = text.trim_start().to_string();
    if after_word && !ai_start {
        t.insert(0, ' ');
    }
    if search {
        t = dictation_search_term(&t);
    }
    if ai_start {
        t = format!("< {t}");
    }
    insert_text(app, &t);
}

/// Sends what a dictation wrote into the search field, like Enter: an AI request (`< …`).
/// Searches stay (Enter would run their first result). Returns what was sent.
pub fn dictation_send(app: &mut App) -> Option<&'static str> {
    let p = app.ui.pal.open.as_ref()?;
    if p.mode != Mode::All || p.secret.is_some() || p.sub.is_some() {
        return None;
    }
    let q = p.query.trim_start();
    if q.starts_with('<') {
        return match submit_ai(app) {
            Ok(()) => Some("AI request"),
            Err(e) => {
                eprintln!("luneod: dictation: not sent: {e}");
                None
            }
        };
    }
    None
}

/// A dictated search term: without the sentence's closing punctuation.
fn dictation_search_term(t: &str) -> String {
    t.trim_end().trim_end_matches(['.', '!', '?', ',', ';', '…']).to_string()
}

/// Removes `n` characters before the cursor (dictation undo).
pub fn delete_before_cursor(app: &mut App, n: usize) {
    edit_at(app, |q, c| {
        let mut i = (*c).min(q.len());
        for _ in 0..n {
            if i == 0 {
                break;
            }
            i = prev_char(q, i);
        }
        q.replace_range(i..(*c).min(q.len()), "");
        *c = i;
    });
    draw(app);
}

/// Inserts `text` at the cursor.
fn insert(app: &mut App, text: &str) {
    // In the AI conversation an empty follow-up that starts with `@` addresses a Claude Code
    // session instead (the `<` would send it to the AI, friction #31): the query becomes `@…`.
    if text.starts_with('@')
        && ai_view(app)
        && let Some(p) = app.ui.pal.open.as_mut()
        && p.query.trim() == "<"
    {
        p.query.clear();
        p.cursor = 0;
    }
    edit_at(app, |q, c| {
        q.insert_str(*c, text);
        *c += text.len();
    });
}

/// Byte offset of the char boundary before / after `i` in `s`.
fn prev_char(s: &str, i: usize) -> usize {
    s[..i].char_indices().next_back().map_or(0, |(j, _)| j)
}

fn next_char(s: &str, i: usize) -> usize {
    s[i..].chars().next().map_or(i, |ch| i + ch.len_utf8())
}

/// Start of the word before `i` (whitespace, `.` and `/` separate words).
fn word_start(s: &str, i: usize) -> usize {
    let t = s[..i].trim_end_matches(char::is_whitespace).len();
    s[..t].rfind(|c: char| c.is_whitespace() || c == '.' || c == '/').map_or(0, |j| j + 1)
}

/// End of the word after `i`.
fn word_end(s: &str, i: usize) -> usize {
    let rest = &s[i..];
    let skip = rest.len() - rest.trim_start_matches(|c: char| c.is_whitespace() || c == '.' || c == '/').len();
    let after = &rest[skip..];
    i + skip + after.find(|c: char| c.is_whitespace() || c == '.' || c == '/').unwrap_or(after.len())
}

#[cfg(test)]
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
    /// Effect, detail line, who waits (the agent, or luneo's own AI).
    Confirm(String, String, String),
    Undo,
}

/// The AI conversation takes the keys (and, outside the start page's chat, the list area): the
/// query starts with `<` and there is one, or the keyboard is in the start page's chat.
fn ai_view(app: &App) -> bool {
    let Some(p) = app.ui.pal.open.as_ref() else { return false };
    let session = app.core.ai.session.as_ref().is_some_and(|s| !s.headless && !s.turns.is_empty());
    p.secret.is_none() && session && (p.query.trim_start().starts_with('<') || chat_focus(p))
}

/// The keyboard is in the start page's chat.
pub fn chat_focus(p: &Palette) -> bool {
    p.chat && p.mode == Mode::All && p.sub.is_none() && p.secret.is_none()
}

/// The keyboard is in the start page's chat with an empty field.
pub fn chat_page(app: &App, p: &Palette) -> bool {
    let _ = app;
    chat_focus(p) && p.query.is_empty() && !p.popup
}

/// The AI view has a row to confirm or undo (↑↓ move between them).
pub fn ai_has_rows(app: &App) -> bool {
    !ai_rows(app).is_empty()
}

fn ai_rows(app: &App) -> Vec<AiRow> {
    let Some(s) = app.core.ai.session.as_ref() else { return Vec::new() };
    if let Some(p) = &s.pending {
        let who = s.agent.clone().unwrap_or_else(|| "luneo's AI".into());
        return vec![AiRow::Confirm(p.effect.clone(), p.detail.clone(), who)];
    }
    if s.busy.is_none() && crate::ai::can_undo(app) { vec![AiRow::Undo] } else { Vec::new() }
}

/// Redraw after AI progress.
pub fn ai_changed(app: &mut App) {
    if is_open(app) {
        if let Some(p) = app.ui.pal.open.as_mut() {
            p.ai_sel = 0;
        }
        draw(app);
    }
}

pub fn key_stored(app: &mut App, provider: &str, result: Result<(), String>) {
    match result {
        Ok(()) => set_note(app, format!("API key for {provider} stored in the keyring"), false),
        Err(e) => set_note(app, e, true),
    }
    if is_open(app) {
        draw(app);
    }
}

/// Ctrl+V text arrived: into the API key field (trimmed) or the query (first line).
fn pasted(app: &mut App, t: String) {
    let Some(p) = app.ui.pal.open.as_mut() else { return };
    if matches!(p.secret, Some(Secret::Wifi(_))) {
        // A password may have meaningful spaces inside; only the line break goes.
        p.query.push_str(t.trim_end_matches(['\r', '\n']));
    } else if p.secret.is_some() {
        p.query.push_str(t.trim());
    }
    if p.secret.is_some() {
        p.cursor = p.query.len();
    } else {
        let line = t.lines().next().unwrap_or("").to_string();
        insert(app, &line);
    }
    draw(app);
}

/// Enter / Esc / arrows while the AI view is shown with an empty prompt. True: handled.
fn ai_key(app: &mut App, k: &KeyIn) -> bool {
    if !ai_view(app) {
        return false;
    }
    let empty = app.ui.pal.open.as_ref().is_some_and(|p| matches!(p.query.trim(), "<" | ""));
    if ai_view_key(app, k, empty) {
        return true;
    }
    let rows = ai_rows(app);
    match k.sym {
        // An agent's grant question: Tab picks a narrower access (B-187).
        Keysym::Tab | Keysym::ISO_Left_Tab if empty && crate::ai::grant_tab(app) => true,
        Keysym::r | Keysym::R if k.ctrl && empty && crate::ai::grant_remember(app) => true,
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
        // Enter confirms a question of the AI; an answer's changes are undone only by a click on
        // its card's button or Ctrl+Z (an Enter on the empty field must not revert them).
        Keysym::Return | Keysym::KP_Enter if empty => {
            if rows.iter().any(|r| matches!(r, AiRow::Confirm(..))) {
                crate::ai::confirm(app);
            }
            true
        }
        Keysym::z | Keysym::Z if k.ctrl && empty && rows.iter().any(|r| matches!(r, AiRow::Undo)) => {
            undo_answer(app);
            true
        }
        _ => false,
    }
}

/// The start page's two fields (B-208): Tab switches between the launcher and the chat (the text
/// moves along), Enter in the chat asks. True: handled.
fn focus_key(app: &mut App, k: &KeyIn) -> bool {
    let pending = app.core.ai.session.as_ref().is_some_and(|s| s.pending.is_some());
    let Some(p) = app.ui.pal.open.as_mut() else { return false };
    if p.mode != Mode::All || p.sub.is_some() || p.secret.is_some() || p.area != Area::Main {
        return false;
    }
    match k.sym {
        // The popup has only the chat: Ctrl+B makes it the start page, Tab stays in it.
        Keysym::b | Keysym::B if k.ctrl && p.popup => {
            go_big(app);
            true
        }
        Keysym::Tab | Keysym::ISO_Left_Tab if p.popup && !(p.query.is_empty() && pending) => true,
        Keysym::Tab | Keysym::ISO_Left_Tab if !k.ctrl && !k.alt => {
            // An agent's grant question in the chat: Tab picks a narrower access (B-187).
            if p.chat && p.query.is_empty() && pending {
                return false;
            }
            p.chat = !p.chat;
            if !p.chat && p.query.starts_with('<') {
                p.query.clear();
                p.cursor = 0;
            }
            p.note = None;
            search(app);
            true
        }
        Keysym::Return | Keysym::KP_Enter if p.chat && !p.query.trim().is_empty() && !p.query.starts_with('<') => {
            let text = p.query.trim().to_string();
            chatctx::ask(app, text);
            true
        }
        // A hit's actions: → at the end of the launcher's field (Tab switches fields now).
        Keysym::Right if !p.chat && !k.ctrl && p.cursor >= p.query.len() && !p.results.is_empty() => {
            let Some(e) = p.results.get(p.sel).cloned() else { return false };
            let items = sub_actions(&e, app);
            if items.is_empty() {
                return false;
            }
            if let Some(p) = app.ui.pal.open.as_mut() {
                p.sub = Some(Sub { title: e.title.clone(), items, sel: 0, scroll: 0 });
                p.confirm = None;
                p.note = None;
            }
            true
        }
        _ => false,
    }
}

/// From History or Models back to the start page, the keyboard in the chat.
fn back_to_chat(app: &mut App) {
    switch_mode(app, Mode::All, false);
    if let Some(p) = app.ui.pal.open.as_mut() {
        p.chat = true;
        p.query.clear();
        p.cursor = 0;
        p.area = Area::Main;
        p.ai_scroll.set(0);
    }
    search(app);
}

/// Opens History or Models from the start page (Esc comes back to it).
pub fn open_chat_picker(app: &mut App, mode: Mode) {
    if !is_open(app) {
        open_mode(app, None, mode);
        return;
    }
    switch_mode(app, mode, true);
}

/// A provider's model list arrived: the model switcher shows it (and fetches the next).
pub fn models_arrived(app: &mut App) {
    if app.ui.pal.open.as_ref().is_some_and(|p| p.mode == Mode::Models) {
        let base = build_base(app);
        if let Some(p) = app.ui.pal.open.as_mut() {
            p.base = base;
        }
        search(app);
        draw(app);
    }
}

/// A click on one of the start page's fields: the keyboard goes there (the text moves along).
pub fn focus_field(app: &mut App, chat: bool) {
    let Some(p) = app.ui.pal.open.as_mut() else { return };
    let changed = p.area != Area::Main || (p.mode == Mode::All && p.chat != chat);
    p.area = Area::Main;
    if p.mode == Mode::All && p.sub.is_none() {
        p.chat = chat;
    }
    if changed {
        search(app);
        crate::card::refresh(app);
    }
}

/// Ctrl+N on the start page: a new conversation (the current one stays stored). True: handled.
fn new_chat_key(app: &mut App, k: &KeyIn) -> bool {
    let on = app.ui.pal.open.as_ref().is_some_and(|p| p.mode == Mode::All && p.sub.is_none() && p.secret.is_none());
    let pick = app.ui.pal.open.as_ref().is_some_and(|p| matches!(p.mode, Mode::All | Mode::History | Mode::Models) && p.secret.is_none());
    if pick && k.ctrl && matches!(k.sym, Keysym::h | Keysym::H | Keysym::m | Keysym::M) {
        let mode = if matches!(k.sym, Keysym::h | Keysym::H) { Mode::History } else { Mode::Models };
        open_chat_picker(app, mode);
        return true;
    }
    if !(on && k.ctrl && matches!(k.sym, Keysym::n | Keysym::N) && crate::ai::has_chat(app)) {
        return false;
    }
    new_chat(app);
    true
}

/// A new conversation on the start page ("New chat", Ctrl+N).
pub fn new_chat(app: &mut App) {
    crate::ai::new_chat(app);
    if let Some(p) = app.ui.pal.open.as_mut() {
        p.query.clear();
        p.cursor = 0;
        p.ai_scroll.set(0);
        p.note = Some(("new chat · the last one is stored".into(), false));
        p.area = Area::Main;
        p.chat = true;
    }
    search(app);
}

/// Reverts every change of the newest answer (its card's Undo, Ctrl+Z).
pub fn undo_answer(app: &mut App) {
    match actions::undo(app, false) {
        Ok(r) => set_note(app, format!("undone: {}", r.effect), false),
        Err(e) => set_note(app, e.message, true),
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
        Keysym::c | Keysym::C if k.ctrl && p.ai_pick.is_some() => {
            if let Some((text, n)) = ai_picked(p) {
                match crate::clipboard::copy_text(app, &text) {
                    Ok(_) => set_note(app, format!("{n} line{} copied", if n == 1 { "" } else { "s" }), false),
                    Err(e) => set_note(app, e, true),
                }
            }
            return true;
        }
        Keysym::Up | Keysym::Down if k.shift && empty && p.ai_find.is_none() => {
            // Pick lines by keyboard: from the newest line visible, then extend.
            let (total, fit, _) = p.ai_lines.get();
            if total == 0 {
                return true;
            }
            let up = k.sym == Keysym::Up;
            p.ai_pick = Some(match p.ai_pick {
                None => {
                    let last = total - 1 - p.ai_scroll.get().min(total - 1);
                    (last, last)
                }
                Some((a, b)) => (a, if up { b.saturating_sub(1) } else { (b + 1).min(total - 1) }),
            });
            // Keep the head in view.
            let head = p.ai_pick.map_or(0, |x| x.1);
            let end = total - p.ai_scroll.get();
            if head < end.saturating_sub(fit) {
                p.ai_scroll.set(total - (head + fit).min(total));
            } else if head >= end {
                p.ai_scroll.set(total - 1 - head);
            }
            return true;
        }
        Keysym::Escape if p.ai_pick.is_some() && p.ai_find.is_none() => {
            p.ai_pick = None;
            return true;
        }
        Keysym::Return | Keysym::KP_Enter if empty && p.ai_find.is_none() && p.ai_pick.is_some() => {
            // Enter with the pick's head on a fold line opens / closes its output.
            let i = p.ai_pick.map_or(0, |x| x.1);
            let fold = p.ai_text.borrow().get(i).and_then(|l| l.1);
            if let Some(key) = fold {
                if !p.ai_unfold.remove(&key) {
                    p.ai_unfold.insert(key);
                }
                // Lines below move: keep only the fold line picked.
                p.ai_pick = Some((i, i));
                return true;
            }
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
    draw(app);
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
    let Some(secret) = app.ui.pal.open.as_ref().and_then(|p| p.secret.clone()) else { return false };
    let Some(p) = app.ui.pal.open.as_mut() else { return false };
    match k.sym {
        Keysym::Escape => {
            p.secret = None;
            p.query.clear();
            p.note = None;
            if matches!(secret, Secret::StreamPin(_)) {
                crate::stream::pin(app, "");
            }
            search(app);
        }
        Keysym::Return | Keysym::KP_Enter => {
            let key = std::mem::take(&mut p.query);
            p.secret = None;
            p.cursor = 0;
            match secret {
                Secret::ApiKey(provider) => {
                    let key = key.trim().to_string();
                    if key.is_empty() {
                        p.note = None;
                    } else {
                        p.note = Some(("storing the key …".into(), false));
                        if let Err(e) = crate::ai::store_key(app, &provider, key) {
                            set_note(app, e, true);
                        }
                    }
                }
                Secret::Model(provider) => {
                    p.note = None;
                    let m = key.trim().to_string();
                    if !m.is_empty() {
                        crate::setup_ai::typed_model(app, &provider, m);
                    }
                }
                Secret::StreamPin(_) => {
                    p.note = None;
                    crate::stream::pin(app, &key);
                    close(app);
                    return true;
                }
                Secret::Wifi(w) => {
                    p.note = None;
                    // Not an action: the password stays out of the journal and the AI.
                    match crate::network::connect_new(app, &w, Some(key)) {
                        Ok(()) => set_note(app, format!("connecting to {} …", w.ssid), false),
                        // Refused before it was sent (too short …): the prompt stays for another try.
                        Err(e) => {
                            if let Some(p) = app.ui.pal.open.as_mut() {
                                p.secret = Some(Secret::Wifi(w.clone()));
                            }
                            set_note(app, e, true);
                            return true;
                        }
                    }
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
    // A secret is only appended to and cut from the end: the cursor stays there.
    if let Some(p) = app.ui.pal.open.as_mut() {
        p.cursor = p.query.len();
    }
    true
}

pub fn key(app: &mut App, k: KeyIn) {
    let t0 = Instant::now();
    let k_sym = k.sym;
    if select_all_key(app, &k) {
        draw(app);
        return;
    }
    if secret_key(app, &k) || chatctx::key(app, &k) || focus_key(app, &k) || ai_key(app, &k) || new_chat_key(app, &k) {
        if is_open(app) {
            draw(app);
        }
        return;
    }
    let in_page = crate::pages::hosting(app).is_some();
    let Some(p) = app.ui.pal.open.as_mut() else { return };
    let in_sub = p.sub.is_some();
    let rows = p.rows.get().max(1) as i64;
    match k.sym {
        Keysym::Escape => {
            if p.confirm.is_some() || p.note.is_some() {
                p.confirm = None;
                p.note = None;
            } else if in_sub && p.sub.as_ref().is_some_and(|s| s.items.iter().any(|e| matches!(e.run, Run::Portal(..)))) {
                // A portal question: Esc is "don't allow".
                close(app);
            } else if in_sub {
                p.sub = None;
            } else if !p.query.is_empty() {
                edit(app, String::clear);
            } else if let Some((from, (name, _))) = p.help_from.filter(|_| p.mode == Mode::Keys) {
                // F1's list goes back to the view it was opened from.
                let chat = app.ui.chats.sel.clone();
                switch_mode(app, from, from != Mode::All);
                if from == Mode::Chats && name == "Chat" && !chat.is_empty() {
                    app.ui.chats.focus = crate::chats::Focus::Chat;
                    crate::whatsapp::open(app, &chat, true);
                }
                return;
            } else if (p.back || p.mode == Mode::Setup) && !in_page {
                switch_mode(app, Mode::All, false);
                return;
            } else {
                close(app);
                return;
            }
        }
        Keysym::F1 if p.mode != Mode::Keys => {
            show_keys(app);
            return;
        }
        Keysym::Down => move_sel(app, 1),
        Keysym::Up => move_sel(app, -1),
        Keysym::Page_Down => move_sel(app, rows),
        Keysym::Page_Up => move_sel(app, -rows),
        Keysym::n | Keysym::j if k.ctrl => move_sel(app, 1),
        Keysym::p | Keysym::k if k.ctrl => move_sel(app, -1),
        Keysym::Left | Keysym::Right if p.mode == Mode::Audio && !in_sub && selected(p).is_some_and(|e| e.level.is_some()) => {
            let e = selected(p).cloned().expect("selected");
            let up = k.sym == Keysym::Right;
            let step = if k.shift { 1 } else { app.core.config.osd.volume_step.max(1) as i32 };
            if let Some(mut params) = sound_params(&e) {
                params["delta"] = json!(if up { step } else { -step });
                let c = Call { name: "audio.volume".into(), params };
                if let Err(err) = actions::run(app, c, false, false, true) {
                    set_note(app, err.message, true);
                }
                mode_changed(app);
            }
        }
        Keysym::Left if k.ctrl => edit_at(app, |q, c| *c = word_start(q, *c)),
        Keysym::Right if k.ctrl => edit_at(app, |q, c| *c = word_end(q, *c)),
        Keysym::Left => edit_at(app, |q, c| *c = prev_char(q, *c)),
        Keysym::Right => edit_at(app, |q, c| *c = next_char(q, *c)),
        // An empty input: the first or last row (Take 10 #89); with text, the cursor.
        Keysym::Home | Keysym::End if p.query.is_empty() && p.mode.live() => {
            let (sel, n) = match &p.sub {
                Some(s) => (s.sel, s.items.len()),
                None => (p.sel, p.results.len()),
            };
            let to = if k.sym == Keysym::End { n.saturating_sub(1) } else { 0 };
            move_sel(app, to as i64 - sel as i64);
        }
        Keysym::Home => edit_at(app, |_, c| *c = 0),
        Keysym::End => edit_at(app, |q, c| *c = q.len()),
        Keysym::e if k.ctrl => edit_at(app, |q, c| *c = q.len()),
        Keysym::Tab | Keysym::ISO_Left_Tab => {
            if in_sub {
                p.sub = None;
            } else if p.mode == Mode::Folder {
                // Tab completes the selected folder into the field.
                dirs::complete(app);
                return;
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
            let live = p.mode.live();
            let mode_before = p.mode;
            // Ctrl+Enter: the entry's alternative (copy instead of paste, run in the background …);
            // Shift+Enter means only "new line" in luneo (KC 2026-12-11).
            if run(app, &e, k.ctrl) {
                // The entry switched the mode (Music, Setup …): stay in it.
                if app.ui.pal.open.as_ref().is_some_and(|p| p.mode != mode_before) {
                    draw(app);
                    return;
                }
                // Live modes stay: their rows show connecting / the new volume and the result.
                if live {
                    if let Some(p) = app.ui.pal.open.as_mut() {
                        p.sub = None;
                        p.confirm = None;
                        p.note = None;
                    }
                    mode_changed(app);
                    draw(app);
                    return;
                }
                close(app);
                return;
            }
        }
        Keysym::BackSpace if k.ctrl || k.alt => edit_at(app, |q, c| {
            let w = word_start(q, *c);
            q.replace_range(w..*c, "");
            *c = w;
        }),
        Keysym::BackSpace => edit_at(app, |q, c| {
            let b = prev_char(q, *c);
            q.replace_range(b..*c, "");
            *c = b;
        }),
        // Ctrl+C on a clipboard or emoji entry copies it (as Ctrl+Enter does).
        Keysym::c | Keysym::C if k.ctrl && matches!(p.mode, Mode::Clipboard | Mode::Emoji) && !in_sub => {
            if let Some(e) = selected(p).cloned() {
                if run(app, &e, true) {
                    close(app);
                } else {
                    draw(app);
                }
            }
        }
        Keysym::Delete if p.mode == Mode::History && !in_sub && p.query.is_empty() => {
            if let Some(Run::Chat(id)) = selected(p).map(|e| e.run.clone()) {
                let sel = p.sel;
                crate::ai::delete_chat(app, &id);
                let base = build_base(app);
                if let Some(p) = app.ui.pal.open.as_mut() {
                    p.base = base;
                    p.note = Some(("conversation deleted".into(), false));
                }
                search(app);
                if let Some(p) = app.ui.pal.open.as_mut() {
                    p.sel = sel.min(p.results.len().saturating_sub(1));
                }
            }
        }
        Keysym::Delete if p.mode == Mode::Clipboard && !in_sub && p.query.is_empty() => {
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
                    let (s, mut sc) = (p.sel, p.scroll);
                    follow(&s, &mut sc, p.rows.get().max(1));
                    p.scroll = sc;
                }
            }
        }
        Keysym::Delete if k.ctrl => edit_at(app, |q, c| {
            let e = word_end(q, *c);
            q.replace_range(*c..e, "");
        }),
        Keysym::Delete => edit_at(app, |q, c| {
            let e = next_char(q, *c);
            q.replace_range(*c..e, "");
        }),
        Keysym::u if k.ctrl => edit_at(app, |q, c| {
            q.replace_range(..*c, "");
            *c = 0;
        }),
        Keysym::v if k.ctrl => crate::clipboard::read_text(app, pasted),
        Keysym::Insert if k.shift => crate::clipboard::read_text(app, pasted),
        Keysym::w if k.ctrl => edit_at(app, |q, c| {
            let w = word_start(q, *c);
            q.replace_range(w..*c, "");
            *c = w;
        }),
        _ => {
            if let Some(text) = k.text.filter(|s| !k.ctrl && !k.alt && !s.chars().any(char::is_control)) {
                insert(app, &text);
            } else {
                return;
            }
        }
    }
    let t1 = Instant::now();
    sync_preview(app);
    let t2 = Instant::now();
    let drew = draw(app);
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

/// A click on row `i` of the main list (or the AI view's confirm/undo rows): runs it like
/// Enter.
/// A click on a line of the AI view: a fold line opens / closes its output; otherwise the line
/// is picked (Shift: the range from the picked one), a second click on it drops the pick.
pub fn click_ai_line(app: &mut App, i: usize) {
    let shift = app.mods.shift;
    let Some(p) = app.ui.pal.open.as_mut() else { return };
    p.area = Area::Main;
    let fold = p.ai_text.borrow().get(i).and_then(|l| l.1);
    if let Some(key) = fold.filter(|_| !shift) {
        if !p.ai_unfold.remove(&key) {
            p.ai_unfold.insert(key);
        }
        p.ai_pick = None;
        return;
    }
    p.ai_pick = match p.ai_pick {
        Some((a, _)) if shift => Some((a, i)),
        Some((a, b)) if a == i && b == i => None,
        _ => Some((i, i)),
    };
}

/// The picked lines of the AI view as text.
fn ai_picked(p: &Palette) -> Option<(String, usize)> {
    let (a, b) = p.ai_pick?;
    let (a, b) = (a.min(b), a.max(b));
    let lines = p.ai_text.borrow();
    let picked: Vec<&str> = lines.get(a..=b.min(lines.len().saturating_sub(1)))?.iter().map(|l| l.0.as_str()).collect();
    Some((picked.join("\n"), picked.len()))
}

/// Row `i` of the shown list as (key, title, group, selected), for panel refs (main list only:
/// not in a sub menu or the AI view).
pub fn row_info(app: &App, p: &Palette, i: usize) -> Option<(String, String, String, bool)> {
    let start = app.ui.pal.open.as_deref().is_some_and(|o| std::ptr::eq(o, p));
    // A row's actions (Tab): `sub:<key>` refs (Take 9 #59: the Agents app's "Jump in / Watch its
    // test monitor …" had none).
    if let Some(sub) = &p.sub {
        return sub.items.get(i).map(|e| {
            let slug: String = e.title.to_lowercase().split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect::<Vec<_>>().join("-");
            (format!("sub:{slug}"), e.title.clone(), sub.title.clone(), sub.sel == i)
        });
    }
    if start && ai_view(app) {
        return None;
    }
    p.results.get(i).map(|e| (e.key.clone(), e.title.clone(), e.group.clone(), p.sel == i))
}

pub fn click_row(app: &mut App, i: usize) {
    let ai = ai_view(app);
    let Some(p) = app.ui.pal.open.as_mut() else { return };
    p.area = Area::Main;
    if ai {
        p.ai_sel = i;
        p.query = "<".into();
        p.cursor = 1;
    } else {
        // Pickers: a click on another row only selects it (the preview follows, like ↑↓);
        // a click on the selected row or Enter applies it.
        let picker = p.mode == Mode::Themes && p.sub.is_none();
        if picker && p.sel != i {
            p.sel = i;
            sync_preview(app);
            draw(app);
            return;
        }
        match &mut p.sub {
            Some(s) => s.sel = i,
            None => p.sel = i,
        }
    }
    key(app, KeyIn { sym: Keysym::Return, text: None, ctrl: false, shift: false, alt: false, logo: false, code: 0 });
}

// ---------------------------------------------------------------------------------------------
// Drawing

/// What the AI view shows (copied out of the session for painting).
pub struct AiView {
    pub turns: Vec<crate::ai::Turn>,
    /// Index of `turns[0]` in the session (older turns aren't shown).
    turn_base: usize,
    pub busy: bool,
    rows: Vec<AiRow>,
    pub provider: String,
}

fn ai_view_model(app: &App) -> Option<AiView> {
    if !ai_view(app) {
        return None;
    }
    chat_model(app)
}

/// The conversation's view model whether or not the list area shows it (the start page keeps
/// it visible above a slim row of hits while a follow-up is typed).
pub fn chat_model(app: &App) -> Option<AiView> {
    let s = app.core.ai.session.as_ref()?;
    let n = s.turns.len();
    Some(AiView {
        turns: s.turns[n.saturating_sub(MAX_TURNS)..].to_vec(),
        turn_base: n.saturating_sub(MAX_TURNS),
        busy: s.busy.is_some(),
        rows: ai_rows(app),
        provider: format!("{} · {}", s.provider, s.model),
    })
}

/// Repaints the card after a change of the palette state. Returns whether it drew.
pub fn draw(app: &mut App) -> bool {
    is_open(app) && crate::card::refresh(app)
}

/// The AI view model if the main area shows the conversation.
pub fn ai_model(app: &App) -> Option<AiView> {
    ai_view_model(app)
}

/// The main area shows the dashboard (empty query in the full search).
pub fn dashboard(app: &App, p: &Palette) -> bool {
    let _ = app;
    p.mode == Mode::All && p.query.is_empty() && p.sub.is_none() && p.secret.is_none() && !p.chat
}

/// Splits `text` into lines that fit `w` (words; long words are cut).
pub(crate) fn wrap(c: &mut Canvas, text: &str, f: Font, w: f32) -> Vec<String> {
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
    let rows_h: f32 = v.rows.iter().map(ai_row_h).sum();
    // A confirmation waits: an accent banner across the top says who (KC 2026-12-19, mockup
    // grant-confirm B: the red key hint in a plain row went unnoticed).
    let (y, h) = match v.rows.iter().find_map(|r| if let AiRow::Confirm(_, _, who) = r { Some(who) } else { None }) {
        Some(who) => {
            c.rect(x, y, w, CONFIRM_BANNER_H, t.accent);
            let bf = ui_font(t, t.fs_body, true);
            let cy = y + CONFIRM_BANNER_H / 2.0;
            c.rrect(x + pad, cy - 4.0, 8.0, 8.0, 4.0, t.on_accent);
            let line = fit(c, &format!("{who} is waiting for you"), bf, w - 2.0 * pad - 18.0);
            c.text(x + pad + 18.0, cy, &line, bf, t.on_accent);
            (y + CONFIRM_BANNER_H, h - CONFIRM_BANNER_H)
        }
        None => (y, h),
    };
    let tw = w - 2.0 * pad;
    // (text, font, colour, indent, fold: the tool output this line opens or closes)
    let mut lines: Vec<(String, Font, luneo_render::Rgba, f32, Option<(usize, usize)>)> = Vec::new();
    // Per line: the answer whose action card it belongs to (B-208 step 4), and the card's Undo line.
    let mut card_of: Vec<Option<usize>> = Vec::new();
    let mut undo_line: Option<usize> = None;
    let undo_row = v.rows.iter().position(|r| matches!(r, AiRow::Undo));
    let n_turns = v.turns.len();
    let kf = Font { family: t.font_num, size: t.fs_small, weight: 400 };
    for (i, turn) in v.turns.iter().enumerate() {
        let mut push = |lines: &mut Vec<_>, l: (String, Font, luneo_render::Rgba, f32, Option<(usize, usize)>), card: Option<usize>| {
            lines.push(l);
            card_of.push(card);
        };
        if i > 0 {
            push(&mut lines, (String::new(), bf, t.muted, 0.0, None), None);
        }
        for l in wrap(c, &turn.ask, bf, tw - 16.0) {
            push(&mut lines, (l, bf, t.muted, 0.0, None), None);
        }
        // What the answer did: one card (its head, the steps, Undo for the newest).
        if !turn.steps.is_empty() {
            let ok = turn.steps.iter().filter(|s| s.ok).count();
            let head = if ok == turn.steps.len() {
                format!("DONE · {} CHANGE{}", ok, if ok == 1 { "" } else { "S" })
            } else if ok == 0 {
                "NOT DONE".to_string()
            } else {
                format!("PARTLY DONE · {ok} OF {}", turn.steps.len())
            };
            push(&mut lines, (head, kf, t.faint, 28.0, None), Some(i));
        }
        for (si, step) in turn.steps.iter().enumerate() {
            let (mark, col) = match (step.ok, step.irreversible) {
                (false, _) => ("×", t.warn),
                (true, false) => ("•", t.accent),
                (true, true) => ("•", t.muted),
            };
            let effect =
                if step.irreversible { format!("{} · not undoable", step.effect) } else { step.effect.clone() };
            for (j, l) in wrap(c, &effect, sf, tw - 56.0).into_iter().enumerate() {
                push(&mut lines, (if j == 0 { format!("{mark} {l}") } else { format!("  {l}") }, sf, col, 28.0, None), Some(i));
            }
            // Claude Code's tool output: one fold line, the output below it when unfolded.
            if let Some(out) = step.output.as_deref() {
                let key = (v.turn_base + i, si);
                let n = out.lines().count();
                let open = p.ai_unfold.contains(&key);
                let head = if open {
                    "− output (enter or click folds)".to_string()
                } else {
                    format!("+ {n} line{} of output", if n == 1 { "" } else { "s" })
                };
                push(&mut lines, (head, sf, t.faint, 44.0, Some(key)), Some(i));
                if open {
                    for l in wrap(c, out, sf, tw - 64.0) {
                        push(&mut lines, (l, sf, t.muted, 52.0, None), Some(i));
                    }
                }
            }
        }
        if !turn.steps.is_empty() && i + 1 == n_turns && undo_row.is_some() {
            undo_line = Some(lines.len());
            push(&mut lines, (String::new(), sf, t.text, 28.0, None), Some(i));
        }
        let answer = turn.answer.trim();
        if !answer.is_empty() {
            for l in wrap(c, answer, af, tw - 16.0) {
                push(&mut lines, (l, af, t.text, 16.0, None), None);
            }
        }
        if let Some(e) = &turn.error {
            for l in wrap(c, e, sf, tw - 16.0) {
                push(&mut lines, (l, sf, t.warn, 16.0, None), None);
            }
        }
        if !turn.done && answer.is_empty() && turn.steps.is_empty() {
            push(&mut lines, ("…".into(), af, t.faint, 16.0, None), None);
        }
    }
    *p.ai_text.borrow_mut() = lines.iter().map(|l| (l.0.clone(), l.4)).collect();
    let pick = p.ai_pick.map(|(a, b)| (a.min(b), a.max(b)));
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
    // The action cards behind their lines (the visible part of each).
    let top_y = cy;
    let mut k = start;
    while k < end {
        let Some(card) = card_of[k] else {
            k += 1;
            continue;
        };
        let a = k;
        while k < end && card_of[k] == Some(card) {
            k += 1;
        }
        let (y0, y1) = (top_y + (a - start) as f32 * lh - lh / 2.0, top_y + (k - start) as f32 * lh - lh / 2.0);
        c.rrect(x + pad + 12.0, y0 + 2.0, tw - 12.0, y1 - y0 - 4.0, (t.radius * 0.6).min(8.0), t.surface_2);
        c.rect(x + pad + 12.0, y0 + 8.0, 2.0, y1 - y0 - 16.0, t.accent.with_alpha(0.7));
    }
    let undo_at = undo_line.filter(|&u| u >= start && u < end).map(|u| top_y + (u - start) as f32 * lh);
    for (i, (text, f, col, indent, _)) in lines.into_iter().enumerate().skip(start).take(end - start) {
        if pick.is_some_and(|(a, b)| (a..=b).contains(&i)) {
            c.rrect(x + pad - 4.0, cy - lh / 2.0, tw + 8.0, lh, 4.0, t.accent.with_alpha(0.18));
        }
        hits.push(x, cy - lh / 2.0, w, lh, Hit::AiLine(i));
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
    // The newest card's Undo (one for the whole answer): a button in the card; Enter on the
    // empty field runs it while it is selected.
    if let (Some(by), Some(_)) = (undo_at, undo_row) {
        let lf = ui_font(t, t.fs_small, true);
        let label = "↶  Undo all";
        let bw = c.measure(label, lf) + 24.0;
        let bx = x + pad + 28.0;
        let r = (t.radius * 0.4).min(4.0);
        c.border(bx, by - 12.0, bw, 24.0, r, 1.0, t.line_strong);
        c.text(bx + 12.0, by, label, lf, t.text);
        c.text(bx + bw + 12.0, by, "ctrl+z · reverts every change of this answer", sf, t.faint);
        hits.push(bx, by - 12.0, bw, 24.0, Hit::AiUndo);
    }
    let mut ry = y + h - rows_h;
    for (i, r) in v.rows.iter().enumerate() {
        let rh = ai_row_h(r);
        if let AiRow::Confirm(effect, detail, _) = r {
            let deny = paint_confirm(c, t, effect, detail, x, ry, w);
            hits.push(x, ry, w, rh, Hit::Row(i));
            if let Some([dx, dy, dw, dh]) = deny {
                hits.push(dx, dy, dw, dh, Hit::AiDeny);
            }
        }
        ry += rh;
    }
}

const CONFIRM_BANNER_H: f32 = 34.0;

fn ai_row_h(r: &AiRow) -> f32 {
    match r {
        AiRow::Confirm(_, detail, _) if confirm_parts(detail).scopes.is_empty() => 92.0,
        AiRow::Confirm(..) => 124.0,
        // Drawn in its card.
        AiRow::Undo => 0.0,
    }
}

/// A confirmation's detail line taken apart: `tab: a › [b] › c` (scopes, the chosen one in
/// brackets), `enter <verb>` and `esc <verb>` (the keys), the rest (who, how long, what it can't undo).
#[derive(Debug, Default, PartialEq)]
struct ConfirmParts {
    scopes: Vec<(String, bool)>,
    allow: String,
    deny: String,
    info: Vec<String>,
}

fn confirm_parts(detail: &str) -> ConfirmParts {
    // "allows" → "Allow", "denies" → "Deny", "runs" → "Run", "skips" → "Skip".
    let verb = |v: &str| {
        let v = v.trim();
        let base = v.strip_suffix("ies").map(|b| format!("{b}y")).or_else(|| v.strip_suffix('s').map(str::to_string));
        let base = base.unwrap_or_else(|| v.to_string());
        let mut ch = base.chars();
        ch.next().map(|f| f.to_uppercase().collect::<String>() + ch.as_str()).unwrap_or_default()
    };
    let mut p = ConfirmParts { allow: "Confirm".into(), deny: "Cancel".into(), ..Default::default() };
    for part in detail.split(" · ").map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(list) = part.strip_prefix("tab: ") {
            p.scopes = list
                .split(" › ")
                .map(|n| match n.strip_prefix('[').and_then(|n| n.strip_suffix(']')) {
                    Some(on) => (on.to_string(), true),
                    None => (n.to_string(), false),
                })
                .collect();
        } else if let Some(v) = part.strip_prefix("enter ") {
            p.allow = verb(v);
        } else if let Some(v) = part.strip_prefix("esc ") {
            p.deny = verb(v);
        } else {
            p.info.push(part.to_string());
        }
    }
    p
}

/// The confirmation block: the question large, the scopes as chips (Tab), Enter and Esc as key caps.
/// Returns the Esc cap's rectangle (a click on it declines).
fn paint_confirm(c: &mut Canvas, t: &Theme, effect: &str, detail: &str, x: f32, y: f32, w: f32) -> Option<[f32; 4]> {
    let pad = t.pad + 10.0;
    let parts = confirm_parts(detail);
    c.rect(x, y, w, 1.0, t.line);
    let qf = ui_font(t, t.fs_body + 3.0, true);
    let mut q = effect.trim().to_string();
    if let Some(f) = q.get(..1) {
        q = f.to_uppercase() + &q[1..];
    }
    if !q.ends_with('?') {
        q.push('?');
    }
    let mut cy = y + 28.0;
    let q = fit(c, &q, qf, w - 2.0 * pad);
    c.text(x + pad, cy, &q, qf, t.text);
    let kf = Font { family: t.font_num, size: t.fs_small, weight: 400 };
    let r = (t.radius * 0.4).min(4.0);
    if !parts.scopes.is_empty() {
        cy += 32.0;
        let mut cx = x + pad;
        for (name, on) in &parts.scopes {
            let nw = c.measure(name, kf) + 16.0;
            c.border(cx, cy - 11.0, nw, 22.0, r, 1.0, if *on { t.accent } else { t.line_strong });
            c.text(cx + 8.0, cy, name, kf, if *on { t.accent } else { t.muted });
            cx += nw + 6.0;
        }
        if parts.scopes.len() > 1 {
            c.text(cx + 6.0, cy, "Tab changes", kf, t.faint);
        }
    }
    cy += 34.0;
    let cap = |c: &mut Canvas, cx: f32, key: &str, label: &str, filled: bool| -> f32 {
        let lf = ui_font(t, t.fs_body, filled);
        let kw = c.measure(key, kf);
        let bw = 12.0 + kw + 8.0 + c.measure(label, lf) + 12.0;
        if filled {
            c.rrect(cx, cy - 14.0, bw, 28.0, r, t.accent);
        } else {
            c.rrect(cx, cy - 14.0, bw, 28.0, r, t.surface_2);
            c.border(cx, cy - 14.0, bw, 28.0, r, 1.0, t.line_strong);
        }
        c.text(cx + 12.0, cy, key, kf, if filled { t.on_accent } else { t.accent });
        c.text(cx + 12.0 + kw + 8.0, cy, label, lf, if filled { t.on_accent } else { t.text });
        bw
    };
    let mut cx = x + pad;
    cx += cap(c, cx, "⏎", &parts.allow, true) + 10.0;
    let dx = cx;
    let dw = cap(c, cx, "Esc", &parts.deny, false);
    cx += dw + 16.0;
    if !parts.info.is_empty() {
        let info = fit(c, &parts.info.join(" · "), kf, x + w - pad - cx);
        let iw = c.measure(&info, kf);
        c.text((x + w - pad - iw).max(cx), cy, &info, kf, t.muted);
    }
    Some([dx, cy - 14.0, dw, 28.0])
}

fn ui_font(t: &Theme, size: f32, strong: bool) -> Font {
    Font { family: t.font_ui, size, weight: if strong { t.weight_strong } else { 400 } }
}

/// `s` with the characters at `hl` (char indices) in `hf`/`hcol`. Returns the width.
#[allow(clippy::too_many_arguments)]
fn text_hl(c: &mut Canvas, x: f32, cy: f32, s: &str, f: Font, col: luneo_render::Rgba, hl: &[u32], hf: Font, hcol: luneo_render::Rgba) -> f32 {
    if hl.is_empty() {
        return c.text(x, cy, s, f, col);
    }
    let mut cx = x;
    let mut run = String::new();
    let mut run_hl = false;
    for (i, ch) in s.chars().enumerate() {
        let h = hl.binary_search(&(i as u32)).is_ok() && ch != '…';
        if h != run_hl && !run.is_empty() {
            cx += if run_hl { c.text(cx, cy, &run, hf, hcol) } else { c.text(cx, cy, &run, f, col) };
            run.clear();
        }
        run_hl = h;
        run.push(ch);
    }
    if !run.is_empty() {
        cx += if run_hl { c.text(cx, cy, &run, hf, hcol) } else { c.text(cx, cy, &run, f, col) };
    }
    cx - x
}

/// `s` cut with an ellipsis to fit `max_w`.
pub fn fit(c: &mut Canvas, s: &str, f: Font, max_w: f32) -> String {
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
/// Paints a list row; returns its volume bar (x, width) if it has one.
fn row(c: &mut Canvas, t: &Theme, e: &Entry, x: f32, y: f32, w: f32, selected: bool) -> Option<(f32, f32)> {
    let mut bar = None;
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
    let tag = e.tag.unwrap_or_else(|| e.kind.tag());
    if !tag.is_empty() {
        let lf = ui_font(t, t.fs_label, false);
        let s = label(t, tag);
        let tw = c.measure(&s, lf);
        c.text(right - tw, cy, &s, lf, t.faint);
        right -= 64.0f32.max(tw + 12.0);
    }
    if let Some((pct, muted)) = e.level {
        let nf = Font { family: t.font_num, size: t.fs_small, weight: 400 };
        let txt = if muted { "muted".to_string() } else { format!("{pct} %") };
        let slot = c.measure("100 %", nf).max(c.measure("muted", nf));
        let tw = c.measure(&txt, nf);
        c.text(right - tw, cy, &txt, nf, if muted { t.warn } else { t.muted });
        right -= slot + 12.0;
        let bw = 120.0;
        let r = t.radius_pill.min(2.0);
        c.rrect(right - bw, cy - 2.0, bw, 4.0, r, t.line_strong);
        if pct > 0 {
            let fill = if muted { t.faint } else if selected { t.accent } else { t.muted };
            c.rrect(right - bw, cy - 2.0, (bw * pct.min(100) as f32 / 100.0).max(2.0), 4.0, r, fill);
        }
        bar = Some((right - bw, bw));
        right -= bw + 18.0;
    }
    let tf = ui_font(t, t.fs_body, selected);
    let df = Font { family: t.font_num, size: t.fs_small, weight: 400 };
    let mut lx = x + pad;
    if e.kind != Kind::Sub {
        let glyph = match e.kind {
            Kind::App | Kind::Window => None,
            Kind::Theme => Some("\u{f1fc}"),
            Kind::Clip if e.icon.is_none() => Some("\u{f0ea}"),
            Kind::Clip | Kind::Emoji => None,
            Kind::Action => Some(e.glyph.unwrap_or("\u{f0e7}")),
            Kind::Setting => Some("\u{f013}"),
            Kind::Undo => Some("\u{f0e2}"),
            Kind::Calc => Some("\u{f1ec}"),
            Kind::Shell => Some("\u{f120}"),
            Kind::Web => Some("\u{f0ac}"),
            Kind::Ai | Kind::Sub => Some("\u{f06a9}"),
            Kind::Menu | Kind::System => Some(e.glyph.unwrap_or_else(|| menu_glyph(&e.key))),
            Kind::Device => Some(e.glyph.unwrap_or("\u{f00af}")),
            Kind::Net => Some(e.glyph.unwrap_or("\u{f05a9}")),
            Kind::Sound if e.icon.is_some() => None,
            Kind::Sound => Some(e.glyph.unwrap_or("\u{f04c3}")),
            Kind::Key => Some("\u{f030c}"),
            Kind::Chat => Some("\u{f05a3}"),
            Kind::File => Some(e.glyph.unwrap_or("\u{f0214}")),
            Kind::Bookmark => Some("\u{f00c0}"),
            Kind::History => Some("\u{f02da}"),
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
    let tw = text_hl(c, lx, cy, &title, tf, t.text, &e.hl, ui_font(t, t.fs_body, true), t.accent);
    if !e.detail.is_empty() {
        let dx = lx + tw + 14.0;
        let d = fit(c, &e.detail, df, right - dx);
        if !d.is_empty() {
            let dw = c.measure(&d, df);
            c.text((right - dw).max(dx), cy, &d, df, if e.warn { t.warn } else { t.muted });
        }
    }
    bar
}

/// Label of a mode in the search field.
fn mode_label(m: Mode) -> &'static str {
    match m {
        Mode::All => "",
        Mode::Themes => "Themes",
        Mode::Clipboard => "Clipboard",
        Mode::Chats => "Chats",
        Mode::Emoji => "Emoji",
        Mode::Menu => "System",
        Mode::History => "History",
        Mode::Models => "Model",
        Mode::Keys => "Keys",
        Mode::Setup => "Setup",
        Mode::Bluetooth => "Bluetooth",
        Mode::Audio => "Audio",
        Mode::Network => "Network",
        Mode::Music => "Music",
        Mode::Folder => "Folder",
        Mode::Agents => "Agents",
    }
}

/// A small filled label (mode, AI) at `x`; returns its width with spacing.
fn chip(c: &mut Canvas, t: &Theme, x: f32, cy: f32, s: &str) -> f32 {
    let lf = ui_font(t, t.fs_small, true);
    let lw = c.measure(s, lf);
    let h = t.fs_small * 2.0;
    c.rrect(x, cy - h / 2.0, lw + 20.0, h, t.radius_pill.min(h / 2.0), t.accent);
    c.text(x + 10.0, cy, s, lf, t.on_accent);
    lw + 32.0
}

/// Width of the microphone at the right end of the search field.
pub const MIC_W: f32 = 40.0;

/// The search field in the box (x, y, w, h): glyph, mode chip, query with its cursor, hints, and
/// with `mic` (dictation on) the microphone at the right end (`Some(true)`: recording into it).
#[allow(clippy::too_many_arguments)]
pub fn paint_input(c: &mut Canvas, t: &Theme, p: &Palette, x: f32, y: f32, w: f32, h: f32, mic: Option<bool>) {
    paint_input_caret(c, t, p, x, y, w, h, mic, true)
}

/// The start page's other field while the keyboard is in this one: its placeholder, dimmed.
pub fn paint_idle_field(c: &mut Canvas, t: &Theme, x: f32, y: f32, w: f32, h: f32, text: &str, key: &str) {
    let qf = ui_font(t, t.fs_large, false);
    let kf = ui_font(t, t.fs_small, false);
    let cy = y + h / 2.0;
    let shown = fit(c, text, qf, w - 80.0);
    c.text(x + 8.0, cy, &shown, qf, t.faint);
    let kw = c.measure(key, kf);
    c.text(x + w - kw - 8.0, cy, key, kf, t.faint);
}

/// `caret`: the field takes typed text (false while another input of the card has it, e.g. a chat's).
#[allow(clippy::too_many_arguments)]
pub fn paint_input_caret(c: &mut Canvas, t: &Theme, p: &Palette, x: f32, y: f32, w: f32, h: f32, mic: Option<bool>, caret: bool) {
    if let Some(rec) = mic {
        let (mx, cy) = (x + w - MIC_W, y + h / 2.0);
        let gf = Font { family: crate::theme::ICON_FONT, size: 18.0, weight: 400 };
        let gw = c.measure("\u{f036c}", gf);
        if rec {
            let d = 30.0;
            c.rrect(mx + (MIC_W - d) / 2.0, cy - d / 2.0, d, d, d / 2.0, t.accent);
        }
        c.text(mx + (MIC_W - gw) / 2.0, cy, "\u{f036c}", gf, if rec { t.on_accent } else { t.muted });
    }
    let w = if mic.is_some() { w - MIC_W } else { w };
    let qf = ui_font(t, t.fs_large, false);
    let cy = y + h / 2.0;
    let mut tx = x + 8.0;
    let caret_h = t.fs_large * 1.3;
    let glyph = match p.mode {
        Mode::Clipboard => "\u{f0ea}",
        Mode::Emoji => "\u{f118}",
        Mode::Themes => "\u{f1fc}",
        Mode::Menu => "\u{f011}",
        Mode::History => "\u{f1da}",
        Mode::Models => "\u{f2db}",
        Mode::Keys => "\u{f030c}",
        Mode::Setup => "\u{f013}",
        Mode::Bluetooth => "\u{f00af}",
        Mode::Audio => "\u{f04c3}",
        Mode::Network => "\u{f05a9}",
        Mode::Music => "\u{f075a}",
        Mode::Chats => "\u{f05a3}",
        Mode::Folder => "\u{f024b}",
        Mode::Agents => "\u{f06a9}",
        Mode::All => "\u{f002}",
    };
    let gf = Font { family: crate::theme::ICON_FONT, size: 18.0, weight: 400 };
    tx += c.text(tx, cy, glyph, gf, t.accent) + 14.0;
    let label = mode_label(p.mode);
    if !label.is_empty() {
        tx += chip(c, t, tx, cy, label);
    }
    let hf = ui_font(t, t.fs_small, false);
    match &p.sub {
        _ if p.secret.is_some() => {
            let label = p.secret.as_ref().map(Secret::label).unwrap_or_default();
            let lw = c.text(tx, cy, &label, qf, t.muted);
            let dots: String = if matches!(p.secret, Some(Secret::Model(_) | Secret::StreamPin(_))) {
                p.query.clone()
            } else {
                "•".repeat(p.query.chars().count().min(40))
            };
            let dw = c.text(tx + lw, cy, &dots, qf, t.text);
            if caret {
                c.rect(tx + lw + dw + 2.0, cy - caret_h / 2.0, 2.0, caret_h, t.accent);
            }
        }
        Some(s) => {
            let crumb = fit(c, &s.title, qf, w - (tx - x) - 40.0);
            let cw = c.text(tx, cy, &crumb, qf, t.muted);
            c.text(tx + cw + 8.0, cy, "›", qf, t.accent);
        }
        None if p.query.is_empty() => {
            if caret {
                c.rect(tx, cy - caret_h / 2.0, 2.0, caret_h, t.accent);
            }
            let hint = match p.mode {
                Mode::All if p.chat => "Ask luneo …",
                Mode::All => "Search apps, windows, actions, settings …",
                Mode::Themes => "Pick a theme",
                Mode::Clipboard => "Search the clipboard history",
                Mode::Emoji => "Search emoji (english or german)",
                Mode::Menu => "Power, toggles, audio, displays",
                Mode::History => "Search your conversations",
                Mode::Models => "Pick the model luneo answers with",
                Mode::Keys => "Search key binds",
                Mode::Setup => "Filter all settings",
                Mode::Bluetooth => "Devices: connect, pair, forget",
                Mode::Audio => "Outputs, inputs, apps",
                Mode::Network => "Wi-Fi, wired, VPN",
                Mode::Music => "Search YouTube",
                Mode::Chats => "Search chats",
                Mode::Folder => p.dir_hint.as_str(),
                Mode::Agents => "Filter sessions · claude <project> opens a new one",
            };
            let hw = c.text(tx + 8.0, cy, hint, qf, t.faint);
            // The prefixes (= > ? < @) are listed under F1; each one names itself once typed.
            if p.mode == Mode::All {
                let pre = "F1 keys";
                let pw = c.measure(pre, hf);
                if tx + 8.0 + hw + 24.0 + pw < x + w - 8.0 {
                    c.text(x + w - 8.0 - pw, cy, pre, hf, t.faint);
                }
            }
        }
        None => {
            let mut tx = tx;
            let mut q = p.query.as_str();
            let mut cur = p.cursor.min(q.len());
            if let Some(rest) = q.trim_start().strip_prefix('<') {
                // AI mode: a label instead of the raw prefix.
                tx += chip(c, t, tx, cy, "AI");
                let skip = q.len() - rest.trim_start().len();
                q = rest.trim_start();
                cur = cur.saturating_sub(skip).min(q.len());
            }
            let avail = x + w - 8.0 - tx;
            let shown = fit_tail(c, q, qf, avail);
            // Characters cut at the front (the shown text starts with an ellipsis then).
            let cut = q.chars().count() + usize::from(shown.starts_with('…') && !q.starts_with('…')) - shown.chars().count();
            let cur_chars = q[..cur].chars().count();
            let before: String = if cur_chars <= cut {
                if cut > 0 { "…".into() } else { String::new() }
            } else {
                let vis: String = q.chars().skip(cut).take(cur_chars - cut).collect();
                if cut > 0 { format!("…{vis}") } else { vis }
            };
            if p.all && !shown.is_empty() {
                let sw = c.measure(&shown, qf);
                c.rrect(tx - 3.0, cy - t.fs_large * 0.75, sw + 6.0, t.fs_large * 1.5, 3.0, t.accent.with_alpha(0.28));
            }
            let sw = c.text(tx, cy, &shown, qf, t.text);
            if p.mode == Mode::All
                && let Some(what) = prefix_hint(q)
            {
                c.text(tx + sw + 14.0, cy, what, hf, t.faint);
            }
            let bw = c.measure(&before, qf);
            if caret {
                c.rect(tx + bw + 1.0, cy - caret_h / 2.0, 2.0, caret_h, t.accent);
            }
        }
    }
}

/// What a lone prefix in the search does (shown after it until more is typed).
fn prefix_hint(q: &str) -> Option<&'static str> {
    Some(match q.trim() {
        "=" => "calculate, e.g. = 2^10 / 3",
        ">" => "run a command in a terminal",
        "?" => "search the web",
        "@" => "ask an agent session",
        "+" => "pin a note on this workspace",
        _ => return None,
    })
}

/// The workspace chips of the dashboard from (x, y) in width `w`. Returns the height used.
#[allow(clippy::too_many_arguments)]
/// Section label inside the main area; returns the y below it.
pub(crate) fn main_section(c: &mut Canvas, t: &Theme, x: f32, y: f32, title: &str) -> f32 {
    let lf = ui_font(t, t.fs_label, false);
    let cy = y + t.pad + 6.0;
    c.text(x + t.pad + 6.0, cy, &label(t, title), lf, t.muted);
    cy + 14.0
}

/// The main area (x, y, w, h): the AI view, or the list of results / a mode with its preview.
#[allow(clippy::too_many_arguments)]
pub fn paint_main(
    c: &mut Canvas,
    t: &Theme,
    p: &Palette,
    ai: Option<&AiView>,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    hits: &mut Hits,
) {
    let pad = t.pad + 6.0;
    if let Some(v) = ai {
        paint_ai(c, t, p, v, x, y + 8.0, w, h - 16.0, hits);
        return;
    }
    let mut cy = y + 6.0;
    let (items, sel, scroll) = match &p.sub {
        Some(s) => (&s.items, s.sel, s.scroll),
        None => (&p.results, p.sel, p.scroll),
    };
    // Bluetooth groups its rows (paired / nearby): headings take about a row each.
    let grouped = p.sub.is_none()
        && (matches!(p.mode, Mode::Bluetooth | Mode::Audio | Mode::Network | Mode::Music | Mode::Agents | Mode::Models)
            || (p.mode == Mode::Keys && p.help_from.is_some())
            || (p.mode == Mode::All && items.iter().any(|e| !e.group.is_empty())));
    // Headings take about a row each: count those in the visible window.
    let fit_rows = ((y + h - 6.0 - cy) / ROW_H).floor() as usize;
    let groups = if grouped {
        let end = (scroll + fit_rows).min(items.len());
        (scroll..end).filter(|&i| !items[i].group.is_empty() && (i == scroll || items[i - 1].group != items[i].group)).count()
    } else {
        0
    };
    let rows = fit_rows.saturating_sub(groups).max(1);
    p.rows.set(rows);
    let mut scroll = scroll;
    follow(&sel, &mut scroll, rows);
    if items.is_empty() {
        c.text(x + pad, cy + ROW_H / 2.0, "No matches", ui_font(t, t.fs_body, false), t.muted);
    }
    let lw = match p.mode {
        Mode::All
        | Mode::Menu
        | Mode::Keys
        | Mode::Setup
        | Mode::Bluetooth
        | Mode::Audio
        | Mode::Network
        | Mode::Music
        | Mode::Folder
        | Mode::History
        | Mode::Models => w,
        Mode::Clipboard => (w * 0.46).max(CLIP_LIST_W),
        Mode::Agents => (w * 0.6).max(CLIP_LIST_W),
        _ => (w * 0.36).max(PICK_LIST_W),
    };
    let list_top = cy;
    let show_sel = p.area == Area::Main;
    let mut last_group: Option<&str> = None;
    for (i, e) in items.iter().enumerate().skip(scroll).take(rows) {
        if grouped && !e.group.is_empty() && last_group != Some(e.group.as_str()) {
            cy = main_section(c, t, x, cy - 4.0, &e.group) + 2.0;
        }
        last_group = Some(e.group.as_str());
        let bar = row(c, t, e, x, cy, lw, show_sel && i == sel);
        hits.push(x, cy, lw, ROW_H, Hit::Row(i));
        // The bar's hit is a little wider than the bar: 0 % and 100 % are easy to reach.
        if let Some((bx, bw)) = bar {
            hits.push(bx - 8.0, cy, bw + 16.0, ROW_H, Hit::Level(i, bx, bw));
        }
        cy += ROW_H;
    }
    let mut live = None;
    if !matches!(p.mode, Mode::All | Mode::Menu | Mode::Keys | Mode::Bluetooth | Mode::Audio | Mode::Network | Mode::Music | Mode::Folder) {
        if let Some((pv, sw)) = items.get(sel).and_then(|e| e.preview.as_ref()) {
            c.rect(x + lw, list_top, t.border, y + h - list_top - 8.0, t.line);
            let rect = Cell::new(None);
            paint_preview(c, t, pv, sw, x + lw + 8.0, list_top, w - lw - 16.0, y + h - list_top - 8.0, &rect);
            if let (Preview::Session(_, _, _, Some(mon)), Some(r)) = (pv, rect.get()) {
                live = Some((mon.clone(), r));
            }
        }
    }
    *p.live_pic.borrow_mut() = live;
}

/// Footer of the card for the palette state: (hint, note, count).
pub fn footer(p: &Palette, ai: Option<&AiView>, area: Area) -> (String, Option<(String, bool)>, String) {
    let note = p.note.clone();
    let rows = p.rows.get().max(1);
    let (items, scroll) = match &p.sub {
        Some(s) => (&s.items, s.scroll),
        None => (&p.results, p.scroll),
    };
    let n = items.len();
    let count = if n > rows && area == Area::Main && ai.is_none() {
        format!("{}–{} of {n}", scroll + 1, (scroll + rows).min(n))
    } else {
        String::new()
    };
    let hint = match area {
        Area::Ws => "arrows move · enter switch · tab menu · del close · 0–9 move to workspace · drag onto a workspace".to_string(),
        Area::Left => "enter switch / open · space quick action (mute, Wi-Fi, Bluetooth) · arrows move · esc close".to_string(),
        Area::Right => "enter open · tab actions · del dismiss · ← back · type to search".to_string(),
        // The chat popup over an app (B-208 step 4): no launcher, no apps above.
        Area::Main if p.popup && p.ai_find.is_none() && ai.is_none_or(|v| !v.busy && v.rows.is_empty()) => {
            let h = "enter asks · alt+1 2 3 context · ctrl+b big · ctrl+n new chat · esc close";
            match ai {
                Some(v) => format!("{h}   {}", v.provider),
                None => h.to_string(),
            }
        }
        Area::Main => match ai {
            Some(v) => {
                let h = if v.busy {
                    "thinking … · esc cancel"
                } else if p.ai_find.is_some() {
                    "type to find · enter/↓ next · ↑ previous · esc ends"
                } else if v.rows.is_empty() && p.query.is_empty() {
                    "follow-up + enter · tab launcher · ↑ apps · shift+↑↓ pick lines · ctrl+c copy · ctrl+n new chat · esc close"
                } else if v.rows.is_empty() {
                    "follow-up + enter · shift+↑↓ or click pick lines · ctrl+c copy · ctrl+f find · esc back"
                } else {
                    "enter on a row runs it · pgup/pgdn scroll · ctrl+f find · esc back"
                };
                let timing = v.turns.last().filter(|_| !v.busy).map(crate::ai::Turn::timing).unwrap_or_default();
                if timing.is_empty() { format!("{h}   {}", v.provider) } else { format!("{h}   {} · {timing}", v.provider) }
            }
            None if matches!(p.secret, Some(Secret::Wifi(_))) => "enter connect · ctrl+v paste · esc cancel".to_string(),
            None if p.secret.is_some() => "enter store · ctrl+v paste · esc cancel".to_string(),
            None => {
                let back = if p.back { "esc back" } else { "esc close" };
                match p.mode {
                    // While filtering, Delete edits the filter text: only an empty filter deletes entries.
                    Mode::Clipboard if !p.query.is_empty() => format!("enter paste · ctrl+c copy · {back}"),
                    Mode::Clipboard => format!("enter paste · ctrl+c copy · del delete · type to filter · {back}"),
                    Mode::Emoji => format!("enter insert · ctrl+c copy · type to filter · {back}"),
                    Mode::Menu if p.sub.is_some() => "enter choose · esc back".to_string(),
                    Mode::Menu => format!("enter run · type to filter · {back}"),
                    Mode::History if !p.query.is_empty() => format!("enter continue · type to filter · {back}"),
                    Mode::History => format!("enter continue · del delete · type to filter · {back}"),
                    Mode::Models => format!("enter use it (also from now on) · type to filter · {back}"),
                    Mode::Folder => format!("enter pick · tab complete · type a name or a path (~/…) · {back}"),
                    Mode::Agents if p.sub.is_some() => "enter run · esc back".to_string(),
                    Mode::Agents => format!("enter jumps in · tab: test monitor, folder, new session · type to filter · {back}"),
                    Mode::Keys if items.get(p.sel).is_some_and(|e| matches!(e.run, Run::None)) => format!("shown for reference · type to filter · {back}"),
                    Mode::Keys => format!("enter runs the bind · type to filter · {back}"),
                    Mode::Setup | Mode::Chats => String::new(),
                    Mode::Bluetooth if p.sub.is_some() => "enter run · esc back".to_string(),
                    Mode::Bluetooth => format!("enter connect / disconnect / pair · tab actions · type to filter · {back}"),
                    Mode::Audio if p.sub.is_some() => "enter run · esc back".to_string(),
                    Mode::Audio => format!("←→ volume (shift: 1 %) · enter default / mute · tab actions · {back}"),
                    Mode::Music => format!("type to search YouTube · enter plays from there on · media keys pause / skip · {back}"),
                    Mode::Network if p.sub.is_some() => "enter run · esc back".to_string(),
                    Mode::Network => format!("enter connect / disconnect · tab actions · type to filter · {back}"),
                    Mode::Themes => format!("↑↓/click preview · enter/click again apply · type to filter · {back}"),
                    Mode::All if p.sub.is_some() => "enter run · esc back".to_string(),
                    Mode::All if p.query.is_empty() => "type to search · tab ask luneo · ↑↓→ the apps and notifications · F1 keys · esc close".to_string(),
                    Mode::All if p.chat => "enter asks luneo · tab back to the launcher · esc clear".to_string(),
                    Mode::All => "enter run · → actions · tab ask luneo · esc clear".to_string(),
                }
            }
        },
    };
    (hint, note, count)
}

/// List width in the pickers; the preview takes the rest.
const PICK_LIST_W: f32 = 250.0;
/// Clipboard entries are text: a wider list.
const CLIP_LIST_W: f32 = 330.0;

/// Picker preview: the background (cover, 16:10) with the theme's colours below. `live`: where a
/// live picture goes (set for a session's live picture).
#[allow(clippy::too_many_arguments)]
fn paint_preview(c: &mut Canvas, t: &Theme, pv: &Preview, sw: &[luneo_render::Rgba], x: f32, y: f32, w: f32, h: f32, live: &Cell<Option<[f32; 4]>>) {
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
        Preview::Session(text, pic, caption, mon) => {
            let bh = h - m;
            c.rrect(bx, by, bw, bh, r, t.surface_2);
            let mut ty = by;
            if let Some((k, pw, ph)) = *pic {
                let iw = bw - 24.0;
                let ih = (iw * ph.max(1) as f32 / pw.max(1) as f32).min(bh * 0.55);
                let iw = ih * pw.max(1) as f32 / ph.max(1) as f32;
                c.rrect(bx + 11.0, by + 11.0, iw + 2.0, ih + 2.0, 4.0, t.line);
                if mon.is_some() {
                    // luneo-wm draws the picture over this (whole px: its rectangle is integral).
                    let (ix, iy) = ((bx + 12.0).round(), (by + 12.0).round());
                    c.rect(ix, iy, iw.round(), ih.round(), luneo_render::Rgba(0, 0, 0, 255));
                    live.set(Some([ix, iy, iw.round(), ih.round()]));
                } else {
                    c.image(bx + 12.0, by + 12.0, iw, ih, 3.0, k);
                }
                let lf = ui_font(t, t.fs_small, false);
                c.text(bx + 12.0, by + 12.0 + ih + 14.0, caption, lf, t.muted);
                ty = by + ih + 34.0;
            }
            paint_preview(c, t, &Preview::Text(text.clone()), sw, x, ty - y + y, w, h - (ty - by), live);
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
            "cursor": p.query.get(..p.cursor.min(p.query.len())).map_or(0, |q| q.chars().count()),
            "area": format!("{:?}", p.area).to_lowercase(),
            "mode": format!("{:?}", p.mode).to_lowercase(),
            "selected_all": p.all,
            "results": p.results.iter().take(12).map(|e| json!({ "kind": e.kind.tag(), "title": e.title, "detail": e.detail })).collect::<Vec<_>>(),
            "count": p.results.len(),
            "selected": p.sel,
            "selected_title": p.results.get(p.sel).map(|e| &e.title),
            // The Tab menu of a result: its heading, rows and the selected row.
            "sub": p.sub.as_ref().map(|s| json!({
                "title": s.title,
                "items": s.items.iter().map(|e| &e.title).collect::<Vec<_>>(),
                "selected": s.sel,
                "selected_title": s.items.get(s.sel).map(|e| &e.title),
            })),
            "note": p.note.as_ref().map(|n| &n.0),
            "preview": p.preview_from.is_some(),
            "apps": app.ui.pal.apps.apps.len(),
            "key_us": { "last": p.key_us.0, "max": p.key_us.1 },
            "secret_input": p.secret.as_ref().map(|s| match s {
                Secret::ApiKey(p) => format!("api key {p}"),
                Secret::Wifi(w) => format!("wifi password {}", w.ssid),
                Secret::Model(p) => format!("model {p}"),
                Secret::StreamPin(d) => format!("stream pin {d}"),
            }),
            "ai_view": ai_view(app),
            "chips": chatctx::chips(app, &p.ctx).iter().map(|c| json!({ "chip": c.0, "label": c.1, "on": c.2 })).collect::<Vec<_>>(),
            "ai_rows": ai_rows(app).iter().map(|r| format!("{r:?}")).collect::<Vec<_>>(),
        }),
    }
}

/// Feeds keys to the open card (IPC `panel.type`, tests): text, or `<down>` style names
/// (`<lt>` types a literal `<`).
pub fn type_keys(app: &mut App, keys: &str) -> Result<(), String> {
    if !is_open(app) {
        return Err("the panel is not open".into());
    }
    // The portal's question is the user's approval: typed keys can't answer it.
    if crate::capture::portal::choosing(app) {
        return Err("a screen-sharing request is waiting for the user's own choice".into());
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
                "x" => Keysym::x,
                "c" => Keysym::c,
                "del" => Keysym::Delete,
                "left" => Keysym::Left,
                "right" => Keysym::Right,
                "home" => Keysym::Home,
                "end" => Keysym::End,
                f if f.len() > 1 && f.starts_with('f') && f[1..].parse::<u32>().is_ok_and(|n| (1..=24).contains(&n)) => {
                    Keysym::new(Keysym::F1.raw() + f[1..].parse::<u32>().unwrap_or(1) - 1)
                }
                "e" => Keysym::e,
                "o" => Keysym::o,
                "space" => Keysym::space,
                "ins" => Keysym::Insert,
                "lt" => {
                    crate::card::key(app, KeyIn { sym: Keysym::less, text: Some("<".into()), ctrl: false, shift: false, alt: false, logo: false, code: 0 });
                    continue;
                }
                _ => return Err(format!("unknown key <{name}>")),
            };
            crate::card::key(app, KeyIn { sym, text: None, ctrl: mods.contains('C'), shift: mods.contains('S'), alt: mods.contains('A'), logo: mods.contains('M'), code: 0 });
            if !is_open(app) {
                return Ok(());
            }
            continue;
        }
        let ch = rest.chars().next().unwrap_or(' ');
        rest = &rest[ch.len_utf8()..];
        crate::card::key(app, KeyIn { sym: Keysym::new(ch as u32), text: Some(ch.to_string()), ctrl: false, shift: false, alt: false, logo: false, code: 0 });
        if !is_open(app) {
            return Ok(());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {

    #[test]
    fn action_titles_are_short() {
        assert_eq!(super::action_title("Open the panel; mode: all (default), themes"), "Open the panel");
        assert_eq!(super::action_title("What the person waited for (B-197): counters"), "What the person waited for");
        assert_eq!(super::action_title("Zoom the screen around the pointer: step in, out"), "Zoom the screen around the pointer");
        assert!(super::action_title(&"word ".repeat(40)).chars().count() <= 72);
    }

    #[test]
    fn long_sources_need_every_word() {
        // Take 9 #66: a shopping page must not match "music moebius fm" by scattered letters.
        assert!(!super::has_words("Amazon.de: Meine Bestellungen amazon.de/gp/your-account", "music moebius fm"));
        assert!(super::has_words("Moebius FM – Synthwave youtube.com/@MoebiusFM", "moebius fm"));
        assert!(super::words_only(super::Kind::History) && !super::words_only(super::Kind::App));
    }

    #[test]
    fn names_key_only_when_exact() {
        assert!(super::names_key("look gap", "look.gap"));
        assert!(super::names_key("Look.Gap", "look.gap"));
        assert!(!super::names_key("log", "look.gap"));
        assert!(!super::names_key("notify keep", "notify.keep_expired"));
    }

    #[test]
    fn confirm_parts_split_the_detail_line() {
        let p = super::confirm_parts(
            "tab: [read] › testmonitor · enter allows · esc denies · claude · see your screen for this connection",
        );
        assert_eq!(p.scopes, vec![("read".to_string(), true), ("testmonitor".to_string(), false)]);
        assert_eq!((p.allow.as_str(), p.deny.as_str()), ("Allow", "Deny"));
        assert_eq!(p.info, vec!["claude", "see your screen for this connection"]);
        let p = super::confirm_parts("asked by Claude · can't be undone · enter runs · esc skips");
        assert!(p.scopes.is_empty());
        assert_eq!((p.allow.as_str(), p.deny.as_str()), ("Run", "Skip"));
        assert_eq!(p.info, vec!["asked by Claude", "can't be undone"]);
        let p = super::confirm_parts("");
        assert_eq!((p.allow.as_str(), p.deny.as_str()), ("Confirm", "Cancel"));
    }

    #[test]
    fn select_all_keeps_the_ai_prefix() {
        assert_eq!(selected_text("< make it dark"), "make it dark");
        assert_eq!(selected_text("firefox"), "firefox");
        assert_eq!(keep_prefix("< x"), "<");
        assert_eq!(keep_prefix("x"), "");
    }

    use super::*;

    #[test]
    fn dictated_search_terms() {
        assert_eq!(dictation_search_term("Pink Floyd Time."), "Pink Floyd Time");
        assert_eq!(dictation_search_term(" Firefox? "), " Firefox");
        assert_eq!(dictation_search_term("Rock'n'Roll"), "Rock'n'Roll");
    }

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
