//! luneo-wm's own sections of luneo.toml (W8, docs/w8-luneo-wm.md "Config"):
//!
//! - `[[output]]`: one entry per monitor (connector name or `desc:<make model serial>`), its mode,
//!   position in the logical layout, scale, VRR and whether it is used at all.
//! - `[input]`: the XKB keymap, key repeat, touchpad and pointer settings (libinput).
//! - `[look]`: gaps, rounded corners, dimming behind modal dialogs, fading.
//! - `[[window_rule]]`: windows matched by app_id/class and title (regexes, whole string) get an
//!   workspace, an output, fullscreen, floating, a size, Super keys or tearing.
//! - `[games]`: only `tearing` (W10c); the section is luneod's (game mode), its other keys are
//!   left to luneod.
//! - `[focus]`: grey/darker inactive windows and the focus flash (B-152); luneod's section too
//!   (Setup → Desktop → Focus), its other keys are left to luneod.
//!
//! luneo-wm reads these sections itself (it works without luneod); luneod writes them (Setup, the
//! migration from `[hypr]`). Only these sections are read: every other section of the file is
//! ignored, an unknown key inside one of the first four is an error naming the key and its line.
//!
//! [`binds`]: luneo-wm's own key bindings (not in the file), one list for luneo-wm and luneod.

pub mod binds;
pub use binds::{BUILTIN_BINDS, BuiltinBind};

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use serde::de::{self, Deserializer};

mod beam;
pub use beam::{BeamGeometry, Flicker, MAX_BEND, MIN_AREA};
use serde::{Deserialize, Serialize, Serializer};

/// The four sections. Missing sections and keys take their defaults.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct WmConfig {
    #[serde(default, rename = "output", skip_serializing_if = "Vec::is_empty")]
    pub outputs: Vec<Output>,
    #[serde(default)]
    pub input: Input,
    #[serde(default)]
    pub look: Look,
    #[serde(default, rename = "window_rule", skip_serializing_if = "Vec::is_empty")]
    pub window_rules: Vec<WindowRule>,
    #[serde(default)]
    pub games: Games,
    #[serde(default)]
    pub focus: Focus,
    #[serde(default)]
    pub render: Render,
    #[serde(default, rename = "beam", skip_serializing_if = "Vec::is_empty")]
    pub beams: Vec<Beam>,
}

/// `[[beam]]` (B-198): a luneo-beam receiver in the network (a TV set over SCART). Its screen is there while it answers.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Beam {
    /// The screen is called NET-<name>.
    pub name: String,
    /// Host name or IP address, with ":port" if it isn't the usual one.
    pub address: String,
    /// The receiver's mode, e.g. "576i50" or "240p60-256" (with the pixels of a console).
    pub mode: String,
    /// Moves the picture on the TV: [right in 1/720 of its width, down in lines]. Changes at once.
    #[serde(default)]
    pub shift: [i16; 2],
    /// Mode → geometry of the picture; games bring modes of their own and stay as they are.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub geometry: BTreeMap<String, BeamGeometry>,
    /// "off", "light" or "strong": against flickering thin lines in interlaced modes (576i50, 480i60).
    #[serde(default, skip_serializing_if = "Flicker::is_default")]
    pub flicker_filter: Flicker,
    /// The same over a fullscreen game. Off for old games, whose pixels are the TV's own.
    #[serde(default, skip_serializing_if = "Flicker::is_default")]
    pub game_filter: Flicker,
    /// [width, height] the windows are drawn in, made smaller or larger to fit the picture. [0, 0]: the TV's own pixels.
    #[serde(default, skip_serializing_if = "drawn_as_it_is")]
    pub render: [u16; 2],
    #[serde(default = "yes")]
    pub enabled: bool,
}

fn drawn_as_it_is(r: &[u16; 2]) -> bool {
    *r == [0, 0]
}

impl Beam {
    /// Whether `render` is a size a screen can have.
    pub fn render_ok(&self) -> bool {
        let [w, h] = self.render;
        drawn_as_it_is(&self.render) || ((320..=1920).contains(&w) && (200..=1200).contains(&h))
    }
}

