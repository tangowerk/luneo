//! The TV set's mode while a game runs: the `mode` of its [[beam]] in luneo.toml, put back afterwards.

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use luneo_beam_proto::Mode;
use serde_json::Value;
use toml_edit::DocumentMut;

pub struct Screen {
    conf: PathBuf,
    /// Notes the mode to put back, also for the next start after a crash.
    note: PathBuf,
    pub name: String,
    before: Setting,
    ours: Setting,
}

/// Mode and place of the picture (as `shift` in luneo.toml, `None`: not there).
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Setting {
    pub mode: String,
    pub shift: Option<[i16; 2]>,
}

/// Where the picture sits in each mode, set in the window. A mode nobody set has the TV's own `shift`.
fn places_path() -> PathBuf {
    crate::state_dir().join("picture.json")
}

fn places() -> BTreeMap<String, [i16; 2]> {
    std::fs::read(places_path()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

pub fn place(mode: &str) -> [i16; 2] {
    places().get(mode).copied().unwrap_or_else(|| {
        let text = std::fs::read_to_string(luneo_wmconf::default_path()).unwrap_or_default();
        find(&text, None).ok().and_then(|(_, s)| s.shift).unwrap_or_default()
    })
}

/// Moves the picture of a mode, at once if the TV set shows it. False: no room.
pub fn set_place(mode: &str, to: [i16; 2]) -> Result<bool, String> {
    if !matches!(Mode::from_name(mode), Some(Mode::Scart(s)) if s.shifted(to[0], to[1]).is_some()) {
        return Ok(false);
    }
    let mut all = places();
    all.insert(mode.into(), to);
    crate::library::write(&places_path(), &serde_json::to_string(&all).map_err(|e| e.to_string())?)?;
    let conf = luneo_wmconf::default_path();
    let text = std::fs::read_to_string(&conf).map_err(|e| e.to_string())?;
    if crate::library::running().is_some_and(|n| !n.monitor)
        && let Ok((name, now)) = find(&text, None)
        && now.mode == mode
    {
        write(&conf, &name, &Setting { mode: mode.into(), shift: Some(to) })?;
    }
    Ok(true)
}

/// Names of the screens that are there, and their first mode's rate in mHz; the active one first.
pub fn outputs() -> Vec<(String, u32)> {
    let Some(state) = state() else { return Vec::new() };
    let active = state["workspaces"].as_array().into_iter().flatten().find(|w| w["active"] == true).and_then(|w| w["output"].as_str());
    let rate = |o: &Value| o["modes"].as_str().and_then(|m| m.split(' ').next()?.split_once('@')?.1.parse().ok()).unwrap_or(60_000);
    let mut l: Vec<(String, u32)> = state["outputs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|o| o["enabled"] != false)
        .filter_map(|o| Some((o["name"].as_str()?.to_string(), rate(o))))
        .collect();
    l.sort_by_key(|o| Some(o.0.as_str()) != active);
    l
}

/// Whether a TV set is on.
pub fn tv() -> bool {
    outputs().iter().any(|o| o.0.starts_with("NET-"))
}

/// Puts RetroArch's window on a monitor (a window rule may send it to the TV set) once it is there.
pub fn to_monitor(output: String) {
    std::thread::spawn(move || {
        for _ in 0..100 {
            std::thread::sleep(Duration::from_millis(100));
            let Some(state) = state() else { continue };
            let is = |w: &&Value| w["app_id"].as_str().is_some_and(|a| a.to_lowercase().contains("retroarch"));
            let Some(w) = state["windows"].as_array().and_then(|l| l.iter().find(is)) else { continue };
            let id = w["id"].to_string();
            // Off and on: a full screen window keeps its size when it changes the screen.
            for args in [vec!["show-app", &id, &output], vec!["fullscreen", &id, "0"], vec!["fullscreen", &id, "1"], vec!["focus", &id]] {
                let _ = Command::new(crate::program("luneo-wm")).arg("msg").args(args).status();
                // Each size has to arrive before the next.
                std::thread::sleep(Duration::from_millis(250));
            }
            return;
        }
    });
}

impl Screen {
    /// Switches the TV set `name` (none: the first one) and waits until its screen has the size.
    pub fn switch(conf: PathBuf, state: &Path, name: Option<&str>, mode: &str) -> Result<Screen, String> {
        let text = std::fs::read_to_string(&conf).map_err(|e| format!("{}: {e}", conf.display()))?;
        let (name, now) = find(&text, name)?;
        let note = state.join(format!("mode-{name}"));
        let known = std::fs::read(&note).ok().and_then(|b| serde_json::from_slice::<Setting>(&b).ok());
        let before = known.filter(|s| Mode::from_name(&s.mode).is_some()).unwrap_or(now);
        crate::library::write(&note, &serde_json::to_string(&before).map_err(|e| e.to_string())?)?;
        let shift = places().get(mode).copied().or(before.shift);
        let screen = Screen { conf, note, name, before, ours: Setting { mode: mode.into(), shift } };
        // From here on dropping it puts the mode back.
        write(&screen.conf, &screen.name, &screen.ours)?;
        let m = Mode::from_name(mode).ok_or_else(|| format!("unknown mode {mode}"))?;
        let size = format!("{}x{}@", m.width(), m.height());
        let end = Instant::now() + Duration::from_secs(10);
        while !shows(&screen.output(), &size) {
            if Instant::now() > end {
                return Err(format!("The TV set {} isn't there or didn't switch to {mode}.", screen.name));
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        std::thread::sleep(Duration::from_millis(500));
        Ok(screen)
    }

    pub fn output(&self) -> String {
        format!("NET-{}", self.name)
    }
}

fn write(conf: &Path, name: &str, s: &Setting) -> Result<(), String> {
    let text = std::fs::read_to_string(conf).map_err(|e| format!("{}: {e}", conf.display()))?;
    let new = with(&text, name, s)?;
    if new == text {
        return Ok(());
    }
    // The file may be a link, and is read while we write.
    let real = conf.canonicalize().map_err(|e| e.to_string())?;
    let tmp = real.with_extension("toml.games");
    let rights = std::fs::metadata(&real).map_err(|e| e.to_string())?.permissions().mode() & 0o777;
    std::fs::write(&tmp, new)
        .and_then(|()| std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(rights)))
        .and_then(|()| std::fs::rename(&tmp, &real))
        .map_err(|e| format!("{}: {e}", real.display()))
}

impl Drop for Screen {
    fn drop(&mut self) {
        // Changed by somebody else meanwhile: that stays.
        let now = std::fs::read_to_string(&self.conf).ok().and_then(|t| find(&t, Some(&self.name)).ok());
        if now.is_some_and(|(_, s)| s.mode == self.ours.mode)
            && let Err(e) = write(&self.conf, &self.name, &self.before)
        {
            eprintln!("luneo-games: {e}");
            return;
        }
        let _ = std::fs::remove_file(&self.note);
    }
}

fn parse(text: &str) -> Result<DocumentMut, String> {
    text.parse().map_err(|e| format!("luneo.toml: {e}"))
}

/// Name and setting of a [[beam]] that is on.
fn find(text: &str, name: Option<&str>) -> Result<(String, Setting), String> {
    let shift = |b: &toml_edit::Table| {
        let a = b.get("shift")?.as_array()?;
        let n = |i| a.get(i).and_then(|v: &toml_edit::Value| v.as_integer()).and_then(|v| i16::try_from(v).ok());
        Some([n(0)?, n(1)?])
    };
    let doc = parse(text)?;
    let beams = doc.get("beam").and_then(|b| b.as_array_of_tables());
    beams
        .into_iter()
        .flatten()
        .filter(|b| b.get("enabled").and_then(|e| e.as_bool()).unwrap_or(true))
        .filter_map(|b| Some((b.get("name")?.as_str()?.to_string(), Setting { mode: b.get("mode")?.as_str()?.to_string(), shift: shift(b) })))
        .find(|(n, _)| name.is_none_or(|want| want == n))
        .ok_or_else(|| "No TV set in luneo.toml ([[beam]]).".to_string())
}

/// Only mode and shift change; comments and the rest stay as they are.
fn with(text: &str, name: &str, s: &Setting) -> Result<String, String> {
    let mut doc = parse(text)?;
    let beams = doc.get_mut("beam").and_then(|b| b.as_array_of_tables_mut()).ok_or("no [[beam]]")?;
    let beam = beams.iter_mut().find(|b| b.get("name").and_then(|n| n.as_str()) == Some(name)).ok_or("no such [[beam]]")?;
    let value = beam.get_mut("mode").and_then(|m| m.as_value_mut()).ok_or("[[beam]] without mode")?;
    let decor = value.decor().clone();
    *value = s.mode.as_str().into();
    *value.decor_mut() = decor;
    match s.shift {
        Some([x, y]) => {
            let new = toml_edit::Value::from_iter([i64::from(x), i64::from(y)]);
            match beam.get_mut("shift").and_then(|v| v.as_value_mut()) {
                Some(v) => {
                    let decor = v.decor().clone();
                    *v = new;
                    *v.decor_mut() = decor;
                }
                None => {
                    beam.insert("shift", toml_edit::Item::Value(new));
                }
            }
        }
        None => {
            beam.remove("shift");
        }
    }
    Ok(doc.to_string())
}

fn state() -> Option<Value> {
    let out = Command::new(crate::program("luneo-wm")).args(["msg", "state"]).output().ok()?;
    serde_json::from_slice(&out.stdout).ok()
}

fn shows(output: &str, size: &str) -> bool {
    let Some(state) = state() else { return false };
    state["outputs"].as_array().into_iter().flatten().any(|o| {
        o["name"] == output && o["enabled"] != false && o["modes"].as_str().is_some_and(|m| m.starts_with(size))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONF: &str = "# mine\n[[beam]] # off\nname = \"old\"\naddress = \"y\"\nmode = \"576i50\"\nenabled = false\n\n[[beam]]\nname = \"tv\"\naddress = \"x\"\nmode   = \"240p60-256\"  # NES\n\n[look]\ngap = 3\n";

    fn set(mode: &str, shift: Option<[i16; 2]>) -> Setting {
        Setting { mode: mode.into(), shift }
    }

    #[test]
    fn only_the_mode_changes() {
        assert_eq!(find(CONF, None).unwrap(), ("tv".into(), set("240p60-256", None)));
        assert!(find(CONF, Some("old")).is_err() && find("", None).is_err());
        let new = with(CONF, "tv", &set("288p50-320", None)).unwrap();
        assert_eq!(new, CONF.replace("240p60-256", "288p50-320"));
        assert_eq!(with(&new, "tv", &set("240p60-256", None)).unwrap(), CONF);
        let moved = with(CONF, "tv", &set("288p50-320", Some([8, -1]))).unwrap();
        assert_eq!(find(&moved, None).unwrap().1, set("288p50-320", Some([8, -1])));
        assert_eq!(luneo_wmconf::parse(&moved).unwrap().beams[1].shift, [8, -1]);
        assert_eq!(with(&moved, "tv", &set("240p60-256", None)).unwrap(), CONF);
    }

    #[test]
    fn put_back_unless_changed_meanwhile() {
        let dir = std::env::temp_dir().join(format!("luneo-games-screen-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (conf, note) = (dir.join("luneo.toml"), dir.join("mode-tv"));
        let screen = || Screen { conf: conf.clone(), note: note.clone(), name: "tv".into(), before: set("240p60-256", None), ours: set("288p50-320", Some([3, 0])) };
        std::fs::write(&conf, CONF).unwrap();
        std::fs::write(&note, "240p60-256").unwrap();
        let s = screen();
        write(&conf, "tv", &s.ours).unwrap();
        drop(s);
        assert_eq!(std::fs::read_to_string(&conf).unwrap(), CONF);
        assert!(!note.exists());
        let other = CONF.replace("240p60-256", "576i50");
        std::fs::write(&conf, &other).unwrap();
        drop(screen());
        assert_eq!(std::fs::read_to_string(&conf).unwrap(), other);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
