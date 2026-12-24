//! Processes of a game that isn't our child: Steam's games hang below its "reaper", RetroArch below the launcher.

use std::collections::HashMap;

/// Every process and its parent.
fn parents() -> HashMap<i32, i32> {
    let all = std::fs::read_dir("/proc").into_iter().flatten().flatten().filter_map(|e| e.file_name().to_str()?.parse().ok());
    all.filter_map(|p: i32| Some((p, parent(&std::fs::read_to_string(format!("/proc/{p}/stat")).ok()?)?))).collect()
}

/// The name in brackets may have spaces and brackets itself.
fn parent(stat: &str) -> Option<i32> {
    stat.rsplit_once(") ")?.1.split(' ').nth(1)?.parse().ok()
}

/// Everything below `top`, itself not.
pub fn below(top: i32) -> Vec<i32> {
    let all = parents();
    let is = |mut p: i32| {
        // Never in circles: a pid may be used again while we read.
        for _ in 0..64 {
            match all.get(&p) {
                Some(&up) if up == top => return true,
                Some(&up) if up > 1 => p = up,
                _ => return false,
            }
        }
        false
    };
    all.keys().copied().filter(|p| is(*p)).collect()
}

/// Whether `pid` is somewhere below `top`: only its own line of parents is read, not every process.
pub fn is_below(mut pid: i32, top: i32) -> bool {
    for _ in 0..64 {
        match std::fs::read_to_string(format!("/proc/{pid}/stat")).ok().and_then(|s| parent(&s)) {
            Some(up) if up == top => return true,
            Some(up) if up > 1 => pid = up,
            _ => return false,
        }
    }
    false
}

pub fn signal(pids: &[i32], signal: i32) {
    for &p in pids.iter().filter(|p| **p > 1) {
        // SAFETY: plain syscall; processes of the user's own game.
        unsafe { libc::kill(p, signal) };
    }
}

fn args(pid: i32) -> Vec<String> {
    std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default().split(|b| *b == 0).map(|a| String::from_utf8_lossy(a).into_owned()).collect()
}

/// `reaper SteamLaunch AppId=42 -- …`
fn launches(args: &[String], id: u32) -> bool {
    args.first().is_some_and(|a| a.ends_with("/reaper") || a == "reaper") && args.get(1).is_some_and(|a| a == "SteamLaunch") && args.iter().take_while(|a| *a != "--").any(|a| *a == format!("AppId={id}"))
}

/// Steam's process that waits for the game's end, while it runs.
pub fn reaper(id: u32) -> Option<i32> {
    let all = std::fs::read_dir("/proc").into_iter().flatten().flatten().filter_map(|e| e.file_name().to_str()?.parse().ok());
    all.filter(|p| std::fs::read_to_string(format!("/proc/{p}/comm")).is_ok_and(|n| n.trim() == "reaper")).find(|p| launches(&args(*p), id))
}

/// Whether this process is still that one.
pub fn reaper_is(pid: i32, id: u32) -> bool {
    launches(&args(pid), id)
}

/// Steam's client, if it runs.
pub fn steam() -> Option<i32> {
    let pid: i32 = std::fs::read_to_string(crate::home().join(".steam/steam.pid")).ok()?.trim().parse().ok()?;
    std::fs::read_to_string(format!("/proc/{pid}/comm")).is_ok_and(|n| n.trim() == "steam").then_some(pid)
}

/// Puts a game to sleep; it wakes when this is dropped.
pub struct Frozen(Vec<i32>);

impl Frozen {
    pub fn new(pids: Vec<i32>) -> Frozen {
        signal(&pids, libc::SIGSTOP);
        Frozen(pids)
    }
}

impl Drop for Frozen {
    fn drop(&mut self) {
        signal(&self.0, libc::SIGCONT);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whose_child() {
        assert_eq!(parent("12 (a) b) c) S 7 1 1"), Some(7));
        let a = |s: &str| s.split(' ').map(String::from).collect::<Vec<_>>();
        assert!(launches(&a("/x/reaper SteamLaunch AppId=42 -- /g/run"), 42));
        assert!(!launches(&a("/x/reaper SteamLaunch AppId=421 -- /g/run"), 42) && !launches(&a("/x/reaper SteamLaunch AppId=1 -- AppId=42"), 42) && !launches(&a("vi SteamLaunch AppId=42"), 42));
    }

    #[test]
    fn sleeps_and_wakes() {
        let mut c = std::process::Command::new("sleep").arg("20").spawn().unwrap();
        let pid = c.id() as i32;
        let us = std::process::id() as i32;
        assert!(below(us).contains(&pid));
        assert!(is_below(pid, us) && !is_below(us, pid) && !is_below(us, us) && !is_below(-1, us));
        let state = || {
            std::thread::sleep(std::time::Duration::from_millis(50));
            std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap().rsplit_once(") ").unwrap().1[..1].to_string()
        };
        let f = Frozen::new(vec![pid]);
        assert_eq!(state(), "T");
        drop(f);
        assert_eq!(state(), "S");
        c.kill().unwrap();
        c.wait().unwrap();
    }
}