/// `[render]` (B-141): what luneo-wm draws with. Read at its start (a change needs a new login).
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Render {
    /// "auto" (the GPU; the CPU through Pixman when there is no usable one), "gles" or "pixman".
    pub backend: String,
    /// Windows straight on the GPU's overlay planes (less composing). Off by default: with them a
    /// window could vanish for a frame on amdgpu (B-183 finding, 2026-12-18).
    pub overlay_planes: bool,
}

impl Default for Render {
    fn default() -> Self {
        Render { backend: "auto".into(), overlay_planes: false }
    }
}

impl Render {
    pub const BACKENDS: [&'static str; 3] = ["auto", "gles", "pixman"];
}

/// `[focus]` as far as luneo-wm reads it (B-152; luneod owns the section).
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Focus {
    /// Windows without the focus towards grey, percent (fullscreen ones keep their colours).
    pub gray: u8,
    /// Windows without the focus darker, percent.
    pub dark: u8,
    /// The window that gets the focus lights up briefly.
    pub flash: bool,
    /// How light, percent.
    pub flash_pct: u8,
    /// For how long (ms).
    pub flash_ms: u32,
    /// A thin frame in the theme's accent around the focused window.
    pub border: bool,
    /// A 2 px accent line along the focused window's top edge.
    pub top_line: bool,
    /// The focused window's shadow deeper, as if it lay on top.
    pub lift: bool,
    /// Grey, frame, line and shadow change over this long (ms, 0: at once).
    pub fade_ms: u32,
}

impl Default for Focus {
    /// The author's choice of 2026-12-05 (B-099): grey, not darker; since 2026-12-18 (the author) no flash but
    /// a lifted shadow, switched at once (2026-12-18: instant reaction over soft transitions;
    /// `fade_ms` brings one back); since 2026-12-19 (the author) no accent frame or top line.
    fn default() -> Self {
        Focus { gray: 100, dark: 0, flash: false, flash_pct: 20, flash_ms: 100, border: false, top_line: false, lift: true, fade_ms: 0 }
    }
}

/// `[games]` as far as luneo-wm reads it (luneod owns the section and its other keys).
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Games {
    /// A fullscreen game that asks for tearing (wp_tearing_control async) gets its frames on screen
    /// at once, without waiting for the vblank (W10c). A window rule can turn it off per game.
    pub tearing: bool,
}

impl Default for Games {
    fn default() -> Self {
        Games { tearing: true }
    }
}

/// `[[output]]`
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Output {
    /// Connector ("eDP-1", "DP-2") or "desc:<make model serial>" (a prefix of it is enough, as in
    /// Hyprland), see [`output_matches`].
    pub name: String,
    /// "WxH" or "WxH@Hz"; none: the monitor's preferred mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
    pub mode: Option<Mode>,
    /// "XxY" in logical pixels of the layout (negative allowed); none: placed automatically.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
    pub position: Option<Position>,
    /// none: luneo-wm picks one.
    #[serde(default, deserialize_with = "opt_number", skip_serializing_if = "Option::is_none")]
    pub scale: Option<f64>,
    #[serde(default)]
    pub vrr: Vrr,
    /// Rotation, counter-clockwise as in wl_output (B-154); "normal" is left out when written.
    #[serde(default, skip_serializing_if = "Transform::is_normal")]
    pub transform: Transform,
    /// Shows another output's picture (B-156): its connector or `desc:`; this output then has no
    /// workspaces of its own. None (or the output itself, or one that mirrors too): extends.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mirror: Option<String>,
    #[serde(default = "yes")]
    pub enabled: bool,
}

/// `[[output]] transform`: wl_output's transform, rotations counter-clockwise.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Transform {
    #[default]
    #[serde(rename = "normal")]
    Normal,
    #[serde(rename = "90")]
    R90,
    #[serde(rename = "180")]
    R180,
    #[serde(rename = "270")]
    R270,
    #[serde(rename = "flipped")]
    Flipped,
    #[serde(rename = "flipped-90")]
    Flipped90,
    #[serde(rename = "flipped-180")]
    Flipped180,
    #[serde(rename = "flipped-270")]
    Flipped270,
}

impl Transform {
    pub const ALL: [Transform; 8] = [
        Transform::Normal,
        Transform::R90,
        Transform::R180,
        Transform::R270,
        Transform::Flipped,
        Transform::Flipped90,
        Transform::Flipped180,
        Transform::Flipped270,
    ];

