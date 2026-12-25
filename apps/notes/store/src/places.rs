//! Where notes belong: at a terminal to the directory it is in, else to the app in front.

use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::path::Path;
use std::time::SystemTime;

use crate::{APPS, INBOX, OWN, Store, SYSTEM, TERMINAL, clean, fail, private_dirs};

/// The folder of `key`'s notes: `~/a/b` and `/etc` a directory, `app:…` and `web:…` an app, `` the inbox.
pub fn place(key: &str) -> String {
    if key.is_empty() {
        return INBOX.into();
    }
    let (base, dir) = match key.strip_prefix('~') {
        Some(r) if r.is_empty() || r.starts_with('/') => (TERMINAL.to_string(), r),
        _ if key.starts_with('/') => (format!("{TERMINAL}/{SYSTEM}"), key),
        _ => return format!("{APPS}/{}", clean(key.split_once(':').map_or(key, |(_, k)| k))),
    };
    dir.split('/').filter(|d| !d.is_empty()).fold(base, |to, d| match d.strip_prefix('.') {
        // The notes folder shows nothing hidden. `..` stays what it is and is refused.
        Some(r) if !r.is_empty() && r != "." => format!("{to}/_{r}"),
        _ => format!("{to}/{d}"),
    })
}

impl Store {
    /// Moves the notes of the time when a file said which project had which folder (`Projects/NAME`) to where they belong
    /// now, once. A copy of everything goes to `backup` first. None: there is nothing to do. Broken off, it begins again.
    pub fn settle_places(&self, backup: &Path) -> Result<Option<usize>, String> {
        let file = self.root.join(OWN).join("places.json");
        let old: BTreeMap<String, String> = match std::fs::read_to_string(&file) {
            Ok(t) => serde_json::from_str(&t).map_err(|e| fail(&file, e))?,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(fail(&file, e)),
        };
        self.copy_to(backup)?;
        let mut lists = self.lists();
        let mut moved = 0;
        for (key, folder) in &old {
            let to = place(key);
            if to == *folder {
                continue;
            }
            for n in self.notes().into_iter().filter(|n| n.path.strip_prefix(folder.as_str()).is_some_and(|r| r.starts_with('/'))) {
                // The user's own folders in it go with it.
                let now = self.move_to(&n.path, &format!("{to}{}", &n.folder()[folder.len()..]))?;
                lists.values_mut().filter(|p| **p == n.path).for_each(|p| p.clone_from(&now));
                self.write_own("lists.json", &lists)?;
                moved += 1;
            }
            self.drop_empty(folder);
        }
        std::fs::remove_file(&file).map_err(|e| fail(&file, e))?;
        Ok(Some(moved))
    }

    /// Takes a folder away with the ones in it and around it, as far as they are empty.
    fn drop_empty(&self, folder: &str) {
        let mut all: Vec<String> = self.folders().into_iter().filter(|f| f.strip_prefix(folder).is_some_and(|r| r.is_empty() || r.starts_with('/'))).collect();
        all.sort_by_key(|f| std::cmp::Reverse(f.len()));
        all.extend(folder.rsplit_once('/').map(|(up, _)| up.to_string()));
        for f in all {
            // Fails when something is in it.
            let _ = std::fs::remove_dir(self.root.join(f));
        }
    }

    /// Copies the notes and what luneo knows of them. A copy that is there is kept: it is the older one.
    fn copy_to(&self, to: &Path) -> Result<(), String> {
        if to.exists() {
            return Ok(());
        }
        let part = to.with_extension("part");
        let own = ["places.json", "lists.json"].map(|f| format!("{OWN}/{f}"));
        for rel in self.notes().into_iter().map(|n| n.path).chain(own) {
            let (a, b) = (self.root.join(&rel), part.join(&rel));
            if !a.exists() {
                continue;
            }
            private_dirs(b.parent().unwrap_or(&part))?;
            std::fs::copy(&a, &b).map_err(|e| fail(&b, e))?;
            let t = a.metadata().and_then(|m| m.modified()).unwrap_or_else(|_| SystemTime::now());
            let _ = std::fs::File::options().write(true).open(&b).and_then(|f| f.set_modified(t));
        }
        std::fs::rename(&part, to).map_err(|e| fail(to, e))
    }
}
