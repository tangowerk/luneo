//! Claims of virtual outputs (A-13 review, A-15): which processes' windows go to a virtual output.
//! The rules, free of compositor state (vout.rs wires them):
//!
//! - A claim is a process known by pid and start time (/proc stat field 22): a pid reused later
//!   is another process. It covers the process and its descendants (parent chain at the window's
//!   first commit).
//! - A session claim (the claimed process led its own session): every process of that session
//!   started after it counts too, but only while the leader still runs with that start time
//!   (a session number can be reused once the session is empty, A-15 review). When the leader
//!   ends, vout.rs turns the session's processes of that moment into plain claims (`members`),
//!   so a program that forked into the background stays claimed.
//! - Never claimable (review): pid ≤ 1, luneo-wm or the claiming client themselves or any of
//!   their ancestors, and the leaders of their sessions: any of those would send the person's
//!   programs to an output nobody sees.

/// At most this many live claims per output (inherited ones from ended sessions: `MAX_INHERITED`).
pub const MAX_CLAIMS: usize = 16;
/// At most this many processes taken over from ended session claims per output.
pub const MAX_INHERITED: usize = 64;

/// A claimed process.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Claim {
    pub pid: i32,
    /// Its start time: a pid reused later is another process.
    pub start: u64,
    /// It led its own session when claimed: processes of that session started since count while
    /// it runs.
    pub session: bool,
}

/// What luneo-wm reads from /proc/<pid>/stat.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stat {
    pub ppid: i32,
    pub sid: i32,
    pub start: u64,
}

/// Parent pid, session id and start time from a /proc/<pid>/stat line (the name may hold
/// spaces and parens).
pub fn parse_stat(stat: &str) -> Option<Stat> {
    let rest = &stat[stat.rfind(')')? + 1..];
    let f: Vec<&str> = rest.split_whitespace().collect();
    // f[0] is field 3 (state): ppid is field 4, session field 6, starttime field 22.
    Some(Stat { ppid: f.get(1)?.parse().ok()?, sid: f.get(3)?.parse().ok()?, start: f.get(19)?.parse().ok()? })
}

pub fn proc_stat(pid: i32) -> Option<Stat> {
    parse_stat(&std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?)
}

/// Whether a claim's process still runs (same pid, same start time).
pub fn alive(c: &Claim, stat: &impl Fn(i32) -> Option<Stat>) -> bool {
    stat(c.pid).is_some_and(|s| s.start == c.start)
}

/// `pid` and its ancestors (pid, start time), at most 64 steps, init excluded.
pub fn chain(pid: i32, stat: &impl Fn(i32) -> Option<Stat>) -> Vec<(i32, u64)> {
    let mut out = Vec::new();
    let mut p = pid;
    for _ in 0..64 {
        if p <= 1 {
            break;
        }
        let Some(s) = stat(p) else { break };
        out.push((p, s.start));
        p = s.ppid;
    }
    out
}

/// Why `pid` may not be claimed by a client running as `client` (luneo-wm runs as `wm`), if so.
pub fn refusal(pid: i32, client: i32, wm: i32, stat: &impl Fn(i32) -> Option<Stat>) -> Option<&'static str> {
    if pid <= 1 {
        return Some("init");
    }
    let Some(me) = stat(pid) else { return Some("no such process") };
    for p in [wm, client] {
        if p <= 1 {
            continue;
        }
        if chain(p, stat).contains(&(pid, me.start)) {
            return Some("luneo-wm, the claiming client or an ancestor of them");
        }
        if stat(p).is_some_and(|s| s.sid == pid) {
            return Some("the leader of luneo-wm's or the claiming client's session");
        }
    }
    None
}

/// Adds a claim after dropping those whose process ended. Err past MAX_CLAIMS.
pub fn add(claims: &mut Vec<Claim>, claim: Claim, stat: impl Fn(i32) -> Option<Stat>) -> Result<(), ()> {
    claims.retain(|c| alive(c, &stat));
    if let Some(c) = claims.iter_mut().find(|c| c.pid == claim.pid && c.start == claim.start) {
        c.session |= claim.session;
        return Ok(());
    }
    if claims.len() >= MAX_CLAIMS {
        return Err(());
    }
    claims.push(claim);
    Ok(())
}

/// Whether `pid` is claimed: one of `claims` or a descendant of one, or in the session of a
/// session claim whose leader still runs, started after it.
pub fn covers(pid: i32, claims: &[Claim], stat: impl Fn(i32) -> Option<Stat>) -> bool {
    if pid <= 1 {
        return false;
    }
    let Some(me) = stat(pid) else { return false };
    if claims.iter().any(|c| c.session && c.pid == me.sid && me.start >= c.start && alive(c, &stat)) {
        return true;
    }
    let mut p = pid;
    for _ in 0..64 {
        if p <= 1 {
            return false;
        }
        let Some(s) = stat(p) else { return false };
        if claims.iter().any(|c| c.pid == p && c.start == s.start) {
            return true;
        }
        p = s.ppid;
    }
    false
}