    pub fn is_normal(&self) -> bool {
        *self == Transform::Normal
    }

    /// The config value ("normal", "90", "flipped-270" …).
    pub fn name(self) -> &'static str {
        match self {
            Transform::Normal => "normal",
            Transform::R90 => "90",
            Transform::R180 => "180",
            Transform::R270 => "270",
            Transform::Flipped => "flipped",
            Transform::Flipped90 => "flipped-90",
            Transform::Flipped180 => "flipped-180",
            Transform::Flipped270 => "flipped-270",
        }
    }

    pub fn parse(s: &str) -> Option<Transform> {
        Transform::ALL.into_iter().find(|t| t.name() == s)
    }

    /// Width and height trade places (a quarter turn).
    pub fn swaps(self) -> bool {
        matches!(self, Transform::R90 | Transform::R270 | Transform::Flipped90 | Transform::Flipped270)
    }
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Vrr {
    Off,
    On,
    /// Only while a window is fullscreen (games): luneo's Hyprland default (`misc.vrr = 2`).
    #[default]
    Fullscreen,
}

/// `[input]`: empty strings leave the value to libxkbcommon (XKB_DEFAULT_* or its built-in "us").
/// The pointer keys go to every libinput device that has the setting (DRM session only; nested,
/// the host compositor decides).
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Input {
    pub kb_layout: String,
    pub kb_variant: String,
    pub kb_options: String,
    pub kb_model: String,
    /// Repeats per second.
    pub repeat_rate: u32,
    /// Milliseconds before a held key repeats.
    pub repeat_delay: u32,
    /// Touchpads: a tap clicks (one finger left, two right, three middle).
    pub tap: bool,
    /// Touchpads: clicking with two fingers is a right click, three a middle click (instead of
    /// the bottom-right corner of a clickpad); luneo's Hyprland `clickfinger_behavior`.
    pub clickfinger: bool,
    /// Content follows the fingers (touchpads) or the wheel turns the other way (mice).
    pub natural_scroll: bool,
    /// Touchpads: off while typing.
    pub disable_while_typing: bool,
    /// Pointer acceleration: adaptive (faster movements go further) or flat (games).
    pub accel_profile: AccelProfile,
    /// -1 … 1, 0 is libinput's default speed.
    #[serde(deserialize_with = "number")]
    pub pointer_speed: f64,
    /// Touchpad scrolling is multiplied by this (wheels keep their notches), 0.1 … 10.
    #[serde(deserialize_with = "number")]
    pub scroll_factor: f64,
    /// Swaps the left and right buttons.
    pub left_handed: bool,
    /// The window the pointer comes over gets the keyboard (no click needed).
    pub focus_follows_mouse: bool,
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AccelProfile {
    #[default]
    Adaptive,
    Flat,
}

impl Default for Input {
    /// luneo's former Hyprland defaults (the migration that went 2026-12-25), libinput's for the
    /// pointer, except tap (on, libinput: off).
    fn default() -> Self {
        Input {
            kb_layout: String::new(),
            kb_variant: String::new(),
            kb_options: String::new(),
            kb_model: String::new(),
            repeat_rate: 40,
            repeat_delay: 250,
            tap: true,
            clickfinger: true,
            natural_scroll: false,
            disable_while_typing: true,
            accel_profile: AccelProfile::Adaptive,
            pointer_speed: 0.0,
            scroll_factor: 1.0,
            left_handed: false,
            focus_follows_mouse: true,
        }
    }
}

/// `[look]`
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Look {
    /// Pixels between two windows.
    pub gap: u32,
    /// Pixels between a window and the screen edge.
    pub gap_out: u32,
    /// Corner radius in pixels (0: square).
    pub rounding: u32,
    /// Darken a window while it has a modal dialog open.
    pub dim_modal: bool,
    /// 0 … 1
    #[serde(deserialize_with = "number")]
    pub dim_strength: f64,
    /// Windows fade in and out.
    pub fade: bool,
    pub fade_ms: u32,
    /// Opening and closing windows grow from / shrink to this size while they fade (1: no
    /// zoom), 0.5 … 1.
    #[serde(deserialize_with = "number")]
    pub fade_zoom: f64,
    /// A window the layout moves slides to its new place in this many ms (0: it jumps).
    pub slide_ms: u32,
    /// A soft shadow under each window that isn't fullscreen (GPU only): how far it reaches
    /// past the window in pixels, 0: none.
    pub shadow: u32,
    /// How dark it is at the window's edge: 0 … 1.
    #[serde(deserialize_with = "number")]
    pub shadow_strength: f64,
    /// Blur behind luneo's translucent surfaces (panel, OSD, toasts) and windows with a `blur`
    /// rule (GPU only): how many halving passes (each doubles the reach), 0: none.
    pub blur: u32,
    /// The layout a workspace starts with: master, grid, dwindle or columns (Super+L steps
    /// through them per workspace).
    pub layout: String,
    /// A window alone on a workspace of a very wide monitor: centred in this aspect ratio
    /// ("16:10"), as high as the screen allows; "off": it fills the screen.
    pub single: String,
    /// From which monitor shape (width / height) `single` applies: 2.0 = ultrawide (21:9 is
    /// 2.39), a 16:10 or 16:9 screen (1.6 / 1.78) keeps the full width.
    #[serde(deserialize_with = "number")]
    pub single_min_aspect: f64,
    /// Pixels above and below such a window.
    pub single_margin: u32,
    /// Window headers (luneod draws them): "unfocused" (default) lies over the top of every window
    /// but the focused one; "hidden" lies over the window's top and shows on demand (a click on the
    /// window's grip, show_headers / Super+H; in "unfocused" too for the focused window); "always"
    /// sits above the window, taking its room. "hover" (until 2026-12-17) reads as "hidden".
    pub header: String,
    /// Settings of the old hover mode: read and ignored, so an older luneo.toml still loads.
    #[serde(skip_serializing)]
    #[cfg_attr(feature = "schema", schemars(skip))]
    pub header_hold_ms: Option<toml::Value>,
    #[serde(skip_serializing)]
    #[cfg_attr(feature = "schema", schemars(skip))]
    pub header_zone: Option<toml::Value>,
    /// What an app's fullscreen request does: "pseudo" tells the app it is fullscreen while the
    /// window keeps the place its layout gives it (alone on a workspace that is the single
    /// window's size); "real" covers the monitor. Games, X windows and window rules with
    /// fullscreen = true always get real fullscreen.
    pub fullscreen: String,
}

/// `[look] header` values.
pub const HEADER_MODES: &[&str] = &["unfocused", "hidden", "always"];

/// `[look] fullscreen` values.
pub const FULLSCREEN_MODES: &[&str] = &["pseudo", "real"];

impl Look {
    /// `single` as width / height; None: off.
    pub fn single_ratio(&self) -> Option<f64> {
        ratio(&self.single)
    }
}

/// "16:10" / "1.6" as width / height (positive, at most 10); None: "off" or unreadable.
pub fn ratio(s: &str) -> Option<f64> {
    let s = s.trim();
    let r = match s.split_once(':') {
        Some((w, h)) => w.trim().parse::<f64>().ok()? / h.trim().parse::<f64>().ok()?,
        None => s.parse::<f64>().ok()?,
    };
    (r.is_finite() && r > 0.1 && r <= 10.0).then_some(r)
}

/// The workspace layouts (`[look] layout`, Super+L in this order).
pub const LAYOUTS: &[&str] = &["master", "grid", "dwindle", "columns"];

impl Default for Look {
    /// luneo's Hyprland look (gaps 0, rounding 6, Hyprland's dim_modal, fadeIn 1.73 ds).
    fn default() -> Self {
        Look {
            gap: 0,
            gap_out: 0,
            rounding: 6,
            dim_modal: true,
            dim_strength: 0.5,
            fade: true,
            fade_ms: 170,
            fade_zoom: 0.94,
            // Windows jump to their new place (2026-12-18: instant over animated).
            slide_ms: 0,
            shadow: 18,
            shadow_strength: 0.35,
            blur: 3,
            layout: "master".into(),
            single: "16:10".into(),
            single_min_aspect: 2.0,
            single_margin: 8,
            header: "unfocused".into(),
            header_hold_ms: None,
            header_zone: None,
            fullscreen: "pseudo".into(),
        }
    }
}

/// `[[window_rule]]`: the first enabled rule that sets an effect decides it (rules are applied in
/// file order, later rules only fill effects earlier ones left unset).
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WindowRule {
    pub name: String,
    #[serde(default = "yes")]
    pub enabled: bool,
    #[serde(rename = "match")]
    pub matches: Match,
    /// The workspace the window goes to: 1–9 (the active monitor's), else a name (the workspace
    /// of that name, else the lowest free one, named so). `island` is the key before 2026-12-16
    /// (luneod rewrites it).
    #[serde(default, alias = "island", skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    /// An `[[output]]` name (connector or desc:…).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fullscreen: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub floating: Option<bool>,
    /// "WxH" in logical pixels (floating windows).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
    pub size: Option<Size>,
    /// Who gets Super combinations while the window has the keyboard and holds back shortcuts
    /// (W10b). Unset: luneo for games (content type game, `steam_app_*`), the window otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub super_keys: Option<SuperKeys>,
    /// Tearing for this window when it asks for it and fills its monitor (W10c); unset: `[games]
    /// tearing`. `false` keeps a game on vsynced flips.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tearing: Option<bool>,
    /// What lies behind the window shows blurred where it is translucent (`[look] blur` passes;
    /// the desktop background, not the windows behind it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blur: Option<bool>,
}

/// `super_keys` of a window rule.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SuperKeys {
    /// luneo's Super bindings work even when the window holds back shortcuts.
    Luneo,
    /// The window gets Super combinations (luneo keeps only its rescue, lock, volume and media
    /// keys), also when it doesn't ask to hold back shortcuts.
    App,
}

