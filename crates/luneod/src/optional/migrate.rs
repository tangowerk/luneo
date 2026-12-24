//! A section of luneo.toml whose part of luneo became a feature moves to `[app.ID]`, once per file: it is only
//! touched while `[app.ID]` isn't there. And what was always there stays on for those who had it. A copy of the file before stays beside it
//! (`luneo.toml.pre-apps`).

use std::path::Path;

use serde::Deserialize;
use toml_edit::{DocumentMut, Item, Table};

use super::{Manifest, all};

#[derive(Deserialize, Debug)]
#[serde(deny_unknown_fields)]
pub(super) struct Was {
    section: String,
    /// Only these keys move, the section stays luneo's (none: all of it moves).
    #[serde(default)]
    keys: Vec<String>,
    /// Old key: new key (`enabled = "on"`); one named "" is dropped.
    #[serde(default)]
    renamed: std::collections::BTreeMap<String, String>,
    /// Whether the app was on without the key that is `on` now.
    #[serde(default)]
    on: Option<bool>,
    /// The app it was a part of: off with that one.
    #[serde(default)]
    part_of: Option<String>,
}

fn is_off(doc: &DocumentMut, id: &str) -> bool {
    doc.get("app").and_then(|a| a.get(id)).and_then(|a| a.get("on")).and_then(Item::as_bool) == Some(false)
}

fn moved(text: &str, apps: &[Manifest]) -> Option<String> {
    let mut doc: DocumentMut = text.parse().ok()?;
    let mut any = false;
    let implicit = || {
        let mut t = Table::new();
        t.set_implicit(true);
        Item::Table(t)
    };
    for (m, was) in apps.iter().filter_map(|m| Some((m, m.was.as_ref()?))) {
        if !was.keys.is_empty() {
            for k in &was.keys {
                // What the app has already wins; luneo doesn't know the old key any more.
                let Some(v) = doc.get_mut(&was.section).and_then(Item::as_table_like_mut).and_then(|t| t.remove(k)) else { continue };
                let app = doc.entry("app").or_insert_with(implicit).as_table_like_mut()?;
                app.entry(&m.id).or_insert_with(|| Item::Table(Table::new())).as_table_like_mut()?.entry(k).or_insert(v);
                any = true;
            }
            // Nothing is left of it: luneo doesn't know the section any more.
            if any && doc.get(&was.section).and_then(Item::as_table_like).is_some_and(|t| t.is_empty()) {
                doc.remove(&was.section);
            }
            continue;
        }
        if !doc.get(&was.section).is_some_and(Item::is_table) {
            continue;
        }
        let Some(Item::Table(old)) = doc.remove(&was.section) else { continue };
        let mut new = Table::new();
        *new.decor_mut() = old.decor().clone();
        for (k, v) in old {
            let k = was.renamed.get(k.as_str()).cloned().unwrap_or(k.to_string());
            let want = m.settings.iter().find(|s| s.key == k).map(|s| &s.default);
            if k == "on" || want.is_some() {
                new.insert(&k, fitted(v, want));
            }
        }
        if let (Some(on), false) = (was.on, new.contains_key("on")) {
            new.insert("on", toml_edit::value(on));
        }
        let app = doc.entry("app").or_insert_with(implicit).as_table_mut()?;
        let off = |id: &String| app.get(id).and_then(|t| t.get("on")).and_then(Item::as_bool) == Some(false);
        if was.part_of.as_ref().is_some_and(off) {
            new.insert("on", toml_edit::value(false));
        }
        match app.get_mut(&m.id).and_then(Item::as_table_like_mut) {
            // It has a table already: what that says wins, but what was off before stays off.
            Some(t) => {
                for (k, v) in new {
                    if k == "on" && v.as_bool() == Some(false) || !t.contains_key(&k) {
                        t.insert(&k, v);
                    }
                }
            }
            None => drop(app.insert(&m.id, Item::Table(new))),
        }
        any = true;
    }
    any.then(|| doc.to_string())
}

