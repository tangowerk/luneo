//! Compositor-neutral window, workspace-reference and monitor types.
//!
//! What luneod's features read about windows and monitors, whichever compositor fills it in: `hypr.rs`
//! deserialises Hyprland's JSON into them (the serde renames are Hyprland's field names), `wmc`/`wmlayout`
//! build them for luneo-wm. `hypr.rs` re-exports them so old paths keep compiling.

use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct Monitor {
    pub id: i64,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub x: i64,
    #[serde(default)]
    pub y: i64,
    pub width: i64,
    pub height: i64,
    pub scale: f64,
    #[serde(rename(deserialize = "refreshRate"), default)]
    pub refresh: f64,
    /// Output this one mirrors ("none": none).
    #[serde(rename(deserialize = "mirrorOf"), default)]
    pub mirror_of: String,
    #[serde(rename(deserialize = "activeWorkspace"))]
    pub active_workspace: WsRef,
    /// The special workspace shown over this monitor (name empty: none).
    #[serde(rename(deserialize = "specialWorkspace"), default)]
    pub special_workspace: SpecialRef,
    pub focused: bool,
}

#[derive(Serialize, Deserialize, Debug, Clone, Default)]
pub struct SpecialRef {
    #[serde(default)]
    pub name: String,
}


/// Hyprland 0.57 sends no `id` for special workspaces (older versions a negative one): read a
/// missing id as negative, which the rest of luneod already treats as special.
pub(crate) fn special_id() -> i64 {
    -99
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct WsRef {
    #[serde(default = "special_id")]
    pub id: i64,
    pub name: String,
}

/// One window from `j/clients`.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct Client {
    pub address: String,
    #[serde(default)]
    pub class: String,
    #[serde(default)]
    pub title: String,
    pub workspace: WsRef,
    #[serde(default)]
    pub mapped: bool,
    /// 0 = focused, 1 = before that …
    #[serde(rename(deserialize = "focusHistoryID"), default)]
    pub focus_history: i64,
    #[serde(default)]
    pub pid: i64,
    /// Global logical position and size.
    #[serde(default)]
    pub at: (i64, i64),
    #[serde(default)]
    pub size: (i64, i64),
    #[serde(default)]
    pub floating: bool,
    /// Pinned floating windows are drawn above the others on every workspace.
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub hidden: bool,
    #[serde(default)]
    pub fullscreen: i64,
    /// Monitor id.
    #[serde(default)]
    pub monitor: i64,
    /// Matches the ext-foreign-toplevel identifier.
    #[serde(rename(deserialize = "stableId"), default)]
    pub stable_id: String,
}
