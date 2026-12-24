//! XWayland, native (W10a, SPEC "W10 Gaming"): luneo-wm runs Xwayland itself and is the X window
//! manager (Smithay's X11Wm, xwm.rs). It replaced xwayland-satellite (Steam drew black windows
//! and popups through it, Proton fullscreen and mouse look broke, X apps froze in the
//! background).
//!
//! On demand, as before: luneo-wm takes an X display number at start (lock file
//! `/tmp/.X<n>-lock`, sockets `/tmp/.X11-unix/X<n>` and the abstract `@/tmp/.X11-unix/X<n>`),
//! exports `DISPLAY=:<n>` and starts Xwayland only when the first X client connects. Smithay's
//! `XWayland::spawn` (the only way to the Xwayland client data its window manager needs) makes
//! its own lock and sockets, so the start hands ours over: our lock file goes, Smithay takes it
//! and binds a fresh path socket, and Xwayland also gets our abstract socket and the old path
//! socket (with the first client waiting in its backlog) as extra `-listenfd`s. Smithay starts
//! the program `Xwayland` from PATH; for that one start PATH begins with a directory of ours
//! whose `Xwayland` is luneo-wm itself (`wrapper`), which adds the two descriptors and runs the
//! real Xwayland. Xwayland's own `-terminate` never fires (the window manager is a client of it),
//! so luneo-wm ends it: `IDLE` after the last X window closed, when XRes counts no X client but
//! ours (a tray app without windows keeps it). When the X server goes (ended, or a crash), the
//! display is taken again and watched for the next client. Three crashes within 10 s stop that.
//!
//! `LUNEO_WM_XWAYLAND=0` turns it off; without `Xwayland` in PATH there is no DISPLAY.
//!
//! Virtual outputs (B-211 step 4): each gets an X display of its own the same way (`for_vout`,
//! told to its creator with test_display), with its own Xwayland started by the first X client
//! there and ended with the output (or idle like this one). It sees only the output's test seat
//! (tseat::can_view), its windows live on the output (xtest.rs), and it shares no clipboard.
//! A program's X windows thus never reach the person's screens, nothing is proxied (Xwayland
//! talks to luneo-wm directly), and a test monitor without X programs costs no X server.

use std::os::fd::{AsFd, AsRawFd};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use smithay::reexports::calloop::generic::Generic;
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::reexports::calloop::{Interest, Mode, PostAction, RegistrationToken};
use smithay::xwayland::{XWayland, XWaylandEvent};

use crate::state::Wm;

/// The X display (":N") luneo-wm offers, once taken.
static DISPLAY: OnceLock<String> = OnceLock::new();

pub fn display() -> Option<&'static str> {
    DISPLAY.get().map(String::as_str)
}

/// Xwayland's pid while it runs.
pub fn server_pid(wm: &Wm) -> Option<i32> {
    let c = wm.xwayland.client.as_ref()?;
    c.get_credentials(&wm.dh).ok().map(|c| c.pid)
}

/// Environment of the wrapper start (see the module text).
const ENV_FDS: &str = "LUNEO_XWL_FDS";
const ENV_PATH: &str = "LUNEO_XWL_PATH";

#[derive(Default)]
pub struct Xwayland {
    /// The virtual output it serves (None: the person's X display).
    pub vout: Option<String>,
    /// That output's test seat (its X server sees only that one).
    pub seat_id: u64,
    pub n: Option<u32>,
    /// Path socket and abstract socket while nobody serves the display.
    listeners: Vec<UnixListener>,
    watches: Vec<RegistrationToken>,
    /// The XWayland event source while the server runs (removing it ends the server).
    server: Option<RegistrationToken>,
    /// Xwayland's Wayland client.
    pub client: Option<smithay::reexports::wayland_server::Client>,
    pub xwm: Option<smithay::xwayland::X11Wm>,
    /// Window managers of ended servers until their connection reports the end: their event
    /// source may still deliver an event, and Smithay asks for the manager each time.
    pub retired: Vec<smithay::xwayland::X11Wm>,
    exits: Vec<Instant>,
    /// Our lock file is Smithay's now (it removes it with the server).
    handed_over: bool,
    /// The idle check after the last X window (`idle`).
    idle: Option<RegistrationToken>,
    /// A virtual output's: its override-redirect windows (menus, tooltips) and keyboard focus
    /// (xtest.rs). The person's use `Wm::xw`.
    pub ors: Vec<smithay::desktop::Window>,
    pub focus: Option<std::sync::mpsc::Sender<crate::xwm::Focus>>,
    pub keeper: Option<crate::xwm::Keeper>,
    pub focused_x: Option<u32>,
    /// This server run's X window ↔ wl_surface matching (xwm.rs `xwayland_shell_state`).
    pub shell: Option<smithay::wayland::xwayland_shell::XWaylandShellState>,
}