/// An old value in the kind the app's setting has: whole numbers, and `a = "b"` tables as the text `a = b, …`.
fn fitted(v: Item, want: Option<&serde_json::Value>) -> Item {
    if let (Some(f), true) = (v.as_float(), want.is_some_and(|w| w.is_i64())) {
        return toml_edit::value(f.round() as i64);
    }
    if let (Some(t), true) = (v.as_table_like(), want.is_some_and(|w| w.is_string())) {
        let pairs: Vec<String> = t.iter().filter_map(|(k, v)| Some(format!("{k} = {}", v.as_str()?))).collect();
        return toml_edit::value(pairs.join(", "));
    }
    v
}

/// `on = true` (`false` with the app it was a part of) for apps that were a part of luneo (`core`) and are new to this installation, whose user has luneo
/// already. One that was switched off or on before stays as it is.
fn kept(text: &str, apps: &[Manifest], known: &[String]) -> Option<String> {
    let mut doc: DocumentMut = text.parse().ok()?;
    let mut any = false;
    for m in apps.iter().filter(|m| m.core && !known.contains(&m.id)) {
        if doc.get("app").and_then(|a| a.get(&m.id)).and_then(|a| a.get("on")).is_some() {
            continue;
        }
        // Split off from an app that is off.
        let off = m.was.as_ref().and_then(|w| w.part_of.as_ref()).is_some_and(|id| is_off(&doc, id));
        let table = |implicit: bool| {
            let mut t = Table::new();
            t.set_implicit(implicit);
            Item::Table(t)
        };
        let app = doc.entry("app").or_insert_with(|| table(true)).as_table_like_mut()?;
        app.entry(&m.id).or_insert_with(|| table(false)).as_table_like_mut()?.insert("on", toml_edit::value(!off));
        any = true;
    }
    any.then(|| doc.to_string())
}

/// Before luneod reads its config.
pub fn migrate(path: &Path) {
    let old = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(_) => return,
    };
    // A file with a mistake waits until it is repaired.
    if old.parse::<DocumentMut>().is_err() {
        return;
    }
    let mut text = moved(&old, all()).unwrap_or_else(|| old.clone());
    // The apps this installation has seen; a new user has neither a config nor a journal, and gets nothing switched on.
    let seen = luneo_proto::apps::dir("apps.json");
    let known: Vec<String> = std::fs::read(&seen).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    let used = path.exists() || crate::journal::default_path().exists();
    if used && let Some(t) = kept(&text, all(), &known) {
        text = t;
    }
    if text != old
        && let Err(e) = replace(path, &text)
    {
        return eprintln!("luneod: {e}; the config stays as it is");
    }
    let mut now = known.clone();
    now.extend(all().iter().map(|m| m.id.clone()).filter(|id| !known.contains(id)));
    if now != known
        && let Err(e) = crate::config::write(&seen, &serde_json::json!(now).to_string())
    {
        eprintln!("luneod: {e}");
    }
}

