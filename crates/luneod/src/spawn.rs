//! Starting programs from luneod: apps and commands run through `uwsm app --` (each in its own
//! systemd scope, so a luneod restart takes nothing with it). Children are reaped through a
//! pidfd on the event loop (no SIGCHLD handling, no polling); an optional callback gets the
//! exit code.

use std::os::fd::{FromRawFd, OwnedFd};
use std::process::{Child, Stdio};

use calloop::generic::Generic;
use calloop::{Interest, Mode, PostAction};

use crate::app::App;

pub type OnExit = Box<dyn FnOnce(&mut App, Option<i32>)>;

pub fn has(bin: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(bin).is_file()))
}

/// `name` from PATH or ~/.local/bin (a systemd user service may have a short PATH).
pub fn find(name: &str) -> std::path::PathBuf {
    use std::path::{Path, PathBuf};
    if name.contains('/') {
        return PathBuf::from(name);
    }
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect()).unwrap_or_default();
    if let Some(h) = std::env::var_os("HOME") {
        dirs.push(Path::new(&h).join(".local/bin"));
    }
    dirs.into_iter().map(|d| d.join(name)).find(|p| p.is_file()).unwrap_or_else(|| PathBuf::from(name))
}

/// A `Command` whose child starts with an empty signal mask: luneod blocks SIGTERM, SIGINT and
/// SIGUSR1 in every thread and std::process keeps that mask in children (a `faked` of
/// checkupdates once held every luneod stop for 90 s). Every program luneod starts goes through
/// this (see `no_raw_commands`). On luneo-wm it also carries `[env]` (sessenv, C-17).
pub fn command(prog: impl AsRef<std::ffi::OsStr>) -> std::process::Command {
    let mut c = luneo_proto::spawn::command(prog);
    c.envs(crate::sessenv::vars());
    c
}
pub use luneo_proto::spawn::unmask;

/// Whether `uwsm` is available (checked once).
pub fn uwsm() -> bool {
    use std::sync::OnceLock;
    static HAS: OnceLock<bool> = OnceLock::new();
    *HAS.get_or_init(|| has("uwsm"))
}

/// Unit name characters systemd accepts; everything else becomes `_`.
pub(crate) fn unit_part(s: &str) -> String {
    let s: String = s.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | ':') { c } else { '_' }).collect();
    if s.is_empty() { "cmd".into() } else { s.chars().take(64).collect() }
}

/// The program a shell line starts: the word after the last `exec`, else the first word, as a
/// basename (`cd /x && exec kitty --y` → kitty).
pub fn program_of(line: &str) -> String {
    let words: Vec<&str> = line.split_whitespace().collect();
    let i = words.iter().rposition(|w| *w == "exec").map(|i| i + 1).unwrap_or(0);
    let w = words.get(i).copied().unwrap_or("");
    w.rsplit('/').next().unwrap_or(w).trim_matches(|c| c == '\'' || c == '"').to_string()
}

/// Whether systemd-run knows `--expand-environment` (systemd ≥ 254; checked once). Without
/// `--expand-environment=no` systemd-run replaces `${VAR}` and `$VAR` words in the command with its
/// own environment and `$$` with `$` before the program sees them (`sh -c 'X=1; echo ${X}'` printed
/// nothing).
pub fn systemd_run_expand_flag() -> bool {
    use std::sync::OnceLock;
    static HAS: OnceLock<bool> = OnceLock::new();
    *HAS.get_or_init(|| {
        command("systemd-run")
            .arg("--help")
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("--expand-environment"))
    })
}

/// `systemd-run --user --scope --quiet --collect [--expand-environment=no]`: the start of every
/// transient scope luneod runs a program in; the caller adds `--unit=…`, `--` and the argv.
pub fn systemd_run_scope() -> Vec<String> {
    let mut v: Vec<String> = ["systemd-run", "--user", "--scope", "--quiet", "--collect"].iter().map(|s| s.to_string()).collect();
    if systemd_run_expand_flag() {
        v.push("--expand-environment=no".into());
    }
    v
}

