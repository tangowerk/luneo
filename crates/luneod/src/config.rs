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

mod sections;
mod edit;

pub use sections::*;
pub use edit::*;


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
    /// The optional apps (`[app.ID]`, optional.rs): `on`, and the settings their app.toml names.
    #[schemars(with = "serde_json::Map<String, Json>")]
    pub app: BTreeMap<String, toml::Table>,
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
    ("games.guide_button", "a setting of the Games app now: [app.games] guide_button"),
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
        crate::optional::check_config(&cfg.app)?;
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
        ("app", "the optional apps: on/off and numbers only (Manifest::check_table), no paths, no addresses"),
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
        ("app.*", false, "the optional apps' settings: only on/off and numbers pass Manifest::check_table; tables of apps not installed are never read"),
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
