//! A process named by pid and start time (field 22 of /proc/<pid>/stat): pids are reused, the
//! pair isn't. Checks that trust a process (the panel AI's MCP proxy) hold one of these, never a
//! bare pid.

use std::path::PathBuf;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Proc {
    pub pid: i32,
    /// Start time in clock ticks after boot.
    pub start: u64,
}

/// The fields of /proc/<pid>/stat after the command name: [state, ppid, pgrp, …] (field n of
/// proc(5) is index n - 3).
fn stat(pid: i32) -> Option<Vec<String>> {
    let st = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    Some(st.rsplit_once(')')?.1.split_whitespace().map(str::to_string).collect())
}

fn start_of(f: &[String]) -> Option<u64> {
    f.get(19)?.parse().ok()
}

impl Proc {
    /// The process running as `pid` now.
    pub fn of(pid: i32) -> Option<Proc> {
        if pid <= 0 {
            return None;
        }
        Some(Proc { pid, start: start_of(&stat(pid)?)? })
    }

    /// Whether this very process still runs (not a later one with its pid).
    pub fn alive(&self) -> bool {
        Proc::of(self.pid) == Some(*self)
    }

    /// Its process group, if it still runs (one read: group and start time belong together).
    pub fn pgrp(&self) -> Option<i32> {
        let f = stat(self.pid)?;
        (start_of(&f)? == self.start).then_some(())?;
        f.get(2)?.parse().ok()
    }

    /// Its executable, if it still runs (checked after the read, so the link was this process's).
    pub fn exe(&self) -> Option<PathBuf> {
        let exe = std::fs::read_link(format!("/proc/{}/exe", self.pid)).ok()?;
        self.alive().then_some(exe)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reused_pid_is_another_process() {
        let mut child = crate::spawn::command("sleep").arg("5").spawn().unwrap();
        let p = Proc::of(child.id() as i32).unwrap();
        assert!(p.alive());
        assert_eq!(p.exe().unwrap().file_name().unwrap(), "sleep");
        // Same pid, other start time: what a reused pid looks like.
        assert!(!Proc { start: p.start + 1, ..p }.alive());
        assert_eq!(Proc { start: p.start + 1, ..p }.pgrp(), None);
        let _ = child.kill();
        let _ = child.wait();
        assert!(!p.alive() && p.pgrp().is_none() && p.exe().is_none());
        assert!(Proc::of(0).is_none());
    }
}
