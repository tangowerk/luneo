//! `~/.config/luneo/luneo.toml`: parsing, validation and format-preserving edits.
//!
//! The file is the single source: settings and AI write into it with toml_edit (comments
//! and order stay), luneod watches it and reloads. An invalid file never replaces the
//! running config.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;
use toml_edit::{DocumentMut, Item};

use crate::theme::{self, Theme, ThemeName};

#[derive(Deserialize, Serialize, JsonSchema, Debug, Clone, PartialEq, Default)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub theme: ThemeCfg,
    pub background: BackgroundCfg,
    pub osd: OsdCfg,
    pub panel: PanelCfg,
    pub palette: PaletteCfg,
    pub ai: AiCfg,
    pub notify: NotifyCfg,
    pub idle: IdleCfg,
    /// Screensaver look (B-059).
    pub screensaver: ScreensaverCfg,
    pub polkit: PolkitCfg,
    pub clipboard: ClipboardCfg,
    pub display: DisplayCfg,
    pub capture: CaptureCfg,
    /// Desktop behaviour (M12f): workspaces per monitor, lid, zoom and more.
    pub desktop: DesktopCfg,
    /// Coding agent sessions (M11d): Claude Code sessions in the panel and their toasts.
    pub agents: AgentsCfg,
    /// Power profile on AC and on battery (B-052).
    pub power: PowerCfg,
    /// Game mode while a fullscreen game has the focus (W10b).
    pub games: GamesCfg,
    /// Crash notifications (B-051).
    pub crash: CrashCfg,
    /// File search in the panel (B-126).
    pub files: FilesCfg,
    /// Removable drives (B-045).
    pub drives: DrivesCfg,
    /// Hot corners (B-098).
    pub corners: CornersCfg,
    /// Focus effects (B-099).
    pub focus: FocusCfg,
    /// Dictation (B-061): speech to text through a local transcription server.
    pub dictation: DictationCfg,
    /// WhatsApp (B-116): chats in the panel through a linked device.
    pub whatsapp: WhatsappCfg,
    /// Podcasts (luneo-pod, luneo-podcasts).
    pub podcasts: PodcastsCfg,
    /// System updates (B-124): checks for pacman updates and the hint in the panel.
    pub updates: UpdatesCfg,
    /// Moonlight host (B-183): devices show the desktop as network displays.
    pub stream: StreamCfg,
    /// Extra app templates (`[[template]]`): rendered with the theme palette on every theme change.
    pub template: Vec<TemplateCfg>,
    /// The former Hyprland config (M12a … W9): read only by the migrations (wmmigrate) and the
    /// legacy `[[hypr.bind]]`/terminal-tag readers until step 19 of W9-1 drops it.
    #[schemars(with = "serde_json::Map<String, Json>")]
    pub hypr: toml::Table,
    /// Key binds (`[[bind]]`, W9-0): the user's deviations from luneo's defaults
    /// (assets/binds.toml); an entry on the same keys replaces luneo's, `unbind = true` removes it.
    #[schemars(with = "Vec<serde_json::Map<String, Json>>")]
    pub bind: Vec<toml::Table>,
    /// Autostart (`[[autostart]]`, W9-1): `cmd` runs once per luneo-wm start (sessenv);
    /// `enabled = false` keeps an entry without running it.
    #[schemars(with = "Vec<serde_json::Map<String, Json>>")]
    pub autostart: Vec<toml::Table>,
    /// Session environment (`[env]`, W9-1): `NAME = "value"` for every program luneo starts,
    /// merged over luneo's defaults (sessenv::DEFAULT_ENV); `NAME = false` turns a default off.
    #[schemars(with = "serde_json::Map<String, Json>")]
    pub env: toml::Table,
    /// luneo-wm's own sections (W8, crates/wmconf): luneo-wm reads them itself, luneod checks and
    /// writes them (migration from `[hypr]`, Setup).
    pub output: Vec<luneo_wmconf::Output>,
    pub input: luneo_wmconf::Input,
    pub look: luneo_wmconf::Look,
    pub window_rule: Vec<luneo_wmconf::WindowRule>,
    pub beam: Vec<luneo_wmconf::Beam>,
    pub render: luneo_wmconf::Render,
}

/// Config keys whose value starts programs or runs commands: the key and everything below it.
/// The one place that knows it (agents and the panel's AI ask before changing them,
/// `ai::mcp::sensitive`); the tests below fail when a section or a command-like field is added
/// without being classified here.
pub const STARTS_PROGRAMS: &[&str] = &[
    // The former Hyprland config: `[[hypr.bind]]` still counts as binds (binds::user) and the
    // one-shot migrations move `[[hypr.exec]]`/`[hypr.env]` into autostart and env.
    "hypr",
    // Key binds: `exec` runs a shell command, `luneo` a luneo command.
    "bind",
    // Commands run at login.
    "autostart",
    // Variables for every program luneo starts (LD_PRELOAD, PATH-like lookups …).
    "env",
    // `reload`: a shell command run after the template is rendered.
    "template",
    // The program luneo runs for shells and terminal apps.
    "desktop.terminal",
    // `command`: the CLI the claude-code provider runs.
    "ai.providers",
];

/// The keys `keyboard.layout` writes (under `[hypr.input]` or luneo-wm's `[input]`): XKB names only.
pub const KEYBOARD_LAYOUT_KEYS: &[&str] = &["kb_layout", "kb_variant", "kb_options"];

const NO_WORKSPACES: &str = "luneo-wm has the workspaces 1–9 on every monitor";

/// Keys this luneod no longer has (W9, docs/w9-inventory.md 3.2): dotted path and what `luneo
/// doctor` says when the file sets one. Accepted and ignored for one version (the file still
/// parses); W9-2 empties the list.
pub const RETIRED: &[(&str, &str)] = &[
    ("desktop.workspace_mode", NO_WORKSPACES),
    ("desktop.monitor_workspaces", NO_WORKSPACES),
    ("desktop.workspaces", NO_WORKSPACES),
    ("desktop.island_flights", "luneo-wm switches workspaces at once (SPEC 2026-12-16)"),
    ("desktop.islands", "luneo-wm has workspaces, no islands (SPEC 2026-12-16)"),
    ("desktop.island_size", "workspaces tile their windows (SPEC 2026-12-16)"),
    ("desktop.island_sky", "no sky behind the workspaces any more (SPEC 2026-12-16)"),
    ("games.calm", "workspaces switch at once, games or not (SPEC 2026-12-16)"),
    ("workspace", "luneo doesn't place windows by folder any more: window rules place apps (SPEC 2026-12-16 R2)"),
    ("desktop.window_pill", "the bar above each window replaced the window pill (R3, [desktop] window_header)"),
    ("updates.aur", "luneo lists no AUR updates any more: pacman only (SPEC 2026-12-18)"),
    ("desktop.window_header", "no bars on windows any more: the frame's app list shows folder and notes (B-199)"),
    ("panel.window_previews", "the panel shows no pictures of open apps any more"),
    ("background.path", "no wallpaper any more: luneo's surface is the desktop (B-199)"),
    ("background.enabled", "luneo's surface is always there, no other wallpaper program (B-199)"),
    ("panel.dim_pct", "nothing darkens any more: pickers are small popups over the app (B-199 2c)"),
    ("panel.shared", "pickers are small popups that hold the keyboard; a click beside one closes it (B-199 2c)"),
    ("desktop.frame", "luneo's frame is always there: the panel and the app list are luneo's desktop (B-199 2b)"),
    ("agents.tasks_root", "no agent lanes any more: luneo accompanies sessions, it doesn't run tasks (B-189)"),
    ("desktop.lid_alone", "luneo-wm leaves the lid to logind when no other monitor is connected (HandleLidSwitch= in logind.conf)"),
];

/// Whether the TOML table `t` has the dotted `path`.
fn has_path(t: &toml::Table, path: &str) -> bool {
    let mut cur = t;
    let mut parts = path.split('.').peekable();
    while let Some(p) = parts.next() {
        match (cur.get(p), parts.peek()) {
            (Some(_), None) => return true,
            (Some(toml::Value::Table(n)), Some(_)) => cur = n,
            _ => return false,
        }
    }
    false
}

/// The file's settings that do nothing here ([`RETIRED`]): (key, why) for doctor.
pub fn dead_keys(text: &str) -> Vec<(String, String)> {
    let Ok(t) = toml::from_str::<toml::Table>(text) else { return Vec::new() };
    RETIRED.iter().filter(|(p, _)| has_path(&t, p)).map(|(p, why)| (p.to_string(), why.to_string())).collect()
}

/// `text` without the `retired` keys it has (comments and order of the rest kept); None: it has none.
fn strip_retired(text: &str, retired: &[&str]) -> Option<String> {
    let t: toml::Table = toml::from_str(text).ok()?;
    let found: Vec<&str> = retired.iter().copied().filter(|p| has_path(&t, p)).collect();
    if found.is_empty() {
        return None;
    }
    let mut doc: DocumentMut = text.parse().ok()?;
    for p in found {
        let (parent, key) = p.rsplit_once('.').map_or(("", p), |(a, b)| (a, b));
        let mut cur: Option<&mut dyn toml_edit::TableLike> = Some(doc.as_table_mut());
        for part in parent.split('.').filter(|s| !s.is_empty()) {
            cur = cur.and_then(|c| c.get_mut(part)).and_then(Item::as_table_like_mut);
        }
        if let Some(c) = cur {
            c.remove(key);
        }
    }
    Some(doc.to_string())
}

/// Whether `key` (dotted) starts programs: it is, lies inside, or contains one of
/// [`STARTS_PROGRAMS`] (setting or removing `desktop` changes `desktop.terminal`).
pub fn starts_programs(key: &str) -> bool {
    key_touches(key, STARTS_PROGRAMS)
}

/// `key` is one of `prefixes`, lies inside one, or contains one. An empty key is the whole file.
pub fn key_touches(key: &str, prefixes: &[&str]) -> bool {
    let key = key.trim();
    key.is_empty()
        || prefixes.iter().any(|p| key == *p || key.starts_with(&format!("{p}.")) || p.starts_with(&format!("{key}.")))
}

#[derive(Deserialize, Serialize, JsonSchema, Debug, Clone, PartialEq, Default)]
#[serde(default, deny_unknown_fields)]
pub struct TemplateCfg {
    /// Template file: relative to `~/.config/luneo/templates`, or absolute / `~/`.
    pub src: String,
    /// Output file (absolute or `~/`).
    pub dest: String,
    /// Shell command run after `dest` changed (empty: none).
    pub reload: String,
}

#[derive(Deserialize, Serialize, JsonSchema, Debug, Clone, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct DisplayCfg {
    /// Nightlight: warmer colours on every monitor (luneo-wm's colour matrix).
    pub nightlight: bool,
    /// Nightlight colour temperature in kelvin.
    pub nightlight_k: u32,
}

impl Default for DisplayCfg {
    fn default() -> Self {
        DisplayCfg { nightlight: false, nightlight_k: 4000 }
    }
}

#[derive(Deserialize, Serialize, JsonSchema, Debug, Clone, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct DesktopCfg {
    /// Lid closed with an external monitor: display-off, lock or nothing.
    pub lid_docked: String,
    /// Zoom step of Super+Ctrl+´ / ß.
    pub zoom_step: f64,
    /// Start each app in its own systemd scope (`app-luneo-<app>-<id>.scope` under app.slice):
    /// memory per app is visible and the OOM killer takes only that app. Without uwsm only; with
    /// uwsm `uwsm app` does it already.
    pub app_scopes: bool,
    /// Terminal luneo opens for shells and terminal apps (binary name, e.g. `kitty`); empty: the
    /// first one installed (B-121, Setup → Default apps).
    pub terminal: String,
    /// Where a picture-in-picture starts (Super+P): top-left, top-right, bottom-left or
    /// bottom-right. A drag moves it and luneo remembers that place until this changes.
    pub pip_corner: String,
    /// Width of a picture-in-picture in px (logical) until a drag or the wheel sizes it.
    pub pip_width: u32,
    /// Every Chrome tab is an app of its own (luneo's browser extension). Off: Chrome keeps its
    /// windows with a tab strip.
    pub browser_apps: bool,
    /// Keep Chrome running without a window (B-212): its extensions stay reachable and a new
    /// window opens without a cold start; closing the last window leaves it running.
    pub warm_browser: bool,
    /// With Chrome as the web browser, http/https links from other apps go through luneo's
    /// extension (`luneo url`): the page shows at once instead of after a new Chrome process.
    pub fast_links: bool,
}

#[derive(Deserialize, Serialize, JsonSchema, Debug, Clone, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct DrivesCfg {
    /// Mount a removable drive (USB stick, SD card) or a disk image you set up when it appears,
    /// with a toast to open it. Eject from the panel search or `luneo run drive.eject`.
    pub automount: bool,
}

#[derive(Deserialize, Serialize, JsonSchema, Debug, Clone, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct FocusCfg {
    /// Inactive windows towards grey, percent (0 = colour as is).
    pub gray: u8,
    /// Inactive windows darker, percent.
    pub dark: u8,
    /// The window that gets the focus flashes briefly.
    pub flash: bool,
    /// Brightness of the flash, percent.
    pub flash_pct: u8,
    /// How long the flash stays before it fades (ms).
    pub flash_ms: u32,
    /// A thin accent frame around the focused window, none around the others (B-114).
    pub border: bool,
    /// A 2 px accent line along the focused window's top edge.
    pub top_line: bool,
    /// The focused window's shadow deeper.
    pub lift: bool,
    /// Grey, frame, line and shadow change over this long (ms, 0: at once).
    pub fade_ms: u32,
}

impl Default for FocusCfg {
    fn default() -> Self {
        FocusCfg { gray: 100, dark: 0, flash: false, flash_pct: 20, flash_ms: 100, border: false, top_line: false, lift: true, fade_ms: 0 }
    }
}