/// Which X display: the person's (None) or a virtual output's (its name).
pub type Key = Option<String>;

/// The instance of `key`.
pub fn inst<'a>(wm: &'a mut Wm, key: &Key) -> Option<&'a mut Xwayland> {
    match key {
        None => Some(&mut wm.xwayland),
        Some(name) => wm.xtests.iter_mut().find(|x| x.vout.as_ref() == Some(name)),
    }
}

pub fn inst_ref<'a>(wm: &'a Wm, key: &Key) -> Option<&'a Xwayland> {
    match key {
        None => Some(&wm.xwayland),
        Some(name) => wm.xtests.iter().find(|x| x.vout.as_ref() == Some(name)),
    }
}

/// The virtual output whose running X window manager is `xwm` (None: the person's, or none).
pub fn vout_of(wm: &Wm, xwm: smithay::xwayland::xwm::XwmId) -> Option<String> {
    wm.xtests.iter().find(|x| x.xwm.as_ref().is_some_and(|w| w.id() == xwm)).and_then(|x| x.vout.clone())
}

/// A new virtual output gets an X display of its own (watched: its first X client starts its
/// Xwayland). Returns the display name.
pub fn for_vout(wm: &mut Wm, name: &str, seat_id: u64) -> Option<String> {
    if !wanted() || seat_id == 0 {
        return None;
    }
    let mut x = Xwayland::default();
    x.vout = Some(name.to_string());
    x.seat_id = seat_id;
    let n = take_display(&mut x)?;
    wm.xtests.push(x);
    watch_key(wm, &Some(name.to_string()));
    eprintln!("luneo-wm: virtual output {name} has X display :{n}");
    Some(format!(":{n}"))
}

/// The virtual output went: its X server ends (its windows went with the output), its display is
/// free again.
pub fn vout_gone(wm: &mut Wm, name: &str) {
    let Some(p) = wm.xtests.iter().position(|x| x.vout.as_deref() == Some(name)) else { return };
    let mut x = wm.xtests.remove(p);
    for t in x.watches.drain(..).chain(x.idle.take()).chain(x.server.take()) {
        wm.handle.remove(t);
    }
    // Its manager's connection reports the end later: the person's instance keeps it till then.
    wm.xwayland.retired.extend(x.xwm.take());
    wm.xwayland.retired.append(&mut x.retired);
    x.client = None;
    eprintln!("luneo-wm: virtual output {name}: its X display goes");
    // Drop: our lock and sockets go (Smithay's went with its server).
}

/// How long Xwayland lives on without X windows before luneo-wm checks for clients.
const IDLE: Duration = Duration::from_secs(30);

impl Drop for Xwayland {
    fn drop(&mut self) {
        if let Some(n) = self.n.filter(|_| !self.handed_over) {
            let _ = std::fs::remove_file(format!("/tmp/.X11-unix/X{n}"));
            let _ = std::fs::remove_file(format!("/tmp/.X{n}-lock"));
        }
    }
}

/// The real `Xwayland` in `path` (not our wrapper).
fn find_xwayland(path: &std::ffi::OsStr) -> Option<PathBuf> {
    let me = std::env::current_exe().ok().and_then(|p| p.canonicalize().ok());
    std::env::split_paths(path).map(|d| d.join("Xwayland")).find(|p| {
        p.is_file() && p.canonicalize().ok() != me
    })
}

fn wanted() -> bool {
    std::env::var("LUNEO_WM_XWAYLAND").map_or(true, |v| v != "0")
        && std::env::var_os("PATH").is_some_and(|p| find_xwayland(&p).is_some())
}

