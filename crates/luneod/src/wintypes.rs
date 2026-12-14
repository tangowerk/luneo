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
    /// Where the window lives: workspace, island, floating over all islands, special workspace.
    #[serde(skip)]
    pub place: Place,
    /// Fullscreen state (`fullscreen` is Hyprland's code).
    #[serde(skip)]
    pub full: Fullscreen,
}

impl Client {
    /// Fills `output`, `place` and `full` from Hyprland's fields (`monitors`: its monitor list).
    pub fn neutral(&mut self, monitors: &[Monitor]) {
        self.output = monitors.iter().find(|m| m.id == self.monitor).map(|m| m.name.clone()).unwrap_or_default();
        self.place = Place::of_workspace(&self.workspace);
        self.full = Fullscreen::from_code(self.fullscreen);
    }
}

/// Where a window lives.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Place {
    /// Hyprland workspace id.
    Workspace(i64),
    /// luneo-wm island id.
    Island(u32),
    /// luneo-wm: not on an island, floats over the world.
    Floating,
    /// A special workspace (its full name, e.g. `special:minimized`).
    Special(String),
    /// luneo-wm: an island that doesn't exist yet (a move to it is under way), by name.
    Pending(String),
    #[default]
    Unknown,
}

impl Place {
    /// Hyprland's workspace reference: special when the name says so (`special:…`) or the id is
    /// missing (-99, 0.57); named workspaces (`name:foo`) have negative ids too and stay workspaces.
    pub fn of_workspace(ws: &WsRef) -> Place {
        if ws.name.starts_with("special:") || ws.id == special_id() {
            Place::Special(ws.name.clone())
        } else {
            Place::Workspace(ws.id)
        }
    }

    /// luneo-wm's island id (0: none, the window floats).
    pub fn of_island(island: u32) -> Place {
        if island == 0 { Place::Floating } else { Place::Island(island) }
    }

    /// The workspace or island id, `None` for floating, special and unknown.
    pub fn id(&self) -> Option<i64> {
        match self {
            Place::Workspace(i) => Some(*i),
            Place::Island(i) => Some(*i as i64),
            _ => None,
        }
    }

    pub fn is_special(&self) -> bool {
        matches!(self, Place::Special(_))
    }

    /// Whether this is the special workspace with that (full) name.
    pub fn is_named(&self, name: &str) -> bool {
        matches!(self, Place::Special(n) if n == name)
    }

    /// The id as text for a workspace or island, the name for a special workspace, "" otherwise
    /// (what `window.move`'s `workspace` and the window lists show).
    pub fn label(&self) -> String {
        match self {
            Place::Workspace(i) if *i > 0 => i.to_string(),
            Place::Island(i) => i.to_string(),
            Place::Special(n) | Place::Pending(n) => n.clone(),
            _ => String::new(),
        }
    }
}

/// The name of a place for people: Hyprland workspace → its name in the model (the id when the
/// model doesn't know it), luneo-wm island → its name in core.wm, special workspace → its full
/// name, floating/unknown → "".
///
/// Hyprland's model of the workspaces can lag a few ms behind a client list (a workspace just
/// created or renamed), so a Hyprland client's own, fresh `workspace.name` wins over the model.
pub fn place_name(app: &crate::app::App, c: &Client) -> String {
    if let Some(n) = fresh_name(c) {
        return n;
    }
    let ws = app.core.hypr.as_ref().map(|h| h.model.workspaces.as_slice()).unwrap_or_default();
    place_name_in(&c.place, ws, &app.core.wm.islands)
}

/// A Hyprland client's own workspace name (None on luneo-wm, whose clients carry none).
fn fresh_name(c: &Client) -> Option<String> {
    (matches!(c.place, Place::Workspace(_) | Place::Special(_)) && !c.workspace.name.is_empty()).then(|| c.workspace.name.clone())
}

