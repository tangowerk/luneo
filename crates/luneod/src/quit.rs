//! Force quit: closing a window only asks its app. When it is still there after 5 s a toast says so
//! and offers "Force quit" (games that ignore the request, hung apps). Nothing is ended without the
//! person's click: the app may be asking whether to save.

use std::os::fd::{AsRawFd, OwnedFd};
use std::time::Duration;

use calloop::timer::{TimeoutAction, Timer};

use crate::app::App;
use crate::wmc::Window;

/// How long an app has to close its window.
const WAIT: Duration = Duration::from_secs(5);
/// From SIGTERM to SIGKILL.
const TERM: Duration = Duration::from_secs(3);
const KEY: &str = "force-quit";

struct Asked {
    window: u32,
    /// The process' windows when it was asked: a new one is its question.
    before: Vec<u32>,
    /// The toast (0: still waiting).
    nid: u32,
}

#[derive(Default)]
pub struct State(Vec<Asked>);

/// Whether the window is still there and nothing new came up that asks the person.
fn stuck(windows: &[Window], id: u32, before: &[u32]) -> bool {
    let Some(w) = windows.iter().find(|w| w.id == id) else { return false };
    !windows.iter().any(|x| x.pid == w.pid && !before.contains(&x.id))
}

fn name(w: &Window) -> String {
    let t = if w.title.trim().is_empty() { w.app_id.trim() } else { w.title.trim() };
    if t.chars().count() > 50 { t.chars().take(50).chain(['…']).collect() } else { t.to_string() }
}

/// The person asked this window to close.
pub fn asked(app: &mut App, id: u32) {
    let windows = &app.core.wm.windows;
    let Some(w) = windows.iter().find(|w| w.id == id && w.pid > 1) else { return };
    if let Some(a) = app.core.quit.0.iter_mut().find(|a| a.window == id) {
        // Asked again, the toast is long gone from the screen: [`check`] shows a new one within a second.
        let old = std::mem::take(&mut a.nid);
        if old != 0 {
            crate::notify::close(app, old, crate::notify::DISMISSED);
        }
        return;
    }
    let before = windows.iter().filter(|x| x.pid == w.pid).map(|x| x.id).collect();
    app.core.quit.0.push(Asked { window: id, before, nid: 0 });
    let r = app.handle().insert_source(Timer::from_duration(WAIT), move |_, _, app: &mut App| check(app, id));
    if r.is_err() {
        app.core.quit.0.retain(|a| a.window != id);
    }
}

/// After the wait: the toast; then every second until the window or the toast is gone.
fn check(app: &mut App, id: u32) -> TimeoutAction {
    let Some(i) = app.core.quit.0.iter().position(|a| a.window == id) else { return TimeoutAction::Drop };
    let a = &app.core.quit.0[i];
    let (nid, windows) = (a.nid, &app.core.wm.windows);
    if !stuck(windows, id, &a.before) {
        app.core.quit.0.remove(i);
        if nid != 0 {
            crate::notify::close(app, nid, crate::notify::DISMISSED);
        }
        return TimeoutAction::Drop;
    }
    if nid != 0 {
        if app.core.items.get(&crate::notify::item_id(nid)).is_some() {
            return TimeoutAction::ToDuration(Duration::from_secs(1));
        }
        app.core.quit.0.remove(i);
        return TimeoutAction::Drop;
    }
    let Some(w) = windows.iter().find(|w| w.id == id) else { return TimeoutAction::Drop };
    let mut body = String::from("It didn't close when asked. It may be waiting for an answer, or be stuck. Force quit loses what isn't saved");
    match windows.iter().filter(|x| x.pid == w.pid).count() {
        1 => body.push('.'),
        n => body.push_str(&format!(" and ends all {n} windows of this app.")),
    }
    let req = crate::notify::Request {
        app: "luneo".into(),
        summary: format!("{} is still open", name(w)),
        body,
        actions: vec![(KEY.into(), "Force quit".into())],
        tag: Some(format!("luneo:quit:{id}")),
        icon: "application-exit".into(),
        timeout: -1,
        ..Default::default()
    };
    let nid = crate::notify::notify(app, req);
    match app.core.quit.0.iter_mut().find(|a| a.window == id) {
        Some(a) if nid != 0 => {
            a.nid = nid;
            TimeoutAction::ToDuration(Duration::from_secs(1))
        }
        _ => {
            app.core.quit.0.retain(|a| a.window != id);
            TimeoutAction::Drop
        }
    }
}

/// The toast's button (`notify::invoke`): true when it was ours.
pub fn action(app: &mut App, nid: u32, key: &str) -> bool {
    let Some(i) = app.core.quit.0.iter().position(|a| a.nid == nid && nid != 0) else { return false };
    // A click beside the button is no answer.
    if key != KEY {
        return true;
    }
    let id = app.core.quit.0.remove(i).window;
    if let Err(e) = kill(app, id) {
        eprintln!("luneod: force quit: {e}");
    }
    crate::notify::close(app, nid, crate::notify::DISMISSED);
    true
}

/// The process of a window that may be ended: never luneo's own or the X server.
fn target(app: &App, id: u32) -> Result<i32, String> {
    let w = app.core.wm.windows.iter().find(|w| w.id == id).ok_or("the window is gone")?;
    let exe = std::fs::read_link(format!("/proc/{}/exe", w.pid)).map_err(|_| "its process is not the user's or gone")?;
    let exe = exe.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    if w.pid <= 1 || w.pid == std::process::id() as i32 || ["luneo-wm", "luneod", "Xwayland"].iter().any(|n| exe.starts_with(n)) {
        return Err("it belongs to the desktop itself".into());
    }
    Ok(w.pid)
}

fn signal(fd: &OwnedFd, s: i32) -> bool {
    // SAFETY: pidfd_send_signal on a pidfd we own, no siginfo.
    unsafe { libc::syscall(libc::SYS_pidfd_send_signal, fd.as_raw_fd(), s, std::ptr::null::<libc::c_void>(), 0) == 0 }
}

pub fn can_kill(app: &App, id: u32) -> Result<(), String> {
    target(app, id).map(|_| ())
}

/// Ends the window's process: SIGTERM, 3 s later SIGKILL. The pidfd keeps it the same process.
pub fn kill(app: &mut App, id: u32) -> Result<(), String> {
    let pid = target(app, id)?;
    let fd = crate::capture::convert::pidfd_open(pid as u32).ok_or("its process is gone")?;
    // The number could have been reused before the pidfd: still the window's process?
    if target(app, id)? != pid || !signal(&fd, libc::SIGTERM) {
        return Err("its process can't be ended".into());
    }
    let r = app.handle().insert_source(Timer::from_duration(TERM), move |_, _, _: &mut App| {
        signal(&fd, libc::SIGKILL);
        TimeoutAction::Drop
    });
    r.map(|_| ()).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn win(id: u32, pid: i32, title: &str) -> Window {
        Window { id, pid, title: title.into(), app_id: "app".into(), ..Default::default() }
    }

    #[test]
    fn a_new_window_of_the_app_is_its_question() {
        let w = [win(1, 10, "a"), win(2, 10, "b"), win(3, 11, "c")];
        assert!(stuck(&w, 1, &[1, 2]));
        assert!(!stuck(&w, 1, &[1]), "2 came up after the request");
        assert!(!stuck(&w[1..], 1, &[1, 2]), "closed");
    }

    #[test]
    fn names() {
        assert_eq!(name(&win(1, 1, " ")), "app");
        assert_eq!(name(&win(1, 1, &"x".repeat(80))).chars().count(), 51);
    }
}
