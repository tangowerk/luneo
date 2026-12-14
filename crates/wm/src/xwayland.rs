//! XWayland through xwayland-satellite (W6, SPEC): X11 apps become ordinary xdg toplevels of
//! a Wayland client, so islands, floating dialogs (`set_parent`) and focus need nothing extra.
//!
//! On demand: luneo-wm takes an X display number at start (lock file `/tmp/.X<n>-lock`, sockets
//! `/tmp/.X11-unix/X<n>` and the abstract `@/tmp/.X11-unix/X<n>`) and exports `DISPLAY=:<n>`,
//! but starts xwayland-satellite only when the first X client connects (it gets the listening
//! sockets with `-listenfd`, Xwayland starts inside it). Why: X apps are rare on KC's desktop and
//! satellite + Xwayland cost memory and wakeups for nothing until then; a client that connects
//! waits only for Xwayland's start (~0.2 s). When satellite exits (the last X client is gone,
//! or a crash), the sockets are watched again. Three exits within 10 s stop the watch (logged).
//!
//! `LUNEO_WM_XWAYLAND=0` turns it off; without `xwayland-satellite` in PATH there is no DISPLAY.

use std::os::fd::{AsFd, AsRawFd};
use std::os::unix::net::UnixListener;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use smithay::reexports::calloop::generic::Generic;
use smithay::reexports::calloop::{Interest, Mode, PostAction, RegistrationToken};

use crate::state::Wm;

/// The X display (":N") luneo-wm offers, once taken.
static DISPLAY: OnceLock<String> = OnceLock::new();

pub fn display() -> Option<&'static str> {
    DISPLAY.get().map(String::as_str)
}

/// xwayland-satellite's pid while it runs (the Wayland client of every X window).
pub fn satellite_pid(x: &Xwayland) -> Option<u32> {
    x.running
}

#[derive(Default)]
pub struct Xwayland {
    n: Option<u32>,
    /// Path socket and abstract socket.
    listeners: Vec<UnixListener>,
    watches: Vec<RegistrationToken>,
    running: Option<u32>,
    exits: Vec<Instant>,
}

impl Drop for Xwayland {
    fn drop(&mut self) {
        if let Some(n) = self.n {
            let _ = std::fs::remove_file(format!("/tmp/.X11-unix/X{n}"));
            let _ = std::fs::remove_file(format!("/tmp/.X{n}-lock"));
        }
    }
}

fn wanted() -> bool {
    std::env::var("LUNEO_WM_XWAYLAND").map_or(true, |v| v != "0")
        && std::env::var_os("PATH")
            .is_some_and(|p| std::env::split_paths(&p).any(|d| d.join("xwayland-satellite").is_file()))
}

/// Takes a display number and its sockets (before the backend: `session::set_env` exports
/// DISPLAY). Returns the display name.
pub fn reserve(x: &mut Xwayland) -> Option<String> {
    if !wanted() {
        eprintln!("luneo-wm: no XWayland (xwayland-satellite missing or LUNEO_WM_XWAYLAND=0)");
        return None;
    }
    let _ = std::fs::create_dir_all("/tmp/.X11-unix");
    for n in 0..64 {
        if !take_lock(n) {
            continue;
        }
        match listen(n) {
            Ok(l) => {
                x.n = Some(n);
                x.listeners = l;
                let name = format!(":{n}");
                let _ = DISPLAY.set(name.clone());
                return Some(name);
            }
            Err(e) => {
                eprintln!("luneo-wm: X display :{n}: {e}");
                let _ = std::fs::remove_file(format!("/tmp/.X{n}-lock"));
            }
        }
    }
    eprintln!("luneo-wm: no free X display");
    None
}

/// The lock file of display `n`: created, or taken over from a dead process.
fn take_lock(n: u32) -> bool {
    let path = format!("/tmp/.X{n}-lock");
    let content = format!("{:>10}\n", std::process::id());
    let create = || {
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .and_then(|mut f| std::io::Write::write_all(&mut f, content.as_bytes()))
    };
    if create().is_ok() {
        return true;
    }
    // Stale (its X server is gone)? Then it is ours.
    let pid: Option<i32> = std::fs::read_to_string(&path).ok().and_then(|s| s.trim().parse().ok());
    if pid.is_some_and(|p| p > 0 && !std::path::Path::new(&format!("/proc/{p}")).exists()) {
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(format!("/tmp/.X11-unix/X{n}"));
        return create().is_ok();
    }
    false
}