fn place_name_in(place: &Place, workspaces: &[crate::hypr::Workspace], islands: &[crate::wmc::Island]) -> String {
    match place {
        Place::Workspace(id) => workspaces.iter().find(|w| w.id == *id).map_or_else(|| id.to_string(), |w| w.name.clone()),
        Place::Island(id) => islands.iter().find(|i| i.id == *id).map(|i| i.name.clone()).unwrap_or_default(),
        Place::Special(n) | Place::Pending(n) => n.clone(),
        Place::Floating | Place::Unknown => String::new(),
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Fullscreen {
    #[default]
    Off,
    Maximized,
    Full,
}

impl Fullscreen {
    /// Hyprland's code: 0 off, 1 maximized, anything else (2, 3) fullscreen.
    pub fn from_code(code: i64) -> Fullscreen {
        match code {
            0 => Fullscreen::Off,
            1 => Fullscreen::Maximized,
            _ => Fullscreen::Full,
        }
    }

    /// The code of Hyprland's `fullscreen` field (Full: 2).
    pub fn code(self) -> i64 {
        match self {
            Fullscreen::Off => 0,
            Fullscreen::Maximized => 1,
            Fullscreen::Full => 2,
        }
    }

    /// The name `window.set` uses.
    pub fn name(self) -> &'static str {
        match self {
            Fullscreen::Off => "off",
            Fullscreen::Maximized => "maximized",
            Fullscreen::Full => "fullscreen",
        }
    }

    /// Not off (maximized counts, as `fullscreen != 0` did).
    pub fn on(self) -> bool {
        self != Fullscreen::Off
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MONITORS: &str = r#"[{"id":0,"name":"DP-2","width":3440,"height":1440,"scale":1.0,"activeWorkspace":{"id":1,"name":"1"},"focused":true},
        {"id":1,"name":"eDP-1","width":1920,"height":1200,"scale":1.5,"activeWorkspace":{"id":11,"name":"11"},"specialWorkspace":{"name":""},"focused":false}]"#;

    fn client(json: &str, monitors: &[Monitor]) -> Client {
        let mut c: Client = serde_json::from_str(json).unwrap();
        c.neutral(monitors);
        c
    }

    #[test]
    fn hyprland_json_gets_neutral_fields() {
        let mons: Vec<Monitor> = serde_json::from_str(MONITORS).unwrap();
        let c = client(r#"{"address":"0x1","workspace":{"id":11,"name":"11"},"monitor":1,"fullscreen":2}"#, &mons);
        assert_eq!((c.output.as_str(), c.place.clone(), c.full), ("eDP-1", Place::Workspace(11), Fullscreen::Full));
        let c = client(r#"{"address":"0x2","workspace":{"id":1,"name":"1"},"monitor":0,"fullscreen":1}"#, &mons);
        assert_eq!((c.output.as_str(), c.place.clone(), c.full), ("DP-2", Place::Workspace(1), Fullscreen::Maximized));
        // Hyprland 0.57: a special workspace has no id; the name stays whole.
        let c = client(r#"{"address":"0x3","workspace":{"name":"special:minimized"},"monitor":0}"#, &mons);
        assert_eq!(c.place, Place::Special("special:minimized".into()));
        assert_eq!(c.full, Fullscreen::Off);
        // A named workspace has a negative id (about -1337) and is no special workspace.
        let c = client(r#"{"address":"0x5","workspace":{"id":-1337,"name":"foo"},"monitor":0}"#, &mons);
        assert_eq!(c.place, Place::Workspace(-1337));
        assert!(!c.place.is_special());
        // A monitor id the list doesn't know (-1: none) gives no output.
        let c = client(r#"{"address":"0x4","workspace":{"id":-98,"name":"special:x"},"monitor":-1}"#, &mons);
        assert_eq!((c.output.as_str(), c.place.is_special()), ("", true));
    }

    #[test]
    fn fullscreen_codes_round_trip() {
        for (code, f) in [(0, Fullscreen::Off), (1, Fullscreen::Maximized), (2, Fullscreen::Full), (3, Fullscreen::Full)] {
            assert_eq!(Fullscreen::from_code(code), f);
            assert_eq!(f.on(), code != 0);
        }
        for f in [Fullscreen::Off, Fullscreen::Maximized, Fullscreen::Full] {
            assert_eq!(Fullscreen::from_code(f.code()), f);
        }
        assert_eq!(Fullscreen::from_code(3).name(), "fullscreen");
    }

    #[test]
    fn place_labels() {
        assert_eq!(Place::Workspace(3).label(), "3");
        assert_eq!(Place::Island(4).label(), "4");
        assert_eq!(Place::Special("special:luneo-min".into()).label(), "special:luneo-min");
        assert!(Place::Special("special:luneo-min".into()).is_named("special:luneo-min"));
        assert!(!Place::Workspace(1).is_named("special:luneo-min"));
        assert_eq!(Place::Floating.label(), "");
    }

    #[test]
    fn place_names() {
        let ws = |id: i64, name: &str| crate::hypr::Workspace { id, name: name.into(), monitor: String::new(), windows: 0 };
        let isle = |id: u32, name: &str| crate::wmc::Island { id, name: name.into(), index: 0, layout: String::new() };
        let wss = [ws(1, "1"), ws(-1337, "foo")];
        let isles = [isle(4, "games")];
        assert_eq!(place_name_in(&Place::Workspace(1), &wss, &isles), "1");
        assert_eq!(place_name_in(&Place::Workspace(-1337), &wss, &isles), "foo", "named workspace: negative id, name from the model");
        assert_eq!(place_name_in(&Place::Workspace(5), &wss, &isles), "5", "unknown to the model: the id");
        assert_eq!(place_name_in(&Place::Island(4), &wss, &isles), "games");
        assert_eq!(place_name_in(&Place::Island(9), &wss, &isles), "");
        assert_eq!(place_name_in(&Place::Special("special:minimized".into()), &wss, &isles), "special:minimized");
        assert_eq!(place_name_in(&Place::Floating, &wss, &isles), "");
        assert_eq!(place_name_in(&Place::Pending("new".into()), &wss, &isles), "new");
        assert_eq!(Place::Pending("new".into()).label(), "new");
        // A client from a fresh Hyprland list names its workspace before the model knows it.
        let j = r#"{"address":"0x1","workspace":{"id":-1338,"name":"name:bar"},"monitor":0}"#;
        let mut c: Client = serde_json::from_str(j).unwrap();
        c.neutral(&[]);
        assert_eq!(fresh_name(&c).as_deref(), Some("name:bar"));
        assert_eq!(place_name_in(&c.place, &wss, &isles), "-1338", "the model alone lags");
        c.place = Place::Island(4);
        assert_eq!(fresh_name(&c), None);
    }

    #[test]
    fn luneo_wm_places() {
        assert_eq!(Place::of_island(0), Place::Floating);
        assert_eq!(Place::of_island(4), Place::Island(4));
        assert_eq!(Place::of_island(4).id(), Some(4));
        assert_eq!(Place::Floating.id(), None);
    }
}
