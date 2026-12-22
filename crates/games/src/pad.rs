//! What the buttons of the controller do: a default per system, changeable per system and per game.

use std::collections::BTreeMap;
use std::path::Path;

use crate::catalogue::System;
use crate::{library, state_dir};

/// Button of an Xbox controller, its name in RetroArch (a RetroPad has A and B, X and Y the other way round) and number.
pub const BUTTONS: [(&str, &str, i32); 10] = [
    ("A", "b", 0),
    ("B", "a", 8),
    ("X", "y", 1),
    ("Y", "x", 9),
    ("LB", "l", 10),
    ("RB", "r", 11),
    ("LT", "l2", 12),
    ("RT", "r2", 13),
    ("View", "select", 2),
    ("Menu", "start", 3),
];

pub const NOTHING: &str = "Nothing";

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Does {
    /// The core's button with this number.
    Pad(i32),
    /// A key, as VICE's options name it.
    Key(&'static str),
}

/// Button → name of what it does; only what differs from the system's default.
pub type Map = BTreeMap<String, String>;

fn path() -> std::path::PathBuf {
    state_dir().join("pads.json")
}

fn load() -> BTreeMap<String, Map> {
    std::fs::read(path()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

/// What each button does in a game (`None`: in all games of the system), in the order of [`BUTTONS`].
pub fn layout(s: &System, game: Option<&Path>) -> [&'static str; 10] {
    resolve(s, &load(), game)
}

fn resolve(s: &System, all: &BTreeMap<String, Map>, game: Option<&Path>) -> [&'static str; 10] {
    let mut now = s.pad;
    let game = game.map(|g| g.display().to_string());
    for m in [Some(s.id), game.as_deref()].into_iter().flatten().filter_map(|k| all.get(k)) {
        for (i, b) in BUTTONS.iter().enumerate() {
            let named = m.get(b.0).and_then(|d| if d == NOTHING { Some(NOTHING) } else { s.does.iter().map(|x| x.0).find(|n| n == d) });
            now[i] = named.unwrap_or(now[i]);
        }
    }
    now
}

pub fn set(s: &System, game: Option<&Path>, button: usize, does: &str) -> Result<(), String> {
    let mut all = load();
    let key = game.map_or(s.id.to_string(), |g| g.display().to_string());
    all.entry(key).or_default().insert(BUTTONS[button].0.into(), does.into());
    library::write(&path(), &serde_json::to_string_pretty(&all).map_err(|e| e.to_string())?)
}

/// Back to the default (a game: to what its system has).
pub fn reset(s: &System, game: Option<&Path>) -> Result<(), String> {
    let mut all = load();
    all.remove(&game.map_or(s.id.to_string(), |g| g.display().to_string()));
    library::write(&path(), &serde_json::to_string_pretty(&all).map_err(|e| e.to_string())?)
}

/// RetroArch's remap file, and options of the core for keys.
pub fn files(s: &System, layout: &[&str; 10]) -> (String, Vec<(String, String)>) {
    let (mut remap, mut options) = (String::new(), Vec::new());
    let keys = s.does.iter().any(|d| matches!(d.1, Does::Key(_)));
    for ((_, name, id), does) in BUTTONS.iter().zip(layout) {
        let does = s.does.iter().find(|d| d.0 == *does).map(|d| d.1);
        let (to, key) = match does {
            None => (-1, "---"),
            Some(Does::Pad(n)) => (n, "---"),
            // Button 0 stays the joystick's fire for whoever is mapped to it: its key moves to a button nobody has.
            Some(Does::Key(k)) if *id == 0 => {
                options.push(("vice_mapper_l3".to_string(), k.to_string()));
                (14, "---")
            }
            Some(Does::Key(k)) => (*id, k),
        };
        remap += &format!("input_player1_btn_{name} = \"{to}\"\n");
        if keys {
            options.push((format!("vice_mapper_{name}"), key.to_string()));
        }
    }
    (remap, options)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalogue::{SYSTEMS, by_id};

    #[test]
    fn defaults_are_known() {
        for s in SYSTEMS {
            for d in s.pad {
                assert!(d == NOTHING || s.does.iter().any(|x| x.0 == d), "{}: {d}", s.id);
            }
        }
    }

    #[test]
    fn game_over_system_over_default() {
        let s = by_id("snes").unwrap();
        let m = |b: &str, d: &str| Map::from([(b.to_string(), d.to_string())]);
        let all = BTreeMap::from([("snes".into(), m("A", "A")), ("/g".into(), m("B", NOTHING))]);
        assert_eq!(resolve(s, &all, Some(Path::new("/g")))[..3], ["A", NOTHING, "Y"]);
        assert_eq!(resolve(s, &all, None)[..3], ["A", "A", "Y"]);
        let odd = BTreeMap::from([("snes".into(), m("A", "no such thing"))]);
        assert_eq!(resolve(s, &odd, None), s.pad);
    }

    #[test]
    fn keys_and_fire() {
        let s = by_id("c64").unwrap();
        let mut l = s.pad;
        (l[0], l[2]) = ("Space", "Fire");
        let (remap, options) = files(s, &l);
        assert!(remap.contains("btn_b = \"14\"") && remap.contains("btn_y = \"0\"") && remap.contains("btn_start = \"3\""), "{remap}");
        let has = |k: &str, v: &str| options.iter().any(|o| o.0 == k && o.1 == v);
        assert!(has("vice_mapper_l3", "RETROK_SPACE") && has("vice_mapper_b", "---") && has("vice_mapper_start", "RETROK_1"));
        let (remap, options) = files(by_id("nes").unwrap(), &by_id("nes").unwrap().pad);
        assert!(remap.contains("btn_a = \"8\"") && remap.contains("btn_l = \"-1\"") && options.is_empty());
    }
}
