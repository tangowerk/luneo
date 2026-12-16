//! The panel's folder mode (B-159, SPEC 2026-12-16): picks the folder of a workspace, or the
//! workspace a window moves to. Empty: the workspaces with windows or a name, then the
//! repositories under ~/projects (recently picked ones first); typing filters them; a path
//! (`~/…`, `/…`) lists that folder's folders, Tab completes the selected one. Opened by the
//! palette entries and `panel.show mode=folder workspace=|window=`.

use std::path::Path;

use serde_json::json;

use super::{Entry, Kind, Mode, call, draw, open_mode, search, switch_mode};
use crate::app::App;
use crate::wsdir;

/// Folders listed for a typed path.
const MAX_TYPED: usize = 40;
const GLYPH_DIR: &str = "\u{f024b}";
const GLYPH_WS: &str = "\u{f041}";

/// What the folder mode places.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DirFor {
    /// A workspace (id): Enter binds it to the folder (workspace.dir).
    Ws(u32),
    /// A window (luneo-wm id): Enter moves it to that folder's workspace (window.move).
    Window(u32),
    /// A window's folder as its header shows it (R3, window.folder).
    WinFolder(u32),
}

/// Opens the panel's folder mode for `what` (an open panel switches to it).
pub fn open_folders(app: &mut App, output: Option<String>, what: DirFor) {
    let output = output.or_else(|| app.output.clone());
    // A panel on another output closes first (that forgets its target).
    if app.ui.pal.open.as_ref().is_some_and(|p| p.output != output) {
        super::hide(app);
    }
    app.ui.pal.dir_for = Some(what);
    let same = app.ui.pal.open.as_ref().is_some_and(|p| p.mode == Mode::Folder);
    if same {
        // Another target in the open mode: build its rows again.
        switch_mode(app, Mode::Folder, false);
        return;
    }
    open_mode(app, output, Mode::Folder);
    draw(app);
}

/// The full search's entries: move the focused window, the focused workspace's layout and
/// folder.
pub(super) fn palette_entries(app: &App) -> Vec<Entry> {
    let st = &app.core.wm;
    let mut v = Vec::new();
    if let Some(w) = st.windows.iter().find(|w| w.id == st.focus.0 && w.workspace != 0) {
        let what = if w.app_id.is_empty() { w.title.clone() } else { w.app_id.clone() };
        v.push(
            Entry::new(Kind::System, "dir:move", "Move window to workspace …", format!("{what}: pick a workspace or a folder"), call("panel.show", json!({ "mode": "folder", "window": format!("0x{:x}", w.id) })))
                .hay("move window to workspace folder arbeitsfläche fenster verschieben ordner"),
        );
    }
    if let Some(ws) = st.workspaces.iter().find(|w| w.id == st.focus.1) {
        let name = shown(&ws.name, ws.slot);
        // One entry per other layout (Super+L steps through them).
        for (other, hay) in [
            ("master", "master stack stapel haupt"),
            ("grid", "grid raster gitter gleich"),
            ("dwindle", "dwindle spirale teilen hyprland"),
            ("columns", "columns spalten scrollen scrolling niri"),
        ] {
            if ws.layout == other {
                continue;
            }
            v.push(
                Entry::new(Kind::System, format!("ws:layout:{other}"), format!("Layout: {}", layout_label(other)), format!("{name}: {} → {other} (Super+L: the next one)", ws.layout), call("workspace.layout", json!({ "workspace": ws.id, "layout": other })))
                    .hay(format!("layout tiling anordnung {hay}")),
            );
        }
        v.push(
            Entry::new(Kind::System, "ws:reset", "Reset layout", format!("{name}: master 55 %, equal tiles, halves, half-wide columns"), call("workspace.layout", json!({ "workspace": ws.id, "layout": "reset" })))
                .hay("reset layout dividers trennlinien zurücksetzen fenstergröße"),
        );
        v.push(
            Entry::new(Kind::System, "dir:ws", "Change this workspace's folder …", format!("{name}: bind it to another folder"), call("panel.show", json!({ "mode": "folder", "workspace": ws.id })))
                .hay("workspace folder change directory arbeitsfläche ordner ändern projekt"),
        );
    }
    v
}

