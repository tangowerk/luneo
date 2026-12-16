//! R1 (SPEC 2026-12-16): islands became workspaces. At every luneod start, before the config is
//! parsed, the old island keys of luneo.toml are renamed: `[island]` / `[[island.rule]]` →
//! `[workspace]` / `[[workspace.rule]]`, and `island = …` of a `[[window_rule]]` → `workspace = …`.
//! Comments, order and everything else stay. The first time it changes something it keeps the
//! file as it was in `luneo.toml.pre-r1`. A file without old keys is not touched.

use std::path::Path;

use toml_edit::{DocumentMut, Item};

/// The file with the old keys renamed; None when it has none.
pub fn migrate(text: &str) -> Result<Option<String>, String> {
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
    Ok(changed.then(|| doc.to_string()))
}

/// Renames the old keys of the config at `path` (luneod start). Never fails: errors are logged.
pub fn run(path: &Path) {
    let Ok(text) = crate::config::read(path) else { return };
    match migrate(&text) {
        Ok(None) => {}
        Ok(Some(new)) => {
            let backup = path.with_file_name("luneo.toml.pre-r1");
            if !backup.exists()
                && let Err(e) = std::fs::write(&backup, &text)
            {
                eprintln!("luneod: islands → workspaces: no backup ({e}), the config stays as it is");
                return;
            }
            match crate::config::write(path, &new) {
                Ok(()) => eprintln!("luneod: config: island keys renamed to workspace ({})", backup.display()),
                Err(e) => eprintln!("luneod: config: island keys not renamed: {e}"),
            }
        }
        Err(e) => eprintln!("luneod: config: island keys not renamed: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn island_keys_become_workspace_keys() {
        let text = "# mine\n[desktop]\nterminal = \"kitty\"\n\n[island]\n\n[[island.rule]]\napp = \"steam\"\ndir = \"Games\"\n\n\
                    [[island.rule]]\napp = \"vidlib\"\ndir = \"vids\"\nmonitor = \"DP-2\"\n\n\
                    [[window_rule]]\nname = \"g\"\nmatch = { app_id = \"game\" }\nisland = \"Games\"\n";
        let new = migrate(text).unwrap().unwrap();
        assert!(!new.contains("island"), "{new}");
        assert!(new.starts_with("# mine\n[desktop]\nterminal = \"kitty\"\n"), "{new}");
        assert_eq!(new.matches("[[workspace.rule]]").count(), 2, "{new}");
        let c = crate::config::Config::parse(&new).unwrap();
        assert_eq!(c.workspace.rule.len(), 2);
        assert_eq!(c.workspace.rule[1].monitor, "DP-2");
        assert_eq!(c.window_rule[0].workspace.as_deref(), Some("Games"));
        assert_eq!(migrate(&new).unwrap(), None, "once only");
    }

    #[test]
    fn island_rules_join_workspace_rules() {
        let text = "[[workspace.rule]]\napp = \"a\"\ndir = \"x\"\n\n[[island.rule]]\napp = \"b\"\ndir = \"y\"\n";
        let new = migrate(text).unwrap().unwrap();
        let c = crate::config::Config::parse(&new).unwrap();
        let apps: Vec<&str> = c.workspace.rule.iter().map(|r| r.app.as_str()).collect();
        assert_eq!(apps, ["a", "b"]);
        assert_eq!(migrate("[desktop]\nterminal = \"kitty\"\n").unwrap(), None);
    }
}