/// `match = { app_id = "…", title = "…" }`: every pattern given must match. `app_id` is the
/// Wayland app_id, or the class of an X11 window.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Match {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
    pub app_id: Option<Pattern>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
    pub title: Option<Pattern>,
}

impl Match {
    pub fn is_match(&self, app_id: &str, title: &str) -> bool {
        self.app_id.as_ref().is_none_or(|p| p.is_match(app_id)) && self.title.as_ref().is_none_or(|p| p.is_match(title))
    }
}

impl WindowRule {
    /// Enabled and matching.
    pub fn applies(&self, app_id: &str, title: &str) -> bool {
        self.enabled && self.matches.is_match(app_id, title)
    }
}

impl WmConfig {
    /// The `[[output]]` entry of a monitor: one naming its connector first, else the first whose
    /// `desc:` matches.
    pub fn output_for(&self, connector: &str, make: &str, model: &str, serial: &str) -> Option<&Output> {
        self.outputs.iter().find(|o| o.name == connector).or_else(|| {
            let desc = description(make, model, serial);
            self.outputs.iter().find(|o| desc_matches(&o.name, &desc))
        })
    }

    /// The enabled rules matching a window, in file order.
    pub fn rules_for<'a>(&'a self, app_id: &'a str, title: &'a str) -> impl Iterator<Item = &'a WindowRule> + 'a {
        self.window_rules.iter().filter(move |r| r.applies(app_id, title))
    }
}

