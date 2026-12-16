//! Terminals follow their folder (B-159, KC 2026-12-15): a terminal whose working folder changes
//! (a `cd` into another project) moves to that folder's workspace: ~ is Home, ~/projects a
//! folder of its own (KC 2026-12-15), any other folder its workspace folder (crate::wsdir::root).
//! A new terminal in ~ or ~/projects still stays on the active workspace (crate::wmc::route: starting
//! there says nothing). Every change of folder counts, also after the window was moved
//! by hand. Checked shortly after the window's title changes (shells set it at the prompt:
//! kitty's shell integration, Arch's bashrc); the first look at a window only records its folder,
//! so a luneod restart moves nothing.

use std::time::Duration;

use calloop::timer::{TimeoutAction, Timer};

use super::Window;
use crate::app::App;

/// Title changes of one window within this time are checked once.
const SETTLE: Duration = Duration::from_millis(300);

/// The workspace folder a terminal works in (`~` form): its Claude Code session's, else its newest
/// process's; "~" in the home folder itself; None only for `/`.
pub(super) fn term_dir(w: &Window) -> Option<String> {
    if w.pid <= 0 || !crate::launch::is_terminal(&w.app_id) {
        return None;
    }
    let kids = crate::launch::children();
    let ident = crate::launch::identity(&kids, w.pid as i64)?;
    let dir = ident.rsplit(" · ").next().unwrap_or_default();
    if dir.is_empty() || dir == crate::wsdir::HOME {
        return (!dir.is_empty()).then(|| crate::wsdir::HOME.into());
    }
    let r = crate::wsdir::root(&crate::wsdir::expand(dir));
    r.parent().is_some().then(|| crate::wsdir::tilde(&r))
}

/// Whether luneod may move this window when its folder changes: a terminal not placed by a
/// rule nor started on a workspace by MCP exec.
fn follows(app: &App, w: &Window) -> bool {
    w.pid > 0
        && w.workspace != 0
        && crate::launch::is_terminal(&w.app_id)
        && !super::placed_by_rule(&app.core.config.window_rule, &w.app_id, &w.title)
        && crate::wsdir::rule(&app.core.config.workspace.rule, &w.app_id, &w.title).is_none()
        && !app.cap.launch.placed.iter().any(|p| crate::capture::launch::descends(w.pid as u32, *p))
}

/// A terminal's title changed (or it was seen first): look at its folder a moment later.
pub(super) fn soon(app: &mut App, id: u32) {
    let Some(w) = app.core.wm.windows.iter_mut().find(|w| w.id == id) else { return };
    if w.dir_check || w.pid <= 0 || !crate::launch::is_terminal(&w.app_id) {
        return;
    }
    w.dir_check = true;
    let _ = app.handle().insert_source(Timer::from_duration(SETTLE), move |_, _, app: &mut App| {
        check(app, id);
        TimeoutAction::Drop
    });
}

/// What a folder change does: None nothing (first look, same folder, no folder), else the
/// folder the window goes to.
fn change(seen: &Option<Option<String>>, now: &Option<String>) -> Option<String> {
    match seen {
        None => None,
        Some(old) if old == now => None,
        Some(_) => now.clone(),
    }
}

fn check(app: &mut App, id: u32) {
    let Some(w) = app.core.wm.windows.iter_mut().find(|w| w.id == id) else { return };
    w.dir_check = false;
    let w = w.clone();
    if !follows(app, &w) {
        return;
    }
    let now = term_dir(&w);
    let to = change(&w.dir, &now);
    if let Some(w) = app.core.wm.windows.iter_mut().find(|w| w.id == id) {
        w.dir = Some(now);
    }
    if let Some(to) = to {
        super::go(app, id, to, None, None);
    }
}

/// The folder a window belongs to: its rule's, its terminal's or its agent session's; None for a
/// window without one (Home counts as a folder).
fn folder_of(app: &App, w: &Window) -> Option<String> {
    match crate::wsdir::rule(&app.core.config.workspace.rule, &w.app_id, &w.title) {
        Some(crate::wsdir::Choice::Dir(d)) => return Some(d),
        Some(crate::wsdir::Choice::Focused) => return None,
        None => {}
    }
    if crate::launch::is_terminal(&w.app_id) {
        return match &w.dir {
            Some(d) => d.clone(),
            None => term_dir(w),
        };
    }
    let addr = format!("0x{:x}", w.id);
    let s = app.core.agents.list.iter().find(|s| s.window.as_deref() == Some(addr.as_str()))?;
    crate::wsdir::auto(&crate::wsdir::expand(&s.dir))
}

/// Window `id` changed workspace (Super+Shift+N, a drag, a move by luneod): the workspace it
/// lands on takes the window's folder name when it has no name and no other workspace has that
/// name (the one it left lost it by emptying). Without this a project's only window moved to
/// another slot and back left both without a name, and the next terminal of that project
/// opened a workspace of its own.
pub(super) fn claim(app: &mut App, id: u32) {
    let st = &app.core.wm;
    let Some(wm) = st.wm.clone() else { return };
    let Some(w) = st.windows.iter().find(|w| w.id == id && w.workspace != 0) else { return };
    let Some(here) = st.workspaces.iter().find(|x| x.id == w.workspace) else { return };
    if !here.name.is_empty() {
        return;
    }
    let Some(dir) = folder_of(app, w) else { return };
    if wants(&dir, &st.workspaces.iter().map(|x| x.name.as_str()).collect::<Vec<_>>()) {
        wm.name_workspace(here.id, dir);
    }
}

/// Whether a window of folder `dir` names its unnamed workspace, given every workspace's name.
fn wants(dir: &str, names: &[&str]) -> bool {
    !dir.is_empty() && !names.contains(&dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_moved_window_names_its_workspace_once() {
        // The folder's workspace was emptied by the move: the new one takes the name.
        assert!(wants("~/projects/a", &["", "", "~"]));
        // Another workspace still holds the folder (other windows of it stayed): no second name.
        assert!(!wants("~/projects/a", &["~/projects/a", ""]));
        assert!(!wants("", &[""]));
    }

    #[test]
    fn only_a_new_folder_moves() {
        let some = |s: &str| Some(s.to_string());
        // First look (a window luneod found open): recorded, nothing moves.
        assert_eq!(change(&None, &some("~/projects/a")), None);
        assert_eq!(change(&Some(some("~/projects/a")), &some("~/projects/a")), None);
        // From ~ into a project, and from one project into another.
        assert_eq!(change(&Some(None), &some("~/projects/a")), some("~/projects/a"));
        assert_eq!(change(&Some(some("~/projects/a")), &some("~/projects/b")), some("~/projects/b"));
        // Back to ~: Home. `/` (None): stays.
        assert_eq!(change(&Some(some("~/projects/a")), &some("~")), some("~"));
        assert_eq!(change(&Some(some("~/projects/a")), &None), None);
    }
}
