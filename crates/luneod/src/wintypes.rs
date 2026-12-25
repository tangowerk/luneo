//! Compositor-neutral window, workspace-reference and monitor types.
//!
//! What luneod's features read about windows and monitors: `wmc` builds them from luneo-wm's
//! windows. The serde renames are Hyprland's field names (the JSON shape tests and agents know).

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

impl WsRef {
    /// No workspace: luneo-wm's clients carry none (their `place` says where they are).
    pub fn none() -> WsRef {
        WsRef { id: 0, name: String::new() }
    }
}

/// One window from `j/clients`.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct Client {
    pub address: String,
    #[serde(default)]
    pub class: String,
    #[serde(default)]
    pub title: String,
    /// Hyprland's workspace reference; readers use `place`.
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
    /// Hyprland's fullscreen code; readers use `full`.
    #[serde(default)]
    pub fullscreen: i64,
    /// Hyprland's monitor id (luneo-wm: index into the output list); readers use `output`.
    #[serde(default)]
    pub monitor: i64,
    /// Matches the ext-foreign-toplevel identifier.
    #[serde(rename(deserialize = "stableId"), default)]
    pub stable_id: String,
    // Neutral meanings of `workspace`, `monitor` and `fullscreen` (not in Hyprland's JSON: the
    // producer fills them, `Client::neutral` for Hyprland's list). Readers move over to these; the
    // Hyprland-shaped fields above go once the last reader is gone.
    /// Name of the output the window is on ("" when unknown or on no output).
    #[serde(skip)]
    pub output: String,
    /// Where the window lives: workspace, floating over all workspaces, special workspace.
    #[serde(skip)]
    pub place: Place,
    /// Fullscreen state (`fullscreen` is Hyprland's code).
    #[serde(skip)]
    pub full: Fullscreen,
}

/// Where a window lives.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Place {
    /// luneo-wm workspace id.
    Ws(u32),
    /// luneo-wm: on no workspace (a dialog floating over the world).
    Floating,
    /// luneo-wm: a workspace that has no such name yet (a move to it is under way), by name.
    Pending(String),
    #[default]
    Unknown,
}

impl Place {
    /// luneo-wm's workspace id (0: none, the window floats).
    pub fn of_ws(ws: u32) -> Place {
        if ws == 0 { Place::Floating } else { Place::Ws(ws) }
    }

    /// The workspace id (Hyprland's or luneo-wm's), `None` for floating, special and unknown.
    pub fn id(&self) -> Option<i64> {
        match self {
            Place::Ws(i) => Some(*i as i64),
            _ => None,
        }
    }

}

/// The name of a place for people: a workspace's name in core.wm; floating/unknown → "".
pub fn place_name(app: &crate::app::App, c: &Client) -> String {
    place_name_in(&c.place, &app.core.wm.workspaces)
}

fn place_name_in(place: &Place, spaces: &[crate::wmc::Workspace]) -> String {
    match place {
        Place::Ws(id) => spaces.iter().find(|i| i.id == *id).map(|i| i.name.clone()).unwrap_or_default(),
        Place::Pending(n) => n.clone(),
        Place::Floating | Place::Unknown => String::new(),
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Fullscreen {
    #[default]
    Off,
    Full,
}

impl Fullscreen {
    /// Not off.
    pub fn on(self) -> bool {
        self != Fullscreen::Off
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn place_names() {
        let ws = |id: u32, name: &str| crate::wmc::Workspace { id, name: name.into(), ..Default::default() };
        let spaces = [ws(4, "games")];
        assert_eq!(place_name_in(&Place::Ws(4), &spaces), "games");
        assert_eq!(place_name_in(&Place::Ws(9), &spaces), "");
        assert_eq!(place_name_in(&Place::Floating, &spaces), "");
        assert_eq!(place_name_in(&Place::Pending("new".into()), &spaces), "new");
    }

    #[test]
    fn luneo_wm_places() {
        assert_eq!(Place::of_ws(0), Place::Floating);
        assert_eq!(Place::of_ws(4), Place::Ws(4));
        assert_eq!(Place::of_ws(4).id(), Some(4));
        assert_eq!(Place::Floating.id(), None);
    }
}