/// The processes of session `sid` started at or after `start` (a /proc scan: only when a
/// session claim's leader ended), as plain claims.
pub fn members(sid: i32, start: u64) -> Vec<Claim> {
    let Ok(dir) = std::fs::read_dir("/proc") else { return Vec::new() };
    dir.flatten()
        .filter_map(|e| e.file_name().to_str().and_then(|n| n.parse::<i32>().ok()))
        .filter_map(|p| proc_stat(p).filter(|s| s.sid == sid && s.start >= start).map(|s| Claim { pid: p, start: s.start, session: false }))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn st(ppid: i32, sid: i32, start: u64) -> Option<Stat> {
        Some(Stat { ppid, sid, start })
    }

    #[test]
    fn stat_lines() {
        let line = "1234 (we ird) name) S 77 1234 1200 0 -1 4194560 100 0 0 0 1 2 0 0 20 0 1 0 98765 1000 10";
        assert_eq!(parse_stat(line), Some(Stat { ppid: 77, sid: 1200, start: 98765 }));
        assert_eq!(parse_stat("garbage"), None);
    }

    #[test]
    fn claims_reach_descendants_only() {
        // 10 (start 5) → 20 → 30; 40 is elsewhere (parent 1). All in session 3.
        let tree = |p: i32| match p {
            10 => st(1, 3, 5),
            20 => st(10, 3, 6),
            30 => st(20, 3, 7),
            40 => st(1, 3, 8),
            _ => None,
        };
        let claims = [Claim { pid: 10, start: 5, session: false }];
        assert!(covers(10, &claims, tree));
        assert!(covers(30, &claims, tree));
        assert!(!covers(40, &claims, tree));
        // pid 10 reused by another process (other start time): not claimed.
        assert!(!covers(30, &[Claim { pid: 10, start: 4, session: false }], tree));
        assert!(!covers(1, &claims, tree));
    }

    /// A program that forks into the background: while its leader runs, the session covers the
    /// reparented child; once the leader is gone (or its pid is another process) only what
    /// vout.rs took over from the session counts (review: session numbers get reused).
    #[test]
    fn session_claims_need_their_leader() {
        // Leader 10 (session 10, start 5) runs; 20 (start 6) has parent 1, session 10. 30 is
        // another session's.
        let running = |p: i32| match p {
            10 => st(1, 10, 5),
            20 => st(1, 10, 6),
            30 => st(1, 7, 9),
            _ => None,
        };
        let session = [Claim { pid: 10, start: 5, session: true }];
        assert!(covers(20, &session, running));
        assert!(!covers(30, &session, running));
        // The same without the session: the background child escapes.
        assert!(!covers(20, &[Claim { pid: 10, start: 5, session: false }], running));
        // The leader ended: the session claim alone matches nothing (a reused session number
        // looks just like this).
        let ended = |p: i32| match p {
            20 => st(1, 10, 6),
            _ => None,
        };
        assert!(!covers(20, &session, ended));
        // pid 10 is now another process leading a new session 10.
        let reused = |p: i32| match p {
            10 => st(1, 10, 50),
            20 => st(10, 10, 51),
            _ => None,
        };
        assert!(!covers(20, &session, reused));
    }

    #[test]
    fn dead_claims_are_dropped() {
        let c = |pid, start| Claim { pid, start, session: false };
        let all_run = |p: i32| st(1, p, 1);
        let mut claims = Vec::new();
        for p in 0..MAX_CLAIMS as i32 {
            assert!(add(&mut claims, c(100 + p, 1), all_run).is_ok());
        }
        assert_eq!(claims.len(), MAX_CLAIMS);
        // While they run, a 17th is refused.
        assert!(add(&mut claims, c(500, 1), all_run).is_err());
        // All ended (pid 100 now another process, start 9): room again.
        let only_500 = |p: i32| match p {
            100 => st(1, 100, 9),
            500 => st(1, 500, 1),
            _ => None,
        };
        assert!(add(&mut claims, c(500, 1), only_500).is_ok());
        assert_eq!(claims, [c(500, 1)]);
        // The same claim again: still one.
        assert!(add(&mut claims, c(500, 1), all_run).is_ok());
        assert_eq!(claims.len(), 1);
    }

    /// Review: a claim must never cover the person's programs.
    #[test]
    fn the_persons_processes_are_never_claimed() {
        // systemd --user 100 (session 100) → luneo-wm 200 (session 100) and luneod 300 (own
        // session 300, a service) → its child 310 (session 300) and 320 (setsid, session 320).
        let tree = |p: i32| match p {
            100 => st(1, 100, 1),
            200 => st(100, 100, 2),
            300 => st(100, 300, 3),
            310 => st(300, 300, 4),
            320 => st(300, 320, 5),
            _ => None,
        };
        let r = |pid| refusal(pid, 300, 200, &tree);
        assert!(r(1).is_some());
        assert!(r(0).is_some());
        assert!(r(999).is_some(), "not running");
        assert!(r(200).is_some(), "luneo-wm");
        assert!(r(300).is_some(), "the client itself");
        assert!(r(100).is_some(), "an ancestor of both, leader of luneo-wm's session");
        // luneod's own children may be claimed (plainly; 320 leads a session of its own).
        assert!(r(310).is_none());
        assert!(r(320).is_none());
        // A session leader that is no ancestor but leads the client's session.
        let tree2 = |p: i32| match p {
            50 => st(1, 50, 1),
            60 => st(1, 50, 2),
            _ => None,
        };
        assert!(refusal(50, 60, 0, &tree2).is_some());
    }
}