/// A shell line wrapped so the program runs in its own transient scope
/// (`app-luneo-<id>-<random>.scope`, the XDG naming systemd uses for apps): `systemd-run --scope`
/// moves the process and then execs it, so it stays the same process (exec rules by pid still
/// match). Unchanged with uwsm (it scopes on its own) or without systemd-run.
pub fn scoped(line: &str, id: Option<&str>, on: bool) -> String {
    if !on || uwsm() || !has("systemd-run") {
        return line.to_string();
    }
    let id = unit_part(&id.map(str::to_string).unwrap_or_else(|| program_of(line)));
    let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.subsec_nanos()).unwrap_or(0);
    let unit = format!("app-luneo-{id}-{:08x}{:04x}", nonce, std::process::id() & 0xffff);
    let quoted = format!("'{}'", line.replace('\'', "'\\''"));
    format!("{} --unit={unit} -- sh -c {quoted}", systemd_run_scope().join(" "))
}

/// argv of a shell line in a scope of its own whatever `app_scopes` says (uwsm's, else systemd's):
/// what the user started must outlive a luneod restart, with its unsaved work.
pub fn own_scope(line: &str) -> Vec<String> {
    if uwsm() { session_argv(&["sh".into(), "-c".into(), line.into()]) } else { vec!["sh".into(), "-c".into(), scoped(line, None, true)] }
}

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
    let chosen = CHOSEN.read().map(|c| c.clone()).unwrap_or_default();
    if !chosen.is_empty() && has(&chosen) {
        let pre = TERMINALS.iter().find(|(t, _)| *t == chosen).map_or(&["-e"][..], |(_, p)| *p);
        // Leaked once per choice: terminal() hands out 'static names.
        static NAMES: std::sync::Mutex<Vec<&'static str>> = std::sync::Mutex::new(Vec::new());
        let mut names = NAMES.lock().ok()?;
        let name = match names.iter().find(|n| **n == chosen) {
            Some(n) => *n,
            None => {
                let n: &'static str = Box::leak(chosen.into_boxed_str());
                names.push(n);
                n
            }
        };
        return Some((name, pre));
    }
    if has("xdg-terminal-exec") {
        return Some(("xdg-terminal-exec", &[]));
    }
    TERMINALS.iter().copied().find(|(t, _)| has(t))
}

/// `[desktop] terminal` (B-121); empty: automatic.
static CHOSEN: std::sync::RwLock<String> = std::sync::RwLock::new(String::new());

pub fn set_terminal(name: &str) {
    if let Ok(mut c) = CHOSEN.write() {
        *c = name.to_string();
    }
}

/// The terminal luneo would start now.
pub fn terminal_name() -> Option<String> {
    terminal().map(|(t, _)| t.to_string())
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

/// argv wrapped for the session: `uwsm app -- argv…`, or as is without uwsm.
pub fn session_argv(argv: &[String]) -> Vec<String> {
    if uwsm() {
        let mut v = vec!["uwsm".into(), "app".into(), "--".into()];
        v.extend(argv.iter().cloned());
        v
    } else {
        argv.to_vec()
    }
}

pub fn pidfd(pid: u32) -> Option<OwnedFd> {
    // SAFETY: plain syscall; a non-negative result is a new fd we own.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid as libc::pid_t, 0) };
    (fd >= 0).then(|| unsafe { OwnedFd::from_raw_fd(fd as i32) })
}

/// Programs a guest never starts, wherever they appear in a command (`sh -c '… sudo …'`, a
/// terminal wrapper, a full path): they act for the whole machine.
const PRIVILEGED: [&str; 10] = ["pkexec", "sudo", "doas", "run0", "su", "shutdown", "reboot", "poweroff", "halt", "rtcwake"];
/// systemctl / loginctl verbs that end or suspend the user's session or machine.
const POWER_VERBS: [&str; 13] = [
    "suspend",
    "hibernate",
    "hybrid-sleep",
    "suspend-then-hibernate",
    "poweroff",
    "reboot",
    "halt",
    "kexec",
    "soft-reboot",
    "terminate-session",
    "terminate-user",
    "kill-session",
    "lock-session",
];

/// The privileged program or power verb a command names, if any (heuristic: words split at
/// blanks, quotes and shell operators, compared by basename).
fn privileged<'a>(words: impl Iterator<Item = &'a str>) -> Option<String> {
    let mut ctl = false;
    for w in words.flat_map(|w| w.split(|c: char| c.is_whitespace() || "'\"`;|&()<>{}$".contains(c))) {
        let base = w.rsplit('/').next().unwrap_or(w);
        if PRIVILEGED.contains(&base) {
            return Some(base.to_string());
        }
        if base == "systemctl" || base == "loginctl" {
            ctl = true;
        } else if ctl && POWER_VERBS.contains(&base) {
            return Some(format!("{{systemctl|loginctl}} {base}"));
        }
    }
    None
}