// ---------------------------------------------------------------------------------------------
// Monitor matching (shared, so luneo-wm and luneod agree)

/// A monitor's description as Hyprland builds it for `desc:`: make, model and serial, the empty
/// ones left out.
pub fn description(make: &str, model: &str, serial: &str) -> String {
    [make, model, serial].iter().map(|s| s.trim()).filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" ")
}

fn desc_matches(selector: &str, desc: &str) -> bool {
    selector.strip_prefix("desc:").map(str::trim).is_some_and(|d| !d.is_empty() && desc.starts_with(d))
}

/// Whether an output name (connector or `desc:<prefix>`) names this monitor. Like Hyprland, a
/// `desc:` selector matches when the description starts with it.
pub fn output_matches(selector: &str, connector: &str, make: &str, model: &str, serial: &str) -> bool {
    selector == connector || desc_matches(selector, &description(make, model, serial))
}

// ---------------------------------------------------------------------------------------------
// Value types written as strings

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Mode {
    pub width: u32,
    pub height: u32,
    /// Hz; none: the highest the monitor offers at that size.
    pub refresh: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Position {
    pub x: i32,
    pub y: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Size {
    pub w: u32,
    pub h: u32,
}

fn pair<T: FromStr>(s: &str, what: &str, example: &str) -> Result<(T, T), String> {
    let bad = || format!("{what} {s:?}: expected {example}");
    let (a, b) = s.trim().split_once('x').ok_or_else(bad)?;
    Ok((a.trim().parse().map_err(|_| bad())?, b.trim().parse().map_err(|_| bad())?))
}

impl FromStr for Mode {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        let (size, hz) = match s.split_once('@') {
            Some((size, hz)) => (size, Some(hz)),
            None => (s, None),
        };
        let (width, height) = pair::<u32>(size, "mode", "\"WxH\" or \"WxH@Hz\"")?;
        let refresh = match hz {
            None => None,
            Some(hz) => Some(
                hz.trim()
                    .parse::<f64>()
                    .ok()
                    .filter(|r| r.is_finite() && *r > 0.0)
                    .ok_or_else(|| format!("mode {s:?}: refresh {hz:?} is not a positive number"))?,
            ),
        };
        if width == 0 || height == 0 {
            return Err(format!("mode {s:?}: width and height must be positive"));
        }
        Ok(Mode { width, height, refresh })
    }
}

impl fmt::Display for Mode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}x{}", self.width, self.height)?;
        match self.refresh {
            Some(r) => write!(f, "@{r}"),
            None => Ok(()),
        }
    }
}

