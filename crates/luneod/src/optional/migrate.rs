//! A section of luneo.toml whose feature became an optional app moves to `[app.ID]`, once per file: it is only
//! touched while `[app.ID]` isn't there. A copy of the file before stays beside it (`luneo.toml.pre-apps`).

use std::path::Path;

use serde::Deserialize;
use toml_edit::{DocumentMut, Item, Table};

use super::{Manifest, all};

#[derive(Deserialize, Debug)]
#[serde(deny_unknown_fields)]
pub(super) struct Was {
    section: String,
    /// Old key: new key (`enabled = "on"`); one named "" is dropped.
    #[serde(default)]
    renamed: std::collections::BTreeMap<String, String>,
    /// Whether the app was on without the key that is `on` now.
    #[serde(default)]
    on: Option<bool>,
}

fn moved(text: &str, apps: &[Manifest]) -> Option<String> {
    let mut doc: DocumentMut = text.parse().ok()?;
    let mut any = false;
    for (m, was) in apps.iter().filter_map(|m| Some((m, m.was.as_ref()?))) {
        if doc.get("app").and_then(|a| a.get(&m.id)).is_some() || !doc.get(&was.section).is_some_and(Item::is_table) {
            continue;
        }
        let Some(Item::Table(old)) = doc.remove(&was.section) else { continue };
        let mut new = Table::new();
        *new.decor_mut() = old.decor().clone();
        for (k, v) in old {
            let k = was.renamed.get(k.as_str()).cloned().unwrap_or(k.to_string());
            if k == "on" || m.settings.iter().any(|s| s.key == k) {
                new.insert(&k, v);
            }
        }
        if let (Some(on), false) = (was.on, new.contains_key("on")) {
            new.insert("on", toml_edit::value(on));
        }
        let app = doc.entry("app").or_insert_with(|| {
            let mut t = Table::new();
            t.set_implicit(true);
            Item::Table(t)
        });
        app.as_table_mut()?.insert(&m.id, Item::Table(new));
        any = true;
    }
    any.then(|| doc.to_string())
}

/// Before luneod reads its config.
pub fn migrate(path: &Path) {
    let Ok(text) = std::fs::read_to_string(path) else { return };
    let Some(new) = moved(&text, all()) else { return };
    let mut bak = path.as_os_str().to_owned();
    bak.push(".pre-apps");
    if !Path::new(&bak).exists()
        && let Err(e) = std::fs::copy(path, &bak)
    {
        return eprintln!("luneod: {}: {e}; the config stays as it is", Path::new(&bak).display());
    }
    match crate::config::write(path, &new) {
        Ok(()) => eprintln!("luneod: {}: sections of apps moved to [app.…]", path.display()),
        Err(e) => eprintln!("luneod: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_section_moves_once() {
        let m: Manifest = toml::from_str(
            "api = 1\nid = \"x\"\nname = \"X\"\nabout = \"\"\nglyph = \"\"\nwindow = \"luneo-x\"\n\
             was = { section = \"old\", renamed = { enabled = \"on\" } }\n[[setting]]\nkey = \"n\"\nlabel = \"\"\nabout = \"\"\ndefault = 1",
        )
        .unwrap();
        let apps = [m];
        let t = "a = 1\n\n# mine\n[old]\nenabled = true # yes\nn = 3\ngone = 4\n\n[z]\nb = 2\n";
        let new = moved(t, &apps).unwrap();
        assert!(new.contains("# mine\n[app.x]\non = true # yes\nn = 3\n") && !new.contains("gone") && new.contains("[z]\nb = 2"), "{new}");
        assert!(moved(&new, &apps).is_none());
        assert!(moved("[z]\nb = 2\n", &apps).is_none());
    }
}
