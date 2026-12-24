//! Claude Code's subscription limits (B-096), handed from `luneo claude-statusline` (Claude Code's
//! status line command, which gets them in its stdin JSON as `rate_limits`) to luneod through a
//! small state file. Claude Code documents this as the only way to read them; luneo never uses
//! the subscription's credentials itself.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// One limit window: percent used (0..100) and when it resets (Unix seconds).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
pub struct Window {
    pub used: f32,
    pub resets_at: i64,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct Limits {
    pub five_hour: Option<Window>,
    pub seven_day: Option<Window>,
    /// When Claude Code last reported them (Unix seconds).
    pub updated: i64,
}

impl Limits {
    /// From the status line's stdin JSON; None when it carries no limits (API key login, or
    /// before the session's first answer).
    pub fn from_status(v: &Value) -> Option<Limits> {
        let rl = v.get("rate_limits")?;
        let win = |k: &str| {
            let w = rl.get(k)?;
            Some(Window { used: w.get("used_percentage")?.as_f64()? as f32, resets_at: w.get("resets_at")?.as_i64()? })
        };
        let l = Limits { five_hour: win("five_hour"), seven_day: win("seven_day"), updated: 0 };
        (l.five_hour.is_some() || l.seven_day.is_some()).then_some(l)
    }
}

fn state_dir() -> PathBuf {
    std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))
        .unwrap_or_else(|| PathBuf::from("/tmp"))
        .join("luneo")
}

/// The limits last reported.
pub fn limits_path() -> PathBuf {
    state_dir().join("claude-limits.json")
}

/// Context window size per Claude Code session (`{"<session id>": tokens}`), kept by the status
/// line command for the agent cards (M14).
pub fn context_path() -> PathBuf {
    state_dir().join("claude-context.json")
}

/// The model of each Claude Code session (`{"<session id>": "<model id>"}`), kept the same way.
pub fn models_path() -> PathBuf {
    state_dir().join("claude-models.json")
}

/// The user's own status line command luneo replaced (run first, its output shown).
pub fn chain_path() -> PathBuf {
    state_dir().join("claude-statusline.json")
}

/// Marker in the command luneo puts into Claude Code's settings.
pub const COMMAND_SUFFIX: &str = " claude-statusline";
/// luneo's PermissionRequest hook command ends with this (M14c).
pub const PERMISSION_SUFFIX: &str = " claude-permission";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn from_status_json() {
        let v: Value = serde_json::from_str(
            r#"{"model":{"display_name":"Opus"},"rate_limits":{"five_hour":{"used_percentage":23.5,"resets_at":1796500000},"seven_day":{"used_percentage":41,"resets_at":1796900000}}}"#,
        )
        .unwrap();
        let l = Limits::from_status(&v).unwrap();
        assert_eq!(l.five_hour, Some(Window { used: 23.5, resets_at: 1796500000 }));
        assert_eq!(l.seven_day.unwrap().used, 41.0);
        assert!(Limits::from_status(&serde_json::json!({ "model": {} })).is_none());
    }
}

/// The command Claude Code runs for the user-scope MCP server `luneo` (`~/.claude.json`
/// `mcpServers.luneo.command`), if registered.
pub fn mcp_command() -> Option<String> {
    let base = std::env::var_os("CLAUDE_CONFIG_DIR").map(std::path::PathBuf::from).or_else(|| std::env::var_os("HOME").map(std::path::PathBuf::from))?;
    let text = std::fs::read_to_string(base.join(".claude.json")).ok()?;
    let v: serde_json::Value = serde_json::from_str(&text).ok()?;
    v.pointer("/mcpServers/luneo/command")?.as_str().map(str::to_string)
}