#[derive(Deserialize, Serialize, JsonSchema, Debug, Clone, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct CornersCfg {
    /// What each screen corner opens: "off", "panel" or a panel mode (clipboard, emoji, menu,
    /// network, audio, bluetooth, setup, keys, themes). Only real screen corners
    /// count: a corner on an edge shared with another monitor stays off (crossing over would fire it).
    pub top_left: String,
    pub top_right: String,
    pub bottom_left: String,
    pub bottom_right: String,
    /// How long the pointer has to rest in the corner (0 = at once).
    pub delay_ms: u32,
    /// Corners also work over a fullscreen window (games, videos).
    pub fullscreen: bool,
}

impl Default for CornersCfg {
    fn default() -> Self {
        CornersCfg {
            top_left: "panel".into(),
            top_right: "off".into(),
            bottom_left: "off".into(),
            bottom_right: "off".into(),
            delay_ms: 0,
            fullscreen: false,
        }
    }
}

impl CornersCfg {
    /// The action of a corner (0 top-left, 1 top-right, 2 bottom-left, 3 bottom-right).
    pub fn get(&self, i: usize) -> &str {
        [&self.top_left, &self.top_right, &self.bottom_left, &self.bottom_right][i.min(3)]
    }
}

impl Default for DrivesCfg {
    fn default() -> Self {
        DrivesCfg { automount: true }
    }
}

#[derive(Deserialize, Serialize, JsonSchema, Debug, Clone, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct PodcastsCfg {
    /// A notification for every new episode of a subscribed podcast, with Play and Queue.
    pub notify: bool,
    /// Minutes between two looks for new episodes (at least 15; 0: only when the window opens).
    pub check_minutes: u32,
}

impl Default for PodcastsCfg {
    fn default() -> Self {
        PodcastsCfg { notify: true, check_minutes: 60 }
    }
}

#[derive(Deserialize, Serialize, JsonSchema, Debug, Clone, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct WhatsappCfg {
    /// Run the linked device (luneo-wa). WhatsApp's terms forbid third-party clients: Setup → WhatsApp
    /// turns this on only after the user accepted that risk. Off: nothing connects, no port opens.
    pub enabled: bool,
    /// Toasts for new messages (muted and archived chats stay silent, like on the phone).
    pub notify: bool,
    /// Send read receipts when a chat is opened in the panel (off: the sender never sees "read").
    pub read_receipts: bool,
    /// Tab in a chat asks the AI provider for a reply suggestion (the chat's recent messages go to it).
    pub suggest: bool,
    /// Voice messages are transcribed by the dictation service ([dictation] endpoint) when they arrive or show.
    pub transcribe: bool,
    /// Commands from the phone: a message in the own chat ("Message yourself") starting with
    /// `control_word` (e.g. `luneo status`) runs one of a fixed list; luneo answers there.
    pub control: bool,
    /// The word that starts a command in the own chat.
    pub control_word: String,
    /// A new message in a one-to-one chat gets an AI reply draft in its toast ("🤖 Send"): the chat's
    /// recent messages go to the chats provider when it arrives; nothing is sent without the user's click.
    pub drafts: bool,
    /// Messages the AI wrote and the user sent unchanged start with 🤖.
    pub mark_ai: bool,
}

impl Default for WhatsappCfg {
    fn default() -> Self {
        WhatsappCfg {
            enabled: false,
            notify: true,
            read_receipts: true,
            suggest: true,
            transcribe: true,
            control: false,
            control_word: "luneo".into(),
            drafts: false,
            mark_ai: true,
        }
    }
}

#[derive(Deserialize, Serialize, JsonSchema, Debug, Clone, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct DictationCfg {
    /// Dictation on (the binds and the panel's microphone stay, but do nothing when off).
    pub enabled: bool,
    /// OpenAI-compatible transcription endpoint (`/v1/audio/transcriptions`). Default: FastFlowLM
    /// on the NPU (`luneo-stt.service`); a whisper.cpp server or a remote one work the same way.
    pub endpoint: String,
    /// Model name sent with each request.
    pub model: String,
    /// Send the server a short silent clip once it is up (at luneod's start and when these
    /// settings change): its first recognition prepares the NPU (~1 s), so the first real
    /// dictation is quick. FastFlowLM then holds ~2.4 GB instead of ~1 GB from the login on.
    pub warm: bool,
    /// Spoken language as a two-letter code (de, en, …); empty: luneo's language (ai.language,
    /// else the keyboard layout, else the locale).
    pub language: String,
    /// Dictation keys are push-to-talk: recording runs only while the key is held. With `tap`
    /// a press shorter than `tap_ms` instead dictates until a pause.
    pub tap: bool,
    /// A press shorter than this (ms) is a tap (too short to dictate without `tap`).
    pub tap_ms: u32,
    /// After a dictation into the open panel, send what it wrote like Enter: an AI request or
    /// an `@session` reply at once, a notification reply after a 2 s countdown (any key stops
    /// it). Searches are never sent (Enter would run their first result).
    pub send: bool,
    /// Pause (ms) that ends a dictation from the panel's microphone (or a tap) once speech was
    /// heard.
    pub silence_ms: u32,
    /// Pause (ms) inside the speech that sends the part so far for recognition: its text is
    /// typed while you go on speaking (held key: once the keys are released). 0: the whole
    /// recording at the end.
    pub segment_ms: u32,
    /// Show the words recognised so far in the dictation OSD while you speak (the current part
    /// is recognised again about every second while recording).
    pub preview: bool,
    /// Level (dBFS) below which audio never counts as speech.
    pub speech_dbfs: f32,
    /// Speech is this many dB above the microphone's noise floor (estimated while recording:
    /// a fixed level fails on a noisy or hot microphone, where nothing would be a pause).
    pub speech_margin_db: f32,
    /// Recordings with less speech than this (ms) are dropped (Whisper invents text on silence).
    pub min_speech_ms: u32,
    /// Longest recording in seconds.
    pub max_s: u32,
    /// Words to fix after recognition, e.g. `Bild = "Build"` (whole words, any case).
    pub replace: BTreeMap<String, String>,
}

impl Default for DictationCfg {
    fn default() -> Self {
        DictationCfg {
            enabled: true,
            endpoint: "http://127.0.0.1:52625/v1/audio/transcriptions".into(),
            model: "whisper-v3:turbo".into(),
            warm: true,
            language: String::new(),
            tap: false,
            tap_ms: 300,
            send: true,
            silence_ms: 1500,
            segment_ms: 600,
            preview: true,
            speech_dbfs: -45.0,
            speech_margin_db: 10.0,
            min_speech_ms: 250,
            max_s: 120,
            replace: BTreeMap::new(),
        }
    }
}

#[derive(Deserialize, Serialize, JsonSchema, Debug, Clone, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct CrashCfg {
    /// A toast when one of your programs crashes (systemd-coredump saved a core). Test binaries
    /// and build artefacts are left out; one toast per program per 10 minutes.
    pub toasts: bool,
}

impl Default for CrashCfg {
    fn default() -> Self {
        CrashCfg { toasts: true }
    }
}

#[derive(Deserialize, Serialize, JsonSchema, Debug, Clone, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct UpdatesCfg {
    /// Hours between automatic checks (checkupdates, never as root, skipped on the power-saver
    /// profile); also after a resume. 0: only when Setup → System updates opens.
    pub interval_hours: u32,
    /// A quiet item in the panel's feed when a new set of updates waits (no toast).
    pub notify: bool,
}

impl Default for UpdatesCfg {
    fn default() -> Self {
        UpdatesCfg { interval_hours: 6, notify: true }
    }
}

#[derive(Deserialize, Serialize, JsonSchema, Debug, Clone, PartialEq, Default)]
#[serde(default, deny_unknown_fields)]
pub struct StreamCfg {
    /// Run the Moonlight host (luneo-stream): paired devices on the local network or Tailscale can
    /// extend or mirror the desktop. Off: no port opens.
    pub enabled: bool,
}

#[derive(Deserialize, Serialize, JsonSchema, Debug, Clone, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct FilesCfg {
    /// The full search also finds files and folders by name (from three characters on).
    pub enabled: bool,
    /// Folders searched (~ for home).
    pub roots: Vec<String>,
    /// Also inside hidden folders (names starting with a dot).
    pub hidden: bool,
}

impl Default for FilesCfg {
    fn default() -> Self {
        FilesCfg { enabled: true, roots: vec!["~".into()], hidden: false }
    }
}

#[derive(Deserialize, Serialize, JsonSchema, Debug, Clone, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct PowerCfg {
    /// power-profiles-daemon profile set when the laptop goes on AC (and at start on AC):
    /// power-saver, balanced, performance; empty: leave it alone.
    pub profile_ac: String,
    /// Profile set when it goes on battery (and at start on battery); empty: leave it alone.
    pub profile_battery: String,
}

impl Default for PowerCfg {
    fn default() -> Self {
        PowerCfg { profile_ac: "balanced".into(), profile_battery: "power-saver".into() }
    }
}

/// `[games]`: game mode (W10b) while a game (content type game or `steam_app_*`) fills a monitor
/// and has the focus. Each part has its own switch.
#[derive(Deserialize, Serialize, JsonSchema, Debug, Clone, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct GamesCfg {
    /// Game mode at all.
    pub mode: bool,
    /// Toasts and luneo's sounds stay quiet (as do not disturb, which stays as it is).
    pub quiet: bool,
    /// power-profiles-daemon profile during game mode (power-saver, balanced, performance); the
    /// one before comes back after. Empty: leave it alone.
    pub power_profile: String,
    /// Have Feral's gamemoded tune the system for the game (needs the gamemode package).
    pub gamemode: bool,
    /// A fullscreen game that asks for tearing gets its frames on screen at once (luneo-wm reads
    /// this key too, W10c); `[[window_rule]] tearing` decides per game.
    pub tearing: bool,
    /// The Xbox (guide) button of a controller opens the Games window, unless a game is in front.
    pub guide_button: bool,
}

impl Default for GamesCfg {
    fn default() -> Self {
        GamesCfg { mode: true, quiet: true, power_profile: "performance".into(), gamemode: false, tearing: true, guide_button: true }
    }
}

#[derive(Deserialize, Serialize, JsonSchema, Debug, Clone, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct AgentsCfg {
    /// Toast when a session needs you (a permission or an answer) and its window isn't focused.
    pub toast_waiting: bool,
    /// Toast when a session has finished its turn and its window isn't focused.
    pub toast_done: bool,
    /// Play luneo's notification sound with these toasts (not during do-not-disturb).
    pub sound: bool,
    /// Show where an agent works: the pointer glides to its target with the agent's name beside
    /// it, keyboard input frames the window it goes to.
    pub show_pointer: bool,
    /// A picture-in-picture of each agent's test monitor once a window is there, on the monitor of the
    /// agent's terminal (its status dot on it; × hides it, a closed mirror brings it back).
    pub preview: bool,
    /// Long edge in pixels of the screenshots agents get (screen:capture, screen:wait …); smaller
    /// pictures cost an AI fewer tokens, screen:zoom still shows any part at full resolution.
    pub image_px: u32,
    /// Long edge of the screenshot an input call returns with `screenshot: true` (a check that the
    /// click or key did what it should; smaller than `image_px` by default).
    pub action_image_px: u32,
    /// Coding agents found on this computer (Claude Code, opencode, agy, Codex, by their process)
    /// may use their own test monitor without asking: create it, start and drive programs there,
    /// nothing on the person's monitors (B-211). Anything more is still asked.
    pub test_monitor_free: bool,
    /// How many test monitors agents may have at once (1–16).
    pub max_test_monitors: u32,
    /// Folder whose direct subfolders are the projects a new agent session can start in; `~/` allowed.
    pub project_root: String,
}

impl Default for AgentsCfg {
    fn default() -> Self {
        AgentsCfg { toast_waiting: true, toast_done: true, sound: true, show_pointer: true, preview: true, test_monitor_free: true, image_px: 1568, action_image_px: 1024, max_test_monitors: 4, project_root: "~/projects".into() }
    }
}

impl Default for DesktopCfg {
    fn default() -> Self {
        DesktopCfg {
            lid_docked: "display-off".into(),
            zoom_step: 1.0,
            app_scopes: true,
            terminal: String::new(),
            pip_corner: "bottom-right".into(),
            pip_width: 480,
            browser_apps: true,
            warm_browser: true,
            fast_links: true,
        }
    }
}

#[derive(Deserialize, Serialize, JsonSchema, Debug, Clone, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct CaptureCfg {
    /// Screenshot folder (empty: XDG_PICTURES_DIR/Screenshots); `~/` allowed.
    pub dir: String,
    /// Tesseract languages for text recognition, joined with `+`, the main one first; `auto`:
    /// the locale's language, then English (installed ones only).
    pub ocr_languages: String,
    /// Recording folder (empty: XDG_VIDEOS_DIR/Screencasts); `~/` allowed.
    pub video_dir: String,
    /// Recording quality: low, medium, high or near-lossless.
    pub video_quality: String,
    /// Highest frame rate of recordings (frames only come when the screen changes).
    pub video_fps: u32,
    /// Record the mouse pointer.
    pub video_cursor: bool,
    /// Video codec: `h264` or `h265` (falls back to H.264 where the GPU can't encode H.265).
    pub video_codec: String,
    /// Constant frame rate: every 1/fps slot gets a frame, also while the screen stands still
    /// (for video editors that dislike variable frame rates; bigger files, more GPU work).
    pub video_cfr: bool,
    /// Video encoder: `auto` (Vulkan Video, else ffmpeg with VA-API, else ffmpeg libx264),
    /// `vulkan`, `vaapi` or `x264`.
    pub video_encoder: String,
    /// Webcam for recordings: `auto` (an external camera, else the built-in one), `off`, a
    /// device path (`/dev/video4`) or part of its name.
    pub webcam: String,
}

impl Default for CaptureCfg {
    fn default() -> Self {
        CaptureCfg {
            dir: String::new(),
            ocr_languages: "auto".into(),
            video_dir: String::new(),
            video_quality: "high".into(),
            video_fps: 60,
            video_cursor: true,
            video_codec: "h264".into(),
            video_cfr: false,
            video_encoder: "auto".into(),
            webcam: "auto".into(),
        }
    }
}