/// A guest refuses commands that run as root or end the user's session (`system.privileged`;
/// LUNEO_GUEST_ALLOW applies). Everything else a guest starts runs unconfined as the user: the
/// guest is a test bed for apps, not a sandbox.
pub fn guest_line_gate<'a>(words: impl Iterator<Item = &'a str>) -> Result<(), String> {
    if !crate::guest() {
        return Ok(());
    }
    match privileged(words) {
        Some(p) => crate::guest_gate("system.privileged").map_err(|e| format!("{e} ({p})")),
        None => Ok(()),
    }
}

/// [`spawn`] for a program that opens a window the user asked for (palette, binds, app launch):
/// on luneo-wm it gets an xdg-activation token, so its window takes the focus.
pub fn spawn_launch(app: &mut App, argv: &[String], on_exit: Option<OnExit>) -> Result<u32, String> {
    let env = crate::activation::launch_env();
    let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
    spawn_env(app, argv, &env, on_exit)
}

/// Starts `argv` detached from our stdio and reaps it when it exits.
pub fn spawn(app: &mut App, argv: &[String], on_exit: Option<OnExit>) -> Result<u32, String> {
    spawn_env(app, argv, &[], on_exit)
}

/// [`spawn`] with extra environment variables.
pub fn spawn_env(app: &mut App, argv: &[String], env: &[(&str, &str)], on_exit: Option<OnExit>) -> Result<u32, String> {
    let (prog, args) = argv.split_first().ok_or("empty command")?;
    guest_line_gate(argv.iter().map(String::as_str))?;
    let mut cmd = command(prog);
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

#[cfg(test)]
mod tests {
    #[test]
    fn privileged_commands_are_found_in_wrappers() {
        let p = |line: &str| super::privileged(std::iter::once(line));
        assert_eq!(p("pkexec /usr/lib/x"), Some("pkexec".into()));
        assert_eq!(p("sh -c 'echo hi; /usr/bin/sudo -n true'"), Some("sudo".into()));
        assert_eq!(p("kitty -e systemctl suspend"), Some("{systemctl|loginctl} suspend".into()));
        assert_eq!(p("loginctl terminate-session self"), Some("{systemctl|loginctl} terminate-session".into()));
        assert_eq!(super::privileged(["sh", "-c", "doas ls"].into_iter()), Some("doas".into()));
        assert_eq!(p("kitty --title suspend-test"), None);
        assert_eq!(p("systemctl --user status luneod"), None);
        assert_eq!(p("foot --title sudoku"), None);
    }
    use super::*;
    use std::process::Command;

    #[test]
    fn program_of_lines() {
        assert_eq!(program_of("kitty --single"), "kitty");
        assert_eq!(program_of("cd '/x y' && exec /usr/bin/foot -e nvim"), "foot");
        assert_eq!(program_of("xdg-open 'a b.pdf'"), "xdg-open");
        assert_eq!(program_of(""), "");
    }

    #[test]
    fn command_clears_the_blocked_signal_mask() {
        // A thread of its own blocks TERM like luneod's threads do; the mask stays in that thread.
        let (plain, clean) = std::thread::spawn(|| {
            unsafe {
                let mut set: libc::sigset_t = std::mem::zeroed();
                libc::sigemptyset(&mut set);
                libc::sigaddset(&mut set, libc::SIGTERM);
                libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
            }
            let blk = |mut c: Command| {
                let o = c.args(["-c", "grep SigBlk /proc/self/status"]).output().unwrap();
                let s = String::from_utf8_lossy(&o.stdout).into_owned();
                u64::from_str_radix(s.split_whitespace().nth(1).unwrap_or("x"), 16).unwrap()
            };
            (blk(Command::new("sh")), blk(command("sh"))) // raw: the std behaviour under test
        })
        .join()
        .unwrap();
        assert_ne!(plain & (1 << (libc::SIGTERM - 1)), 0, "std keeps the mask: the reason for command()");
        assert_eq!(clean, 0);
    }

    /// Every program luneod starts goes through [`command`] (also in the crates it runs
    /// in-process): a raw `Command::new` hands the child
    /// luneod's blocked SIGTERM/SIGINT/SIGUSR1 (C-08: a `faked` that held luneod stops for 90 s).
    /// A line that really needs one says why with a `// raw:` comment.
    #[test]
    fn no_raw_commands() {
        fn walk(dir: &std::path::Path, bad: &mut Vec<String>) {
            for e in std::fs::read_dir(dir).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    walk(&p, bad);
                } else if p.extension().is_some_and(|x| x == "rs") {
                    let text = std::fs::read_to_string(&p).unwrap();
                    for (i, line) in text.lines().enumerate() {
                        let code = line.trim_start();
                        if code.starts_with("//") || line.contains("// raw:") {
                            continue;
                        }
                        if code.contains(concat!("Command", "::new(")) {
                            bad.push(format!("{}:{}: {}", p.display(), i + 1, code));
                        }
                    }
                }
            }
        }
        // luneod's own code and the crates it runs in-process (proto: doctor::run in Setup).
        let mut bad = Vec::new();
        let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        for c in ["luneod", "proto", "render"] {
            walk(&crates.join(c).join("src"), &mut bad);
        }
        assert!(bad.is_empty(), "use crate::spawn::command instead:\n{}", bad.join("\n"));
    }

    #[test]
    fn unit_names_are_clean() {
        assert_eq!(unit_part("org.gnome.Nautilus"), "org.gnome.Nautilus");
        assert_eq!(unit_part("my app/ä"), "my_app__");
        assert_eq!(unit_part(""), "cmd");
    }

    #[test]
    fn scoped_quotes_the_line() {
        if uwsm() || !has("systemd-run") {
            return;
        }
        let s = scoped("echo 'hi' && exec kitty", Some("kitty"), true);
        let flag = if systemd_run_expand_flag() { " --expand-environment=no" } else { "" };
        assert!(s.starts_with(&format!("systemd-run --user --scope --quiet --collect{flag} --unit=app-luneo-kitty-")), "{s}");
        assert!(s.ends_with(" -- sh -c 'echo '\\''hi'\\'' && exec kitty'"), "{s}");
        assert_eq!(scoped("kitty", None, false), "kitty");
        // The live run needs a systemd user manager (none in a CI container).
        let user_bus = std::env::var_os("XDG_RUNTIME_DIR").is_some_and(|d| std::path::Path::new(&d).join("systemd/private").exists());
        if !user_bus {
            return;
        }
        let out = command("sh").arg("-c").arg(scoped("cat /proc/self/cgroup", Some("t"), true)).output().unwrap();
        assert!(String::from_utf8_lossy(&out.stdout).contains("/app-luneo-t-"));
        // `$` reaches the shell untouched: systemd-run would empty `${X}` (unset in its own
        // environment) and turn `$$` into `$`. Older systemd without the flag still expands.
        if !systemd_run_expand_flag() {
            return;
        }
        let line = r#"X=inner; echo "${X}|$X|$$|\$X|${UNSET_LUNEO_T:-dflt}""#;
        let out = command("sh").arg("-c").arg(scoped(line, Some("t"), true)).output().unwrap();
        let got = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let parts: Vec<&str> = got.split('|').collect();
        assert_eq!(parts.len(), 5, "{got}");
        assert_eq!(&parts[..2], ["inner", "inner"], "{got}");
        assert!(parts[2].parse::<u32>().is_ok(), "$$ not expanded by sh: {got}");
        assert_eq!(&parts[3..], ["$X", "dflt"], "{got}");
    }
}
