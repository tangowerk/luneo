//! The sections of luneo.toml with their defaults. An optional app's settings are not here (optional.rs).

use super::*;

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
    pub(super) lock_after_s: Option<u32>,
    #[serde(skip_serializing)]
    pub(super) suspend_after_s: Option<u32>,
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
pub(super) fn battery_times<'de, D: serde::Deserializer<'de>>(d: D) -> Result<IdleTimes, D::Error> {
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

pub(super) fn yes() -> bool {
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