#[derive(Deserialize, Serialize, JsonSchema, Debug, Clone, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct ClipboardCfg {
    /// Keep a history of copies (Super+Ctrl+V); off: nothing is read or stored.
    pub history: bool,
}

impl Default for ClipboardCfg {
    fn default() -> Self {
        ClipboardCfg { history: true }
    }
}

#[derive(Deserialize, Serialize, JsonSchema, Debug, Clone, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct PolkitCfg {
    /// luneo is the polkit authentication agent of this session (off: another agent is).
    pub enabled: bool,
}

impl Default for PolkitCfg {
    fn default() -> Self {
        PolkitCfg { enabled: true }
    }
}

#[derive(Deserialize, Serialize, JsonSchema, Debug, Clone, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct IdleCfg {
    /// luneo runs the idle chain, locks before sleep and serves org.freedesktop.ScreenSaver
    /// (off: another idle daemon does; `luneo lock` works either way).
    pub enabled: bool,
    /// Times on AC (B-059).
    pub ac: IdleTimes,
    /// Times on battery (missing fields: the battery defaults, not the AC ones).
    #[serde(deserialize_with = "battery_times")]
    pub battery: IdleTimes,
    /// Lock before every suspend / hibernate (also lid close).
    pub lock_before_sleep: bool,
    /// Before B-059 one lock and one suspend time held for both power sources: still read (into
    /// both), never written.
    #[serde(skip_serializing)]
    lock_after_s: Option<u32>,
    #[serde(skip_serializing)]
    suspend_after_s: Option<u32>,
    /// `hibernate_after_s` is written in the file, per power source ([AC, battery]): the user
    /// decided for that source, luneo doesn't ask (C-05, `sleepask`).
    #[serde(skip)]
    pub hibernate_set: [bool; 2],
}

impl Default for IdleCfg {
    fn default() -> Self {
        IdleCfg {
            enabled: true,
            ac: IdleTimes::AC,
            battery: IdleTimes::BATTERY,
            lock_before_sleep: true,
            lock_after_s: None,
            suspend_after_s: None,
            hibernate_set: [false; 2],
        }
    }
}

/// A partly written `[idle.battery]`: the rest from [`IdleTimes::BATTERY`].
fn battery_times<'de, D: serde::Deserializer<'de>>(d: D) -> Result<IdleTimes, D::Error> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Partial {
        saver_after_s: Option<u32>,
        lock_after_s: Option<u32>,
        screen_off_after_s: Option<u32>,
        suspend_after_s: Option<u32>,
        hibernate_after_s: Option<u32>,
    }
    let p = Partial::deserialize(d)?;
    let b = IdleTimes::BATTERY;
    Ok(IdleTimes {
        saver_after_s: p.saver_after_s.unwrap_or(b.saver_after_s),
        lock_after_s: p.lock_after_s.unwrap_or(b.lock_after_s),
        screen_off_after_s: p.screen_off_after_s.unwrap_or(b.screen_off_after_s),
        suspend_after_s: p.suspend_after_s.unwrap_or(b.suspend_after_s),
        hibernate_after_s: p.hibernate_after_s.unwrap_or(b.hibernate_after_s),
    })
}

impl IdleCfg {
    pub fn times(&self, on_battery: bool) -> &IdleTimes {
        if on_battery { &self.battery } else { &self.ac }
    }

    /// `hibernate_after_s` of this power source is written in the file.
    pub fn hibernate_written(&self, on_battery: bool) -> bool {
        self.hibernate_set[on_battery as usize]
    }
}

/// The idle chain's steps, in seconds without input (0 = never).
#[derive(Deserialize, Serialize, JsonSchema, Debug, Clone, Copy, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct IdleTimes {
    /// Screensaver.
    pub saver_after_s: u32,
    /// Lock screen (at or before the screensaver: the screensaver runs on the lock screen).
    pub lock_after_s: u32,
    /// Displays off.
    pub screen_off_after_s: u32,
    pub suspend_after_s: u32,
    /// Hibernate this long after an idle or lid suspend (suspend-then-hibernate; 0 = plain suspend).
    pub hibernate_after_s: u32,
}

impl IdleTimes {
    pub const AC: IdleTimes =
        IdleTimes { saver_after_s: 300, lock_after_s: 600, screen_off_after_s: 900, suspend_after_s: 36000, hibernate_after_s: 0 };
    pub const BATTERY: IdleTimes =
        IdleTimes { saver_after_s: 120, lock_after_s: 300, screen_off_after_s: 420, suspend_after_s: 900, hibernate_after_s: 7200 };
}

impl Default for IdleTimes {
    fn default() -> Self {
        IdleTimes::AC
    }
}

/// The screensaver "Synapse" (B-059): sliders 0..100.
#[derive(Deserialize, Serialize, JsonSchema, Debug, Clone, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct ScreensaverCfg {
    /// How much fires.
    pub activity: u8,
    /// Drift, sway, turnover, sparks.
    pub chaos: u8,
    /// Number of neurons.
    pub density: u8,
    /// Frames per second on AC and on battery.
    pub fps: u8,
    pub fps_battery: u8,
    /// Time and date in the corner.
    pub clock: bool,
}

impl Default for ScreensaverCfg {
    fn default() -> Self {
        ScreensaverCfg { activity: 65, chaos: 65, density: 50, fps: 30, fps_battery: 15, clock: true }
    }
}

#[derive(Deserialize, Serialize, JsonSchema, Debug, Clone, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct ThemeCfg {
    /// ember, lunar, glass or a user theme (`~/.config/luneo/themes/<name>/theme.toml`).
    pub name: String,
    /// Token overrides on top of the named theme (`accent = "#ff8800"`).
    #[schemars(with = "BTreeMap<String, Json>")]
    pub overrides: BTreeMap<String, toml::Value>,
    /// Icon theme for app icons (empty: the system's GTK icon theme).
    pub icon_theme: String,
    /// Theme apps too (templates into ~/.local/state/luneo/theme, GTK, browser colour).
    pub apps: bool,
    /// Websites (accent, scroll bars, selection; luneo's extension) and Chrome's new tab page in the
    /// theme's colours. The latter through the root helper `browser-color` (pkexec): never run
    /// unasked (B-132 N5). Unset: only when an earlier luneo already applied it.
    pub browser: Option<bool>,
    /// Hyprland's blur behind luneo's surfaces (until 0.3): read and ignored, so an older
    /// luneo.toml still loads. luneo-wm blurs by `[look] blur`.
    #[serde(skip_serializing)]
    #[schemars(skip)]
    pub blur: String,
}

impl Default for ThemeCfg {
    fn default() -> Self {
        ThemeCfg { name: "ember".into(), overrides: BTreeMap::new(), icon_theme: String::new(), apps: true, browser: None, blur: "auto".into() }
    }
}

#[derive(Deserialize, Serialize, JsonSchema, Debug, Clone, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct BackgroundCfg {
    /// Crossfade of the luneo surface on a theme switch, in milliseconds (0: switch at once).
    pub fade_ms: u32,
}

impl Default for BackgroundCfg {
    fn default() -> Self {
        BackgroundCfg { fade_ms: 400 }
    }
}

#[derive(Deserialize, Serialize, JsonSchema, Debug, Clone, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct OsdCfg {
    /// How long the OSD stays after the last change.
    pub timeout_ms: u32,
    /// Step of `luneo volume +`/`-` without a number, in percent.
    pub volume_step: u8,
    /// Step of `luneo brightness +`/`-` without a number, in percent.
    pub brightness_step: u8,
    /// Show the OSD for changes made outside luneo (pavucontrol, brightness daemons …).
    pub external: bool,
}

impl Default for OsdCfg {
    fn default() -> Self {
        OsdCfg { timeout_ms: 1500, volume_step: 5, brightness_step: 5, external: true }
    }
}

#[derive(Deserialize, Serialize, JsonSchema, Debug, Clone, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct PanelCfg {
    /// Battery percent at or below which a "Battery low" item appears (0 = off).
    pub battery_low: u8,
    /// Battery percent at or below which the item turns urgent.
    pub battery_critical: u8,
    /// CPU pressure (share of 10 s with tasks waiting for CPU) for "High CPU load" (0 = off).
    pub psi_cpu_pct: u8,
    /// Memory pressure (share of 10 s with tasks stalled on memory) for "Memory pressure" (0 = off).
    pub psi_memory_pct: u8,
    /// VPN interfaces / connection names watched for "VPN disconnected" (empty = all).
    pub vpn_devices: Vec<String>,
    /// How long a toast stays (urgent ones stay until clicked).
    pub toast_ms: u32,
    /// Toasts shown at once.
    pub toast_max: u8,
    /// A synthwave horizon in the Music app that moves with the music (only while the app shows and
    /// music plays).
    pub visualizer: bool,
    /// The panel shows the files used last before anything is typed (their names are visible to
    /// everybody who sees the screen, recordings included).
    pub recent_files: bool,
    /// Programs that run without a window but with a tray icon show under the app list.
    pub background_apps: bool,
}

impl Default for PanelCfg {
    fn default() -> Self {
        PanelCfg {
            battery_low: 15,
            battery_critical: 5,
            psi_cpu_pct: 80,
            psi_memory_pct: 10,
            vpn_devices: Vec::new(),
            visualizer: true,
            recent_files: true,
            background_apps: true,
            toast_ms: 4000,
            toast_max: 3,
        }
    }
}

#[derive(Deserialize, Serialize, JsonSchema, Debug, Clone, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct NotifyCfg {
    /// Own `org.freedesktop.Notifications` (off: another daemon keeps showing them).
    pub enabled: bool,
    /// Do not disturb: no toasts and no sounds except critical; everything goes to the panel.
    pub dnd: bool,
    /// No toasts while the focused window is fullscreen (critical ones still show).
    pub fullscreen_quiet: bool,
    /// Play a sound for normal and critical notifications that bring none of their own.
    pub sound: bool,
    /// Default sound (empty: luneo's bundled one).
    pub sound_file: String,
    /// Sound for critical notifications (empty: luneo's bundled one).
    pub sound_critical_file: String,
    /// Notifications kept in the panel (the oldest go first).
    pub max: u32,
    /// Per-app rules, first match wins: `[[notify.rule]] app = "Spotify" mute = true`.
    pub rule: Vec<RuleCfg>,
    /// Sort notifications into needs you / later / quiet; quiet ones show no toast and fold
    /// into one line in the panel (B-060).
    pub triage: bool,
    /// After an absence (lock, idle) with at least this many new notifications the AI writes a
    /// digest (0: never).
    pub digest_after: u32,
    /// A click on a notification in the panel: "open" (its app, the notification stays, dimmed)
    /// or "open_remove" (its app, then it goes).
    pub click: String,
    /// A right click on one in the panel: "dismiss", "menu" (Open, actions, Reply, Mute, Dismiss)
    /// or "nothing".
    pub right_click: String,
    /// Notifications whose time runs out stay in the panel (only their toast goes); only ×,
    /// a right click, "Clear all" or the app itself remove them.
    pub keep_expired: bool,
}

impl Default for NotifyCfg {
    fn default() -> Self {
        NotifyCfg {
            enabled: true,
            dnd: false,
            fullscreen_quiet: true,
            sound: true,
            sound_file: String::new(),
            sound_critical_file: String::new(),
            max: 100,
            rule: Vec::new(),
            triage: true,
            digest_after: 5,
            click: "open".into(),
            right_click: "dismiss".into(),
            keep_expired: true,
        }
    }
}

#[derive(Deserialize, Serialize, JsonSchema, Debug, Clone, PartialEq, Default)]
#[serde(default, deny_unknown_fields)]
pub struct RuleCfg {
    /// Glob on the app name (`*`, `?`; case-insensitive; empty = any).
    pub app: String,
    /// Glob on the summary (empty = any).
    pub summary: String,
    /// Panel only, no toast and no sound.
    pub mute: bool,
    /// Drop the notification entirely.
    pub hide: bool,
    /// Force low, normal or critical.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub urgency: Option<String>,
    /// false: never play a sound.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sound: Option<bool>,
    /// Sort as "need", "later" or "quiet" instead of luneo's guess (B-060).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub triage: Option<String>,
}

#[derive(Deserialize, Serialize, JsonSchema, Debug, Clone, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct PaletteCfg {
    /// Web search URL for the `?` prefix; `{q}` becomes the query.
    pub web_search: String,
}

impl Default for PaletteCfg {
    fn default() -> Self {
        PaletteCfg { web_search: "https://www.google.com/search?q={q}".into() }
    }
}

#[derive(Deserialize, Serialize, JsonSchema, Debug, Clone, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct AiCfg {
    /// Name of the active provider in `[ai.providers]` (empty: the first one).
    pub provider: String,
    /// auto: one-shot plan that continues as a loop when the model asks for information;
    /// plan: one model call, no loop.
    pub mode: String,
    /// Model rounds per request in auto mode.
    pub max_rounds: u8,
    /// Output token limit per model call.
    pub max_tokens: u32,
    /// The user's language for translations and explanations of screen regions ("German", "de"
    /// …); auto: the keyboard layout's language unless it is English, else the locale.
    pub language: String,
    pub providers: BTreeMap<String, ProviderCfg>,
    /// Provider for notification digests (B-060); empty: `provider`.
    pub digest: String,
    /// Provider for reply suggestions in chats; empty: `provider`.
    pub chats: String,
    /// Provider for questions sent from the phone (`luneo ask …`, M17c); empty: `provider`.
    pub phone: String,
    /// Keep a started Claude Code waiting for the next question (claude-code provider): answers
    /// start sooner, at ~70 MB and some wakeups a second while it waits.
    pub warm: bool,
}

impl Default for AiCfg {
    fn default() -> Self {
        AiCfg {
            provider: String::new(),
            mode: "auto".into(),
            max_rounds: 6,
            max_tokens: 2048,
            language: "auto".into(),
            providers: BTreeMap::new(),
            digest: String::new(),
            chats: String::new(),
            phone: String::new(),
            warm: true,
        }
    }
}

