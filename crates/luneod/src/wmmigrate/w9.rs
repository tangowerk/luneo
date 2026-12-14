//! W9-0 (B-150): the user's `[[hypr.bind]]` → `[[bind]]`, once per config file.
//!
//! Same rules as pre-w8 (wmmigrate.rs): at luneod's start, before the config is parsed, only while
//! `luneo.toml.pre-w9` doesn't exist. The backup is written first (the file without `[[bind]]`, so
//! an older luneod can read it), then the entries move: an entry on keys `[[bind]]` already has is
//! dropped (it did nothing: `[[bind]]` wins, binds::user), the others are appended to `[[bind]]`
//! with their comments. The rest of `[hypr]` stays. With the backup present nothing happens.

use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::{Value as Json, json};
use toml_edit::{DocumentMut, Item};

/// What the pre-w9 step found (introspect `.wmconf.w9`).
#[derive(Default, Debug, Clone, Serialize)]
pub struct State {
    /// Entries moved by this start.
    pub now: usize,
    /// Entries dropped by this start (keys `[[bind]]` already had).
    pub dropped: usize,
    /// When it ran (the backup's mtime), None: not yet / nothing to move.
    pub done_at: Option<String>,
    pub backup: Option<String>,
    pub error: Option<String>,
}

impl State {
    pub fn json(&self) -> Json {
        json!({ "now": self.now, "dropped": self.dropped, "done_at": self.done_at, "backup": self.backup, "error": self.error })
    }
}

/// Result over one text.
#[derive(Default, Debug, PartialEq)]
pub struct Outcome {
    /// The new text, None when `[[hypr.bind]]` has nothing.
    pub text: Option<String>,
    pub moved: usize,
    pub dropped: usize,
}

pub fn backup_path(config: &Path) -> PathBuf {
    let mut s = config.as_os_str().to_os_string();
    s.push(".pre-w9");
    PathBuf::from(s)
}

/// Moves `[[hypr.bind]]` in `text` to `[[bind]]`; `today` goes into the comment above the first moved entry.
pub fn migrate(text: &str, today: &str) -> Result<Outcome, String> {
    let mut doc: DocumentMut = text.parse().map_err(|e: toml_edit::TomlError| e.to_string())?;
    let legacy: Vec<toml_edit::Table> = match doc.get("hypr").and_then(|h| h.get("bind")) {
        None => return Ok(Outcome::default()),
        Some(i) => i.as_array_of_tables().ok_or("hypr.bind is not an array of tables")?.iter().cloned().collect(),
    };
    if legacy.is_empty() {
        return Ok(Outcome::default());
    }
    let norm = |t: &toml_edit::Table| t.get("keys").and_then(Item::as_str).map(crate::binds::norm_keys);
    let taken: Vec<String> = match doc.get("bind") {
        None => Vec::new(),
        Some(i) => i.as_array_of_tables().ok_or("bind is not an array of tables")?.iter().filter_map(norm).collect(),
    };
    let mut out = Outcome::default();
    let mut pos = super::last_position(doc.as_table()) + 1;
    let mut moved = Vec::new();
    for mut t in legacy {
        if norm(&t).is_some_and(|k| taken.contains(&k)) {
            out.dropped += 1;
            continue;
        }
        if moved.is_empty() {
            let prefix = t.decor().prefix().and_then(|p| p.as_str()).unwrap_or("").trim_start_matches('\n').to_string();
            t.decor_mut().set_prefix(format!("\n# Key binds: moved from [[hypr.bind]] on {today} (backup: luneo.toml.pre-w9)\n{prefix}"));
        }
        t.set_position(Some(pos));
        pos += 1;
        moved.push(t);
    }
    out.moved = moved.len();
    let hypr = doc.get_mut("hypr").and_then(Item::as_table_like_mut).ok_or("hypr is not a table")?;
    hypr.remove("bind");
    if hypr.is_empty() {
        doc.as_table_mut().remove("hypr");
    }
    if !moved.is_empty() {
        let arr = doc.as_table_mut().entry("bind").or_insert(Item::ArrayOfTables(toml_edit::ArrayOfTables::new()));
        let arr = arr.as_array_of_tables_mut().ok_or("bind is not an array of tables")?;
        for t in moved {
            arr.push(t);
        }
    }
    let new = doc.to_string();
    crate::config::Config::parse(&new).map_err(|e| format!("the migrated config would not be valid, nothing written: {e}"))?;
    luneo_wmconf::parse(&new).map_err(|e| format!("the migrated config would not be valid, nothing written: {e}"))?;
    out.text = Some(new);
    Ok(out)
}

/// The backup's text: the file without `[[bind]]` (an older luneod rejects the section).
pub fn pre_w9(text: &str) -> Result<String, String> {
    let mut doc: DocumentMut = text.parse().map_err(|e: toml_edit::TomlError| e.to_string())?;
    if doc.remove("bind").is_none() {
        return Ok(text.to_string());
    }
    Ok(doc.to_string())
}

