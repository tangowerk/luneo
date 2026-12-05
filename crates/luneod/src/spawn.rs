//! Starting programs from luneod: apps and commands run through `uwsm app --` (each in its own
//! systemd scope, so a luneod restart takes nothing with it). Children are reaped through a
//! pidfd on the event loop (no SIGCHLD handling, no polling); an optional callback gets the
//! exit code.

use std::os::fd::{FromRawFd, OwnedFd};
use std::process::{Child, Command, Stdio};

use calloop::generic::Generic;
use calloop::{Interest, Mode, PostAction};

use crate::app::App;

pub type OnExit = Box<dyn FnOnce(&mut App, Option<i32>)>;

pub fn has(bin: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(bin).is_file()))
}

/// Whether `uwsm` is available (checked once).
pub fn uwsm() -> bool {
    use std::sync::OnceLock;
    static HAS: OnceLock<bool> = OnceLock::new();
    *HAS.get_or_init(|| has("uwsm"))
}

/// argv wrapped for the session: `uwsm app -- argv…`, or as is without uwsm.
/// Terminals tried when `xdg-terminal-exec` is missing, with the words that come before a command.
const TERMINALS: &[(&str, &[&str])] = &[
    ("kitty", &[]),
    ("foot", &[]),
    ("ghostty", &["-e"]),
    ("alacritty", &["-e"]),
    ("wezterm", &["start", "--"]),
    ("konsole", &["-e"]),
    ("gnome-terminal", &["--"]),
    ("xterm", &["-e"]),
];

/// The terminal to use: `xdg-terminal-exec` if installed, else the first installed of `TERMINALS`
/// (name, words before a command).
fn terminal() -> Option<(&'static str, &'static [&'static str])> {
    if has("xdg-terminal-exec") {
        return Some(("xdg-terminal-exec", &[]));
    }
    TERMINALS.iter().copied().find(|(t, _)| has(t))
}

/// argv for running `cmd` (empty: a plain shell) in a terminal.
pub fn terminal_argv(cmd: &[String]) -> Vec<String> {
    let (t, pre) = terminal().unwrap_or(("xdg-terminal-exec", &[]));
    let mut v = vec![t.to_string()];
    if !cmd.is_empty() {
        v.extend(pre.iter().map(|s| s.to_string()));
        v.extend(cmd.iter().cloned());
    }
    v
}

/// Shell command line: a leading `xdg-terminal-exec` (luneo's default binds and targets) becomes the
/// installed terminal when xdg-terminal-exec itself is missing.
pub fn terminal_cmd(line: &str) -> String {
    let t = line.trim_start();
    let Some(rest) = t.strip_prefix("xdg-terminal-exec").filter(|r| r.is_empty() || r.starts_with(' ')) else {
        return line.to_string();
    };
    match terminal() {
        Some(("xdg-terminal-exec", _)) | None => line.to_string(),
        Some((term, pre)) => {
            let rest = rest.trim();
            if rest.is_empty() { term.to_string() } else { format!("{term} {}{rest}", pre.iter().map(|p| format!("{p} ")).collect::<String>()) }
        }
    }
}

pub fn session_argv(argv: &[String]) -> Vec<String> {
    if uwsm() {
        let mut v = vec!["uwsm".into(), "app".into(), "--".into()];
        v.extend(argv.iter().cloned());
        v
    } else {
        argv.to_vec()
    }
}

fn pidfd(pid: u32) -> Option<OwnedFd> {
    // SAFETY: plain syscall; a non-negative result is a new fd we own.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid as libc::pid_t, 0) };
    (fd >= 0).then(|| unsafe { OwnedFd::from_raw_fd(fd as i32) })
}

/// Starts `argv` detached from our stdio and reaps it when it exits.
pub fn spawn(app: &mut App, argv: &[String], on_exit: Option<OnExit>) -> Result<u32, String> {
    spawn_env(app, argv, &[], on_exit)
}

/// [`spawn`] with extra environment variables.
pub fn spawn_env(app: &mut App, argv: &[String], env: &[(&str, &str)], on_exit: Option<OnExit>) -> Result<u32, String> {
    let (prog, args) = argv.split_first().ok_or("empty command")?;
    let mut cmd = Command::new(prog);
    cmd.args(args).envs(env.iter().copied()).stdin(Stdio::null()).stdout(Stdio::null());
    // Children must not inherit our blocked signal mask (calloop Signals blocks SIGTERM …).
    unsafe {
        use std::os::unix::process::CommandExt;
        cmd.pre_exec(|| {
            let mut set: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut set);
            libc::pthread_sigmask(libc::SIG_SETMASK, &set, std::ptr::null_mut());
            libc::setsid();
            Ok(())
        });
    }
    let child = cmd.spawn().map_err(|e| format!("{prog}: {e}"))?;
    let pid = child.id();
    let _ = watch(app, child, on_exit);
    Ok(pid)
}

/// Reaps `child` and runs `on_exit` with its exit code. Returns false when the callback will
/// never run (no pidfd on an old kernel, or the source could not be added).
pub fn watch(app: &mut App, mut child: Child, on_exit: Option<OnExit>) -> bool {
    let Some(fd) = pidfd(child.id()) else {
        // No pidfd (old kernel): a thread waits instead, without the callback.
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        return false;
    };
    let mut on_exit = on_exit;
    let mut child = Some(child);
    let src = Generic::new(fd, Interest::READ, Mode::Level);
    let r = app.handle().insert_source(src, move |_, _, app: &mut App| {
        let code = child.take().and_then(|mut c| c.wait().ok()).and_then(|s| s.code());
        if let Some(f) = on_exit.take() {
            f(app, code);
        }
        Ok(PostAction::Remove)
    });
    if let Err(e) = r {
        eprintln!("luneod: watching child: {e}");
        return false;
    }
    true
}
