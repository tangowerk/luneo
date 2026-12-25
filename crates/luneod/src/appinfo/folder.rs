//! The folder each window works in (R3, 2026-12-16), only for its header: luneo places no
//! window by it. Picked by hand (Folder ›, `app.folder`) first, else found: the Claude Code
//! session in the window, the working directory of a terminal's newest process, a path in the
//! title, the folder most of its open files lie in. A folder is shown as its root (crate::folders::
//! root: the git repository, the folder right under ~/projects); the home folder and ~/projects
//! themselves count as none.
//!
//! Looking is cheap only for agents and titles: a terminal's processes and a program's open files
//! are read when its title changes, at most every `AGAIN` per window (Claude Code animates its
//! title), and once more after that time when the title changed meanwhile.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::app::App;
use crate::wmc::Window;
use crate::folders::{HOME, expand, root, tilde};

/// The shortest time between two looks at one window's processes.
const AGAIN: Duration = Duration::from_secs(2);

#[derive(Default)]
pub struct Folders {
    seen: HashMap<u32, Seen>,
    /// Picked by hand (`app.folder`), `~` form; until the window closes.
    pub manual: HashMap<u32, String>,
    /// Windows whose title changed within `AGAIN` of the last look: looked at again then.
    late: HashSet<u32>,
    pub looks: u64,
}

struct Seen {
    title: String,
    pid: i32,
    at: Instant,
    dir: Option<String>,
    /// The directory a terminal is in, as it is.
    here: Option<String>,
}

/// The folder (`~` form) a found working directory stands for, None for none (`/`, ~, ~/projects).
pub fn auto(dir: &Path) -> Option<String> {
    let r = root(dir);
    let name = tilde(&r);
    (name != HOME && name != "~/projects" && r.parent().is_some()).then_some(name)
}

/// A window's folder (`~` form) or None, looking again when its title changed. True in the
/// second value when a late look is due (the caller asks for a repaint after `AGAIN`).
pub fn of(app: &mut App, w: &Window) -> (Option<String>, bool) {
    if let Some(d) = app.ui.appinfo.folders.manual.get(&w.id) {
        return (Some(d.clone()), false);
    }
    let addr = format!("0x{:x}", w.id);
    if let Some(s) = app.core.agents.list.iter().find(|s| s.window.as_deref() == Some(addr.as_str()))
        && let Some(d) = auto(&expand(&s.dir))
    {
        return (Some(d), false);
    }
    let late = refresh(app, w);
    (app.ui.appinfo.folders.seen.get(&w.id).and_then(|s| s.dir.clone()), late)
}

/// The directory a terminal is in (`~` form): the one of the program that runs there last, for a coding agent its own.
pub fn here(app: &mut App, w: &Window) -> Option<String> {
    // Whoever asks for the folder too hears that a look is due.
    if refresh(app, w) {
        app.ui.appinfo.folders.late.remove(&w.id);
    }
    app.ui.appinfo.folders.seen.get(&w.id).and_then(|s| s.here.clone())
}

/// The next question looks again: before something is written by the answer.
pub fn forget(app: &mut App, id: u32) {
    app.ui.appinfo.folders.seen.remove(&id);
}

/// Looks again when it is time to; true when a late look is due.
fn refresh(app: &mut App, w: &Window) -> bool {
    let f = &mut app.ui.appinfo.folders;
    let now = Instant::now();
    if let Some(s) = f.seen.get(&w.id) {
        let same = s.title == w.title && s.pid == w.pid;
        if same || now.duration_since(s.at) < AGAIN {
            let late = !same && f.late.insert(w.id);
            return late;
        }
    }
    f.late.remove(&w.id);
    f.looks += 1;
    let (dir, here) = look(w);
    f.seen.insert(w.id, Seen { title: w.title.clone(), pid: w.pid, at: now, dir, here });
    false
}

/// Looks at a window: terminal processes, title, open files; and the directory a terminal is in.
fn look(w: &Window) -> (Option<String>, Option<String>) {
    let mut here = None;
    (find(w, &mut here), here)
}