#[derive(Deserialize, Serialize, JsonSchema, Debug, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ProviderCfg {
    /// openai (chat completions: OpenAI, Ollama, llama.cpp, OpenRouter …), anthropic, or
    /// claude-code (runs the local Claude Code CLI signed in with the user's subscription).
    #[serde(rename = "type")]
    pub kind: String,
    /// Base URL, e.g. `http://host:8000/v1` or `https://api.anthropic.com` (not for claude-code).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub url: String,
    pub model: String,
    /// Look up an API key in the Secret Service (`service=luneo provider=<name>`).
    #[serde(default = "yes")]
    pub key: bool,
    /// Anthropic: output_config.effort (low … max).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// OpenAI type: sampling temperature (unset: the server's default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
    /// claude-code: the CLI to run (default `claude` from PATH or ~/.local/bin).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// The model understands images (default: yes for anthropic and claude-code, no for
    /// openai); without, screenshots go to it as recognised text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vision: Option<bool>,
}

fn yes() -> bool {
    true
}

impl AiCfg {
    /// The active provider (name, settings).
    pub fn active(&self) -> Option<(&str, &ProviderCfg)> {
        if self.provider.is_empty() {
            return self.providers.iter().next().map(|(k, v)| (k.as_str(), v));
        }
        self.providers.get_key_value(&self.provider).map(|(k, v)| (k.as_str(), v))
    }

    /// The provider for one function (digest, chats, phone; anything else: the panel's). A
    /// choice naming a removed provider falls back to the default.
    pub fn for_fn(&self, func: &str) -> Option<(&str, &ProviderCfg)> {
        let name = match func {
            "digest" => &self.digest,
            "chats" => &self.chats,
            "phone" => &self.phone,
            _ => "",
        };
        if !name.is_empty()
            && let Some((k, v)) = self.providers.get_key_value(name)
        {
            return Some((k.as_str(), v));
        }
        self.active()
    }
}

impl Config {
    /// Parses and validates (theme name, overrides, ranges).
    /// The luneo-wm sections as luneo-wm reads them.
    pub fn wm(&self) -> luneo_wmconf::WmConfig {
        luneo_wmconf::WmConfig {
            outputs: self.output.clone(),
            input: self.input.clone(),
            look: self.look.clone(),
            window_rules: self.window_rule.clone(),
            beams: self.beam.clone(),
            games: luneo_wmconf::Games { tearing: self.games.tearing },
            focus: luneo_wmconf::Focus {
                gray: self.focus.gray,
                dark: self.focus.dark,
                flash: self.focus.flash,
                flash_pct: self.focus.flash_pct,
                flash_ms: self.focus.flash_ms,
                border: self.focus.border,
                top_line: self.focus.top_line,
                lift: self.focus.lift,
                fade_ms: self.focus.fade_ms.min(1000),
            },
            render: self.render.clone(),
        }
    }

    pub fn parse(text: &str) -> Result<Config, String> {
        let retired: Vec<&str> = RETIRED.iter().map(|(p, _)| *p).collect();
        Self::parse_with(text, &retired)
    }

    fn parse_with(text: &str, retired: &[&str]) -> Result<Config, String> {
        // Retired keys are accepted and ignored (dead_keys lists them).
        let stripped = strip_retired(text, retired);
        let text = stripped.as_deref().unwrap_or(text);
        let mut cfg: Config = toml::from_str(text).map_err(|e| e.to_string().trim().to_string())?;
        cfg.idle.hibernate_set = hibernate_written(text);
        cfg.wm().validate().map_err(|e| e.0.trim_start_matches("luneo.toml: ").to_string())?;
        let i = &mut cfg.idle;
        for t in [&mut i.ac, &mut i.battery] {
            if let Some(v) = i.lock_after_s {
                t.lock_after_s = v;
            }
            if let Some(v) = i.suspend_after_s {
                t.suspend_after_s = v;
            }
        }
        cfg.theme()?;
        for (i, t) in cfg.template.iter().enumerate() {
            let abs = |p: &str| p.starts_with('/') || p.starts_with("~/");
            if t.src.is_empty() || t.src.split('/').any(|c| c == "..") {
                return Err(format!("template[{i}].src: expected a file name in ~/.config/luneo/templates or an absolute path"));
            }
            if !abs(&t.dest) || t.dest.split('/').any(|c| c == "..") {
                return Err(format!("template[{i}].dest: expected an absolute or ~/ path"));
            }
        }
        if !(100..=60_000).contains(&cfg.osd.timeout_ms) {
            return Err("osd.timeout_ms: expected 100..60000".into());
        }
        if !(1..=50).contains(&cfg.osd.volume_step) || !(1..=50).contains(&cfg.osd.brightness_step) {
            return Err("osd.volume_step / osd.brightness_step: expected 1..50".into());
        }
        let p = &cfg.panel;
        if p.battery_low > 100 || (p.battery_low > 0 && p.battery_critical > p.battery_low) {
            return Err("panel.battery_low: expected 0..100, panel.battery_critical ≤ battery_low".into());
        }
        if p.psi_cpu_pct > 100 || p.psi_memory_pct > 100 {
            return Err("panel.psi_cpu_pct / panel.psi_memory_pct: expected 0..100".into());
        }
        if !(500..=60_000).contains(&p.toast_ms) || !(1..=5).contains(&p.toast_max) {
            return Err("panel.toast_ms: expected 500..60000, panel.toast_max: 1..5".into());
        }
        if !cfg.palette.web_search.contains("{q}") || !cfg.palette.web_search.starts_with("http") {
            return Err("palette.web_search: expected an http(s) URL containing {q}".into());
        }
        let ai = &cfg.ai;
        if ai.mode != "auto" && ai.mode != "plan" {
            return Err("ai.mode: expected auto or plan".into());
        }
        if !(1..=12).contains(&ai.max_rounds) || !(256..=64_000).contains(&ai.max_tokens) {
            return Err("ai.max_rounds: expected 1..12, ai.max_tokens: 256..64000".into());
        }
        if !ai.provider.is_empty() && !ai.providers.contains_key(&ai.provider) {
            return Err(format!("ai.provider: no [ai.providers.{}]", ai.provider));
        }
        for (name, p) in &ai.providers {
            if !["openai", "anthropic", "claude-code"].contains(&p.kind.as_str()) {
                return Err(format!("ai.providers.{name}.type: expected openai, anthropic or claude-code"));
            }
            if p.kind != "claude-code" && !p.url.starts_with("http://") && !p.url.starts_with("https://") {
                return Err(format!("ai.providers.{name}.url: expected an http(s) URL"));
            }
            // An empty model is "not chosen yet" (Setup → AI adds providers before their list is known).
        }
        let n = &cfg.notify;
        if !(10..=1000).contains(&n.max) {
            return Err("notify.max: expected 10..1000".into());
        }
        for (i, r) in n.rule.iter().enumerate() {
            if r.urgency.as_deref().is_some_and(|u| !["low", "normal", "critical"].contains(&u)) {
                return Err(format!("notify.rule[{i}].urgency: expected low, normal or critical"));
            }
        }
        if cfg.background.fade_ms > 5000 {
            return Err("background.fade_ms: expected 0..5000".into());
        }
        for (src, t) in [("ac", &cfg.idle.ac), ("battery", &cfg.idle.battery)] {
            for (k, v) in [("saver_after_s", t.saver_after_s), ("lock_after_s", t.lock_after_s), ("screen_off_after_s", t.screen_off_after_s), ("suspend_after_s", t.suspend_after_s)] {
                if v != 0 && v < 30 {
                    return Err(format!("idle.{src}.{k}: expected 0 (never) or at least 30"));
                }
            }
            if t.hibernate_after_s != 0 && t.hibernate_after_s < 60 {
                return Err(format!("idle.{src}.hibernate_after_s: expected 0 (never) or at least 60"));
            }
        }
        let sv = &cfg.screensaver;
        if sv.activity > 100 || sv.chaos > 100 || sv.density > 100 {
            return Err("screensaver.activity / chaos / density: expected 0..100".into());
        }
        if !(5..=60).contains(&sv.fps) || !(5..=60).contains(&sv.fps_battery) {
            return Err("screensaver.fps / fps_battery: expected 5..60".into());
        }
        Ok(cfg)
    }

    /// The named theme (built-in or user theme) with the overrides applied.
    pub fn theme(&self) -> Result<Theme, String> {
        let mut t = crate::themes::load(&self.theme.name)?.build()?;
        for (k, v) in &self.theme.overrides {
            let tok = theme::token(v).ok_or_else(|| format!("theme.overrides.{k}: unsupported value type"))?;
            theme::apply_override(&mut t, k, &tok)?;
        }
        Ok(t)
    }

    /// Base theme and every token on top (theme.toml, then overrides), as luneo-lock takes them.
    pub fn theme_tokens(&self) -> (ThemeName, Vec<(String, theme::Token)>) {
        let (base, mut v) = match crate::themes::load(&self.theme.name) {
            Ok(d) => (d.base, d.tokens),
            Err(_) => (ThemeName::Ember, Vec::new()),
        };
        v.extend(self.theme.overrides.iter().filter_map(|(k, val)| Some((k.clone(), theme::token(val)?))));
        (base, v)
    }
}

/// "20261205-013012" (local time), the stamp of `*.luneo-bak-*` files.
pub(crate) fn bak_stamp() -> String {
    // SAFETY: localtime_r writes into the tm we own.
    let tm = unsafe {
        let now = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&now, &mut tm);
        tm
    };
    format!("{:04}{:02}{:02}-{:02}{:02}{:02}", tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday, tm.tm_hour, tm.tm_min, tm.tm_sec)
}

/// Config file path: `$LUNEO_CONFIG`, else `$XDG_CONFIG_HOME/luneo/luneo.toml`.
pub fn path() -> PathBuf {
    if let Some(p) = std::env::var_os("LUNEO_CONFIG") {
        return PathBuf::from(p);
    }
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    base.join("luneo").join("luneo.toml")
}

/// Reads the file; a missing file is an empty config.
pub fn read(path: &Path) -> Result<String, String> {
    match std::fs::read_to_string(path) {
        Ok(s) => Ok(s),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// Whether `[idle.ac]` / `[idle.battery]` hold `hibernate_after_s` (a second, cheap parse: the
/// typed config fills in defaults and can't tell).
fn hibernate_written(text: &str) -> [bool; 2] {
    let Ok(t) = toml::from_str::<toml::Table>(text) else { return [false; 2] };
    let idle = t.get("idle").and_then(|v| v.as_table());
    ["ac", "battery"].map(|s| idle.and_then(|i| i.get(s)).and_then(|v| v.as_table()).is_some_and(|x| x.contains_key("hibernate_after_s")))
}

/// Writes atomically (temp file + rename in the same directory). A symlink (dotfiles) is written
/// through: the temp file goes next to its target, the link stays a link.
pub fn write(path: &Path, text: &str) -> Result<(), String> {
    let target = link_target(path)?;
    let linked = target != path;
    let path = target.as_path();
    let dir = path.parent().ok_or("config path has no directory")?;
    // Only the caller's own path gets its directory created, never a link target's.
    if !linked {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let tmp = tmp_path(path);
    let res = std::fs::write(&tmp, text)
        .map_err(|e| format!("{}: {e}", tmp.display()))
        .and_then(|()| std::fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display())));
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res
}

/// A temp file next to `path` that no other writer uses (pid + counter), so cleaning up after a
/// failure only ever removes this writer's own file.
pub fn tmp_path(path: &Path) -> PathBuf {
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("luneo.toml");
    path.with_file_name(format!(".{name}.{}.{n}.tmp", std::process::id()))
}

/// The file a path finally names: symlinks followed. A path that doesn't exist is itself; a
/// dangling or cyclic symlink is an error (writing would create a file somewhere unexpected).
fn link_target(path: &Path) -> Result<PathBuf, String> {
    let mut p = path.to_path_buf();
    for _ in 0..40 {
        let meta = match std::fs::symlink_metadata(&p) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && p == path => return Ok(p),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(format!("{}: the symlink points to {}, which doesn't exist", path.display(), p.display()));
            }
            Err(e) => return Err(format!("{}: {e}", p.display())),
        };
        if !meta.file_type().is_symlink() {
            return Ok(p);
        }
        let to = std::fs::read_link(&p).map_err(|e| format!("{}: {e}", p.display()))?;
        p = if to.is_absolute() { to } else { p.parent().map_or(to.clone(), |d| d.join(&to)) };
    }
    Err(format!("{}: too many levels of symlinks", path.display()))
}

/// Sets (`Some`) or removes (`None`) the dotted `key` in `text`, keeping everything else.
/// Returns the new text and the value the file had before (None: key was absent).
pub fn edit(text: &str, key: &str, value: Option<&Json>) -> Result<(String, Option<Json>), String> {
    edit_slot(text, key, value, None).map(|e| (e.text, e.old))
}

/// The result of [`edit_slot`].
pub struct Edited {
    pub text: String,
    /// The value the file had before (None: key was absent).
    pub old: Option<Json>,
    /// Where and how the old value was written (position, comments, spelling, the tables its
    /// removal pruned): handed back to `edit_slot` with `old`, it puts the file back byte for
    /// byte. None when the key was absent (removing the new key is exact already).
    pub slot: Option<Json>,
}

