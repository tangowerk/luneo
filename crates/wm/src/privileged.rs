//! Privileged clients (W5): protocols that let a client act as the user (the virtual keyboard)
//! are only for luneod; the session lock (W6) only for luneo-lock started by luneod. `LUNEO_WM_VKBD_ANY=1` opens the virtual keyboard to every client (tests
//! with wtype).
//!
//! A client is luneod when both hold:
//! - its process runs a binary named `luneod` (`/proc/<pid>/exe`), and
//! - it was started as luneod: it lives in a luneod systemd unit's cgroup (`luneod.service`,
//!   the dev unit `luneod-dev.service`, the wm guest's `luneo-wm-guest[-<n>].service`), or it is
//!   a child luneo-wm started itself (`--exec`).
//!
//! What remains: a process of the same user can still get there (edit the user unit, ptrace
//! luneod where yama allows it, or ask luneod over its socket to type), as with any desktop
//! that trusts its own user; the check keeps out other clients (apps, a copied or symlinked
//! binary run by hand, sandboxed clients). The pid comes from SO_PEERCRED at connect time; a
//! client that hands its socket to another process after its own pid was reused by luneod is
//! not covered (wayland-server exposes no pidfd).

use smithay::reexports::wayland_server::{Client, DisplayHandle};

/// Whether the client's process is luneod.
pub fn is_luneod(dh: &DisplayHandle, client: &Client) -> bool {
    let Ok(cred) = client.get_credentials(dh) else { return false };
    exe_is_luneod(cred.pid) && started_as_luneod(cred.pid)
}

fn exe_is_luneod(pid: i32) -> bool {
    exe_named(pid, "luneod")
}

/// The process runs a binary of that name (a rebuilt one shows as "NAME (deleted)" until it
/// restarts).
fn exe_named(pid: i32, name: &str) -> bool {
    let Ok(exe) = std::fs::read_link(format!("/proc/{pid}/exe")) else { return false };
    exe.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n == name || n.strip_suffix(" (deleted)") == Some(name))
}

fn started_as_luneod(pid: i32) -> bool {
    let cgroup = std::fs::read_to_string(format!("/proc/{pid}/cgroup")).unwrap_or_default();
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
    cgroup.lines().any(luneod_cgroup) || parent_pid(&stat) == Some(std::process::id() as i32)
}

/// A cgroup line (`0::/user.slice/…/luneod.service`) of a unit that runs luneod.
fn luneod_cgroup(line: &str) -> bool {
    let unit = line.rsplit('/').next().unwrap_or("");
    let Some(name) = unit.strip_suffix(".service") else { return false };
    name == "luneod"
        || name == "luneod-dev"
        || name == "luneo-wm-guest"
        || name.strip_prefix("luneo-wm-guest-").is_some_and(|n| !n.is_empty() && !n.ends_with("-bus"))
}

/// The parent pid from `/proc/<pid>/stat` (after the `(comm)` field, which may hold spaces).
fn parent_pid(stat: &str) -> Option<i32> {
    stat.rsplit_once(')')?.1.split_whitespace().nth(1)?.parse().ok()
}

/// Whether the client's process is luneo-lock started by luneod (W6): its binary is named
/// `luneo-lock` and its parent is luneod (luneod starts it through `systemd-run --scope`, which
/// execs in place, so the parent stays luneod).
pub fn is_luneo_lock(dh: &DisplayHandle, client: &Client) -> bool {
    let Ok(cred) = client.get_credentials(dh) else { return false };
    let stat = std::fs::read_to_string(format!("/proc/{}/stat", cred.pid)).unwrap_or_default();
    exe_named(cred.pid, "luneo-lock")
        && parent_pid(&stat).is_some_and(|pp| exe_is_luneod(pp) && started_as_luneod(pp))
}

/// The filter for the session lock global: luneo-lock only (`LUNEO_WM_LOCK_ANY=1`: every
/// client, for tests with other lockers).
pub fn session_lock(dh: &DisplayHandle) -> impl Fn(&Client) -> bool + Send + Sync + 'static {
    let any = std::env::var_os("LUNEO_WM_LOCK_ANY").is_some_and(|v| v != "0");
    let dh = dh.clone();
    move |c| any || is_luneo_lock(&dh, c)
}

/// Global data of a global only luneod may see (`can_view`).
pub struct Filter(Box<dyn Fn(&Client) -> bool + Send + Sync>);

impl Filter {
    /// luneod only (`LUNEO_WM_VKBD_ANY=1` opens these to every client as well, for tests).
    pub fn luneod(dh: &DisplayHandle) -> Filter {
        Filter(Box::new(virtual_keyboard(dh)))
    }

    pub fn allows(&self, client: &Client) -> bool {
        (self.0)(client)
    }
}

/// The filter for the virtual keyboard global.
pub fn virtual_keyboard(dh: &DisplayHandle) -> impl Fn(&Client) -> bool + Send + Sync + 'static {
    let any = std::env::var_os("LUNEO_WM_VKBD_ANY").is_some_and(|v| v != "0");
    let dh = dh.clone();
    move |c| any || is_luneod(&dh, c)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_process_is_not_luneod() {
        assert!(!exe_is_luneod(std::process::id() as i32));
    }

    #[test]
    fn cgroups() {
        let base = "0::/user.slice/user-1000.slice/user@1000.service";
        assert!(luneod_cgroup(&format!("{base}/session.slice/session-graphical.slice/luneod.service")));
        assert!(luneod_cgroup(&format!("{base}/app.slice/luneod-dev.service")));
        assert!(luneod_cgroup(&format!("{base}/app.slice/luneo-wm-guest-a.service")));
        assert!(luneod_cgroup(&format!("{base}/app.slice/luneo-wm-guest.service")));
        assert!(!luneod_cgroup(&format!("{base}/app.slice/luneo-wm-guest-a-bus.service")));
        assert!(!luneod_cgroup(&format!("{base}/app.slice/app-kitty-1234.scope")));
        assert!(!luneod_cgroup(&format!("{base}/app.slice/run-u12.service")));
        assert!(!luneod_cgroup(&format!("{base}/app.slice/luneod.service/x.scope")));
    }

    #[test]
    fn ppid() {
        assert_eq!(parent_pid("42 (a b) c) S 7 42 42 0"), Some(7));
        assert_eq!(parent_pid("42 (luneod) S 1 42"), Some(1));
        let own = std::fs::read_to_string("/proc/self/stat").unwrap();
        assert!(parent_pid(&own).is_some_and(|p| p > 0));
    }
}
