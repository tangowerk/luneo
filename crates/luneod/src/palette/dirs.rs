//! The panel's folder mode (B-159, SPEC 2026-12-14): picks the folder of an island, or the
//! island a window moves to. Empty: the islands there are, then the repositories under
//! ~/projects (recently picked ones first); typing filters them; a path (`~/…`, `/…`) lists
//! that folder's folders, Tab completes the selected one. Opened by the folder chip in an
//! island's column, the palette entries and `panel.show mode=folder island=|window=`.

use std::path::Path;

use serde_json::json;

use super::{Entry, Kind, Mode, call, draw, open_mode, search, switch_mode};
use crate::app::App;
use crate::islandir;

/// Folders listed for a typed path.
const MAX_TYPED: usize = 40;
const GLYPH_DIR: &str = "\u{f024b}";
const GLYPH_ISLE: &str = "\u{f041}";

/// What the folder mode places.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DirFor {
    /// An island (id): Enter binds it to the folder (island.dir).
    Island(u32),
    /// A window (luneo-wm id): Enter moves it to that folder's island (window.move).
    Window(u32),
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

/// The full search's entries: move the focused window, reset its size, change the focused
/// island's folder.
pub(super) fn palette_entries(app: &App) -> Vec<Entry> {
    let st = &app.core.wm;
    let mut v = Vec::new();
    if let Some(w) = st.windows.iter().find(|w| w.id == st.focus.0 && w.island != 0) {
        let what = if w.app_id.is_empty() { w.title.clone() } else { w.app_id.clone() };
        v.push(
            Entry::new(Kind::System, "dir:move", "Move window to island …", format!("{what}: pick an island or a folder"), call("panel.show", json!({ "mode": "folder", "window": format!("0x{:x}", w.id) })))
                .hay("move window to island folder insel fenster verschieben ordner"),
        );
    }
    if let Some(w) = st.windows.iter().find(|w| w.id == st.focus.0 && w.island != 0 && !w.floating) {
        let what = if w.app_id.is_empty() { w.title.clone() } else { w.app_id.clone() };
        v.push(
            Entry::new(Kind::System, "win:reset-size", "Reset window size", format!("{what}: the island's size again"), call("window.reset_size", json!({ "address": format!("0x{:x}", w.id) })))
                .hay("reset window size fenstergröße zurücksetzen größe standard grid dividers"),
        );
    }
    // Every monitor has islands of its own (SPEC 2026-12-15): the focused island to another one.
    let isl = st.windows.iter().find(|w| w.id == st.focus.0).map(|w| w.island).filter(|i| *i != 0).unwrap_or(st.focus.1);
    if let Some(i) = st.islands.iter().find(|i| i.id == isl && i.slot > 0) {
        for o in st.outputs.iter().filter(|o| o.enabled && (o.name != i.output || i.guest)) {
            let what = if o.desc.is_empty() { o.name.clone() } else { format!("{} · {}", o.name, o.desc) };
            v.push(
                Entry::new(Kind::System, format!("isle:monitor:{}", o.name), format!("Move island to {}", o.name), format!("{}: onto {what}", shown(&i.name, i.index)), call("island.monitor", json!({ "island": i.id, "monitor": o.name })))
                    .hay(format!("move island to monitor screen display insel bildschirm verschieben {}", o.name)),
            );
        }
    }
    if let Some(i) = st.islands.iter().find(|i| i.id == st.focus.1) {
        v.push(
            Entry::new(Kind::System, "dir:island", "Change this island's folder …", format!("{}: bind it to another folder", shown(&i.name, i.index)), call("panel.show", json!({ "mode": "folder", "island": i.id })))
                .hay("island folder change directory insel ordner ändern projekt"),
        );
    }
    v
}