/// [`edit`] that also returns the old entry's slot, and takes one: a `slot` from an earlier edit
/// of the same key restores that entry exactly (where it was, with its comments) as long as
/// it still holds `value` and its place is free; otherwise the edit is a plain one.
pub fn edit_slot(text: &str, key: &str, value: Option<&Json>, slot: Option<&Json>) -> Result<Edited, String> {
    let mut doc: DocumentMut = text.parse().map_err(|e: toml_edit::TomlError| e.to_string())?;
    let parts: Vec<&str> = key.split('.').collect();
    if parts.iter().any(|p| p.is_empty()) {
        return Err(format!("invalid key {key:?}"));
    }
    if let (Some(v), Some(slot)) = (value, slot) {
        let old = item_at(doc.as_item(), &parts).and_then(item_json);
        let redo = make_slot(doc.as_item(), &parts, false);
        let mut restored = doc.clone();
        if restore_slot(&mut restored, &parts, v, slot).is_some() {
            // Read back what would be written: the key holds the value and the rest of the file
            // says what it said before (else a plain edit).
            let text = restored.to_string();
            if restored_ok(&doc, &text, &parts, v) {
                return Ok(Edited { text, slot: old.as_ref().and(redo), old });
            }
        }
    }
    let new_slot = make_slot(doc.as_item(), &parts, value.is_none());
    let (last, parents) = parts.split_last().expect("non-empty");
    let mut item: &mut Item = doc.as_item_mut();
    for p in parents {
        if value.is_none() && item.get(p).is_none() {
            return Ok(Edited { text: text.to_string(), old: None, slot: None }); // nothing to remove
        }
        if item.get(p).is_none() {
            item.as_table_like_mut()
                .ok_or_else(|| format!("{key}: {p} is not a table"))?
                .insert(p, Item::Table({
                    // Implicit: a table holding only subtables gets no header of its own.
                    let mut t = toml_edit::Table::new();
                    t.set_implicit(true);
                    t
                }));
        }
        item = item.get_mut(p).expect("just ensured");
        if !item.is_table_like() {
            return Err(format!("{key}: {p} is not a table"));
        }
    }
    let table = item.as_table_like_mut().expect("checked");
    // Tables too (`[ai.providers.x]`): their undo must bring the whole table back.
    let old = table.get(last).and_then(item_json);
    match value {
        Some(v) => {
            let mut new = from_json(v)?;
            // Keep the spacing and trailing comment of the value being replaced.
            if let Some(old) = table.get(last).and_then(|i| i.as_value()) {
                *new.decor_mut() = old.decor().clone();
            }
            table.insert(last, Item::Value(new));
        }
        None => {
            table.remove(last);
            // Drop the tables the removal left empty, deepest first.
            for depth in (1..=parents.len()).rev() {
                let (name, path) = parents[..depth].split_last().expect("depth >= 1");
                let mut it: &mut Item = doc.as_item_mut();
                for p in path {
                    it = it.get_mut(p).expect("walked before");
                }
                let tl = it.as_table_like_mut().expect("walked before");
                if tl.get(name).and_then(|i| i.as_table_like()).is_some_and(|t| t.is_empty()) {
                    tl.remove(name);
                }
            }
        }
    }
    let slot = if old.is_some() { new_slot } else { None };
    Ok(Edited { text: doc.to_string(), old, slot })
}

/// A restored text parses, holds `value` at `parts`, and apart from that key says what `before`
/// said (compared as data: the slot may only change formatting and place).
fn restored_ok(before: &DocumentMut, text: &str, parts: &[&str], value: &Json) -> bool {
    let Ok(after) = text.parse::<DocumentMut>() else { return false };
    if item_at(after.as_item(), parts).and_then(item_json).as_ref() != Some(value) {
        return false;
    }
    let strip = |doc: &DocumentMut| {
        let mut j = item_json(doc.as_item()).unwrap_or(Json::Null);
        remove_json(&mut j, parts);
        j
    };
    strip(before) == strip(&after)
}

/// Removes the dotted path from a JSON tree and the objects that removal leaves empty.
fn remove_json(j: &mut Json, parts: &[&str]) {
    let Some((first, rest)) = parts.split_first() else { return };
    let Some(map) = j.as_object_mut() else { return };
    if rest.is_empty() {
        map.remove(*first);
        return;
    }
    if let Some(child) = map.get_mut(*first) {
        remove_json(child, rest);
        if child.as_object().is_some_and(|m| m.is_empty()) {
            map.remove(*first);
        }
    }
}

fn item_at<'a>(mut item: &'a Item, path: &[&str]) -> Option<&'a Item> {
    for p in path {
        item = item.as_table_like()?.get(p)?;
    }
    Some(item)
}

fn item_at_mut<'a>(mut item: &'a mut Item, path: &[&str]) -> Option<&'a mut Item> {
    for p in path {
        item = item.as_table_like_mut()?.get_mut(p)?;
    }
    Some(item)
}

/// The slot of the entry at `parts`: the outermost entry an edit replaces or (`removing`)
/// takes away together with the tables it leaves empty, as TOML text with its comments, its
/// index among its parent's entries and the document positions of its tables.
fn make_slot(root: &Item, parts: &[&str], removing: bool) -> Option<Json> {
    item_at(root, parts)?;
    let mut depth = parts.len();
    // A removal also prunes each parent it leaves empty, deepest first.
    while removing && depth > 1 && item_at(root, &parts[..depth - 1])?.as_table_like()?.len() == 1 {
        depth -= 1;
    }
    let (name, parent_path) = parts[..depth].split_last()?;
    let parent = item_at(root, parent_path)?.as_table_like()?;
    let index = parent.iter().position(|(k, _)| k == *name)?;
    let (k, item) = parent.get_key_value(name)?;
    let mut frag = DocumentMut::new();
    frag.as_table_mut().insert_formatted(k, item.clone());
    // Each header of the entry with the number of other headers shown before it (positions
    // are renumbered when the file is read again, so they can't be kept as they are).
    let base: Vec<String> = parts[..depth].iter().map(|p| p.to_string()).collect();
    let mut own = Vec::new();
    table_paths(item, &mut Vec::new(), &mut own);
    let order = table_order(root);
    let positions: Vec<Json> = own
        .iter()
        .filter_map(|rel| {
            let abs = [base.clone(), rel.clone()].concat();
            let at = order.iter().position(|p| *p == abs)?;
            let before = order[..at].iter().filter(|p| !p.starts_with(&base)).count();
            Some(serde_json::json!([rel, before]))
        })
        .collect();
    Some(serde_json::json!({
        "path": parts[..depth],
        "index": index,
        "toml": frag.to_string(),
        "positions": positions,
    }))
}

/// The paths (keys; an array of tables adds the entry's index) of the header tables in `item`,
/// `item` itself included.
fn table_paths(item: &Item, path: &mut Vec<String>, out: &mut Vec<Vec<String>>) {
    let table = |t: &toml_edit::Table, path: &mut Vec<String>, out: &mut Vec<Vec<String>>| {
        if !t.is_dotted() {
            out.push(path.clone());
        }
        for (k, v) in t.iter() {
            path.push(k.to_string());
            table_paths(v, path, out);
            path.pop();
        }
    };
    match item {
        Item::Table(t) => table(t, path, out),
        Item::ArrayOfTables(a) => {
            for (i, t) in a.iter().enumerate() {
                path.push(i.to_string());
                table(t, path, out);
                path.pop();
            }
        }
        _ => {}
    }
}

/// The header tables of a document in the order they are written (as toml_edit's Display
/// orders them: by position, a table without one right after the one before it).
fn table_order(root: &Item) -> Vec<Vec<String>> {
    let mut paths = Vec::new();
    table_paths(root, &mut Vec::new(), &mut paths);
    let mut last = 0;
    let mut keyed: Vec<(isize, Vec<String>)> = paths
        .into_iter()
        .filter(|p| !p.is_empty())
        .map(|p| {
            if let Some(pos) = table_at(root, &p).and_then(toml_edit::Table::position) {
                last = pos;
            }
            (last, p)
        })
        .collect();
    keyed.sort_by_key(|(pos, _)| *pos);
    keyed.into_iter().map(|(_, p)| p).collect()
}

fn table_at<'a>(item: &'a Item, path: &[String]) -> Option<&'a toml_edit::Table> {
    let Some((p, rest)) = path.split_first() else { return item.as_table() };
    match item {
        Item::ArrayOfTables(a) => {
            let t = a.get(p.parse().ok()?)?;
            let Some((q, rest)) = rest.split_first() else { return Some(t) };
            table_at(t.get(q)?, rest)
        }
        other => table_at(other.as_table_like()?.get(p)?, rest),
    }
}

fn table_at_mut<'a>(item: &'a mut Item, path: &[String]) -> Option<&'a mut toml_edit::Table> {
    let Some((p, rest)) = path.split_first() else { return item.as_table_mut() };
    match item {
        Item::ArrayOfTables(a) => {
            let t = a.get_mut(p.parse().ok()?)?;
            let Some((q, rest)) = rest.split_first() else { return Some(t) };
            table_at_mut(t.get_mut(q)?, rest)
        }
        other => table_at_mut(other.as_table_like_mut()?.get_mut(p)?, rest),
    }
}

/// Puts a slot's entry back when it still holds `value` at `parts` and its place is free (or,
/// for the key itself, holds a value to replace). None: the slot doesn't fit, nothing changed.
fn restore_slot(doc: &mut DocumentMut, parts: &[&str], value: &Json, slot: &Json) -> Option<()> {
    let path: Vec<&str> = slot.get("path")?.as_array()?.iter().map(|p| p.as_str()).collect::<Option<_>>()?;
    if path.is_empty() || path.len() > parts.len() || path != parts[..path.len()] {
        return None;
    }
    let frag: DocumentMut = slot.get("toml")?.as_str()?.parse().ok()?;
    let (name, parent_path) = path.split_last()?;
    let (key, item) = frag.as_table().get_key_value(name)?;
    let (key, item) = (key.clone(), item.clone());
    // The entry must hold the value and nothing else (the pruned tables only the way to it): a
    // slot changes where and how the value is written, never what the file says.
    let want = parts[path.len()..].iter().rev().fold(value.clone(), |v, k| serde_json::json!({ *k: v }));
    if item_json(&item).as_ref() != Some(&want) {
        return None;
    }
    let mut own: Vec<(Vec<String>, usize)> = Vec::new();
    for p in slot.get("positions")?.as_array()? {
        own.push((serde_json::from_value(p.get(0)?.clone()).ok()?, p.get(1)?.as_u64()? as usize));
    }
    let base: Vec<String> = path.iter().map(|p| p.to_string()).collect();
    let mut order: Vec<Vec<String>> = table_order(doc.as_item()).into_iter().filter(|p| !p.starts_with(&base)).collect();
    let parent = item_at_mut(doc.as_item_mut(), parent_path)?;
    let existing = parent.as_table_like()?.contains_key(name).then_some(());
    if existing.is_some() && path.len() != parts.len() {
        return None; // a pruned table is back (keys added under it): a plain edit
    }
    let index = slot.get("index")?.as_u64()? as usize;
    match parent {
        Item::Table(t) => {
            // In place when it is there, else at the end and the later ones moved after it.
            let later: Vec<String> =
                if existing.is_some() { Vec::new() } else { t.iter().skip(index).map(|(k, _)| k.to_string()).collect() };
            t.insert_formatted(&key, item);
            for k in later {
                let (k, v) = t.remove_entry(&k)?;
                t.insert_formatted(&k, v);
            }
        }
        Item::Value(toml_edit::Value::InlineTable(t)) => {
            let v = item.into_value().ok()?;
            let later: Vec<String> =
                if existing.is_some() { Vec::new() } else { t.iter().skip(index).map(|(k, _)| k.to_string()).collect() };
            t.insert_formatted(&key, v);
            for k in later {
                let (k, v) = t.remove_entry(&k)?;
                t.insert_formatted(&k, v);
            }
        }
        _ => return None,
    }
    // Number the headers again with the entry's ones where they were.
    own.sort_by_key(|(_, before)| *before);
    for (n, (rel, before)) in own.into_iter().enumerate() {
        order.insert((before + n).min(order.len()), [base.clone(), rel].concat());
    }
    for (i, p) in order.iter().enumerate() {
        if let Some(t) = table_at_mut(doc.as_item_mut(), p) {
            t.set_position(Some(i as isize + 1));
        }
    }
    Some(())
}

/// Replaces or removes entries of the top-level array of tables `[[<list>]]` matched by `field`
/// (autostart/cmd): Some(table) replaces the entry in place (or appends it, `field` first), None
/// removes it. Returns the new text and the old entries.
pub fn set_keyed(text: &str, list: &str, field: &str, changes: &[(String, Option<Json>)]) -> Result<(String, Vec<Option<Json>>), String> {
    let mut doc: DocumentMut = text.parse().map_err(|e: toml_edit::TomlError| e.to_string())?;
    let top = doc.as_table_mut();
    if top.get(list).is_none() {
        top.insert(list, Item::ArrayOfTables(toml_edit::ArrayOfTables::new()));
    }
    let arr = top.get_mut(list).and_then(Item::as_array_of_tables_mut).ok_or_else(|| format!("{list} is not an array of tables"))?;
    let mut olds = Vec::new();
    for (key, entry) in changes {
        let pos = arr.iter().position(|t| t.get(field).and_then(Item::as_str) == Some(key.as_str()));
        olds.push(pos.and_then(|i| arr.get(i)).map(|t| {
            Json::Object(t.iter().filter_map(|(k, v)| Some((k.to_string(), item_json(v)?))).collect())
        }));
        let new = match entry {
            Some(Json::Object(m)) => {
                let mut t = toml_edit::Table::new();
                t.insert(field, Item::Value(key.as_str().into()));
                // Conditions right after the key, then the rest.
                if let Some(v) = m.get("match").filter(|v| !v.is_null()) {
                    t.insert("match", Item::Value(from_json(v)?));
                }
                for (k, v) in m.iter().filter(|(k, v)| k.as_str() != field && k.as_str() != "match" && !v.is_null()) {
                    t.insert(k, Item::Value(from_json(v)?));
                }
                Some(t)
            }
            Some(_) => return Err(format!("{list} entry {key} must be a table")),
            None => None,
        };
        match (pos, new) {
            (Some(i), Some(t)) => {
                let old = arr.get_mut(i).expect("position");
                let decor = old.decor().clone();
                *old = t;
                *old.decor_mut() = decor;
            }
            (Some(i), None) => {
                arr.remove(i);
            }
            (None, Some(t)) => arr.push(t),
            (None, None) => {}
        }
    }
    if arr.is_empty() {
        top.remove(list);
    }
    Ok((doc.to_string(), olds))
}

