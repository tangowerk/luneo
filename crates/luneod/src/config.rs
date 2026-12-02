//! `~/.config/luneo/luneo.toml`: parsing, validation and format-preserving edits.
//!
//! The file is the single source: settings and AI write into it with toml_edit (comments
//! and order stay), luneod watches it and reloads. An invalid file never replaces the
//! running config.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value as Json;
use toml_edit::{DocumentMut, Item};

use crate::theme::{self, Theme, ThemeName};

#[derive(Deserialize, Serialize, Debug, Clone, PartialEq, Default)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub theme: ThemeCfg,
    pub osd: OsdCfg,
    pub panel: PanelCfg,
    pub palette: PaletteCfg,
    pub ai: AiCfg,
}

#[derive(Deserialize, Serialize, Debug, Clone, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct ThemeCfg {
    /// ember, lunar or glass.
    pub name: String,
    /// Token overrides on top of the named theme (`accent = "#ff8800"`).
    pub overrides: BTreeMap<String, toml::Value>,
}

impl Default for ThemeCfg {
    fn default() -> Self {
        ThemeCfg { name: "ember".into(), overrides: BTreeMap::new() }
    }
}

#[derive(Deserialize, Serialize, Debug, Clone, PartialEq)]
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

#[derive(Deserialize, Serialize, Debug, Clone, PartialEq)]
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
    /// Hot corners top-left and top-right open the panel.
    pub hot_corners: bool,
}

impl Default for PanelCfg {
    fn default() -> Self {
        PanelCfg {
            battery_low: 15,
            battery_critical: 5,
            psi_cpu_pct: 50,
            psi_memory_pct: 10,
            vpn_devices: Vec::new(),
            toast_ms: 4000,
            toast_max: 3,
            hot_corners: true,
        }
    }
}

#[derive(Deserialize, Serialize, Debug, Clone, PartialEq)]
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

#[derive(Deserialize, Serialize, Debug, Clone, PartialEq)]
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
    pub providers: BTreeMap<String, ProviderCfg>,
}

impl Default for AiCfg {
    fn default() -> Self {
        AiCfg { provider: String::new(), mode: "auto".into(), max_rounds: 6, max_tokens: 2048, providers: BTreeMap::new() }
    }
}

#[derive(Deserialize, Serialize, Debug, Clone, PartialEq)]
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
}

impl Config {
    /// Parses and validates (theme name, overrides, ranges).
    pub fn parse(text: &str) -> Result<Config, String> {
        let cfg: Config = toml::from_str(text).map_err(|e| e.to_string().trim().to_string())?;
        cfg.theme()?;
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
            if p.model.is_empty() {
                return Err(format!("ai.providers.{name}.model: must not be empty"));
            }
        }
        Ok(cfg)
    }

    /// The named theme with the overrides applied.
    pub fn theme(&self) -> Result<Theme, String> {
        let name = ThemeName::parse(&self.theme.name)
            .ok_or_else(|| format!("theme.name: unknown theme {:?} (ember, lunar, glass)", self.theme.name))?;
        let mut t = *theme::theme(name);
        for (k, v) in &self.theme.overrides {
            theme::apply_override(&mut t, k, v)?;
        }
        Ok(t)
    }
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

/// Writes atomically (temp file + rename in the same directory).
pub fn write(path: &Path, text: &str) -> Result<(), String> {
    let dir = path.parent().ok_or("config path has no directory")?;
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let tmp = dir.join(format!(".{}.tmp", path.file_name().and_then(|n| n.to_str()).unwrap_or("luneo.toml")));
    std::fs::write(&tmp, text).map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))
}

/// Sets (`Some`) or removes (`None`) the dotted `key` in `text`, keeping everything else.
/// Returns the new text and the value the file had before (None: key was absent).
pub fn edit(text: &str, key: &str, value: Option<&Json>) -> Result<(String, Option<Json>), String> {
    let mut doc: DocumentMut = text.parse().map_err(|e: toml_edit::TomlError| e.to_string())?;
    let parts: Vec<&str> = key.split('.').collect();
    if parts.iter().any(|p| p.is_empty()) {
        return Err(format!("invalid key {key:?}"));
    }
    let (last, parents) = parts.split_last().expect("non-empty");
    let mut item: &mut Item = doc.as_item_mut();
    for p in parents {
        if value.is_none() && item.get(p).is_none() {
            return Ok((text.to_string(), None)); // nothing to remove
        }
        if item.get(p).is_none() {
            item.as_table_like_mut()
                .ok_or_else(|| format!("{key}: {p} is not a table"))?
                .insert(p, Item::Table(toml_edit::Table::new()));
        }
        item = item.get_mut(p).expect("just ensured");
        if !item.is_table_like() {
            return Err(format!("{key}: {p} is not a table"));
        }
    }
    let table = item.as_table_like_mut().expect("checked");
    let old = table.get(last).and_then(|i| i.as_value()).map(to_json);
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
        }
    }
    Ok((doc.to_string(), old))
}

fn from_json(v: &Json) -> Result<toml_edit::Value, String> {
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
        Json::Null | Json::Object(_) => return Err("value must be a bool, number, string or array".into()),
    })
}

fn to_json(v: &toml_edit::Value) -> Json {
    match v {
        toml_edit::Value::Boolean(b) => Json::Bool(*b.value()),
        toml_edit::Value::Integer(i) => Json::from(*i.value()),
        toml_edit::Value::Float(f) => Json::from(*f.value()),
        toml_edit::Value::String(s) => Json::String(s.value().clone()),
        toml_edit::Value::Array(a) => Json::Array(a.iter().map(to_json).collect()),
        other => Json::String(other.to_string().trim().to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