/// luneo-wm started as `Xwayland` (Smithay's start through our PATH directory): runs the real
/// Xwayland with Smithay's arguments and our listening sockets. Never returns when it is one.
pub fn wrapper() {
    let argv0 = std::env::args_os().next().unwrap_or_default();
    if Path::new(&argv0).file_name().is_none_or(|n| n != "Xwayland") {
        return;
    }
    let path = std::env::var_os(ENV_PATH).unwrap_or_default();
    let fds = std::env::var(ENV_FDS).unwrap_or_default();
    let Some(real) = find_xwayland(&path) else {
        eprintln!("luneo-wm: Xwayland not found in PATH");
        std::process::exit(127);
    };
    let mut cmd = std::process::Command::new(real);
    cmd.args(std::env::args_os().skip(1));
    for fd in fds.split_whitespace() {
        cmd.arg("-listenfd").arg(fd);
    }
    cmd.env("PATH", path).env_remove(ENV_PATH).env_remove(ENV_FDS);
    let e = std::os::unix::process::CommandExt::exec(&mut cmd);
    eprintln!("luneo-wm: Xwayland: {e}");
    std::process::exit(127);
}

/// Takes a display number and its sockets (before the backend: `session::set_env` exports
/// DISPLAY). Returns the display name.
pub fn reserve(x: &mut Xwayland) -> Option<String> {
    if !wanted() {
        eprintln!("luneo-wm: no XWayland (Xwayland missing or LUNEO_WM_XWAYLAND=0)");
        return None;
    }
    let name = format!(":{}", take_display(x)?);
    let _ = DISPLAY.set(name.clone());
    Some(name)
}