/// Sets (None: removes) the flicker filter of the `[[beam]]` called `name`. Returns the new text and what the entry had.
pub fn set_flicker_filter(text: &str, name: &str, value: Option<luneo_wmconf::Flicker>) -> Result<(String, Option<Json>), String> {
    const KEY: &str = "flicker_filter";
    let mut doc: DocumentMut = text.parse().map_err(|e: toml_edit::TomlError| e.to_string())?;
    let beams = doc.get_mut("beam").and_then(Item::as_array_of_tables_mut);
    let beam = beams.and_then(|b| b.iter_mut().find(|b| b.get("name").and_then(Item::as_str) == Some(name)));
    let beam = beam.ok_or_else(|| format!("no [[beam]] called {name:?}"))?;
    let old = beam.get(KEY).and_then(item_json);
    match value {
        Some(v) => {
            beam[KEY] = Item::Value(from_json(&serde_json::json!(v))?);
        }
        None => drop(beam.remove(KEY)),
    }
    Ok((doc.to_string(), old))
}

/// Replaces the user's `[[bind]]` entries on each key combination (compared normalised, so
/// "super + w" is "SUPER + W"): Some(list) writes those entries where the first old one was (or at
/// the end), None removes them. Entries on the same keys still in `[[hypr.bind]]` (a config the
/// pre-w9 migration hasn't moved) are removed too and count as old entries when `[[bind]]` had
/// none. Returns the new text and the old entries of each change.
/// Entries per key combination (None: none of the user's).
pub type BindEntries = Option<Vec<Json>>;

pub fn set_binds(text: &str, changes: &[(String, BindEntries)]) -> Result<(String, Vec<BindEntries>), String> {
    let mut doc: DocumentMut = text.parse().map_err(|e: toml_edit::TomlError| e.to_string())?;
    let tables_of = |i: Option<&Item>, name: &str| -> Result<Vec<toml_edit::Table>, String> {
        match i {
            None => Ok(Vec::new()),
            Some(i) => Ok(i.as_array_of_tables().ok_or(format!("{name} is not an array of tables"))?.iter().cloned().collect()),
        }
    };
    let mut tables = tables_of(doc.get("bind"), "bind")?;
    let mut legacy = tables_of(doc.get("hypr").and_then(|h| h.get("bind")), "hypr.bind")?;
    let legacy_len = legacy.len();
    let norm = |t: &toml_edit::Table| t.get("keys").and_then(Item::as_str).map(crate::binds::norm_keys);
    // Old entries without their keys: they are keys.bind entries again (its undo).
    let as_json = |t: &toml_edit::Table| {
        Json::Object(t.iter().filter(|(k, _)| *k != "keys").filter_map(|(k, v)| Some((k.to_string(), to_json(v.as_value()?)))).collect())
    };
    let mut olds = Vec::new();
    for (keys, entries) in changes {
        let want = crate::binds::norm_keys(keys);
        if want.is_empty() {
            return Err("keys is empty".into());
        }
        let hits = |ts: &[toml_edit::Table]| -> Vec<usize> { (0..ts.len()).filter(|&i| norm(&ts[i]).as_deref() == Some(want.as_str())).collect() };
        let hit = hits(&tables);
        let old_hit = hits(&legacy);
        let old: Vec<Json> = if hit.is_empty() { old_hit.iter().map(|&i| as_json(&legacy[i])).collect() } else { hit.iter().map(|&i| as_json(&tables[i])).collect() };
        olds.push((!old.is_empty()).then_some(old));
        for &i in old_hit.iter().rev() {
            legacy.remove(i);
        }
        let at = hit.first().copied().unwrap_or(tables.len());
        for &i in hit.iter().rev() {
            tables.remove(i);
        }
        let mut new = Vec::new();
        for e in entries.iter().flatten() {
            let Json::Object(m) = e else { return Err(format!("bind on {keys} must be a table")) };
            let mut t = toml_edit::Table::new();
            t.insert("keys", Item::Value(keys.as_str().into()));
            let order = ["desc", "luneo", "exec", "dsp", "args"];
            for k in order {
                if let Some(v) = m.get(k).filter(|v| !v.is_null()) {
                    t.insert(k, Item::Value(from_json(v)?));
                }
            }
            for (k, v) in m.iter().filter(|(k, v)| k.as_str() != "keys" && !order.contains(&k.as_str()) && !v.is_null()) {
                t.insert(k, Item::Value(from_json(v)?));
            }
            new.push(t);
        }
        for (j, t) in new.into_iter().enumerate() {
            tables.insert(at + j, t);
        }
    }
    let arr = |ts: Vec<toml_edit::Table>| {
        let mut arr = toml_edit::ArrayOfTables::new();
        for t in ts {
            arr.push(t);
        }
        Item::ArrayOfTables(arr)
    };
    if legacy.len() != legacy_len
        && let Some(hypr) = doc.get_mut("hypr").and_then(Item::as_table_like_mut)
    {
        if legacy.is_empty() {
            hypr.remove("bind");
        } else {
            hypr.insert("bind", arr(legacy));
        }
        if hypr.is_empty() {
            doc.as_table_mut().remove("hypr");
        }
    }
    if tables.is_empty() {
        doc.as_table_mut().remove("bind");
    } else {
        // New tables go after every existing one (an array of tables split over the file would
        // otherwise take them in between).
        let mut pos = crate::wmmigrate::last_position(doc.as_table()) + 1;
        let had = doc.get("bind").is_some();
        let mut tables = tables;
        if !had {
            for t in &mut tables {
                t.set_position(Some(pos));
                pos += 1;
            }
        }
        doc.as_table_mut().insert("bind", arr(tables));
    }
    Ok((doc.to_string(), olds))
}

/// Adds (`mute`) or removes a plain mute rule `[[notify.rule]] app = "<app>" mute = true`.
/// Returns the new text (unchanged if there was nothing to do).
pub fn set_mute_rule(text: &str, app: &str, mute: bool) -> Result<String, String> {
    let mut doc: DocumentMut = text.parse().map_err(|e: toml_edit::TomlError| e.to_string())?;
    let is_plain = |t: &toml_edit::Table| {
        t.get("app").and_then(|v| v.as_str()) == Some(app)
            && t.get("mute").and_then(|v| v.as_bool()) == Some(true)
            && t.iter().all(|(k, _)| k == "app" || k == "mute")
    };
    let notify = doc.entry("notify").or_insert(Item::Table(toml_edit::Table::new()));
    let notify = notify.as_table_like_mut().ok_or("notify is not a table")?;
    if notify.get("rule").is_none() {
        if !mute {
            return Ok(text.to_string());
        }
        notify.insert("rule", Item::ArrayOfTables(toml_edit::ArrayOfTables::new()));
    }
    let rules = notify.get_mut("rule").and_then(|i| i.as_array_of_tables_mut()).ok_or("notify.rule is not [[notify.rule]]")?;
    let exists = rules.iter().any(is_plain);
    if mute && !exists {
        let mut t = toml_edit::Table::new();
        t.insert("app", toml_edit::value(app));
        t.insert("mute", toml_edit::value(true));
        rules.push(t);
    } else if !mute && exists {
        rules.retain(|t| !is_plain(t));
    } else {
        return Ok(text.to_string());
    }
    Ok(doc.to_string())
}

pub(crate) fn from_json(v: &Json) -> Result<toml_edit::Value, String> {
    Ok(match v {
        Json::Bool(b) => (*b).into(),
        Json::Number(n) => match n.as_i64() {
            Some(i) => i.into(),
            None => n.as_f64().ok_or("number out of range")?.into(),
        },
        Json::String(s) => s.as_str().into(),
        Json::Array(a) => {
            let mut arr = toml_edit::Array::new();
            for x in a {
                arr.push(from_json(x)?);
            }
            toml_edit::Value::Array(arr)
        }
        Json::Object(m) => {
            let mut t = toml_edit::InlineTable::new();
            for (k, x) in m {
                t.insert(k, from_json(x)?);
            }
            toml_edit::Value::InlineTable(t)
        }
        Json::Null => return Err("value must be a bool, number, string, array or table".into()),
    })
}

/// Any item as JSON: values, tables (also `[a.b]` sections and their subtables) and arrays of tables.
pub(crate) fn item_json(i: &Item) -> Option<Json> {
    match i {
        Item::None => None,
        Item::Value(v) => Some(to_json(v)),
        Item::Table(t) => Some(Json::Object(t.iter().filter_map(|(k, v)| Some((k.to_string(), item_json(v)?))).collect())),
        Item::ArrayOfTables(a) => Some(Json::Array(
            a.iter().map(|t| Json::Object(t.iter().filter_map(|(k, v)| Some((k.to_string(), item_json(v)?))).collect())).collect(),
        )),
    }
}