impl FromStr for Position {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        // "-1920x0": the separator is the first 'x', a sign belongs to the number after it.
        let (x, y) = pair::<i32>(s, "position", "\"XxY\" (e.g. \"1920x0\")")?;
        Ok(Position { x, y })
    }
}

impl fmt::Display for Position {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}x{}", self.x, self.y)
    }
}

impl FromStr for Size {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        let (w, h) = pair::<u32>(s, "size", "\"WxH\" (e.g. \"1280x800\")")?;
        if w == 0 || h == 0 {
            return Err(format!("size {s:?}: width and height must be positive"));
        }
        Ok(Size { w, h })
    }
}

impl fmt::Display for Size {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}x{}", self.w, self.h)
    }
}

/// A regex that must match the whole string (as `^(?:…)$`).
#[derive(Clone)]
pub struct Pattern {
    source: String,
    re: regex_lite::Regex,
}

impl Pattern {
    pub fn new(source: &str) -> Result<Pattern, String> {
        let re = regex_lite::Regex::new(&format!("^(?:{source})$")).map_err(|e| format!("regex {source:?}: {e}"))?;
        Ok(Pattern { source: source.to_string(), re })
    }
    pub fn as_str(&self) -> &str {
        &self.source
    }
    pub fn is_match(&self, s: &str) -> bool {
        self.re.is_match(s)
    }
}

impl PartialEq for Pattern {
    fn eq(&self, o: &Self) -> bool {
        self.source == o.source
    }
}

impl fmt::Debug for Pattern {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}", self.source)
    }
}

macro_rules! string_serde {
    ($($t:ty: $parse:expr),*) => {$(
        impl Serialize for $t {
            fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                s.collect_str(self)
            }
        }
        impl<'de> Deserialize<'de> for $t {
            fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                let s = String::deserialize(d)?;
                $parse(&s).map_err(de::Error::custom)
            }
        }
    )*};
}

impl fmt::Display for Pattern {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.source)
    }
}

string_serde!(Mode: Mode::from_str, Position: Position::from_str, Size: Size::from_str, Pattern: Pattern::new);

/// An integer or a float (TOML `scale = 1` as well as `1.5`).
#[derive(Deserialize)]
#[serde(untagged)]
enum Num {
    I(i64),
    F(f64),
}

fn number<'de, D: Deserializer<'de>>(d: D) -> Result<f64, D::Error> {
    Ok(match Num::deserialize(d)? {
        Num::I(i) => i as f64,
        Num::F(f) => f,
    })
}

fn opt_number<'de, D: Deserializer<'de>>(d: D) -> Result<Option<f64>, D::Error> {
    number(d).map(Some)
}