fn find(w: &Window, here: &mut Option<String>) -> Option<String> {
    if w.pid > 0 && crate::launch::is_terminal(&w.app_id) {
        let kids = crate::launch::children();
        if let Some(ident) = crate::launch::identity(&kids, w.pid as i64) {
            let dir = ident.strip_prefix("Claude Code · ").unwrap_or(&ident);
            *here = Some(tilde(&expand(dir)));
            // A shell in ~ or ~/projects works on nothing in particular: the title may still say.
            if let Some(d) = auto(&expand(dir)) {
                return Some(d);
            }
        }
    }
    if let Some(d) = of_title(&w.title).and_then(|d| auto(&d)) {
        return Some(d);
    }
    if w.pid > 0 && !crate::launch::is_terminal(&w.app_id) {
        return of_open_files(w.pid as i64).and_then(|d| auto(&d));
    }
    None
}

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").filter(|h| !h.is_empty()).map(PathBuf::from)
}

/// The folder a window title names ("main.rs - ~/projects/x/src", "/home/user/notes.md"): the
/// first path in it that exists (as written or cut back to an existing folder), in the home
/// folder or a git checkout.
pub fn of_title(title: &str) -> Option<PathBuf> {
    let h = home();
    let cut = |c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '(' | ')' | '[' | ']' | '<' | '>' | '|' | '—' | '–' | '•' | '·');
    for tok in title.split(cut) {
        let tok = tok.strip_prefix("file://").unwrap_or(tok);
        let tok = tok.trim_end_matches([':', ',', ';', '.', '!', '?']);
        // "user@host:~/x" (a shell's title): the path after the colon.
        let tok = match tok.find(":~/").or_else(|| tok.find(":/")) {
            Some(i) => &tok[i + 1..],
            None => tok,
        };
        if !(tok.starts_with("~/") || tok.starts_with('/')) || tok.len() < 3 {
            continue;
        }
        let mut p = expand(tok);
        while !p.exists() {
            if !p.pop() {
                break;
            }
        }
        let dir = if p.is_dir() { p } else { p.parent().map(Path::to_path_buf).unwrap_or_default() };
        let in_home = h.as_ref().is_some_and(|h| dir.starts_with(h) && dir != *h);
        if dir.parent().is_some() && (in_home || root(&dir) != dir || dir.join(".git").exists()) {
            return Some(dir);
        }
    }
    None
}

/// The folder most of a process's open files in the home folder lie in (hidden folders such as
/// ~/.cache or ~/.config don't count: every program keeps its own things there).
pub fn of_open_files(pid: i64) -> Option<PathBuf> {
    let h = home()?;
    let rd = std::fs::read_dir(format!("/proc/{pid}/fd")).ok()?;
    let mut count: HashMap<PathBuf, usize> = HashMap::new();
    for e in rd.flatten().take(512) {
        let Ok(p) = std::fs::read_link(e.path()) else { continue };
        let Ok(rel) = p.strip_prefix(&h) else { continue };
        if rel.components().any(|c| c.as_os_str().to_string_lossy().starts_with('.')) || !p.is_file() {
            continue;
        }
        let Some(dir) = p.parent() else { continue };
        *count.entry(root(dir)).or_default() += 1;
    }
    count.into_iter().max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(&a.0))).map(|(d, _)| d)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("luneo-hdr-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn titles_name_existing_checkouts() {
        let d = scratch("title");
        let repo = d.join("repo");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::write(repo.join("src/main.rs"), "").unwrap();
        let t = format!("main.rs - {}/src/main.rs — Editor", repo.display());
        assert_eq!(of_title(&t).map(|p| root(&p)), Some(repo.clone()));
        // "user@host:/path" as shells set it.
        let t = format!("user@host:{}/src", repo.display());
        assert_eq!(of_title(&t).map(|p| root(&p)), Some(repo.clone()));
        assert_eq!(of_title("Chrome – GitHub"), None);
        let _ = std::fs::remove_dir_all(&d);
    }
}