/// The target, the focused island when none was given (`panel.show mode=folder`).
fn target(app: &App) -> Option<DirFor> {
    let st = &app.core.wm;
    let t = app.ui.pal.dir_for.unwrap_or(DirFor::Island(st.focus.1));
    match t {
        DirFor::Island(id) => st.islands.iter().any(|i| i.id == id).then_some(t),
        DirFor::Window(id) => st.windows.iter().any(|w| w.id == id).then_some(t),
    }
}

/// The island a window is on, or the island itself.
fn own_island(app: &App, t: DirFor) -> u32 {
    match t {
        DirFor::Island(id) => id,
        DirFor::Window(id) => app.core.wm.windows.iter().find(|w| w.id == id).map_or(0, |w| w.island),
    }
}

fn hint(app: &App, t: Option<DirFor>) -> String {
    let st = &app.core.wm;
    match t {
        Some(DirFor::Island(id)) => {
            let name = st.islands.iter().find(|i| i.id == id).map(|i| shown(&i.name, i.index)).unwrap_or_default();
            format!("Folder of {name}: pick one or type a path (~/…)")
        }
        Some(DirFor::Window(id)) => {
            let w = st.windows.iter().find(|w| w.id == id);
            let what = w.map(|w| if w.app_id.is_empty() { w.title.clone() } else { w.app_id.clone() }).unwrap_or_default();
            let what: String = what.chars().take(40).collect();
            format!("Move {what} to an island: pick or type a path (~/…)")
        }
        None => "No such island or window any more".into(),
    }
}

/// An island's name on screen ("luneo", "island 3" for one without a folder).
fn shown(name: &str, index: u32) -> String {
    let l = islandir::label(name);
    if l.is_empty() { format!("island {index}") } else { l }
}

/// The run of picking folder `dir` (`~` form) for the target.
fn pick(t: DirFor, dir: &str) -> super::Run {
    match t {
        DirFor::Island(id) => call("island.dir", json!({ "island": id, "dir": dir })),
        DirFor::Window(id) => call("window.move", json!({ "address": format!("0x{id:x}"), "workspace": dir })),
    }
}