fn yes() -> bool {
    true
}

// ---------------------------------------------------------------------------------------------
// Parsing

#[derive(Debug, Clone, PartialEq)]
pub struct Error(pub String);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

/// Parses luneo.toml text: the four sections, checked (unknown keys, bad values, duplicate names,
/// a rule without a pattern). Other sections are ignored, but the file must be valid TOML.
pub fn parse(text: &str) -> Result<WmConfig, Error> {
    let mut c: WmConfig = toml::from_str(text).map_err(|e| Error(format!("luneo.toml: {e}")))?;
    if c.look.header == "hover" {
        c.look.header = "hidden".into();
    }
    c.validate()?;
    if beam_off(text) {
        c.beams.clear();
    }
    Ok(c)
}

/// The Beam app is switched off (`[app.beam] on = false`): its `[[beam]]` entries stay in the file and give no screen.
/// Without that key the entries count.
pub fn beam_off(text: &str) -> bool {
    let t = toml::from_str::<toml::Table>(text).ok();
    let on = t.as_ref().and_then(|t| t.get("app")?.get("beam")?.get("on")?.as_bool());
    on == Some(false)
}

/// Reads and parses a file; a missing file is the default config.
pub fn load(path: &Path) -> Result<WmConfig, Error> {
    match std::fs::read_to_string(path) {
        Ok(s) => parse(&s).map_err(|e| Error(e.0.replacen("luneo.toml", &path.display().to_string(), 1))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(WmConfig::default()),
        Err(e) => Err(Error(format!("{}: {e}", path.display()))),
    }
}

/// luneod's config path: `$LUNEO_CONFIG`, else `$XDG_CONFIG_HOME/luneo/luneo.toml`, else
/// `~/.config/luneo/luneo.toml`.
pub fn default_path() -> PathBuf {
    if let Some(p) = std::env::var_os("LUNEO_CONFIG") {
        return PathBuf::from(p);
    }
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    base.join("luneo").join("luneo.toml")
}

/// The largest `gap` / `gap_out` (px): more leaves no room for the windows.
pub const MAX_GAP: u32 = 200;
/// The longest shadow (`[look] shadow`).
pub const MAX_SHADOW: u32 = 64;
/// The most blur passes (`[look] blur`): 6 reaches ~128 px.
pub const MAX_BLUR: u32 = 6;
/// The slowest slide (`[look] slide_ms`).
pub const MAX_SLIDE_MS: u32 = 1000;

impl WmConfig {
    pub fn validate(&self) -> Result<(), Error> {
        let err = |s: String| Err(Error(format!("luneo.toml: {s}")));
        for (i, o) in self.outputs.iter().enumerate() {
            let at = format!("[[output]] #{} ({:?})", i + 1, o.name);
            if o.name.trim().is_empty() || o.name.trim() == "desc:" {
                return err(format!("[[output]] #{}: name is empty", i + 1));
            }
            if self.outputs[..i].iter().any(|p| p.name == o.name) {
                return err(format!("{at}: a second entry for the same name"));
            }
            if let Some(s) = o.scale.filter(|s| !(s.is_finite() && (0.25..=10.0).contains(s))) {
                return err(format!("{at}: scale {s} is outside 0.25 … 10"));
            }
        }
        for (i, b) in self.beams.iter().enumerate() {
            let plain = |c: char| c.is_ascii_alphanumeric() || "-_.".contains(c);
            if b.name.is_empty() || b.name.len() > 40 || !b.name.chars().all(plain) {
                return err(format!("[[beam]] #{}: name {:?}: up to 40 ASCII letters, digits and - _ .", i + 1, b.name));
            }
            if self.beams[..i].iter().any(|p| p.name == b.name) {
                return err(format!("[[beam]] #{} ({:?}): a second entry for the same name", i + 1, b.name));
            }
            if b.address.trim().is_empty() {
                return err(format!("[[beam]] #{} ({:?}): address is empty", i + 1, b.name));
            }
            if !b.render_ok() {
                return err(format!("[[beam]] #{} ({:?}): render {:?} is outside 320x200 … 1920x1200", i + 1, b.name, b.render));
            }
            for (mode, g) in &b.geometry {
                g.check().or_else(|e| err(format!("[[beam]] #{} ({:?}): geometry {mode}: {e}", i + 1, b.name)))?;
            }
        }
        for (key, v) in [("gap", self.look.gap), ("gap_out", self.look.gap_out)] {
            if v > MAX_GAP {
                return err(format!("[look]: {key} {v} is above {MAX_GAP}"));
            }
        }
        if !(self.input.pointer_speed.is_finite() && (-1.0..=1.0).contains(&self.input.pointer_speed)) {
            return err(format!("[input]: pointer_speed {} is outside -1 … 1", self.input.pointer_speed));
        }
        if !(self.input.scroll_factor.is_finite() && (0.1..=10.0).contains(&self.input.scroll_factor)) {
            return err(format!("[input]: scroll_factor {} is outside 0.1 … 10", self.input.scroll_factor));
        }
        if !LAYOUTS.contains(&self.look.layout.as_str()) {
            return err(format!("[look]: layout {:?} is none of {}", self.look.layout, LAYOUTS.join(", ")));
        }
        if self.look.single.trim() != "off" && self.look.single_ratio().is_none() {
            return err(format!("[look]: single {:?} is no aspect ratio like \"16:10\" (or \"off\")", self.look.single));
        }
        if !(self.look.single_min_aspect.is_finite() && (1.0..=10.0).contains(&self.look.single_min_aspect)) {
            return err(format!("[look]: single_min_aspect {} is outside 1 … 10", self.look.single_min_aspect));
        }
        // "hover" is the old name of "hidden" (until 2026-12-17): still read.
        if !HEADER_MODES.contains(&self.look.header.as_str()) && self.look.header != "hover" {
            return err(format!("[look]: header {:?} is none of {}", self.look.header, HEADER_MODES.join(", ")));
        }
        if !FULLSCREEN_MODES.contains(&self.look.fullscreen.as_str()) {
            return err(format!("[look]: fullscreen {:?} is none of {}", self.look.fullscreen, FULLSCREEN_MODES.join(", ")));
        }
        if !Render::BACKENDS.contains(&self.render.backend.as_str()) {
            return err(format!("[render]: backend {:?} is none of {}", self.render.backend, Render::BACKENDS.join(", ")));
        }
        if self.look.single_margin > MAX_GAP {
            return err(format!("[look]: single_margin {} is above {MAX_GAP}", self.look.single_margin));
        }
        if !(0.5..=1.0).contains(&self.look.fade_zoom) {
            return err(format!("[look]: fade_zoom {} is outside 0.5 … 1", self.look.fade_zoom));
        }
        if self.look.slide_ms > MAX_SLIDE_MS {
            return err(format!("[look]: slide_ms {} is above {MAX_SLIDE_MS}", self.look.slide_ms));
        }
        if self.look.shadow > MAX_SHADOW {
            return err(format!("[look]: shadow {} is above {MAX_SHADOW}", self.look.shadow));
        }
        if !(0.0..=1.0).contains(&self.look.shadow_strength) {
            return err(format!("[look]: shadow_strength {} is outside 0 … 1", self.look.shadow_strength));
        }
        if self.look.blur > MAX_BLUR {
            return err(format!("[look]: blur {} is above {MAX_BLUR}", self.look.blur));
        }
        if !(0.0..=1.0).contains(&self.look.dim_strength) {
            return err(format!("[look]: dim_strength {} is outside 0 … 1", self.look.dim_strength));
        }
        for (i, r) in self.window_rules.iter().enumerate() {
            let at = format!("[[window_rule]] #{} ({:?})", i + 1, r.name);
            if r.name.trim().is_empty() {
                return err(format!("[[window_rule]] #{}: name is empty", i + 1));
            }
            if self.window_rules[..i].iter().any(|p| p.name == r.name) {
                return err(format!("{at}: a second rule with the same name"));
            }
            if r.matches.app_id.is_none() && r.matches.title.is_none() {
                return err(format!("{at}: match needs app_id or title"));
            }
            if r.workspace.as_deref().is_some_and(|s| s.trim().is_empty()) || r.output.as_deref().is_some_and(|s| s.trim().is_empty()) {
                return err(format!("{at}: workspace and output must not be empty"));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