/// The target, the focused workspace when none was given (`panel.show mode=folder`).
fn target(app: &App) -> Option<DirFor> {
    let st = &app.core.wm;
    let t = app.ui.pal.dir_for.unwrap_or(DirFor::Ws(st.focus.1));
    match t {
        DirFor::Ws(id) => st.workspaces.iter().any(|i| i.id == id).then_some(t),
        DirFor::Window(id) | DirFor::WinFolder(id) => st.windows.iter().any(|w| w.id == id).then_some(t),
    }
}

/// The workspace a window is on, or the workspace itself.
fn own_ws(app: &App, t: DirFor) -> u32 {
    match t {
        DirFor::Ws(id) => id,
        DirFor::Window(id) => app.core.wm.windows.iter().find(|w| w.id == id).map_or(0, |w| w.workspace),
        DirFor::WinFolder(_) => 0,
    }
}

fn hint(app: &App, t: Option<DirFor>) -> String {
    let st = &app.core.wm;
    match t {
        Some(DirFor::Ws(id)) => {
            let name = st.workspaces.iter().find(|i| i.id == id).map(|i| shown(&i.name, i.slot)).unwrap_or_default();
            format!("Folder of {name}: pick one or type a path (~/…)")
        }
        Some(DirFor::Window(id)) => {
            let w = st.windows.iter().find(|w| w.id == id);
            let what = w.map(|w| if w.app_id.is_empty() { w.title.clone() } else { w.app_id.clone() }).unwrap_or_default();
            let what: String = what.chars().take(40).collect();
            format!("Move {what} to a workspace: pick or type a path (~/…)")
        }
        Some(DirFor::WinFolder(id)) => {
            let w = st.windows.iter().find(|w| w.id == id);
            let what = w.map(|w| if w.app_id.is_empty() { w.title.clone() } else { w.app_id.clone() }).unwrap_or_default();
            let what: String = what.chars().take(40).collect();
            format!("Folder of {what}: pick one or type a path (~/…)")
        }
        None => "No such workspace or window any more".into(),
    }
}

/// A workspace's name on screen ("luneo", "workspace 3" for one without a folder).
/// A layout's name as the panel shows it.
pub fn layout_label(layout: &str) -> &'static str {
    match layout {
        "grid" => "Grid",
        "dwindle" => "Dwindle",
        "columns" => "Scrolling columns",
        _ => "Master and stack",
    }
}

fn shown(name: &str, slot: u32) -> String {
    let l = wsdir::label(name);
    if l.is_empty() { format!("workspace {slot}") } else { l }
}

/// The run of picking folder `dir` (`~` form) for the target.
fn pick(t: DirFor, dir: &str) -> super::Run {
    match t {
        DirFor::Ws(id) => call("workspace.dir", json!({ "workspace": id, "dir": dir })),
        DirFor::Window(id) => call("window.move", json!({ "address": format!("0x{id:x}"), "workspace": dir })),
        DirFor::WinFolder(id) => call("window.folder", json!({ "address": format!("0x{id:x}"), "dir": dir })),
    }
}

fn dir_entry(t: DirFor, dir: &str, detail: String) -> Entry {
    let mut e = Entry::new(Kind::File, format!("dir:{dir}"), wsdir::label(dir), detail, pick(t, dir))
        .hay(wsdir::label(dir));
    e.glyph = Some(GLYPH_DIR);
    e.tag = Some("folder");
    e
}

/// The rows of the folder mode with nothing typed (or a filter typed).
pub(super) fn entries(app: &mut App) -> Vec<Entry> {
    let t = target(app);
    let h = hint(app, t);
    if let Some(p) = app.ui.pal.open.as_mut() {
        p.dir_hint = h;
    }
    let Some(t) = t else { return Vec::new() };
    list(app, t)
}