fn listen(n: u32) -> std::io::Result<Vec<UnixListener>> {
    use std::os::linux::net::SocketAddrExt;
    let path = format!("/tmp/.X11-unix/X{n}");
    let addr = std::os::unix::net::SocketAddr::from_abstract_name(path.as_bytes())?;
    let abs = UnixListener::bind_addr(&addr)?;
    // A socket file left by a dead server (we hold its lock now).
    let _ = std::fs::remove_file(&path);
    let file = UnixListener::bind(&path)?;
    Ok(vec![abs, file])
}

/// Watches the sockets: the first X client starts xwayland-satellite.
pub fn watch(wm: &mut Wm) {
    let fds: Vec<_> = wm.xwayland.listeners.iter().filter_map(|l| l.try_clone().ok()).collect();
    for l in fds {
        let token = wm.handle.insert_source(Generic::new(l, Interest::READ, Mode::Level), |_, _, wm| {
            start(wm);
            Ok(PostAction::Continue)
        });
        match token {
            Ok(t) => wm.xwayland.watches.push(t),
            Err(e) => eprintln!("luneo-wm: X socket watch: {e}"),
        }
    }
}

fn start(wm: &mut Wm) {
    for t in &wm.xwayland.watches {
        let _ = wm.handle.disable(t);
    }
    let Some(n) = wm.xwayland.n else { return };
    // Copies of the listening sockets for the child (close-on-exec cleared there only).
    let keep: Vec<std::os::fd::OwnedFd> =
        wm.xwayland.listeners.iter().filter_map(|l| l.as_fd().try_clone_to_owned().ok()).collect();
    let fds: Vec<i32> = keep.iter().map(|f| f.as_raw_fd()).collect();
    let mut cmd = std::process::Command::new("xwayland-satellite");
    cmd.arg(format!(":{n}"));
    for fd in &fds {
        cmd.arg("-listenfd").arg(fd.to_string());
    }
    cmd.env("WAYLAND_DISPLAY", &wm.socket).env("DISPLAY", format!(":{n}"));
    cmd.env_remove("HYPRLAND_INSTANCE_SIGNATURE");
    crate::state::unblock_signals(&mut cmd);
    let inherit = fds.clone();
    // SAFETY: only fcntl (async-signal-safe) between fork and exec.
    unsafe {
        use std::os::unix::process::CommandExt;
        cmd.pre_exec(move || {
            use smithay::reexports::rustix::io::{FdFlags, fcntl_setfd};
            for &fd in &inherit {
                // SAFETY: the fd is open in the child (a copy of the parent's).
                let fd = std::os::fd::BorrowedFd::borrow_raw(fd);
                fcntl_setfd(fd, FdFlags::empty()).map_err(std::io::Error::from)?;
            }
            Ok(())
        });
    }
    let child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("luneo-wm: xwayland-satellite: {e}");
            return;
        }
    };
    drop(keep);
    let pid = child.id();
    wm.xwayland.running = Some(pid);
    eprintln!("luneo-wm: X client on :{n}: xwayland-satellite started (pid {pid})");
    let (tx, rx) = smithay::reexports::calloop::channel::channel::<()>();
    std::thread::spawn(move || {
        let mut child = child;
        let _ = child.wait();
        let _ = tx.send(());
    });
    let _ = wm.handle.insert_source(rx, |_, _, wm| exited(wm));
}

fn exited(wm: &mut Wm) {
    let x = &mut wm.xwayland;
    if x.running.take().is_none() {
        return;
    }
    let now = Instant::now();
    x.exits.retain(|t| now - *t < Duration::from_secs(10));
    x.exits.push(now);
    if x.exits.len() >= 3 {
        eprintln!("luneo-wm: xwayland-satellite exited 3 times within 10 s: X clients are refused from now on");
        return;
    }
    eprintln!("luneo-wm: xwayland-satellite exited; waiting for the next X client");
    for t in &wm.xwayland.watches {
        let _ = wm.handle.enable(t);
    }
}
