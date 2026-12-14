//! Starting programs from a process that blocks signals (luneod runs this crate's code
//! in-process, e.g. `doctor::run`).

use std::process::Command;

/// `Command::new(prog)` whose child starts with an empty signal mask. luneod blocks SIGTERM,
/// SIGINT and SIGUSR1 in every thread (calloop's signal source), a child keeps that mask across
/// exec and std::process does not reset it: a helper the child daemonizes could then not be
/// ended with TERM and held every luneod stop for 90 s (C-08, 2026-12-14).
pub fn command(prog: impl AsRef<std::ffi::OsStr>) -> Command {
    let mut c = Command::new(prog); // raw: the one place (see luneod's no_raw_commands)
    unmask(&mut c);
    c
}

/// Lets `cmd`'s child start with an empty signal mask (see [`command`]).
pub fn unmask(cmd: &mut Command) -> &mut Command {
    use std::os::unix::process::CommandExt;
    // SAFETY: only async-signal-safe calls between fork and exec.
    unsafe {
        cmd.pre_exec(|| {
            let mut set: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut set);
            libc::pthread_sigmask(libc::SIG_SETMASK, &set, std::ptr::null_mut());
            Ok(())
        })
    }
}
