//! The TV set's mode while a game runs: the `mode` of its [[beam]] in luneo.toml, put back afterwards.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use luneo_beam_proto::Mode;
use toml_edit::DocumentMut;

pub struct Screen {
    conf: PathBuf,
    /// Notes the mode to put back, also for the next start after a crash.
    note: PathBuf,
    pub name: String,
    before: String,
    ours: String,
}

impl Screen {
    /// Switches the TV set `name` (none: the first one) and waits until its screen has the size.
    pub fn switch(conf: PathBuf, state: &Path, name: Option<&str>, mode: &str) -> Result<Screen, String> {
        let text = std::fs::read_to_string(&conf).map_err(|e| format!("{}: {e}", conf.display()))?;
        let (name, now) = find(&text, name)?;
        let note = state.join(format!("mode-{name}"));
        let before = std::fs::read_to_string(&note).ok().filter(|m| Mode::from_name(m).is_some()).unwrap_or(now);
        std::fs::write(&note, &before).map_err(|e| format!("{}: {e}", note.display()))?;
        let screen = Screen { conf, note, name, before, ours: mode.into() };
        // From here on dropping it puts the mode back.
        screen.write(mode)?;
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

    fn write(&self, mode: &str) -> Result<(), String> {
        let text = std::fs::read_to_string(&self.conf).map_err(|e| format!("{}: {e}", self.conf.display()))?;
        let new = with_mode(&text, &self.name, mode)?;
        if new == text {
            return Ok(());
        }
        // The file may be a link, and is read while we write.
        let real = self.conf.canonicalize().map_err(|e| e.to_string())?;
        let tmp = real.with_extension("toml.games");
        let rights = std::fs::metadata(&real).map_err(|e| e.to_string())?.permissions().mode() & 0o777;
        std::fs::write(&tmp, new)
            .and_then(|()| std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(rights)))
            .and_then(|()| std::fs::rename(&tmp, &real))
            .map_err(|e| format!("{}: {e}", real.display()))
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        // Changed by somebody else meanwhile: that stays.
        let now = std::fs::read_to_string(&self.conf).ok().and_then(|t| find(&t, Some(&self.name)).ok());
        if now.is_some_and(|(_, mode)| mode == self.ours)
            && let Err(e) = self.write(&self.before)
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

/// Name and mode of a [[beam]] that is on.
fn find(text: &str, name: Option<&str>) -> Result<(String, String), String> {
    let doc = parse(text)?;
    let beams = doc.get("beam").and_then(|b| b.as_array_of_tables());
    beams
        .into_iter()
        .flatten()
        .filter(|b| b.get("enabled").and_then(|e| e.as_bool()).unwrap_or(true))
        .filter_map(|b| Some((b.get("name")?.as_str()?.to_string(), b.get("mode")?.as_str()?.to_string())))
        .find(|(n, _)| name.is_none_or(|want| want == n))
        .ok_or_else(|| "No TV set in luneo.toml ([[beam]]).".to_string())
}

/// Only the mode changes; comments and the rest stay as they are.
fn with_mode(text: &str, name: &str, mode: &str) -> Result<String, String> {
    let mut doc = parse(text)?;
    let beams = doc.get_mut("beam").and_then(|b| b.as_array_of_tables_mut()).ok_or("no [[beam]]")?;
    let beam = beams.iter_mut().find(|b| b.get("name").and_then(|n| n.as_str()) == Some(name)).ok_or("no such [[beam]]")?;
    let value = beam.get_mut("mode").and_then(|m| m.as_value_mut()).ok_or("[[beam]] without mode")?;
    let decor = value.decor().clone();
    *value = mode.into();
    *value.decor_mut() = decor;
    Ok(doc.to_string())
}

fn shows(output: &str, size: &str) -> bool {
    let wm = crate::program("luneo-wm");
    let Ok(out) = Command::new(wm).args(["msg", "state"]).output() else { return false };
    let Ok(state) = serde_json::from_slice::<serde_json::Value>(&out.stdout) else { return false };
    state["outputs"].as_array().into_iter().flatten().any(|o| {
        o["name"] == output && o["enabled"] != false && o["modes"].as_str().is_some_and(|m| m.starts_with(size))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONF: &str = "# mine\n[[beam]] # off\nname = \"old\"\nmode = \"576i50\"\nenabled = false\n\n[[beam]]\nname = \"tv\"\naddress = \"x\"\nmode   = \"240p60-256\"  # NES\n\n[look]\ngap = 3\n";

    #[test]
    fn only_the_mode_changes() {
        assert_eq!(find(CONF, None).unwrap(), ("tv".into(), "240p60-256".into()));
        assert!(find(CONF, Some("old")).is_err() && find("", None).is_err());
        let new = with_mode(CONF, "tv", "288p50-320").unwrap();
        assert_eq!(new, CONF.replace("240p60-256", "288p50-320"));
        assert_eq!(with_mode(&new, "tv", "240p60-256").unwrap(), CONF);
    }

    #[test]
    fn put_back_unless_changed_meanwhile() {
        let dir = std::env::temp_dir().join(format!("luneo-games-screen-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (conf, note) = (dir.join("luneo.toml"), dir.join("mode-tv"));
        let screen = || Screen { conf: conf.clone(), note: note.clone(), name: "tv".into(), before: "240p60-256".into(), ours: "288p50-320".into() };
        std::fs::write(&conf, CONF).unwrap();
        std::fs::write(&note, "240p60-256").unwrap();
        let s = screen();
        s.write("288p50-320").unwrap();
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
