//! The notes luneo kept before in one JSON file (`workspace-notes.json`), moved into the folder once.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::{Duration, UNIX_EPOCH};

use serde::Deserialize;

use crate::{Store, fail};

#[derive(Deserialize, Default)]
struct Of {
    #[serde(default)]
    notes: Vec<Note>,
    #[serde(default)]
    list: Option<List>,
}

#[derive(Deserialize)]
struct Note {
    text: String,
    #[serde(default)]
    t: u64,
}

#[derive(Deserialize)]
struct List {
    title: String,
    items: Vec<String>,
    #[serde(default)]
    t: u64,
}

#[derive(Debug, PartialEq)]
pub struct Moved {
    pub notes: usize,
}

/// Moves the notes of `file` into `s`; then the file is called `….before-notes-app` (the backup). None: there is none.
/// `general` is the key of the notes that belong to no app; keys that are neither a folder nor an app are older still. Broken off, it begins again: what is there
/// already with the same text isn't written twice.
pub fn move_in(s: &Store, file: &Path, general: &str) -> Result<Option<Moved>, String> {
    let text = match std::fs::read_to_string(file) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(fail(file, e)),
    };
    let all: BTreeMap<String, Of> = serde_json::from_str(&text).map_err(|e| fail(file, e))?;
    let mut notes = 0;
    for (key, of) in all {
        let mut its_list = None;
        let list = of.list.map(|l| {
            let items: Vec<String> = l.items.iter().map(|i| format!("- [ ] {i}\n")).collect();
            let text = format!("# {}\n\n{}", l.title, items.concat());
            its_list = Some(text.clone());
            Note { text, t: l.t }
        });
        let texts: Vec<Note> = of.notes.into_iter().chain(list).filter(|n| !n.text.trim().is_empty()).collect();
        if texts.is_empty() {
            continue;
        }
        let folder = if key == general {
            crate::INBOX.to_string()
        } else if !(key.starts_with('~') || key.starts_with('/') || key.starts_with("app:") || key.starts_with("web:")) {
            "Older notes".to_string()
        } else {
            crate::place(&key)
        };
        let there = s.notes_in(&folder);
        for n in texts {
            notes += 1;
            let is_list = its_list.as_ref() == Some(&n.text);
            if let Some(o) = there.iter().find(|o| o.text == n.text) {
                if is_list {
                    s.set_list(&key, Some(&o.path))?;
                }
                continue;
            }
            let saved = s.create(&folder, &n.text)?;
            if is_list {
                s.set_list(&key, Some(&saved.path))?;
            }
            // It keeps its age, so the order stays.
            if n.t > 0
                && let Ok(f) = std::fs::File::options().write(true).open(s.root().join(&saved.path))
            {
                let _ = f.set_modified(UNIX_EPOCH + Duration::from_millis(n.t));
            }
        }
    }
    let mut to = file.as_os_str().to_owned();
    to.push(".before-notes-app");
    std::fs::rename(file, &to).map_err(|e| fail(file, e))?;
    Ok(Some(Moved { notes }))
}
