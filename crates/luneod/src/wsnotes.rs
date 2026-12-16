//! Notes and a list per workspace (B-131, `workspace.note`, `workspace.list`; agents write them
//! through MCP). They are kept under the workspace's folder (its name), else `#<id>`, in
//! `$XDG_STATE_HOME/luneo/workspace-notes.json`. The window headers (R3, crate::header) show the
//! notes of their window's folder; without a workspace given, a note goes to the focused window's
//! folder.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

use crate::app::App;

#[derive(Default)]
pub struct State {
    notes: Option<HashMap<String, Notes>>,
}

#[derive(Serialize, Deserialize, Default, Clone, Debug)]
pub struct Notes {
    #[serde(default)]
    pub notes: Vec<Note>,
    #[serde(default)]
    pub list: Option<List>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Note {
    pub id: u64,
    pub text: String,
    #[serde(default)]
    pub by: String,
    /// Unix milliseconds.
    pub t: u64,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct List {
    pub title: String,
    pub items: Vec<String>,
    #[serde(default)]
    pub by: String,
    pub t: u64,
}

fn state_dir() -> std::path::PathBuf {
    std::env::var_os("XDG_STATE_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".local/state")))
        .unwrap_or_else(|| std::path::PathBuf::from("/tmp"))
        .join("luneo")
}

fn notes_path() -> std::path::PathBuf {
    state_dir().join("workspace-notes.json")
}

fn notes(app: &mut App) -> &mut HashMap<String, Notes> {
    let st = &mut app.ui.notes;
    st.notes.get_or_insert_with(load_notes)
}

/// The notes file (before R1: island-notes.json, read once when the new one isn't there yet);
/// notes kept under a project name by an older luneod move to that project's folder once (B-159;
/// the file as it was stays as island-notes.json.pre-dirs).
fn load_notes() -> HashMap<String, Notes> {
    let path = notes_path();
    let text = std::fs::read_to_string(&path)
        .or_else(|_| std::fs::read_to_string(state_dir().join("island-notes.json")))
        .unwrap_or_default();
    let mut all: HashMap<String, Notes> = serde_json::from_str(&text).unwrap_or_default();
    if migrate_notes(&mut all, crate::wsdir::migrated_key) {
        let bak = state_dir().join("island-notes.json.pre-dirs");
        if !bak.exists() {
            let _ = std::fs::write(&bak, &text);
        }
        if let Ok(t) = serde_json::to_string_pretty(&all) {
            let tmp = path.with_extension("json.tmp");
            if std::fs::write(&tmp, t).is_ok() {
                let _ = std::fs::rename(&tmp, &path);
            }
        }
    }
    all
}

/// Moves notes from old keys to the ones `to` gives (joined with notes already there, numbered
/// after them); true when something moved.
fn migrate_notes(all: &mut HashMap<String, Notes>, to: impl Fn(&str) -> Option<String>) -> bool {
    let moves: Vec<(String, String)> = all.keys().filter_map(|k| to(k).map(|t| (k.clone(), t))).collect();
    for (from, key) in &moves {
        let Some(old) = all.remove(from) else { continue };
        merge_notes(all, key, old);
    }
    !moves.is_empty()
}

/// A workspace got a folder: notes it had without one (under `#<id>` or a name given by hand) go
/// with it. Notes of a folder stay with that folder.
pub fn renamed(app: &mut App, id: u32, old: &str, new: &str) {
    let from = if old.is_empty() { format!("#{id}") } else { old.to_string() };
    if crate::wsdir::is_dir(&from) || from == new || new.is_empty() {
        return;
    }
    let all = notes(app);
    let Some(n) = all.remove(&from) else { return };
    merge_notes(all, new, n);
    save_notes(app);
}

/// Adds `old`'s notes (and its list, when `key` has none) to the notes of `key`.
pub(crate) fn merge_notes(all: &mut HashMap<String, Notes>, key: &str, old: Notes) {
    let e = all.entry(key.to_string()).or_default();
    let mut next = e.notes.iter().map(|n| n.id).max().unwrap_or(0);
    for mut n in old.notes {
        next += 1;
        n.id = next;
        e.notes.push(n);
    }
    if e.list.is_none() {
        e.list = old.list;
    }
}

fn save_notes(app: &mut App) {
    // The headers count each folder's notes (R3).
    crate::header::changed(app);
    let all = notes(app).clone();
    let path = notes_path();
    if let Some(d) = path.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    if let Ok(t) = serde_json::to_string_pretty(&all) {
        let tmp = path.with_extension("json.tmp");
        if std::fs::write(&tmp, t).is_ok() {
            let _ = std::fs::rename(&tmp, &path);
        }
    }
}

/// Where a note goes by default: the folder the focused window's header shows (R3), else the
/// workspace the active monitor shows (its folder, else `#<id>`).
pub fn focused_key(app: &App) -> Option<String> {
    if let Some(f) = crate::header::drawn(app, app.core.wm.focus.0).and_then(|b| b.folder.clone()) {
        return Some(f);
    }
    let ws = app.core.wm.focus.1;
    (ws != 0).then(|| key(app, ws))
}

/// The key a workspace's notes are kept under: its name (its folder), else `#<id>`.
pub(crate) fn key(app: &App, id: u32) -> String {
    let n = app.core.wm.workspaces.iter().find(|w| w.id == id).map(|w| w.name.clone()).unwrap_or_default();
    if n.is_empty() { format!("#{id}") } else { n }
}

/// Adds a note to a workspace (default the focused one); returns its id.
pub fn add_note(app: &mut App, ws: Option<String>, text: &str, by: &str) -> Result<(String, u64), String> {
    let key = ws.or_else(|| focused_key(app)).ok_or("no workspace")?;
    let text = text.trim();
    if text.is_empty() {
        return Err("the note is empty".into());
    }
    let t = crate::journal::now_ms();
    let all = notes(app);
    let e = all.entry(key.clone()).or_default();
    let id = e.notes.iter().map(|n| n.id).max().unwrap_or(0) + 1;
    e.notes.push(Note { id, text: text.chars().take(400).collect(), by: by.to_string(), t });
    save_notes(app);
    Ok((key, id))
}

/// Replaces a note's text; returns the old text (for the undo).
pub fn edit_note(app: &mut App, ws: Option<String>, id: u64, text: &str) -> Result<(String, String), String> {
    let key = ws.or_else(|| focused_key(app)).ok_or("no workspace")?;
    let text = text.trim();
    if text.is_empty() {
        return Err("the note is empty (workspace.unnote removes it)".into());
    }
    let all = notes(app);
    let n = all.get_mut(&key).and_then(|e| e.notes.iter_mut().find(|n| n.id == id)).ok_or_else(|| format!("no note {id} on {key}"))?;
    let old = std::mem::replace(&mut n.text, text.chars().take(400).collect());
    save_notes(app);
    Ok((key, old))
}

/// Removes a note; returns it (for the undo).
pub fn remove_note(app: &mut App, ws: Option<String>, id: u64) -> Result<(String, Note), String> {
    let key = ws.or_else(|| focused_key(app)).ok_or("no workspace")?;
    let all = notes(app);
    let e = all.get_mut(&key).ok_or_else(|| format!("no notes on {key}"))?;
    let i = e.notes.iter().position(|n| n.id == id).ok_or_else(|| format!("no note {id} on {key}"))?;
    let n = e.notes.remove(i);
    save_notes(app);
    Ok((key, n))
}

/// Puts a note back as it was (undo of a removal).
pub fn restore_note(app: &mut App, ws: &str, n: Note) {
    let all = notes(app);
    let e = all.entry(ws.to_string()).or_default();
    e.notes.retain(|o| o.id != n.id);
    e.notes.push(n);
    e.notes.sort_by_key(|n| n.id);
    save_notes(app);
}

/// Sets (or with no items clears) a workspace's list; returns the previous one.
pub fn set_list(app: &mut App, ws: Option<String>, title: &str, items: Vec<String>, by: &str) -> Result<(String, Option<List>), String> {
    let key = ws.or_else(|| focused_key(app)).ok_or("no workspace")?;
    let t = crate::journal::now_ms();
    let all = notes(app);
    let e = all.entry(key.clone()).or_default();
    let old = e.list.take();
    if !items.is_empty() {
        let title = if title.trim().is_empty() { "List".to_string() } else { title.trim().to_string() };
        e.list = Some(List { title, items: items.into_iter().take(12).map(|i| i.chars().take(120).collect()).collect(), by: by.to_string(), t });
    }
    save_notes(app);
    Ok((key, old))
}

pub fn notes_of(app: &mut App, key: &str) -> Notes {
    notes(app).get(key).cloned().unwrap_or_default()
}

pub fn state(app: &App) -> Json {
    json!({
        "notes": app.ui.notes.notes.as_ref().map(|n| n.iter().map(|(k, v)| (k.clone(), json!({ "notes": v.notes.len(), "list": v.list.as_ref().map(|l| l.items.len()) }))).collect::<serde_json::Map<_, _>>()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notes_move_to_their_folder() {
        let note = |id, t: &str| Note { id, text: t.into(), by: String::new(), t: 0 };
        let mut all: HashMap<String, Notes> = HashMap::new();
        all.insert("luneo".into(), Notes { notes: vec![note(1, "a"), note(2, "b")], list: None });
        all.insert("~/projects/luneo".into(), Notes { notes: vec![note(1, "c")], list: None });
        all.insert("gone".into(), Notes { notes: vec![note(1, "d")], list: None });
        let to = |k: &str| (k == "luneo").then(|| "~/projects/luneo".to_string());
        assert!(migrate_notes(&mut all, to));
        let l = &all["~/projects/luneo"].notes;
        assert_eq!(l.iter().map(|n| (n.id, n.text.as_str())).collect::<Vec<_>>(), vec![(1, "c"), (2, "a"), (3, "b")]);
        assert!(!all.contains_key("luneo"));
        assert!(all.contains_key("gone"), "a name without a folder keeps its notes");
        assert!(!migrate_notes(&mut all, to));
    }
}
