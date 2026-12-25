//! The panel's folder mode (B-159; B-199): picks the project folder an app works in (a
//! terminal's identity, window.folder). Empty: the folders other apps work in, home, then the
//! repositories under ~/projects; typing filters them; a path (`~/…`, `/…`) lists that folder's
//! folders, Tab completes the selected one. Opened by the search entry and
//! `panel.show mode=folder window=`.

use std::path::Path;

use serde_json::json;

use super::{Entry, Kind, Mode, call, draw, open_mode, search, switch_mode};
use crate::app::App;
use crate::folders;

/// Folders listed for a typed path.
const MAX_TYPED: usize = 40;
const GLYPH_DIR: &str = "\u{f024b}";

/// What the folder mode places.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DirFor {
    /// A window's project folder (window.folder).
    WinFolder(u32),
}

/// Opens the panel's folder mode for `what` (an open panel switches to it).
pub fn open_folders(app: &mut App, output: Option<String>, what: DirFor) {
    let output = output.or_else(|| app.output.clone());
    // A panel on another output closes first (that forgets its target).
    if app.ui.search.open.as_ref().is_some_and(|p| p.output != output) {
        super::hide(app);
    }
    app.ui.search.dir_for = Some(what);
    let same = app.ui.search.open.as_ref().is_some_and(|p| p.mode == Mode::Folder);
    if same {
        // Another target in the open mode: build its rows again.
        switch_mode(app, Mode::Folder, false);
        return;
    }
    open_mode(app, output, Mode::Folder);
    draw(app);
}

/// The full search's entry: the focused app's project folder.
pub(super) fn palette_entries(app: &App) -> Vec<Entry> {
    let st = &app.core.wm;
    let mut v = Vec::new();
    if let Some(w) = st.windows.iter().find(|w| w.id == st.focus.0 && st.apps.contains(&w.id)) {
        let what = if w.app_id.is_empty() { w.title.clone() } else { w.app_id.clone() };
        v.push(
            Entry::new(Kind::System, "dir:app", "Project folder of this app …", format!("{what}: the folder it works in (its notes and place go by it)"), call("panel.show", json!({ "mode": "folder", "window": format!("0x{:x}", w.id) })))
                .hay("project folder app ordner projekt terminal"),
        );
    }
    v
}

/// The target, the focused app when none was given (`panel.show mode=folder`).
fn target(app: &App) -> Option<DirFor> {
    let st = &app.core.wm;
    let t = app.ui.search.dir_for.unwrap_or(DirFor::WinFolder(st.focus.0));
    let DirFor::WinFolder(id) = t;
    st.windows.iter().any(|w| w.id == id).then_some(t)
}

fn hint(app: &App, t: Option<DirFor>) -> String {
    let st = &app.core.wm;
    match t {
        Some(DirFor::WinFolder(id)) => {
            let w = st.windows.iter().find(|w| w.id == id);
            let what = w.map(|w| if w.app_id.is_empty() { w.title.clone() } else { w.app_id.clone() }).unwrap_or_default();
            let what: String = what.chars().take(40).collect();
            format!("Folder of {what}: pick one or type a path (~/…)")
        }
        None => "No such app any more".into(),
    }
}

/// The run of picking folder `dir` (`~` form) for the target.
fn pick(t: DirFor, dir: &str) -> super::Run {
    let DirFor::WinFolder(id) = t;
    call("window.folder", json!({ "address": format!("0x{id:x}"), "dir": dir }))
}

fn dir_entry(t: DirFor, dir: &str, detail: String) -> Entry {
    let mut e = Entry::new(Kind::File, format!("dir:{dir}"), folders::label(dir), detail, pick(t, dir))
        .hay(folders::label(dir));
    e.glyph = Some(GLYPH_DIR);
    e.tag = Some("folder");
    e
}

/// The rows of the folder mode with nothing typed (or a filter typed).
pub(super) fn entries(app: &mut App) -> Vec<Entry> {
    let t = target(app);
    let h = hint(app, t);
    if let Some(p) = app.ui.search.open.as_mut() {
        p.dir_hint = h;
    }
    let Some(t) = t else { return Vec::new() };
    list(app, t)
}

