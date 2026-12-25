//! What the panel shows before anything is typed (mockups/big-popup C): the often used apps as
//! tiles and the files used last. The files come from a thread (their paths may lie on a slow or
//! dead mount); the last answer shows until then.

use std::cell::Cell;
use std::path::PathBuf;

use super::{Entry, Kind, Mode, Search, call};
use crate::app::App;
use serde_json::json;

/// Tiles in a row; a narrow panel has one column of rows instead.
pub const COLS: usize = 4;
const APPS: usize = 8;
const FILES: usize = 6;

/// A file used lately: path, folder or not, last use (seconds since the epoch).
pub type Used = (PathBuf, bool, u64);

#[derive(Default)]
pub struct Idle {
    /// The apps, then the files.
    pub list: Vec<Entry>,
    pub apps: usize,
    pub sel: usize,
    /// How the last paint laid it out: one app per row, and no room for the files.
    pub narrow: Cell<bool>,
    pub no_files: Cell<bool>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Step {
    Left,
    Right,
    Up,
    Down,
}

impl Idle {
    pub fn state(&self) -> serde_json::Value {
        json!({ "apps": self.apps, "files": self.list.len() - self.apps, "sel": self.list.get(self.sel).map(|e| e.key.clone()) })
    }

    /// Where an arrow leads (None: nowhere in here).
    fn next(&self, step: Step) -> Option<usize> {
        let (i, apps) = (self.sel, self.apps);
        let n = if self.no_files.get() { apps } else { self.list.len() };
        let cols = if self.narrow.get() { 1 } else { COLS };
        let to = if i < apps {
            match step {
                Step::Left => (i % cols > 0).then(|| i - 1),
                Step::Right if i % cols + 1 < cols && i + 1 < apps => Some(i + 1),
                // Past the last tile: the files, about as high as the tile (a tile is two rows).
                Step::Right => (apps < n).then(|| (apps + i / cols * 2).min(n - 1)),
                Step::Up => i.checked_sub(cols),
                Step::Down => (i + cols < apps).then_some(i + cols),
            }
        } else {
            match step {
                Step::Left => (apps > 0).then(|| ((i - apps) / 2 * cols + cols - 1).min(apps - 1)),
                Step::Right => None,
                Step::Up => (i > apps).then(|| i - 1),
                Step::Down => Some(i + 1),
            }
        };
        to.filter(|t| *t < n)
    }
}

/// Moves the selection. False: there is nothing that way.
pub fn step(app: &mut App, step: Step) -> bool {
    let Some(p) = app.ui.search.open.as_mut() else { return false };
    let Some(to) = p.idle.next(step) else { return false };
    p.idle.sel = to;
    true
}

/// The apps used most and latest; a new user's gaps are filled with browser, files and terminal.
fn apps(app: &App, p: &Search) -> Vec<Entry> {
    let Some(fr) = app.ui.search.frecency.as_ref() else { return Vec::new() };
    let known = |e: &&Entry| e.kind == Kind::App;
    let mut v: Vec<(f32, &Entry)> = p.base.iter().filter(known).map(|e| (fr.score(&e.key), e)).filter(|(s, _)| *s > 0.0).collect();
    v.sort_by(|a, b| b.0.total_cmp(&a.0));
    let mut out: Vec<Entry> = v.into_iter().take(APPS).map(|(_, e)| e.clone()).collect();
    let bare = |s: &str| s.trim_start_matches("app:").trim_end_matches(".desktop").to_lowercase();
    let mut usual: Vec<String> =
        ["x-scheme-handler/http", "inode/directory"].iter().filter_map(|m| crate::setup_apps::current(app, m)).collect();
    usual.extend(crate::spawn::terminal_name().map(|s| s.to_string()));
    for id in usual {
        if out.len() < APPS
            && let Some(e) = p.base.iter().filter(known).find(|e| bare(&e.key) == bare(&id))
            && !out.iter().any(|o| o.key == e.key)
        {
            out.push(e.clone());
        }
    }
    out
}

/// "now", "5 min", "3 h", "2 d", else the date.
fn when(unix: u64) -> String {
    let s = crate::items::unix_now().saturating_sub(unix);
    match s {
        0..60 => "now".into(),
        60..3600 => format!("{} min", s / 60),
        3600..86_400 => format!("{} h", s / 3600),
        86_400..604_800 => format!("{} d", s / 86_400),
        _ => {
            // SAFETY: localtime_r writes into the tm we own.
            let tm = unsafe {
                let mut tm: libc::tm = std::mem::zeroed();
                libc::localtime_r(&(unix as libc::time_t), &mut tm);
                tm
            };
            format!("{:04}-{:02}-{:02}", tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday)
        }
    }
}

fn file(u: &Used) -> Option<Entry> {
    let (path, dir, last) = u;
    let name = path.file_name()?.to_string_lossy().into_owned();
    let folder = path.parent().map(|d| crate::folders::label(&d.to_string_lossy())).unwrap_or_default();
    let p = path.to_string_lossy();
    let mut e = Entry::new(Kind::File, format!("file:{p}"), name, folder, call("file.open", json!({ "path": p })));
    e.glyph = Some(if *dir { "\u{f024b}" } else { "\u{f0214}" });
    e.group = when(*last);
    Some(e)
}

/// Fills the open panel's idle view and asks for the recent files.
pub fn load(app: &mut App) {
    if app.ui.search.open.as_ref().is_none_or(|p| p.mode != Mode::All) {
        return;
    }
    fill(app);
    if !app.core.config.panel.recent_files {
        return;
    }
    let own: Vec<(String, u32, u64)> = app.ui.search.frecency.as_ref().map(|f| f.uses("file:")).unwrap_or_default();
    crate::files::background(app, move || crate::filechooser::recent::latest(own, FILES), |app, v| {
        if app.ui.search.recent != v {
            app.ui.search.recent = v;
            fill(app);
            super::draw(app);
        }
    });
}

fn fill(app: &mut App) {
    let Some(p) = app.ui.search.open.as_ref() else { return };
    let mut list = apps(app, p);
    let n = list.len();
    if app.core.config.panel.recent_files {
        list.extend(app.ui.search.recent.iter().filter_map(file));
    }
    if let Some(p) = app.ui.search.open.as_mut() {
        let sel = p.idle.sel.min(list.len().saturating_sub(1));
        let (narrow, no_files) = (p.idle.narrow.clone(), p.idle.no_files.clone());
        p.idle = Idle { list, apps: n, sel, narrow, no_files };
    }
}

/// Opens the selected tile or file.
pub fn run_selected(app: &mut App) {
    let Some(e) = app.ui.search.open.as_ref().and_then(|p| p.idle.list.get(p.idle.sel)).cloned() else { return };
    if super::run(app, &e, false) {
        super::close(app);
    }
}

pub fn run_at(app: &mut App, i: usize) {
    if let Some(p) = app.ui.search.open.as_mut() {
        p.area = super::Area::Main;
        p.idle.sel = i;
    }
    run_selected(app);
    crate::panel::repaint(app);
}

#[cfg(test)]
mod tests {
    use super::super::Run;
    use super::*;