/// The workspaces and folders on offer for `t`.
fn list(app: &App, t: DirFor) -> Vec<Entry> {
    let st = &app.core.wm;
    let own = own_ws(app, t);
    let mut v = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    // The workspaces with windows or a folder: a window moves onto one, a workspace on the same
    // folder merges.
    let used = |id: u32| st.windows.iter().any(|w| w.workspace == id);
    // A window's folder: the folders other windows' headers show come first.
    if let DirFor::WinFolder(id) = t {
        let mut shown: Vec<String> = st
            .windows
            .iter()
            .filter(|w| w.id != id)
            .filter_map(|w| crate::header::drawn(app, w.id).and_then(|b| b.folder.clone()))
            .collect();
        shown.sort();
        shown.dedup();
        for d in shown {
            v.push(dir_entry(t, &d, format!("{d} · another window works there")));
            seen.push(d);
        }
    }
    for i in st.workspaces.iter().filter(|i| !matches!(t, DirFor::WinFolder(_)) && (!i.name.is_empty() || used(i.id))) {
        if i.id == own {
            // Its own folder isn't on offer again.
            if wsdir::is_dir(&i.name) {
                seen.push(i.name.clone());
            }
            continue;
        }
        let n = st.windows.iter().filter(|w| w.workspace == i.id).count();
        let (title, run) = match t {
            DirFor::Window(id) => {
                (shown(&i.name, i.slot), call("window.move", json!({ "address": format!("0x{id:x}"), "workspace": i.id.to_string() })))
            }
            DirFor::Ws(_) if wsdir::is_dir(&i.name) => (shown(&i.name, i.slot), pick(t, &i.name)),
            // A workspace without a folder can't be picked as one.
            DirFor::Ws(_) | DirFor::WinFolder(_) => continue,
        };
        let merge = if matches!(t, DirFor::Ws(_)) { " · the workspaces merge" } else { "" };
        let where_ = if wsdir::is_dir(&i.name) { i.name.clone() } else { "no folder".into() };
        let key = if i.name.is_empty() { format!("#{}", i.id) } else { i.name.clone() };
        let mut e = Entry::new(Kind::File, format!("dir:{key}"), title, format!("{} {} · {where_} · {n} windows{merge}", i.output, i.slot), run)
            .hay(format!("{} {} workspace", wsdir::label(&i.name), i.name));
        e.glyph = Some(GLYPH_WS);
        e.tag = Some("workspace");
        v.push(e);
        seen.push(i.name.clone());
    }
    // Home and the repositories under ~/projects.
    if !seen.iter().any(|s| s == wsdir::HOME) {
        v.push(dir_entry(t, wsdir::HOME, "your home folder".into()));
        seen.push(wsdir::HOME.into());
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
    let base = wsdir::expand("~/projects");
    let Ok(rd) = std::fs::read_dir(&base) else { return Vec::new() };
    let mut v: Vec<(bool, String)> = rd
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            (!name.starts_with('.')).then(|| (!e.path().join(".git").exists(), wsdir::tilde(&e.path())))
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
    let full = wsdir::expand(q);
    let (parent, part) = if q.ends_with('/') || q == "~" {
        (full.clone(), String::new())
    } else {
        let part = full.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
        (full.parent().map(Path::to_path_buf).unwrap_or_else(|| full.clone()), part)
    };
    if full.is_dir() {
        let d = wsdir::tilde(&full);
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
        let d = wsdir::tilde(&path);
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
    let root = wsdir::root(path);
    if root != path {
        format!("{plain} · part of {}", wsdir::label(&wsdir::tilde(&root)))
    } else if path.join(".git").exists() {
        format!("{plain} · repository")
    } else {
        plain.into()
    }
}

/// Tab: the selected row's folder into the field, ready for its subfolders. False when the row
/// is no folder.
pub(super) fn complete(app: &mut App) -> bool {
    let Some(p) = app.ui.pal.open.as_mut() else { return false };
    let Some(dir) = p.results.get(p.sel).and_then(|e| e.key.strip_prefix("dir:")).filter(|d| wsdir::is_dir(d)) else {
        return false;
    };
    let q = if dir == wsdir::HOME { "~/".to_string() } else { format!("{}/", dir.trim_end_matches('/')) };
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