/// A free display number, its lock and sockets.
fn take_display(x: &mut Xwayland) -> Option<u32> {
    let _ = std::fs::create_dir_all("/tmp/.X11-unix");
    for n in 0..64 {
        if !take_lock(n) {
            continue;
        }
        match listen(n) {
            Ok(l) => {
                x.n = Some(n);
                x.listeners = l;
                return Some(n);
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
    if pid.is_some_and(|p| p > 0 && !Path::new(&format!("/proc/{p}")).exists()) {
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

/// Watches the sockets: the first X client starts Xwayland.
pub fn watch(wm: &mut Wm) {
    watch_key(wm, &None);
}

fn watch_key(wm: &mut Wm, key: &Key) {
    let Some(x) = inst(wm, key) else { return };
    let fds: Vec<_> = x.listeners.iter().filter_map(|l| l.try_clone().ok()).collect();
    for l in fds {
        let k = key.clone();
        let token = wm.handle.insert_source(Generic::new(l, Interest::READ, Mode::Level), move |_, _, wm| {
            start(wm, &k);
            Ok(PostAction::Continue)
        });
        match token {
            Ok(t) => {
                if let Some(x) = inst(wm, key) {
                    x.watches.push(t);
                }
            }
            Err(e) => eprintln!("luneo-wm: X socket watch: {e}"),
        }
    }
}

/// Our PATH directory with `Xwayland` → luneo-wm (made once per run).
fn wrapper_dir() -> std::io::Result<PathBuf> {
    let base = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    let dir = base.join(format!("luneo-wm-xwl-{}", std::process::id()));
    let link = dir.join("Xwayland");
    if link.exists() {
        return Ok(dir);
    }
    std::fs::create_dir_all(&dir)?;
    // This process's image even after an install replaced the file on disk.
    std::os::unix::fs::symlink(format!("/proc/{}/exe", std::process::id()), &link)?;
    Ok(dir)
}

/// Removes our PATH directory (luneo-wm ends).
pub fn cleanup() {
    let base = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    let _ = std::fs::remove_dir_all(base.join(format!("luneo-wm-xwl-{}", std::process::id())));
}

fn set_cloexec(fd: std::os::fd::BorrowedFd<'_>, on: bool) {
    use smithay::reexports::rustix::io::{FdFlags, fcntl_setfd};
    let _ = fcntl_setfd(fd, if on { FdFlags::CLOEXEC } else { FdFlags::empty() });
}

fn start(wm: &mut Wm, key: &Key) {
    let handle = wm.handle.clone();
    let blank = wm.xshell_blank.clone();
    let Some(x) = inst(wm, key) else { return };
    for t in x.watches.drain(..) {
        handle.remove(t);
    }
    let Some(n) = x.n else { return };
    let dir = match wrapper_dir() {
        Ok(d) => d,
        Err(e) => {
            eprintln!("luneo-wm: Xwayland start: {e}");
            return;
        }
    };
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut wrapped = std::ffi::OsString::from(dir.as_os_str());
    wrapped.push(":");
    wrapped.push(&path);
    let fds: Vec<String> = x.listeners.iter().map(|l| l.as_raw_fd().to_string()).collect();
    let envs = [("PATH", wrapped), (ENV_PATH, path), (ENV_FDS, std::ffi::OsString::from(fds.join(" ")))];
    // Our sockets stay open across exec for this one child; Smithay takes the lock again.
    for l in &x.listeners {
        set_cloexec(l.as_fd(), false);
    }
    let _ = std::fs::remove_file(format!("/tmp/.X{n}-lock"));
    x.handed_over = true;
    let seat_id = x.seat_id;
    // A fresh serial map for this run (see xwm.rs `xwayland_shell_state`).
    x.shell = Some(blank);
    let listeners = std::mem::take(&mut x.listeners);
    let null = std::process::Stdio::null;
    let res = XWayland::spawn(&wm.dh, Some(n), envs, false, null(), null(), |data| {
        // A virtual output's X server sees only its test seat (tseat::can_view); tagged before it
        // binds anything (its first requests are read after this returns).
        if seat_id != 0 {
            data.insert_if_missing_threadsafe(|| crate::tseat::XSeat(seat_id));
        }
    });
    for l in &listeners {
        set_cloexec(l.as_fd(), true);
    }
    // Xwayland has them now (or nothing does: the display is taken again below).
    drop(listeners);
    let (server, client) = match res {
        Ok(s) => s,
        Err(e) => {
            eprintln!("luneo-wm: Xwayland start: {e}");
            return exited(wm, key);
        }
    };
    eprintln!("luneo-wm: X client on :{n}: Xwayland started");
    if let Some(name) = key {
        crate::xtest::started(wm, name, &client);
    }
    let Some(x) = inst(wm, key) else { return };
    x.client = Some(client.clone());
    let k = key.clone();
    let token = wm.handle.insert_source(server, move |ev, _, wm| match ev {
        XWaylandEvent::Ready { x11_socket, display_number } => match &k {
            None => crate::xwm::ready(wm, x11_socket, client.clone(), display_number),
            Some(name) => crate::xtest::ready(wm, name, x11_socket, client.clone(), display_number),
        },
        XWaylandEvent::Error => {
            eprintln!("luneo-wm: Xwayland on :{display} failed to start", display = n);
            exited(wm, &k);
        }
    });
    match token {
        Ok(t) => {
            if let Some(x) = inst(wm, key) {
                x.server = Some(t);
            }
        }
        Err(e) => {
            eprintln!("luneo-wm: Xwayland source: {e}");
            exited(wm, key);
        }
    }
}

/// The X server is gone (or never came): its windows go, the display is taken again (a moment
/// later: the dead server's abstract socket may still be bound) and watched.
pub fn exited(wm: &mut Wm, key: &Key) {
    ended(wm, key, true);
}

fn ended(wm: &mut Wm, key: &Key, crash: bool) {
    match key {
        None => crate::xwm::gone(wm),
        Some(name) => crate::xtest::gone(wm, name),
    }
    let handle = wm.handle.clone();
    let Some(x) = inst(wm, key) else { return };
    if let Some(t) = x.idle.take() {
        handle.remove(t);
    }
    // Its connection's end comes later when luneo-wm ended it (`disconnected` drops it then); a
    // crash reported that end already.
    let old = x.xwm.take();
    if !crash {
        x.retired.extend(old);
    }
    x.client = None;
    (x.focus, x.keeper) = (None, None);
    x.focused_x = None;
    if let Some(t) = x.server.take() {
        // Drops Smithay's XWayland: its lock file and path socket go with it.
        handle.remove(t);
    }
    let now = Instant::now();
    x.exits.retain(|t| now - *t < Duration::from_secs(10));
    if crash {
        x.exits.push(now);
    }
    if x.exits.len() >= 3 {
        eprintln!("luneo-wm: Xwayland exited 3 times within 10 s: X clients are refused from now on");
        return;
    }
    let mut tries = 0;
    let key = key.clone();
    let _ = wm.handle.insert_source(Timer::from_duration(Duration::from_millis(100)), move |_, _, wm| {
        let Some(x) = inst(wm, &key) else { return TimeoutAction::Drop };
        let Some(n) = x.n else { return TimeoutAction::Drop };
        tries += 1;
        if take_lock(n) {
            match listen(n) {
                Ok(l) => {
                    x.listeners = l;
                    x.handed_over = false;
                    watch_key(wm, &key);
                    eprintln!("luneo-wm: Xwayland ended; waiting for the next X client on :{n}");
                    return TimeoutAction::Drop;
                }
                Err(e) => {
                    let _ = std::fs::remove_file(format!("/tmp/.X{n}-lock"));
                    if tries >= 20 {
                        eprintln!("luneo-wm: X display :{n} not free again: {e}");
                        return TimeoutAction::Drop;
                    }
                }
            }
        } else if tries >= 20 {
            eprintln!("luneo-wm: X display :{n} is locked by someone else");
            return TimeoutAction::Drop;
        }
        TimeoutAction::ToDuration(Duration::from_millis(100))
    });
}

/// Whether the X server of `key` has windows (the person's: in `wins`; a virtual output's: on it).
fn has_windows(wm: &Wm, key: &Key) -> bool {
    match key {
        None => wm.wins.iter().any(|w| w.window.x11_surface().is_some()),
        Some(name) => crate::xtest::has_windows(wm, name),
    }
}

/// X windows exist again (`false`) or the last one went (`true`): the idle check is (re)armed.
pub fn idle(wm: &mut Wm, key: &Key, none_left: bool) {
    let handle = wm.handle.clone();
    let Some(x) = inst(wm, key) else { return };
    if let Some(t) = x.idle.take() {
        handle.remove(t);
    }
    if !none_left || x.xwm.is_none() {
        return;
    }
    let k = key.clone();
    let t = handle.insert_source(Timer::from_duration(IDLE), move |_, _, wm| {
        if let Some(x) = inst(wm, &k) {
            x.idle = None;
        }
        check_clients(wm, &k);
        TimeoutAction::Drop
    });
    x.idle = t.ok();
}

/// Counts X clients (XRes) on a thread; with none but ours Xwayland ends.
fn check_clients(wm: &mut Wm, key: &Key) {
    let Some(n) = inst_ref(wm, key).and_then(|x| x.n) else { return };
    let (tx, rx) = smithay::reexports::calloop::channel::channel::<usize>();
    let display = format!(":{n}");
    let spawned = std::thread::Builder::new().name("x-clients".into()).spawn(move || {
        use x11rb::protocol::res::ConnectionExt;
        let Ok((conn, _)) = x11rb::rust_connection::RustConnection::connect(Some(&display)) else { return };
        // Clients other than the server itself (client 0) and luneo-wm's (window manager, this).
        use x11rb::protocol::res::{ClientIdMask, ClientIdSpec};
        let spec = ClientIdSpec { client: 0, mask: ClientIdMask::LOCAL_CLIENT_PID };
        let me = std::process::id();
        let count = conn.res_query_client_ids(&[spec]).ok().and_then(|c| c.reply().ok()).map(|r| {
            r.ids.iter().filter(|i| i.spec.client != 0 && i.value.first().is_none_or(|p| *p != me)).count()
        });
        if let Some(c) = count {
            let _ = tx.send(c);
        }
    });
    if spawned.is_err() {
        return;
    }
    let key = key.clone();
    let _ = wm.handle.insert_source(rx, move |ev, _, wm| {
        let smithay::reexports::calloop::channel::Event::Msg(count) = ev else { return };
        if crate::xwm::xdebug() {
            eprintln!("luneo-wm: X clients on :{n}: {count}");
        }
        let windows = has_windows(wm, &key);
        if count > 0 || windows || inst_ref(wm, &key).is_none_or(|x| x.xwm.is_none()) {
            if count > 0 {
                // Retried later: a windowless client (tray) may leave.
                idle(wm, &key, !windows);
            }
            return;
        }
        eprintln!("luneo-wm: no X client on :{n} for {} s: Xwayland ends", IDLE.as_secs());
        ended(wm, &key, false);
    });
}