    fn idle(apps: usize, files: usize, sel: usize) -> Idle {
        let e = || Entry::new(Kind::App, "app:x", "x", "", Run::None);
        Idle { list: (0..apps + files).map(|_| e()).collect(), apps, sel, ..Idle::default() }
    }

    #[test]
    fn arrows_walk_tiles_and_files() {
        use Step::*;
        assert_eq!(idle(8, 6, 0).next(Right), Some(1));
        assert_eq!(idle(8, 6, 3).next(Right), Some(8));
        assert_eq!(idle(8, 6, 7).next(Right), Some(10));
        assert_eq!(idle(8, 6, 1).next(Down), Some(5));
        assert_eq!(idle(6, 6, 3).next(Down), None);
        assert_eq!(idle(8, 6, 10).next(Left), Some(7));
        assert_eq!(idle(3, 6, 12 - 4).next(Left), Some(2));
        assert_eq!(idle(8, 6, 8).next(Up), None);
        assert_eq!(idle(8, 6, 13).next(Down), None);
        assert_eq!(idle(8, 6, 13).next(Right), None);
        assert_eq!(idle(8, 0, 3).next(Right), None);
        assert_eq!(idle(0, 2, 0).next(Left), None);
        assert_eq!(idle(0, 0, 0).next(Down), None);
    }

    #[test]
    fn arrows_in_a_narrow_panel() {
        use Step::*;
        let narrow = |sel| {
            let i = idle(8, 6, sel);
            i.narrow.set(true);
            i.no_files.set(true);
            i
        };
        assert_eq!(narrow(0).next(Down), Some(1));
        assert_eq!(narrow(1).next(Up), Some(0));
        assert_eq!(narrow(0).next(Up), None);
        // Files that aren't shown can't be selected.
        assert_eq!(narrow(7).next(Down), None);
        assert_eq!(narrow(7).next(Right), None);
        assert_eq!(narrow(3).next(Left), None);
    }
}
