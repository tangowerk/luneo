//! R1 (SPEC 2026-12-16): islands became workspaces. At every luneod start, before the config is
//! parsed, the old island keys of luneo.toml are renamed: `[island]` / `[[island.rule]]` →
//! `[workspace]` / `[[workspace.rule]]`, and `island = …` of a `[[window_rule]]` → `workspace = …`.
//! Comments, order and everything else stay. The first time it changes something it keeps the
//! file as it was in `luneo.toml.pre-r1`. A file without old keys is not touched.
//!
//! R2 (KC 2026-12-16): luneo places no window by its folder any more. `[[workspace.rule]]`
//! entries become `[[window_rule]]`s with the same app/title and `workspace` (the rule's dir as a
//! name) and `output` (its monitor); "focused" rules and layouts go. `[workspace]` goes when empty.
//! Backup `luneo.toml.pre-r2` (once).

use std::path::Path;

use toml_edit::{DocumentMut, Item};

/// The file with the old keys renamed and the backup's suffix ("pre-r1": islands, "pre-r2":
/// workspace rules); None when it has none.
pub fn migrate(text: &str) -> Result<Option<(String, &'static str)>, String> {
    let mut doc: DocumentMut = text.parse().map_err(|e: toml_edit::TomlError| e.to_string())?;
    let mut changed = false;
    if let Some(old) = doc.as_table_mut().remove("island") {
        changed = true;
        match doc.get_mut("workspace").and_then(|w| w.as_table_like_mut()) {
            // Both: the island rules come after the workspace's own.
            Some(ws) => {
                let rules = old.as_table_like().and_then(|t| t.get("rule")).and_then(|r| r.as_array_of_tables()).cloned();
                if let Some(rules) = rules {
                    match ws.get_mut("rule").and_then(|r| r.as_array_of_tables_mut()) {
                        Some(have) => rules.iter().for_each(|t| have.push(t.clone())),
                        None => {
                            ws.insert("rule", Item::ArrayOfTables(rules));
                        }
                    }
                }
            }
            None => {
                doc.as_table_mut().insert("workspace", old);
            }
        }
    }
    if let Some(rules) = doc.get_mut("window_rule").and_then(|r| r.as_array_of_tables_mut()) {
        for t in rules.iter_mut() {
            if let Some(v) = t.remove("island") {
                changed = true;
                if !t.contains_key("workspace") {
                    t.insert("workspace", v);
                }
            }
        }
    }
    let rules = rules_to_window_rules(&mut doc);
    Ok(match (changed, rules) {
        (true, _) => Some((doc.to_string(), "pre-r1")),
        (false, true) => Some((doc.to_string(), "pre-r2")),
        (false, false) => None,
    })
}

/// `[[workspace.rule]]` → `[[window_rule]]` (R2). Returns whether there were any.
fn rules_to_window_rules(doc: &mut DocumentMut) -> bool {
    let Some(ws) = doc.get_mut("workspace").and_then(|w| w.as_table_like_mut()) else { return false };
    let Some(old) = ws.remove("rule") else { return false };
    let empty = ws.is_empty();
    if empty {
        doc.as_table_mut().remove("workspace");
    }
    let Some(old) = old.as_array_of_tables() else { return true };
    let mut names: Vec<String> = doc
        .get("window_rule")
        .and_then(|r| r.as_array_of_tables())
        .map(|r| r.iter().filter_map(|t| t.get("name").and_then(|n| n.as_str()).map(str::to_string)).collect())
        .unwrap_or_default();
    let mut new = Vec::new();
    for t in old.iter() {
        let get = |k: &str| t.get(k).and_then(|v| v.as_str()).map(str::trim).unwrap_or_default().to_string();
        let (app, title, dir, monitor) = (get("app"), get("title"), get("dir"), get("monitor"));
        let workspace = match dir.as_str() {
            "" | "focused" => None,
            "home" => Some("~".to_string()),
            d => Some(d.to_string()),
        };
        if (app.is_empty() && title.is_empty()) || (workspace.is_none() && monitor.is_empty()) {
            continue;
        }
        let base = format!("{}-workspace", if app.is_empty() { "title" } else { app.as_str() });
        let mut name = base.clone();
        let mut n = 2;
        while names.contains(&name) {
            name = format!("{base}-{n}");
            n += 1;
        }
        names.push(name.clone());
        let mut m = toml_edit::InlineTable::new();
        if !app.is_empty() {
            m.insert("app_id", regex_lite::escape(&app).into());
        }
        if !title.is_empty() {
            m.insert("title", format!(".*{}.*", regex_lite::escape(&title)).into());
        }
        let mut r = toml_edit::Table::new();
        r.insert("name", toml_edit::value(name));
        r.insert("match", toml_edit::value(m));
        if let Some(w) = workspace {
            r.insert("workspace", toml_edit::value(w));
        }
        if !monitor.is_empty() {
            r.insert("output", toml_edit::value(monitor));
        }
        new.push(r);
    }
    if new.is_empty() {
        return true;
    }
    if doc.get("window_rule").and_then(|r| r.as_array_of_tables()).is_none() {
        doc.as_table_mut().insert("window_rule", Item::ArrayOfTables(toml_edit::ArrayOfTables::new()));
    }
    if let Some(have) = doc.get_mut("window_rule").and_then(|r| r.as_array_of_tables_mut()) {
        new.into_iter().for_each(|t| have.push(t));
    }
    true
}