fn replace(path: &Path, text: &str) -> Result<(), String> {
    let mut bak = path.as_os_str().to_owned();
    bak.push(".pre-apps");
    if path.exists() && !Path::new(&bak).exists() {
        std::fs::copy(path, &bak).map_err(|e| format!("{}: {e}", Path::new(&bak).display()))?;
    }
    crate::config::write(path, text)?;
    eprintln!("luneod: {}: what became a feature is in [app.…] now", path.display());
    Ok(())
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

    #[test]
    fn values_change_their_kind_and_off_stays_off() {
        let m: Manifest = toml::from_str(
            "api = 1\nid = \"x\"\nname = \"X\"\nabout = \"\"\nglyph = \"\"\nwindow = \"luneo-x\"\n\
             was = { section = \"old\", renamed = { enabled = \"on\" } }\n[[setting]]\nkey = \"n\"\nlabel = \"\"\nabout = \"\"\ndefault = 1\n\
             [[setting]]\nkey = \"r\"\nlabel = \"\"\nabout = \"\"\ndefault = \"\"",
        )
        .unwrap();
        let new = moved("[app.x]\non = true\nn = 7\n[old]\nenabled = false\nn = 3\n[old.replace]\nq = 1\n[old.r]\nBild = \"Build\"\n\"a b\" = \"c\"\n", &[m]).unwrap();
        let t: toml::Table = new.parse().unwrap();
        let x = &t["app"]["x"];
        assert!(!t.contains_key("old") && x["on"].as_bool() == Some(false) && x["n"].as_integer() == Some(7), "{new}");
        assert_eq!(x["r"].as_str(), Some("Bild = Build, a b = c"));
        assert_eq!(fitted(toml_edit::value(9.6), Some(&serde_json::json!(10))).as_integer(), Some(10));
    }

    #[test]
    fn network_displays_are_on_only_as_they_were() {
        let on = |t: &str| {
            let t: toml::Table = moved(t, all()).unwrap_or(t.into()).parse().unwrap();
            t.get("app").and_then(|a| a.get("stream")).and_then(|s| s.get("on")).and_then(toml::Value::as_bool)
        };
        assert_eq!(on("[stream]\nenabled = true\n"), Some(true));
        assert_eq!(on("[app.video]\non = true\n[stream]\nenabled = false\n"), Some(false));
        assert_eq!(on("[app.video]\non = false\n[stream]\nenabled = true\n"), Some(false), "it was off with Recording & streaming");
        assert_eq!(on("[app.video]\non = true\n"), None);
        let m = all().iter().find(|m| m.id == "stream").unwrap();
        assert!(!super::super::wanted(&crate::config::Config::parse("").unwrap(), m), "its folder opens no port");
    }

    #[test]
    fn single_keys_move() {
        let t = "api = 1\nid = \"x\"\nname = \"X\"\nabout = \"\"\nglyph = \"\"\nwindow = \"luneo-x\"\nwas = { section = \"old\", keys = [\"n\"] }";
        let apps = [toml::from_str::<Manifest>(t).unwrap()];
        assert_eq!(moved("[old]\nn = 3\nm = 4\n", &apps).unwrap(), "[old]\nm = 4\n\n[app.x]\nn = 3\n");
        assert_eq!(moved("[old]\nn = 3\n[app.x]\nn = 5\n", &apps).unwrap(), "[app.x]\nn = 5\n", "an empty section goes");
        assert!(moved("[old]\nm = 4\n", &apps).is_none());
    }

    #[test]
    fn agents_become_two_apps() {
        let known: Vec<String> = all().iter().map(|m| m.id.clone()).filter(|id| id != "access").collect();
        let new = |t: &str| -> toml::Table {
            let t = moved(t, all()).unwrap_or(t.into());
            let t = kept(&t, all(), &known).unwrap_or(t);
            crate::config::Config::parse(&t).unwrap();
            t.parse().unwrap()
        };
        let t = new("[agents]\nsound = false\nimage_px = 1024\nproject_root = \"~/src\"\n[app.agents]\non = true\n");
        let (a, b) = (&t["app"]["agents"], &t["app"]["access"]);
        assert!(!t.contains_key("agents") && a["on"].as_bool() == Some(true) && b["on"].as_bool() == Some(true), "{t:?}");
        assert_eq!((a["sound"].as_bool(), a["project_root"].as_str(), b["image_px"].as_integer()), (Some(false), Some("~/src"), Some(1024)));
        let t = new("[agents]\npreview = false\n[app.agents]\non = false\n");
        assert_eq!(t["app"]["access"]["on"].as_bool(), Some(false), "it was off with Agents");
    }

    #[test]
    fn former_parts_stay_on_once() {
        let app = |id: &str, core: bool| {
            let t = format!("api = 1\nid = \"{id}\"\nname = \"X\"\nabout = \"\"\nglyph = \"\"\nwindow = \"luneo-x\"\ncore = {core}");
            toml::from_str::<Manifest>(&t).unwrap()
        };
        let apps = [app("a", true), app("b", false), app("c", true)];
        let new = kept("# mine\n[app.c]\non = false\n", &apps, &[]).unwrap();
        assert!(new.starts_with("# mine\n[app.c]\non = false\n") && new.contains("[app.a]\non = true") && !new.contains("app.b"), "{new}");
        assert!(kept("", &apps, &["a".into(), "c".into()]).is_none(), "seen before: the user's own choice");
        assert_eq!(kept("", &apps[..1], &[]).unwrap(), "[app.a]\non = true\n");
    }
}
