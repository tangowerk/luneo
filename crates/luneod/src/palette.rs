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
pub mod music;
mod chatpick;
pub mod idle;
mod dirs;
pub use dirs::{DirFor, open_folders};

mod entries;
mod live;
mod find;
mod edit;
mod aiview;
mod paint;

pub use entries::*;
pub use live::*;
pub use find::*;
pub use edit::*;
pub use aiview::*;
pub use paint::*;


pub const ROW_H: f32 = 40.0;
/// Rows end here on a wide screen: value and name stay together.
const LIST_MAX: f32 = 1120.0;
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
    /// What an optional app publishes (optional.rs): a podcast, an episode to go on with.
    Optional,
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
            Kind::Sub | Kind::Theme | Kind::Clip | Kind::Emoji | Kind::Menu | Kind::Optional => "",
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
    /// A folder for a workspace or a window (B-159, palette/dirs.rs): workspaces, recent folders,
    /// repositories, a typed path.
    Folder,
    /// The Agents app (B-189): every agent session, today's ended ones, a new one.
    Agents,
    /// The AI view's stored conversations (B-208 step 3b).
    History,
    /// The AI view's model switcher: every provider's models (B-208 step 3b).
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

impl Entry {
    /// Its heading in the search results: the kind's, for an optional app's rows the app's name.
    fn heading(&self) -> &str {
        if self.kind == Kind::Optional { &self.group } else { self.kind.group() }
    }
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
    /// The panel's keyboard is in the chat (right) instead of the launcher (left): Tab
    /// switches, the typed text moves along (B-208, KC 2026-12-20).
    pub chat: bool,
    /// Opened after ≥ 15 min away from the conversation: when the panel last closed (the
    /// "since you left" card under it, gone once something is typed; B-208 step 3).
    pub brief: Option<std::time::Instant>,
    /// The chat's context chips (B-208 step 4).
    pub ctx: chatctx::Ctx,
    /// What shows before anything is typed.
    pub idle: idle::Idle,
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
            idle: idle::Idle::default(),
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
    if app.ui.pal.apps.refresh() {
        crate::browser::warm::apps_changed(app);
    }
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
    /// The files used last, as read for the last opening.
    recent: Vec<idle::Used>,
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
    // B-199 2b: pages are luneo apps of their own; the System menu is a picker (B-208).
    if crate::pages::is_page(mode) {
        return crate::pages::open(app, mode, output);
    }
    if crate::pages::hosting(app).is_some() {
        // Asked from inside a luneo app (its palette is in `pal.open`): the panel opens
        // once the page's event is done.
        let _ = app.handle().insert_idle(move |app| open_mode(app, output, mode));
        return;
    }
    if let Some(p) = app.ui.pal.open.as_ref() {
        if p.output == output {
            if p.mode != mode {
                switch_mode(app, mode, false);
            }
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
    if mode == Mode::All {
        crate::ai::restore(app);
        // The toast about the conversation has done its job once the panel shows it.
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
    idle::load(app);
    crate::card::open(app, output);
    if std::env::var_os("LUNEO_DEBUG").is_some() {
        eprintln!("luneod: card open in {:?}", t0.elapsed());
    }
}

/// Away this long, the AI conversation gets a "since you left" card.
const BRIEF_AFTER: std::time::Duration = std::time::Duration::from_secs(15 * 60);

/// Fills the fresh palette in `pal.open` for `mode` (the panel, a picker or a luneo app).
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
    let from = crate::viewkeys::current(mode, area, ai_view(app)).map(|v| (mode, v));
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
    idle::load(app);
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
    // The panel's AI view takes it (B-208); the field stays as typed.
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
    } else if is_open(app) && !crate::card::elsewhere(app) {
        close(app)
    } else {
        open(app, output)
    }
}

// ---------------------------------------------------------------------------------------------
// Running entries

/// The approval popup ran an entry's action (B-215 step 2): count it and close, as Enter would.
pub(crate) fn ran(app: &mut App, ckey: &str) {
    // The frecency key is the entry key before the call's parameters.
    let key = ckey.split_once(":{").map_or(ckey, |(k, _)| k).to_string();
    bump(app, &key);
    if is_open(app) {
        close(app);
    }
}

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

pub(crate) fn url_encode(s: &str) -> String {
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
                // The panel shows the conversation under an empty field (B-208 step 3).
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
                // B-215 step 2: the approval popup asks (power, luneo-wm restart, what can't be undone).
                let effect = actions::run(app, c.clone(), true, false, false).map(|r| r.effect).unwrap_or_else(|e| e.message);
                let from = match app.ui.pal.open.as_ref().map(|p| p.mode) {
                    Some(Mode::Menu) => format!("from the System menu · {}", e.title),
                    _ => format!("from the search · {}", e.title),
                };
                crate::approve::ask_panel(app, c, effect, ckey, from);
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
            } else if !p.query.is_empty() && !(p.mode == Mode::Keys && p.help_from.is_some()) {
                edit(app, String::clear);
            } else if let Some((from, _)) = p.help_from.filter(|_| p.mode == Mode::Keys) {
                // F1's list goes back to the view it was opened from, its filter with it (os-tester
                // 0.7.0 F9: three Esc to close).
                if !p.query.is_empty() {
                    edit(app, String::clear);
                }
                switch_mode(app, from, from != Mode::All);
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
        Keysym::Left | Keysym::Right if p.mode == Mode::Music && !in_sub && p.query.is_empty() => {
            let by = if k.sym == Keysym::Left { -music::SEEK_STEP } else { music::SEEK_STEP };
            if let Err(e) = crate::media::seek_by(app, by)
                && let Some(p) = app.ui.pal.open.as_mut()
            {
                p.note = Some((e, true));
            }
            draw(app);
        }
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
                        // A result plays: the page shows the queue it started (typing brings the
                        // results back).
                        if p.mode == Mode::Music && e.key.starts_with("music:") && music::queue_index(&e.key).is_none() && !in_sub {
                            p.query.clear();
                            p.cursor = 0;
                        }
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
        Keysym::Delete if p.mode == Mode::Music && !in_sub && p.query.is_empty() => {
            if let Some(i) = selected(p).and_then(|e| music::queue_index(&e.key)) {
                match crate::music::remove(app, i) {
                    Ok(m) | Err(m) => {
                        if let Some(p) = app.ui.pal.open.as_mut() {
                            p.note = Some((m, false));
                        }
                    }
                }
                draw(app);
            }
        }
        Keysym::space if p.mode == Mode::Music && !in_sub && p.query.is_empty() => {
            if let Err(e) = crate::media::command(app, crate::media::Cmd::PlayPause, false) {
                if let Some(p) = app.ui.pal.open.as_mut() {
                    p.note = Some((e, true));
                }
            }
            draw(app);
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

/// Runs action `i` of the selected row (the panel lists them beside the hits).
pub fn run_action(app: &mut App, i: usize) {
    let Some(e) = app.ui.pal.open.as_ref().and_then(|p| p.results.get(p.sel)).cloned() else { return };
    let items = sub_actions(&e, app);
    if i >= items.len() {
        return;
    }
    if let Some(p) = app.ui.pal.open.as_mut() {
        p.area = Area::Main;
        p.sub = Some(Sub { title: e.title, items, sel: i, scroll: 0 });
        p.confirm = None;
        p.note = None;
    }
    key(app, KeyIn { sym: Keysym::Return, text: None, ctrl: false, shift: false, alt: false, logo: false, code: 0 });
}

/// The selected hit and its actions' names, for the column beside the hits.
pub fn hit_actions(app: &App, p: &Palette) -> Option<(String, Vec<String>)> {
    let e = p.results.get(p.sel).filter(|_| p.sub.is_none())?;
    let v: Vec<String> = sub_actions(e, app).into_iter().map(|a| a.title).collect();
    (!v.is_empty()).then(|| (e.title.clone(), v))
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
