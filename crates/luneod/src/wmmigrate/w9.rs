//! W9-0 (B-150): the user's `[[hypr.bind]]` → `[[bind]]`, once per config file; since W9-1 also
//! `[[hypr.exec]]` → `[[autostart]]` and `[hypr.env]` → `[env]`.
//!
//! Same rules as pre-w8 (wmmigrate.rs): at luneod's start, before the config is parsed, only while
//! `luneo.toml.pre-w9` doesn't exist. The backup is written first (the file without `[[bind]]`, so
//! an older luneod can read it), then the entries move: an entry on keys `[[bind]]` already has is
//! dropped (it did nothing: `[[bind]]` wins, binds::user), the others are appended to `[[bind]]`
//! with their comments. Autostart and environment move the same way (a command or name the new
//! section already has is dropped; luneo's old Hyprland plumbing command too). The rest of `[hypr]`
//! stays. With the backup present nothing happens.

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

/// luneo's Hyprland-era default autostart entry: luneo-wm's session does it itself.
const PLUMBING: &str = "dbus-update-activation-environment --systemd --all";

/// Moves `[[hypr.bind]]`, `[[hypr.exec]]` and `[hypr.env]` in `text` to `[[bind]]`, `[[autostart]]`
/// and `[env]`; `today` goes into the comment above the first moved entry of each.
pub fn migrate(text: &str, today: &str) -> Result<Outcome, String> {
    let mut doc: DocumentMut = text.parse().map_err(|e: toml_edit::TomlError| e.to_string())?;
    let mut out = Outcome::default();
    let any = ["bind", "exec", "env"].iter().any(|k| doc.get("hypr").and_then(|h| h.get(k)).is_some());
    if !any {
        return Ok(out);
    }
    binds(&mut doc, today, &mut out)?;
    autostart(&mut doc, today, &mut out)?;
    env(&mut doc, today, &mut out)?;
    if let Some(hypr) = doc.get("hypr").and_then(Item::as_table_like)
        && hypr.is_empty()
    {
        doc.as_table_mut().remove("hypr");
    }
    let new = doc.to_string();
    crate::config::Config::parse(&new).map_err(|e| format!("the migrated config would not be valid, nothing written: {e}"))?;
    luneo_wmconf::parse(&new).map_err(|e| format!("the migrated config would not be valid, nothing written: {e}"))?;
    out.text = Some(new);
    Ok(out)
}

/// Takes `[hypr.<key>]` out of `doc` (None: not there).
fn take_hypr(doc: &mut DocumentMut, key: &str) -> Result<Option<Item>, String> {
    let Some(hypr) = doc.get_mut("hypr") else { return Ok(None) };
    let hypr = hypr.as_table_like_mut().ok_or("hypr is not a table")?;
    Ok(hypr.remove(key))
}

/// Appends `moved` to the top-level `[[name]]`, the first one with a comment.
fn append(doc: &mut DocumentMut, name: &str, label: &str, from: &str, today: &str, mut moved: Vec<toml_edit::Table>) -> Result<(), String> {
    if moved.is_empty() {
        return Ok(());
    }
    let mut pos = super::last_position(doc.as_table()) + 1;
    for (i, t) in moved.iter_mut().enumerate() {
        if i == 0 {
            let prefix = t.decor().prefix().and_then(|p| p.as_str()).unwrap_or("").trim_start_matches('\n').to_string();
            t.decor_mut().set_prefix(format!("\n# {label}: moved from {from} on {today} (backup: luneo.toml.pre-w9)\n{prefix}"));
        }
        t.set_position(Some(pos));
        pos += 1;
    }
    let arr = doc.as_table_mut().entry(name).or_insert(Item::ArrayOfTables(toml_edit::ArrayOfTables::new()));
    let arr = arr.as_array_of_tables_mut().ok_or_else(|| format!("{name} is not an array of tables"))?;
    for t in moved {
        arr.push(t);
    }
    Ok(())
}

fn autostart(doc: &mut DocumentMut, today: &str, out: &mut Outcome) -> Result<(), String> {
    let Some(item) = take_hypr(doc, "exec")? else { return Ok(()) };
    let legacy = item.as_array_of_tables().ok_or("hypr.exec is not an array of tables")?;
    let cmd = |t: &toml_edit::Table| t.get("cmd").and_then(Item::as_str).map(|c| c.trim().to_string());
    let taken: Vec<String> = match doc.get("autostart") {
        None => Vec::new(),
        Some(i) => i.as_array_of_tables().ok_or("autostart is not an array of tables")?.iter().filter_map(cmd).collect(),
    };
    let mut moved = Vec::new();
    for t in legacy.iter() {
        match cmd(t) {
            Some(c) if c != PLUMBING && !taken.contains(&c) => moved.push(t.clone()),
            _ => out.dropped += 1,
        }
    }
    out.moved += moved.len();
    append(doc, "autostart", "Autostart", "[[hypr.exec]]", today, moved)
}