/// Runs the step on the file at `path` once (luneod start, after pre-w8). Never fails: errors end
/// up in the state.
pub fn run(path: &Path, today: &str) -> State {
    let mut st = State::default();
    let backup = backup_path(path);
    if !backup.exists() {
        let res = (|| -> Result<Outcome, String> {
            let text = crate::config::read(path)?;
            if text.trim().is_empty() {
                return Ok(Outcome::default());
            }
            let out = migrate(&text, today)?;
            let Some(new) = &out.text else { return Ok(out) };
            super::write_new(&backup, &pre_w9(&text)?)?;
            if let Err(e) = crate::config::write(path, new) {
                return Err(match std::fs::remove_file(&backup) {
                    Ok(()) => e,
                    Err(r) => format!("{e}; the backup {} could not be removed ({r}): delete it and restart luneod", backup.display()),
                });
            }
            Ok(out)
        })();
        match res {
            Ok(out) => {
                if out.text.is_some() {
                    eprintln!("luneod: key binds: moved {} from [[hypr.bind]] to [[bind]] ({} dropped)", out.moved, out.dropped);
                }
                (st.now, st.dropped) = (out.moved, out.dropped);
            }
            Err(e) => {
                eprintln!("luneod: key binds not moved to [[bind]]: {e}");
                st.error = Some(e);
            }
        }
    }
    if backup.exists() {
        st.done_at = super::mtime(&backup).or_else(|| Some("?".into()));
        st.backup = Some(backup.display().to_string());
    }
    st
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEXT: &str = r#"# my config
[panel]
battery_low = 20

[hypr.general]
gaps_in = 2

# my volume key
[[hypr.bind]]
keys = "XF86AudioRaiseVolume"
luneo = "volume +5"

[[hypr.bind]]
keys = "SUPER + W"
unbind = true

[[bind]]
keys = "super + w"
exec = "kitty"
"#;

    #[test]
    fn moves_and_drops() {
        let out = migrate(TEXT, "2026-12-14").unwrap();
        assert_eq!((out.moved, out.dropped), (1, 1));
        let new = out.text.unwrap();
        let c = crate::config::Config::parse(&new).unwrap();
        let keys: Vec<&str> = c.bind.iter().map(|b| b["keys"].as_str().unwrap()).collect();
        assert_eq!(keys, ["super + w", "XF86AudioRaiseVolume"]);
        assert!(!c.hypr.contains_key("bind"));
        assert_eq!(c.hypr["general"]["gaps_in"].as_integer(), Some(2));
        assert!(new.contains("# Key binds: moved from [[hypr.bind]] on 2026-12-14 (backup: luneo.toml.pre-w9)\n# my volume key\n[[bind]]\nkeys = \"XF86AudioRaiseVolume\""), "{new}");
        assert!(new.starts_with("# my config\n[panel]"), "{new}");
        // Again: nothing left.
        assert_eq!(migrate(&new, "x").unwrap(), Outcome::default());
    }

    #[test]
    fn empty_hypr_goes_and_backup_is_old_readable() {
        let text = "[[hypr.bind]]\nkeys = \"SUPER + J\"\nexec = \"j\"\n";
        let new = migrate(text, "d").unwrap().text.unwrap();
        assert!(!crate::config::Config::parse(&new).unwrap().hypr.contains_key("bind") && !new.lines().any(|l| l.starts_with("[hypr") || l.starts_with("[[hypr")), "{new}");
        assert_eq!(pre_w9(text).unwrap(), text);
        assert_eq!(pre_w9("[[bind]]\nkeys = \"A\"\n\n[panel]\nbattery_low = 20\n").unwrap(), "\n[panel]\nbattery_low = 20\n");
        assert_eq!(migrate("[panel]\nbattery_low = 20\n", "d").unwrap(), Outcome::default());
    }

    #[test]
    fn run_once_with_backup() {
        let dir = std::env::temp_dir().join(format!("luneo-w9-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("luneo.toml");
        std::fs::write(&path, TEXT).unwrap();
        let st = run(&path, "2026-12-14");
        assert_eq!((st.now, st.dropped, st.error.as_deref()), (1, 1, None));
        assert!(st.done_at.is_some());
        let bak = std::fs::read_to_string(backup_path(&path)).unwrap();
        assert!(bak.contains("[[hypr.bind]]") && !bak.contains("[[bind]]"));
        // Gate closed: a [[hypr.bind]] added afterwards stays where it is.
        let later = format!("{}\n[[hypr.bind]]\nkeys = \"SUPER + Z\"\nexec = \"z\"\n", std::fs::read_to_string(&path).unwrap());
        std::fs::write(&path, &later).unwrap();
        let st = run(&path, "x");
        assert_eq!(st.now, 0);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), later);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