fn dir_entry(t: DirFor, dir: &str, detail: String) -> Entry {
    let mut e = Entry::new(Kind::File, format!("dir:{dir}"), islandir::label(dir), detail, pick(t, dir))
        .hay(islandir::label(dir));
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

/// The islands and folders on offer for `t`.
fn list(app: &App, t: DirFor) -> Vec<Entry> {
    let st = &app.core.wm;
    let own = own_island(app, t);
    let mut v = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    // The islands there are: a window moves onto one, an island on the same folder merges.
    for i in &st.islands {
        if i.id == own {
            // Its own folder isn't on offer again.
            if islandir::is_dir(&i.name) {
                seen.push(i.name.clone());
            }
            continue;
        }
        let n = st.windows.iter().filter(|w| w.island == i.id).count();
        let (title, run) = match t {
            DirFor::Window(id) => {
                (shown(&i.name, i.index), call("window.move", json!({ "address": format!("0x{id:x}"), "workspace": i.name })))
            }
            DirFor::Island(_) if islandir::is_dir(&i.name) => (shown(&i.name, i.index), pick(t, &i.name)),
            // An island without a folder can't be picked as one.
            DirFor::Island(_) => continue,
        };
        let merge = if matches!(t, DirFor::Island(_)) { " · the islands merge" } else { "" };
        let where_ = if islandir::is_dir(&i.name) { i.name.clone() } else { "no folder".into() };
        let mut e = Entry::new(Kind::File, format!("dir:{}", i.name), title, format!("island {} · {where_} · {n} windows{merge}", i.index), run)
            .hay(format!("{} {} island", islandir::label(&i.name), i.name));
        e.glyph = Some(GLYPH_ISLE);
        e.tag = Some("island");
        v.push(e);
        seen.push(i.name.clone());
    }
    // Home and the repositories under ~/projects.
    if !seen.iter().any(|s| s == islandir::HOME) {
        v.push(dir_entry(t, islandir::HOME, "your home folder".into()));
        seen.push(islandir::HOME.into());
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
    let base = islandir::expand("~/projects");
    let Ok(rd) = std::fs::read_dir(&base) else { return Vec::new() };
    let mut v: Vec<(bool, String)> = rd
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            (!name.starts_with('.')).then(|| (!e.path().join(".git").exists(), islandir::tilde(&e.path())))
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
    let full = islandir::expand(q);
    let (parent, part) = if q.ends_with('/') || q == "~" {
        (full.clone(), String::new())
    } else {
        let part = full.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
        (full.parent().map(Path::to_path_buf).unwrap_or_else(|| full.clone()), part)
    };
    if full.is_dir() {
        let d = islandir::tilde(&full);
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
        let d = islandir::tilde(&path);
        v.push(dir_entry(t, &d, detail(&path, "folder")));
    }
    if v.is_empty() {
        let mut e = Entry::new(Kind::File, "dir:none", "No such folder", q, super::Run::None);
        e.warn = true;
        v.push(e);
    }
    v
}

/// The folder picker's rows (crate::islepick) for `t`: as the folder mode's, recently picked
/// ones first; a typed path lists its folders, other text keeps the rows holding every word.
pub(crate) fn rows(app: &App, t: DirFor, q: &str) -> Vec<Entry> {
    let q = q.trim();
    if q.starts_with('~') || q.starts_with('/') {
        return typed_for(t, q);
    }
    let fr = app.ui.pal.frecency.as_ref();
    let words: Vec<String> = q.to_lowercase().split_whitespace().map(str::to_string).collect();
    let mut v: Vec<(f32, usize, Entry)> = list(app, t)
        .into_iter()
        .enumerate()
        .filter(|(_, e)| {
            let hay = format!("{} {}", e.hay, e.detail).to_lowercase();
            words.iter().all(|w| hay.contains(w.as_str()))
        })
        .map(|(i, e)| (fr.map_or(0.0, |f| f.score(&e.key)), i, e))
        .collect();
    v.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
    let mut v: Vec<Entry> = v.into_iter().map(|x| x.2).collect();
    // A window can go to a new island of any name (no folder).
    if let DirFor::Window(id) = t
        && !q.is_empty()
        // Digits name an island by id, `#…` is luneo-wm's placeholder.
        && q.parse::<u32>().is_err()
        && !q.starts_with('#')
        && !app.core.wm.islands.iter().any(|i| i.name == q || islandir::label(&i.name).eq_ignore_ascii_case(q))
    {
        let run = call("window.move", json!({ "address": format!("0x{id:x}"), "workspace": q }));
        let mut e = Entry::new(Kind::File, format!("new:{q}"), format!("New island \u{201e}{q}\u{201c}"), "an island of that name, no folder", run);
        e.glyph = Some(GLYPH_ISLE);
        e.tag = Some("new");
        v.insert(0, e);
    }
    v
}

/// A row of the folder picker was picked: it counts for "recently picked".
pub(crate) fn picked(app: &mut App, key: &str) {
    loaded(app);
    super::bump(app, key);
}

/// The frecency store, read once (the picker can come before the panel ever opened).
pub(crate) fn loaded(app: &mut App) {
    if app.ui.pal.frecency.is_none() {
        app.ui.pal.frecency = Some(super::Frecency::open(super::frecency::default_path()));
    }
}



/// A folder's row detail: a folder inside a repository goes to the repository's island.
fn detail(path: &Path, plain: &str) -> String {
    let root = islandir::root(path);
    if root != path {
        format!("{plain} · part of {}", islandir::label(&islandir::tilde(&root)))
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
    let Some(dir) = p.results.get(p.sel).and_then(|e| e.key.strip_prefix("dir:")).filter(|d| islandir::is_dir(d)) else {
        return false;
    };
    let q = if dir == islandir::HOME { "~/".to_string() } else { format!("{}/", dir.trim_end_matches('/')) };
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