fn env(doc: &mut DocumentMut, today: &str, out: &mut Outcome) -> Result<(), String> {
    let Some(item) = take_hypr(doc, "env")? else { return Ok(()) };
    let legacy = item.as_table_like().ok_or("hypr.env is not a table")?;
    if doc.get("env").is_none() {
        let mut t = toml_edit::Table::new();
        t.set_position(Some(super::last_position(doc.as_table()) + 1));
        t.decor_mut().set_prefix(format!("\n# Environment: moved from [hypr.env] on {today} (backup: luneo.toml.pre-w9)\n"));
        doc.as_table_mut().insert("env", Item::Table(t));
    }
    let env = doc.get_mut("env").and_then(Item::as_table_like_mut).ok_or("env is not a table")?;
    for (k, v) in legacy.iter() {
        if env.contains_key(k) {
            out.dropped += 1;
        } else {
            env.insert(k, v.clone());
            out.moved += 1;
        }
    }
    Ok(())
}

fn binds(doc: &mut DocumentMut, today: &str, out: &mut Outcome) -> Result<(), String> {
    let legacy: Vec<toml_edit::Table> = match doc.get("hypr").and_then(|h| h.get("bind")) {
        None => return Ok(()),
        Some(i) => i.as_array_of_tables().ok_or("hypr.bind is not an array of tables")?.iter().cloned().collect(),
    };
    let norm = |t: &toml_edit::Table| t.get("keys").and_then(Item::as_str).map(crate::binds::norm_keys);
    let taken: Vec<String> = match doc.get("bind") {
        None => Vec::new(),
        Some(i) => i.as_array_of_tables().ok_or("bind is not an array of tables")?.iter().filter_map(norm).collect(),
    };
    let (moved, dropped): (Vec<_>, Vec<_>) = legacy.into_iter().partition(|t| !norm(t).is_some_and(|k| taken.contains(&k)));
    out.dropped += dropped.len();
    out.moved += moved.len();
    take_hypr(doc, "bind")?;
    append(doc, "bind", "Key binds", "[[hypr.bind]]", today, moved)
}

/// The backup's text: the file without `[[bind]]`, `[[autostart]]` and `[env]` (an older luneod
/// rejects those sections).
pub fn pre_w9(text: &str) -> Result<String, String> {
    let mut doc: DocumentMut = text.parse().map_err(|e: toml_edit::TomlError| e.to_string())?;
    let removed = ["bind", "autostart", "env"].iter().filter(|k| doc.remove(k).is_some()).count();
    if removed == 0 {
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
                    eprintln!("luneod: pre-w9: moved {} entries from [hypr] to [[bind]]/[[autostart]]/[env] ({} dropped)", out.moved, out.dropped);
                }
                (st.now, st.dropped) = (out.moved, out.dropped);
            }
            Err(e) => {
                eprintln!("luneod: pre-w9: [hypr] entries not moved: {e}");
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
    fn moves_autostart_and_env() {
        let text = "[hypr.env]\nFOO = \"1\"\nBAR = \"old\"\n\n[[hypr.exec]]\ncmd = \"dbus-update-activation-environment --systemd --all\"\n\n# bar\n[[hypr.exec]]\ncmd = \"waybar\"\n\n[[hypr.exec]]\ncmd = \"nm-applet\"\nenabled = false\n\n[env]\nBAR = \"new\"\n";
        let out = migrate(text, "d").unwrap();
        assert_eq!((out.moved, out.dropped), (3, 2));
        let new = out.text.unwrap();
        let c = crate::config::Config::parse(&new).unwrap();
        assert!(c.hypr.is_empty(), "{new}");
        assert_eq!(c.env["FOO"].as_str(), Some("1"));
        assert_eq!(c.env["BAR"].as_str(), Some("new"));
        assert_eq!(crate::sessenv::autostart(&c.autostart), ["waybar"]);
        assert_eq!(c.autostart.len(), 2);
        assert!(new.contains("# Autostart: moved from [[hypr.exec]] on d (backup: luneo.toml.pre-w9)\n# bar\n[[autostart]]\ncmd = \"waybar\""), "{new}");
        let bak = pre_w9(&new).unwrap();
        assert!(!bak.contains("[env]") && !bak.contains("autostart"), "{bak}");
        // Without an [env] yet: a new table with the comment.
        let new = migrate("[hypr.env]\nFOO = \"1\"\n", "d").unwrap().text.unwrap();
        assert!(new.contains("# Environment: moved from [hypr.env] on d (backup: luneo.toml.pre-w9)\n[env]\nFOO = \"1\""), "{new}");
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
