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
        super::go(app, id, to, None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