/// Renames the old keys of the config at `path` (luneod start). Never fails: errors are logged.
pub fn run(path: &Path) {
    let Ok(text) = crate::config::read(path) else { return };
    match migrate(&text) {
        Ok(None) => {}
        Ok(Some((new, suffix))) => {
            let backup = path.with_file_name(format!("luneo.toml.{suffix}"));
            if !backup.exists()
                && let Err(e) = std::fs::write(&backup, &text)
            {
                eprintln!("luneod: config migration ({suffix}): no backup ({e}), the config stays as it is");
                return;
            }
            match crate::config::write(path, &new) {
                Ok(()) => eprintln!("luneod: config: old workspace keys migrated ({})", backup.display()),
                Err(e) => eprintln!("luneod: config: old workspace keys not migrated: {e}"),
            }
        }
        Err(e) => eprintln!("luneod: config: old workspace keys not migrated: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn island_keys_become_window_rules() {
        let text = "# mine\n[desktop]\nterminal = \"kitty\"\n\n[island]\n\n[[island.rule]]\napp = \"steam\"\ndir = \"Games\"\n\n\
                    [[island.rule]]\napp = \"vidlib\"\ndir = \"vids\"\nmonitor = \"DP-2\"\n\n\
                    [[window_rule]]\nname = \"g\"\nmatch = { app_id = \"game\" }\nisland = \"Games\"\n";
        let (new, suffix) = migrate(text).unwrap().unwrap();
        assert_eq!(suffix, "pre-r1");
        assert!(!new.contains("island") && !new.contains("[workspace"), "{new}");
        assert!(new.starts_with("# mine\n[desktop]\nterminal = \"kitty\"\n"), "{new}");
        let c = crate::config::Config::parse(&new).unwrap();
        let r = &c.window_rule;
        assert_eq!(r.len(), 3, "{new}");
        assert_eq!(r[0].workspace.as_deref(), Some("Games"));
        assert_eq!((r[1].name.as_str(), r[1].workspace.as_deref()), ("steam-workspace", Some("Games")));
        assert_eq!((r[2].workspace.as_deref(), r[2].output.as_deref()), (Some("vids"), Some("DP-2")));
        assert!(r[1].applies("steam", "x") && !r[1].applies("steamwebhelper", "x"));
        assert_eq!(migrate(&new).unwrap(), None, "once only");
    }

    #[test]
    fn workspace_rules_become_window_rules() {
        let text = "[workspace]\n\n[[workspace.rule]]\napp = \"google-chrome\"\ndir = \"Interweb\"\n\n\
                    [[workspace.rule]]\ntitle = \"Notes (x)\"\ndir = \"home\"\nlayout = \"grid\"\n\n\
                    [[workspace.rule]]\napp = \"kitty\"\ndir = \"focused\"\n";
        let (new, suffix) = migrate(text).unwrap().unwrap();
        assert_eq!(suffix, "pre-r2");
        assert!(!new.contains("[workspace") && !new.contains("layout") && !new.contains("kitty"), "{new}");
        let c = crate::config::Config::parse(&new).unwrap();
        let r = &c.window_rule;
        assert_eq!(r.len(), 2, "{new}");
        assert!(r[0].applies("google-chrome", "anything"));
        assert_eq!(r[0].workspace.as_deref(), Some("Interweb"));
        assert!(r[1].applies("any", "My Notes (x) - Editor") && !r[1].applies("any", "Notes"));
        assert_eq!((r[1].name.as_str(), r[1].workspace.as_deref()), ("title-workspace", Some("~")));
        assert_eq!(migrate("[desktop]\nterminal = \"kitty\"\n").unwrap(), None);
    }
}