fn to_json(v: &toml_edit::Value) -> Json {
    match v {
        toml_edit::Value::Boolean(b) => Json::Bool(*b.value()),
        toml_edit::Value::Integer(i) => Json::from(*i.value()),
        toml_edit::Value::Float(f) => Json::from(*f.value()),
        toml_edit::Value::String(s) => Json::String(s.value().clone()),
        toml_edit::Value::Array(a) => Json::Array(a.iter().map(to_json).collect()),
        toml_edit::Value::InlineTable(t) => Json::Object(t.iter().map(|(k, v)| (k.to_string(), to_json(v))).collect()),
        other => Json::String(other.to_string().trim().to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_times_and_legacy_fields() {
        let c = Config::parse("[idle]\nlock_after_s = 1200\nsuspend_after_s = 0\n").expect("legacy");
        assert_eq!((c.idle.ac.lock_after_s, c.idle.battery.lock_after_s), (1200, 1200));
        assert_eq!((c.idle.ac.suspend_after_s, c.idle.battery.suspend_after_s), (0, 0));
        assert_eq!(c.idle.ac.saver_after_s, IdleTimes::AC.saver_after_s);
        let c = Config::parse("[idle.battery]\nsaver_after_s = 60\n[screensaver]\nchaos = 90\n").expect("new");
        assert_eq!((c.idle.battery.saver_after_s, c.idle.battery.lock_after_s), (60, IdleTimes::BATTERY.lock_after_s));
        assert_eq!(c.screensaver.chaos, 90);
        assert!(Config::parse("[idle.ac]\nlock_after_s = 10\n").is_err());
    }

    #[test]
    fn edit_keeps_comments_and_reports_old_value() {
        let text = "# mine\n[osd]\ntimeout_ms = 2000 # long\n";
        let (new, old) = edit(text, "osd.timeout_ms", Some(&Json::from(900))).unwrap();
        assert_eq!(old, Some(Json::from(2000)));
        assert!(new.starts_with("# mine\n[osd]\ntimeout_ms = 900 # long\n"), "{new}");
        let (new, old) = edit(&new, "theme.name", Some(&Json::from("glass"))).unwrap();
        assert_eq!(old, None);
        assert!(new.contains("[theme]\nname = \"glass\""), "{new}");
        let (new, old) = edit(&new, "theme.name", None).unwrap();
        assert_eq!(old, Some(Json::from("glass")));
        assert!(!new.contains("glass"));
        Config::parse(&new).unwrap();
    }

    #[test]
    fn unset_of_a_table_reports_it_whole() {
        let text = "[ai.providers.spark]\nurl = \"http://x\"\nmodel = \"m\"\n[ai.providers.spark.extra]\nk = 1\n";
        let (new, old) = edit(text, "ai.providers.spark", None).unwrap();
        assert!(!new.contains("spark"), "{new}");
        let old = old.expect("the table");
        assert_eq!(old["url"], "http://x");
        assert_eq!(old["extra"]["k"], 1);
        // Undo puts it back (inline is fine: same values).
        let (back, _) = edit(&new, "ai.providers.spark", Some(&old)).unwrap();
        let c: toml::Value = toml::from_str(&back).unwrap();
        assert_eq!(c["ai"]["providers"]["spark"]["extra"]["k"].as_integer(), Some(1));
    }

    /// An unset and its undo (config.set with the old value and slot) give the file back byte for byte.
    fn unset_undo(text: &str, key: &str) {
        let e = edit_slot(text, key, None, None).unwrap();
        assert_ne!(e.text, text, "{key} was there");
        let (old, slot) = (e.old.expect("old value"), e.slot.expect("slot"));
        let back = edit_slot(&e.text, key, Some(&old), Some(&slot)).unwrap();
        assert_eq!(back.text, text, "unset+undo of {key}");
        assert_eq!(back.old, None);
        // Through the journal: the slot survives JSON.
        let slot: Json = serde_json::from_str(&slot.to_string()).unwrap();
        assert_eq!(edit_slot(&e.text, key, Some(&old), Some(&slot)).unwrap().text, text);
    }

    /// A set and its undo give the file back byte for byte (unset for a new key, set with slot
    /// for one that was there).
    fn set_undo(text: &str, key: &str, value: Json) {
        let e = edit_slot(text, key, Some(&value), None).unwrap();
        let back = match (e.old, e.slot) {
            (Some(old), Some(slot)) => edit_slot(&e.text, key, Some(&old), Some(&slot)).unwrap(),
            (None, None) => edit_slot(&e.text, key, None, None).unwrap(),
            other => panic!("old and slot go together: {other:?}"),
        };
        assert_eq!(back.text, text, "set+undo of {key}");
    }

    const COMMENTED: &str = "# luneo\n\n[osd]\n# how long\ntimeout_ms = 2000 # ms\nstyle = 'pill'\n\n\
        # the theme\n[theme]  # header\nname = \"glass\"\n\n[theme.overrides]\naccent = \"#ff8800\"\n\n\
        [input]\nkb = { layout = \"de\" ,  variant = 'nodeadkeys', options = \"\" } # inline\n\
        hex = 0x10\nlist = [ 1, 2,\n  3 ]\n\n# end\n[z]\nlast = true\n# trailing\n";

    #[test]
    fn unset_undo_is_byte_identical() {
        Config::parse(COMMENTED).ok();
        for key in [
            "osd.timeout_ms",
            "osd.style",
            "theme.name",
            "theme.overrides.accent",
            "theme.overrides",
            "theme",
            "input.kb.layout",
            "input.kb.variant",
            "input.kb.options",
            "input.kb",
            "input.hex",
            "input.list",
            "z.last",
            "z",
        ] {
            unset_undo(COMMENTED, key);
        }
        // Root keys, dotted keys, arrays of tables, a table whose subtable sits after another one.
        unset_undo("a = 1\n# b\nb = 2\nc = 3\n", "a");
        unset_undo("a = 1\n# b\nb = 2\nc = 3\n", "b");
        unset_undo("hypr.input.kb_layout = \"de\" # mine\nx = 1\n", "hypr.input.kb_layout");
        unset_undo("[a]\nx = 1\n[b]\ny = 2\n[a.sub]\nz = 3\n\n# c\n[c]\n", "a");
        unset_undo("[a]\nx = 1\n[b]\ny = 2\n[a.sub]\nz = 3\n\n# c\n[c]\n", "a.sub.z");
        let aot = "[hypr]\nx = 1\n# rules\n[[hypr.exec]]\ncmd = \"a\"\n[[hypr.exec]]\ncmd = \"b\" # two\n[other]\nk = 1\n";
        unset_undo(aot, "hypr.exec");
        unset_undo("[ai.providers.spark]\nurl = \"http://x\"\nmodel = \"m\"\n[ai.providers.spark.extra]\nk = 1\n[ai]\nprovider = \"spark\"\n", "ai.providers.spark");
    }

    #[test]
    fn set_undo_is_byte_identical() {
        set_undo(COMMENTED, "osd.timeout_ms", Json::from(900));
        set_undo(COMMENTED, "osd.new_key", Json::from(true));
        set_undo(COMMENTED, "theme.overrides.bg", Json::from("#000000"));
        set_undo(COMMENTED, "input.kb.layout", Json::from("us"));
        set_undo(COMMENTED, "input.kb.model", Json::from("pc105"));
        set_undo(COMMENTED, "input.hex", Json::from(17));
        set_undo(COMMENTED, "input.list", serde_json::json!([4]));
        set_undo(COMMENTED, "brand.new.table", Json::from(1));
        set_undo(COMMENTED, "theme", serde_json::json!({ "name": "ember" }));
        set_undo("", "a.b", Json::from(1));
    }

    #[test]
    fn a_stale_slot_is_a_plain_edit() {
        let text = "[osd]\ntimeout_ms = 2000\nstyle = \"pill\"\n";
        let e = edit_slot(text, "osd.timeout_ms", None, None).unwrap();
        let slot = e.slot.unwrap();
        // Another value than the slot holds: written plainly, at the end.
        let t = edit_slot(&e.text, "osd.timeout_ms", Some(&Json::from(5)), Some(&slot)).unwrap().text;
        assert_eq!(t, "[osd]\nstyle = \"pill\"\ntimeout_ms = 5\n");
        // The whole table went and came back with another key: the slot's table doesn't fit.
        let e = edit_slot("[osd]\nx = 1\n", "osd.x", None, None).unwrap();
        let (slot, old) = (e.slot.unwrap(), e.old.unwrap());
        let t = edit_slot(&e.text, "osd.y", Some(&Json::from(2)), None).unwrap().text;
        let t = edit_slot(&t, "osd.x", Some(&old), Some(&slot)).unwrap().text;
        assert_eq!(t, "[osd]\ny = 2\nx = 1\n");
        // Headers added meanwhile don't move it: it comes back between the same neighbours.
        let text = "[a]\nx = 1\n\n# t\n[t]\ny = 2\n[t.sub]\nz = 3\n[b]\nw = 4\n";
        let e = edit_slot(text, "t", None, None).unwrap();
        let t = edit_slot(&e.text, "c.k", Some(&Json::from(5)), None).unwrap().text;
        let t = edit_slot(&t, "t", Some(&e.old.unwrap()), Some(&e.slot.unwrap())).unwrap().text;
        assert_eq!(t, format!("{text}\n[c]\nk = 5\n"));
        unset_undo(text, "a");
        // A slot whose entry holds more than the value (made by hand) is a plain edit.
        let forged = serde_json::json!({ "path": ["osd"], "index": 0, "toml": "[osd]\nx = 1\nevil = 2\n", "positions": [] });
        let t = edit_slot("", "osd.x", Some(&Json::from(1)), Some(&forged)).unwrap().text;
        assert_eq!(t, "[osd]\nx = 1\n");
        // The read-back check: the rest of the file must say what it said before.
        let doc: DocumentMut = "[osd]\nx = 1\n".parse().unwrap();
        assert!(restored_ok(&doc, "[osd]\nx = 1\ny = 2\n", &["osd", "y"], &Json::from(2)));
        assert!(!restored_ok(&doc, "[osd]\ny = 2\n", &["osd", "y"], &Json::from(2)));
        assert!(!restored_ok(&doc, "[osd]\nx = 1\ny = 2\nz = 3\n", &["osd", "y"], &Json::from(2)));
        assert!(!restored_ok(&doc, "[osd]\nx = 1\ny = 3\n", &["osd", "y"], &Json::from(2)));
        // A slot for another key is ignored.
        let t = edit_slot("", "osd.z", Some(&old), Some(&slot)).unwrap().text;
        assert_eq!(t, "[osd]\nz = 1\n");
    }

    /// Every top-level section, classified: a new one must be added here (and to
    /// STARTS_PROGRAMS when a value of it can start a program or run a command).
    const SECTIONS: &[(&str, &str)] = &[
        ("theme", "names and colours"),
        ("background", "the luneo surface's crossfade"),
        ("osd", "look and timing"),
        ("panel", "look and behaviour"),
        ("palette", "look and behaviour"),
        ("ai", "providers: ai.providers runs a CLI (starts programs); the rest redirects data (sensitive in ai::mcp)"),
        ("notify", "rules hide/mute (sensitive in ai::mcp), no commands"),
        ("idle", "times"),
        ("screensaver", "look"),
        ("polkit", "on/off of luneo's agent"),
        ("clipboard", "history on/off"),
        ("display", "nightlight, brightness"),
        ("capture", "folders, codecs, a webcam name"),
        ("desktop", "desktop.terminal starts programs"),
        ("agents", "toasts (sensitive in ai::mcp)"),
        ("power", "profile names"),
        ("games", "game mode switches and a power profile name"),
        ("crash", "toasts"),
        ("files", "search folders"),
        ("drives", "automount"),
        ("corners", "panel modes only (CornersCfg)"),
        ("focus", "look"),
        ("render", "luneo-wm's renderer name"),
        ("dictation", "endpoint redirects audio (sensitive in ai::mcp)"),
        ("podcasts", "notifications and how often to look: no paths, no addresses"),
        ("whatsapp", "the linked device (sensitive in ai::mcp)"),
        ("updates", "check interval; never runs pacman on its own"),
        ("stream", "the Moonlight host: devices control the desktop (sensitive in ai::mcp)"),
        ("template", "reload: a shell command"),
        ("hypr", "the former Hyprland config (ignored, kept for the migrations)"),
        ("bind", "key binds: exec and luneo run commands"),
        ("autostart", "commands run at login"),
        ("env", "variables for every started program"),
        ("output", "luneo-wm monitors"),
        ("input", "luneo-wm keyboard and pointer"),
        ("look", "luneo-wm look"),
        ("beam", "TV sets in the network: get a screen and sound (sensitive in ai::mcp)"),
        ("window_rule", "luneo-wm rules: match, workspace, output, fullscreen, floating, size; no commands"),
    ];

    #[test]
    fn every_section_is_classified() {
        let j = serde_json::to_value(Config::default()).unwrap();
        let have: std::collections::BTreeSet<&str> = j.as_object().unwrap().keys().map(String::as_str).collect();
        let known: std::collections::BTreeSet<&str> = SECTIONS.iter().map(|(k, _)| *k).collect();
        assert_eq!(have, known, "a section was added or removed: classify it in SECTIONS (and STARTS_PROGRAMS)");
        for p in STARTS_PROGRAMS {
            assert!(known.contains(p.split('.').next().unwrap()), "{p}");
        }
    }

    /// Free-form leaves of the config schema: (path, kind) with `*` for a map entry and `[]` for a
    /// list item; kind "string" (free text) or "any" (free-form value: a table of anything).
    /// Fixed-choice strings (enums), numbers and bools are left out: they can't name a program.
    fn free_leaves() -> Vec<(String, &'static str)> {
        fn walk(s: &Json, defs: &Json, path: &str, out: &mut Vec<(String, &'static str)>, depth: usize) {
            assert!(depth < 40, "schema too deep at {path}");
            let join = |k: &str| if path.is_empty() { k.to_string() } else { format!("{path}.{k}") };
            if let Some(r) = s.get("$ref").and_then(Json::as_str) {
                let name = r.rsplit('/').next().unwrap();
                return walk(&defs[name], defs, path, out, depth + 1);
            }
            if s == &Json::Bool(true) || s.as_object().is_some_and(|m| m.is_empty()) {
                return out.push((path.to_string(), "any"));
            }
            for k in ["anyOf", "oneOf", "allOf"] {
                for sub in s.get(k).and_then(Json::as_array).into_iter().flatten() {
                    walk(sub, defs, path, out, depth + 1);
                }
            }
            if let Some(props) = s.get("properties").and_then(Json::as_object) {
                for (k, v) in props {
                    walk(v, defs, &join(k), out, depth + 1);
                }
            }
            if let Some(ap) = s.get("additionalProperties").filter(|a| **a != Json::Bool(false)) {
                walk(ap, defs, &join("*"), out, depth + 1);
            }
            if let Some(items) = s.get("items") {
                walk(items, defs, &format!("{path}[]"), out, depth + 1);
            }
            let types: Vec<&str> = match s.get("type") {
                Some(Json::String(t)) => vec![t.as_str()],
                Some(Json::Array(a)) => a.iter().filter_map(Json::as_str).collect(),
                _ => vec![],
            };
            if types.contains(&"string") && s.get("enum").is_none() && s.get("const").is_none() {
                out.push((path.to_string(), "string"));
            }
        }
        let schema = schemars::schema_for!(Config);
        let root = schema.as_value();
        let mut out = Vec::new();
        walk(root, &root["$defs"], "", &mut out, 0);
        out.sort();
        out.dedup();
        out
    }

    /// Every free-form leaf of the config (from its JSON schema, so nested types, lists and
    /// luneo-wm's sections included), reviewed by full path: `true` = it can start a program or
    /// run a command (must be covered by STARTS_PROGRAMS), `false` = data, with why not.
    const REVIEWED: &[(&str, bool, &str)] = &[
        ("look.layout", false, "a layout name (wmconf checks it)"),
        ("look.fullscreen", false, "pseudo or real (wmconf checks it)"),
        ("look.single", false, "an aspect ratio or off (wmconf checks it)"),
        ("look.header", false, "unfocused, hidden or always (wmconf checks it)"),
        ("render.backend", false, "auto, gles or pixman (checked)"),
        ("ai.chats", false, "a mode name; ai is sensitive in ai::mcp anyway"),
        ("ai.digest", false, "a mode name"),
        ("ai.language", false, "a language code"),
        ("ai.mode", false, "a mode name"),
        ("ai.phone", false, "a mode name; phone control is sensitive in ai::mcp"),
        ("ai.provider", false, "the name of an [ai.providers] entry"),
        ("ai.providers.*.command", true, "the CLI the claude-code provider runs"),
        ("ai.providers.*.effort", true, "under ai.providers (covered as a whole)"),
        ("ai.providers.*.model", true, "under ai.providers (covered as a whole)"),
        ("ai.providers.*.type", true, "under ai.providers: claude-code runs a CLI"),
        ("ai.providers.*.url", true, "under ai.providers (covered as a whole)"),
        ("capture.dir", false, "a folder screenshots are written to"),
        ("capture.ocr_languages", false, "tesseract language codes"),
        ("capture.video_codec", false, "h264 | h265"),
        ("capture.video_dir", false, "a folder recordings are written to"),
        ("capture.video_encoder", false, "auto | vulkan | vaapi | x264"),
        ("capture.video_quality", false, "low … near-lossless"),
        ("capture.webcam", false, "auto | off | a device path or name, only opened as a camera"),
        ("corners.bottom_left", false, "off | panel | a panel mode"),
        ("corners.bottom_right", false, "off | panel | a panel mode"),
        ("corners.top_left", false, "off | panel | a panel mode"),
        ("corners.top_right", false, "off | panel | a panel mode"),
        ("desktop.lid_docked", false, "a lid policy name"),
        ("desktop.pip_corner", false, "a corner name"),
        ("desktop.terminal", true, "the program luneo runs for shells and terminal apps"),
        ("dictation.endpoint", false, "where audio goes (sensitive in ai::mcp)"),
        ("dictation.language", false, "a language code"),
        ("dictation.model", false, "a model name"),
        ("dictation.replace.*", false, "text typed instead of a spoken word"),
        ("files.roots[]", false, "folders searched by name"),
        ("hypr.*", true, "the former Hyprland config (ignored, kept for the migrations)"),
        ("agents.project_root", false, "a folder; new agent sessions open only when the user starts one"),
        ("bind[].*", true, "key binds: exec runs a shell command, luneo a luneo command"),
        ("autostart[].*", true, "commands run at login"),
        ("env.*", true, "variables for every started program"),
        ("input.kb_layout", false, "XKB names"),
        ("input.kb_model", false, "XKB names"),
        ("input.kb_options", false, "XKB names"),
        ("input.kb_variant", false, "XKB names"),
        ("notify.click", false, "open | open_remove"),
        ("notify.right_click", false, "dismiss | menu | nothing"),
        ("notify.rule[].app", false, "a glob"),
        ("notify.rule[].summary", false, "a glob"),
        ("notify.rule[].triage", false, "need | later | quiet"),
        ("notify.rule[].urgency", false, "low | normal | critical"),
        ("notify.sound_critical_file", false, "a sound file, only played"),
        ("notify.sound_file", false, "a sound file, only played"),
        ("output[].mode", false, "WxH@Hz"),
        ("output[].mirror", false, "a connector or desc: of the monitor shown"),
        ("output[].name", false, "a connector or desc:"),
        ("output[].position", false, "XxY"),
        ("palette.web_search", false, "an http(s) URL template (checked at parse); searches go there (sensitive in ai::mcp)"),
        ("panel.vpn_devices[]", false, "network device names"),
        ("power.profile_ac", false, "a power profile name"),
        ("games.power_profile", false, "a power profile name"),
        ("power.profile_battery", false, "a power profile name"),
        ("template[].dest", true, "a file luneo writes (the template section runs reload)"),
        ("template[].reload", true, "a shell command"),
        ("template[].src", true, "a template file (the template section runs reload)"),
        ("theme.icon_theme", false, "an icon theme name"),
        ("theme.name", false, "a theme name"),
        ("theme.overrides.*", false, "colour tokens, checked as #rrggbb at parse"),
        ("whatsapp.control_word", false, "a word (whatsapp is sensitive in ai::mcp)"),
        ("beam[].name", false, "letters, digits, - _ . (wmconf checks it)"),
        ("beam[].address", false, "host or IP: gets a screen and sound (sensitive in ai::mcp)"),
        ("beam[].mode", false, "a mode's name (luneo-wm checks it)"),
        ("window_rule[].workspace", false, "a workspace name or 1-9"),
        ("window_rule[].match.app_id", false, "a regex"),
        ("window_rule[].match.title", false, "a regex"),
        ("window_rule[].name", false, "the rule's name"),
        ("window_rule[].output", false, "an [[output]] name"),
        ("window_rule[].size", false, "WxH"),
    ];

    /// A schema path as a config key (`ai.providers.*.command` → `ai.providers.x.command`).
    fn as_key(path: &str) -> String {
        path.replace("[]", "").replace('*', "x")
    }

    #[test]
    fn every_free_field_is_reviewed() {
        let leaves = free_leaves();
        assert!(leaves.iter().any(|(p, _)| p == "template[].reload"), "the schema walk reaches list items");
        assert!(leaves.iter().any(|(p, _)| p == "window_rule[].match.title"), "and luneo-wm's sections");
        for (path, kind) in &leaves {
            let Some((_, program, _)) = REVIEWED.iter().find(|(p, ..)| p == path) else {
                panic!("config field `{path}` ({kind}) is new: review it in REVIEWED (and STARTS_PROGRAMS if it can start a program)")
            };
            assert_eq!(*program, starts_programs(&as_key(path)), "{path}: REVIEWED and STARTS_PROGRAMS disagree");
        }
        for (path, ..) in REVIEWED {
            assert!(leaves.iter().any(|(p, _)| p == path), "REVIEWED lists `{path}`, which the schema no longer has");
        }
    }

    #[test]
    fn program_keys_and_their_parents() {
        for k in ["hypr", "hypr.workspace_rule", "hypr.exec", "template", "desktop", "desktop.terminal", "ai", "ai.providers.x.command", ""] {
            assert!(starts_programs(k), "{k}");
        }
        for k in ["desktop.zoom_step", "hyprx", "ai.language", "theme.name", "window_rule"] {
            assert!(!starts_programs(k), "{k}");
        }
    }

    #[test]
    fn keyed_entry_keeps_its_subtables() {
        let text = "[[autostart]]\ncmd = \"x\"\n[autostart.extra]\nk = \"foo\"\n";
        let (_, olds) = set_keyed(text, "autostart", "cmd", &[("x".into(), None)]).unwrap();
        assert_eq!(olds[0].as_ref().unwrap()["extra"]["k"], "foo");
    }

    #[test]
    fn keyed_replace_add_remove() {
        let text = "[a]\nx = 1\n\n# mine\n[[autostart]]\ncmd = \"waybar\"\nenabled = true\n";
        let entry = serde_json::json!({ "enabled": false });
        let (t, old) = set_keyed(text, "autostart", "cmd", &[("waybar".into(), Some(entry))]).unwrap();
        assert!(t.contains("# mine\n[[autostart]]\ncmd = \"waybar\"\nenabled = false"), "{t}");
        assert_eq!(old[0], Some(serde_json::json!({ "cmd": "waybar", "enabled": true })));
        let (t2, old2) = set_keyed(&t, "autostart", "cmd", &[("x".into(), Some(serde_json::json!({})))]).unwrap();
        assert_eq!(old2[0], None);
        assert!(t2.contains("cmd = \"x\""));
        let (t3, _) = set_keyed(&t2, "autostart", "cmd", &[("x".into(), None), ("waybar".into(), None)]).unwrap();
        assert_eq!(t3, "[a]\nx = 1\n");
    }

    #[test]
    fn edit_prunes_empty_tables() {
        let (t, _) = edit("[a]\nx = 1\n", "hypr.general.col.b", Some(&serde_json::json!("y"))).unwrap();
        assert!(!t.contains("[hypr]") && !t.contains("[hypr.general]\n"), "{t}");
        let (t, _) = edit(&t, "hypr.general.col.b", None).unwrap();
        assert_eq!(t, "[a]\nx = 1\n");
    }

    #[test]
    fn mute_rules_add_and_remove() {
        let t = set_mute_rule("# c\n[notify]\ndnd = true\n", "Spotify", true).unwrap();
        let c = Config::parse(&t).unwrap();
        assert_eq!(c.notify.rule.len(), 1);
        assert!(c.notify.rule[0].mute && c.notify.rule[0].app == "Spotify");
        assert_eq!(set_mute_rule(&t, "Spotify", true).unwrap(), t);
        let t2 = set_mute_rule(&t, "Spotify", false).unwrap();
        assert!(Config::parse(&t2).unwrap().notify.rule.is_empty());
        assert!(t2.starts_with("# c\n[notify]\ndnd = true\n"), "{t2}");
    }

    #[test]
    fn write_goes_through_a_symlink() {
        let dir = std::env::temp_dir().join(format!("luneo-cfg-link-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("dotfiles")).unwrap();
        std::fs::create_dir_all(dir.join("config")).unwrap();
        let real = dir.join("dotfiles/luneo.toml");
        let link = dir.join("config/luneo.toml");
        std::fs::write(&real, "a = 1\n").unwrap();
        std::os::unix::fs::symlink("../dotfiles/luneo.toml", &link).unwrap();
        write(&link, "a = 2\n").unwrap();
        assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink(), "still a link");
        assert_eq!(std::fs::read_to_string(&real).unwrap(), "a = 2\n");
        assert!(!dir.join("config/.luneo.toml.tmp").exists() && !dir.join("dotfiles/.luneo.toml.tmp").exists(), "no temp file left");
        // Dangling and cyclic links: an error, nothing created, the link stays.
        let dangling = dir.join("config/dangling.toml");
        std::os::unix::fs::symlink("../nowhere/x.toml", &dangling).unwrap();
        assert!(write(&dangling, "c = 1\n").unwrap_err().contains("doesn't exist"));
        assert!(!dir.join("nowhere").exists());
        assert!(std::fs::symlink_metadata(&dangling).unwrap().file_type().is_symlink());
        let (l1, l2) = (dir.join("config/l1.toml"), dir.join("config/l2.toml"));
        std::os::unix::fs::symlink("l2.toml", &l1).unwrap();
        std::os::unix::fs::symlink("l1.toml", &l2).unwrap();
        assert!(write(&l1, "d = 1\n").unwrap_err().contains("too many levels"));
        // A failed rename leaves no temp file: the target is a directory.
        // Another writer's temp file stays.
        std::fs::create_dir_all(dir.join("isdir.toml/x")).unwrap();
        std::fs::write(dir.join(".isdir.toml.tmp"), "someone else's").unwrap();
        assert!(write(&dir.join("isdir.toml"), "e = 1\n").is_err());
        let left: Vec<String> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| n.ends_with(".tmp")).collect();
        assert_eq!(left, vec![".isdir.toml.tmp".to_string()], "own temp file removed, the other one kept");
        let (a, b) = (tmp_path(&dir.join("x.toml")), tmp_path(&dir.join("x.toml")));
        assert_ne!(a, b);
        assert!(a.file_name().unwrap().to_string_lossy().contains(&std::process::id().to_string()));
        // A plain file stays a plain file.
        let plain = dir.join("plain.toml");
        write(&plain, "b = 1\n").unwrap();
        assert_eq!(std::fs::read_to_string(&plain).unwrap(), "b = 1\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parse_validates() {
        assert!(Config::parse("").is_ok());
        assert!(Config::parse("[theme]\nname = \"nope\"").is_err());
        assert!(Config::parse("[theme.overrides]\naccent = \"#ff8800\"").is_ok());
        assert!(Config::parse("[theme.overrides]\naccent = \"red\"").is_err());
        assert!(Config::parse("[osd]\nbogus = 1").is_err());
        let ai = "[ai]\nprovider = \"spark\"\n[ai.providers.spark]\ntype = \"openai\"\nurl = \"http://x:8100/v1\"\nmodel = \"m\"\n";
        let c = Config::parse(ai).unwrap();
        assert_eq!(c.ai.active().unwrap().0, "spark");
        assert!(c.ai.active().unwrap().1.key);
        assert!(Config::parse(&ai.replace("openai", "gemini")).is_err());
        assert!(Config::parse("[ai]\nprovider = \"nope\"").is_err());
    }

    #[test]
    fn flicker_filter_of_a_beam() {
        let text = "[[beam]]\nname = \"a\"\n\n[[beam]] # the TV\nname = \"tv\"\nmode = \"480i60\"\n\n[beam.geometry.480i60]\narea = [1, 2, 640, 400]\n";
        let (t, old) = set_flicker_filter(text, "tv", Some(luneo_wmconf::Flicker::Light)).unwrap();
        assert_eq!((t.as_str(), old), (text.replace("480i60\"\n", "480i60\"\nflicker_filter = \"light\"\n").as_str(), None));
        let (t, old) = set_flicker_filter(&t, "tv", None).unwrap();
        assert_eq!((t.as_str(), old), (text, Some(serde_json::json!("light"))));
        assert!(set_flicker_filter(text, "b", None).is_err());
    }

    #[test]
    fn set_binds_writes_bind_section_and_takes_legacy_along() {
        let text = "[hypr.general]\ngaps_in = 2\n\n[[hypr.bind]]\nkeys = \"SUPER + W\"\nexec = \"old\"\n\n[[hypr.bind]]\nkeys = \"SUPER + K\"\nexec = \"k\"\n\n[panel]\nbattery_low = 20\n";
        let ch = vec![("super + w".to_string(), Some(vec![serde_json::json!({ "exec": "new", "desc": "N" })]))];
        let (new, olds) = set_binds(text, &ch).unwrap();
        assert_eq!(olds, vec![Some(vec![serde_json::json!({ "exec": "old" })])]);
        let c = Config::parse(&new).unwrap();
        assert_eq!(c.bind.len(), 1);
        assert_eq!(c.bind[0]["exec"].as_str(), Some("new"));
        assert_eq!(c.bind[0]["keys"].as_str(), Some("super + w"));
        let legacy = crate::binds::list(&c.hypr["bind"]);
        assert_eq!(legacy.len(), 1, "only the changed keys leave [[hypr.bind]]");
        assert!(new.trim_end().ends_with("desc = \"N\"\nexec = \"new\""), "new section at the end:\n{new}");
        // Second change: into the existing section, then removal.
        let (new2, olds2) = set_binds(&new, &[("SUPER + K".into(), Some(vec![serde_json::json!({ "unbind": true })]))]).unwrap();
        assert_eq!(olds2, vec![Some(vec![serde_json::json!({ "exec": "k" })])]);
        let c2 = Config::parse(&new2).unwrap();
        assert_eq!(c2.bind.len(), 2);
        assert!(!c2.hypr.contains_key("bind"));
        assert_eq!(c2.hypr["general"]["gaps_in"].as_integer(), Some(2), "[hypr] keeps the rest");
        let (new3, _) = set_binds(&new2, &[("SUPER + W".into(), None), ("SUPER + K".into(), None)]).unwrap();
        let c3 = Config::parse(&new3).unwrap();
        assert!(c3.bind.is_empty());
        assert!(!new3.contains("[[bind]]"));
    }

    #[test]
    fn bind_section_starts_programs() {
        assert!(starts_programs("bind"));
        assert!(starts_programs("bind.0.exec"));
    }

    #[test]
    fn retired_keys_parse_and_are_listed() {
        let text = "# mine\n[desktop]\nold_thing = 3\nterminal = \"kitty\"\n\n[panel]\nbattery_low = 20\n";
        assert!(Config::parse(text).is_err(), "unknown today");
        let c = Config::parse_with(text, &["desktop.old_thing"]).unwrap();
        assert_eq!(c.desktop.terminal, "kitty");
        assert_eq!(strip_retired(text, &["desktop.old_thing"]).unwrap(), "# mine\n[desktop]\nterminal = \"kitty\"\n\n[panel]\nbattery_low = 20\n");
        assert!(strip_retired(text, &["desktop.nope"]).is_none());
    }

    #[test]
    fn retired_desktop_keys_parse_and_are_listed() {
        let text = "[desktop]\nworkspace_mode = \"monitor\"\nmonitor_workspaces = 5\nislands = true\nisland_flights = false\n\
                    island_size = [120, 60]\nisland_sky = false\n\
                    lid_alone = \"suspend\"\nlid_docked = \"lock\"\nterminal = \"kitty\"\n\n\
                    [[desktop.workspaces]]\nmonitor = \"DP-2\"\nworkspaces = [1, 2]\n\n[panel]\nbattery_low = 20\n";
        let c = Config::parse(text).unwrap();
        assert_eq!((c.desktop.lid_docked.as_str(), c.desktop.terminal.as_str(), c.panel.battery_low), ("lock", "kitty", 20));
        let keys: Vec<String> = dead_keys(text).into_iter().map(|(k, _)| k).collect();
        assert_eq!(keys.len(), 8, "{keys:?}");
        assert!(dead_keys("[desktop]\nterminal = \"kitty\"\n").is_empty());
    }

    #[test]
    fn retired_aur_key_parses() {
        let text = "[updates]\ninterval_hours = 3\naur = true\n";
        let c = Config::parse(text).unwrap();
        assert_eq!(c.updates.interval_hours, 3);
        assert_eq!(dead_keys(text).into_iter().map(|(k, _)| k).collect::<Vec<_>>(), ["updates.aur"]);
    }
}