/// The folders on offer for `t`: the ones other apps work in first.
fn list(app: &mut App, t: DirFor) -> Vec<Entry> {
    let DirFor::WinFolder(id) = t;
    let mut v = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    let others: Vec<u32> = app.core.wm.apps.iter().copied().filter(|a| *a != id).collect();
    let mut shown: Vec<String> =
        others.iter().filter_map(|a| crate::frame::key(app, *a)).filter_map(|k| k.strip_prefix("dir:").map(str::to_string)).collect();
    shown.sort();
    shown.dedup();
    for d in shown {
        v.push(dir_entry(t, &d, format!("{d} · another app works there")));
        seen.push(d);
    }
    // Home and the repositories under ~/projects.
    if !seen.iter().any(|s| s == folders::HOME) {
        v.push(dir_entry(t, folders::HOME, "your home folder".into()));
        seen.push(folders::HOME.into());
    }
    for d in repos() {
        if !seen.contains(&d) {
            v.push(dir_entry(t, &d, d.clone()));
            seen.push(d);
        }
    }
    v
}

/// The folders right under ~/projects, repositories first then by name (`~` form).
fn repos() -> Vec<String> {
    let base = folders::expand("~/projects");
    let Ok(rd) = std::fs::read_dir(&base) else { return Vec::new() };
    let mut v: Vec<(bool, String)> = rd
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            (!name.starts_with('.')).then(|| (!e.path().join(".git").exists(), folders::tilde(&e.path())))
        })
        .collect();
    v.sort();
    v.into_iter().map(|(_, d)| d).collect()
}

/// A typed path (`~…` or `/…`): the folders it names, the typed folder itself first. None when
/// the query is no path (then the rows are filtered as usual).
pub(super) fn typed(app: &App, q: &str) -> Option<Vec<Entry>> {
    let q = q.trim();
    if !(q.starts_with('~') || q.starts_with('/')) {
        return None;
    }
    Some(typed_for(target(app)?, q))
}

/// The folders a typed path names for `t`, the typed folder itself first.
fn typed_for(t: DirFor, q: &str) -> Vec<Entry> {
    let mut v = Vec::new();
    let full = folders::expand(q);
    let (parent, part) = if q.ends_with('/') || q == "~" {
        (full.clone(), String::new())
    } else {
        let part = full.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
        (full.parent().map(Path::to_path_buf).unwrap_or_else(|| full.clone()), part)
    };
    if full.is_dir() {
        let d = folders::tilde(&full);
        v.push(dir_entry(t, &d, detail(&full, "this folder")));
    }
    let lp = part.to_lowercase();
    let mut kids: Vec<(String, std::path::PathBuf)> = std::fs::read_dir(&parent)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()) || e.path().is_dir())
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let hidden = name.starts_with('.') && !part.starts_with('.');
            (!hidden && name.to_lowercase().starts_with(&lp) && name != part).then(|| (name, e.path()))
        })
        .collect();
    kids.sort_by_key(|k| k.0.to_lowercase());
    for (_, path) in kids.into_iter().take(MAX_TYPED) {
        let d = folders::tilde(&path);
        v.push(dir_entry(t, &d, detail(&path, "folder")));
    }
    if v.is_empty() {
        let mut e = Entry::new(Kind::File, "dir:none", "No such folder", q, super::Run::None);
        e.warn = true;
        v.push(e);
    }
    v
}

/// A folder's row detail: a folder inside a repository goes to the repository's workspace.
fn detail(path: &Path, plain: &str) -> String {
    let root = folders::root(path);
    if root != path {
        format!("{plain} · part of {}", folders::label(&folders::tilde(&root)))
    } else if path.join(".git").exists() {
        format!("{plain} · repository")
    } else {
        plain.into()
    }
}

/// Tab: the selected row's folder into the field, ready for its subfolders. False when the row
/// is no folder.
pub(super) fn complete(app: &mut App) -> bool {
    let Some(p) = app.ui.search.open.as_mut() else { return false };
    let Some(dir) = p.results.get(p.sel).and_then(|e| e.key.strip_prefix("dir:")).filter(|d| folders::is_dir(d)) else {
        return false;
    };
    let q = if dir == folders::HOME { "~/".to_string() } else { format!("{}/", dir.trim_end_matches('/')) };
    p.cursor = q.len();
    p.query = q;
    p.all = false;
    search(app);
    draw(app);
    true
}

/// Picks of the folder mode count by their folder (recent folders first).
pub(super) fn recent(mode: Mode) -> bool {
    mode == Mode::Folder
}
