//! Privileged clients (W5): protocols that let a client act as the user (virtual keyboard and
//! pointer, CTM) are only for luneod; the session lock (W6) only for luneo-lock started by luneod; screen capture
//! (W7) only for luneod and its luneo-rec/luneo-cast. Test switches (`LUNEO_WM_*_ANY=1`: wtype,
//! grim, other lockers) open them to every client, but only in a debug luneo-wm that runs nested
//! with `LUNEO_GUEST=1` (`test_switch`); release binaries don't contain their names
//! (scripts/check-test-switches-release.sh).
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
//!
//! The session lock's real control is the pid gate: luneod announces the pid of the luneo-lock
//! it started (luneo_wm_v1 `expect_locker`) and only that process may lock. The binary, parent
//! and environment checks (no LD_*/VK_*/GCONV_PATH that load other code; an unreadable
//! environment is refused) are defence in depth against a same-user process that execs the
//! real binary with injected code.

use smithay::reexports::wayland_server::backend::ClientId;
use smithay::reexports::wayland_server::{Client, DisplayHandle};

/// Whether the client's process is luneod.
pub fn is_luneod(dh: &DisplayHandle, client: &Client) -> bool {
    let Ok(cred) = client.get_credentials(dh) else { return false };
    exe_is_luneod(cred.pid) && started_as_luneod(cred.pid)
}

/// Whether the client with this id is luneod (as `is_luneod`).
pub fn is_luneod_id(dh: &DisplayHandle, id: &ClientId) -> bool {
    let Ok(cred) = dh.backend_handle().get_client_credentials(id.clone()) else { return false };
    exe_is_luneod(cred.pid) && started_as_luneod(cred.pid)
}

/// luneod's helpers that may capture the screen (W7): its recorder and its screen-cast streams,
/// started by luneod from beside its own binary.
const CAPTURE_HELPERS: &[&str] = &["luneo-rec", "luneo-cast"];
/// luneo-stream (B-183) may have luneo-rec capture for it.
const STREAM_HOSTS: &[&str] = &["luneo-stream"];
const STREAM_CAPTURE: &[&str] = &["luneo-rec"];

static NESTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Called once before the backend starts: nested (winit) luneo-wm is a test bed (the guests).
pub fn set_nested(nested: bool) {
    NESTED.store(nested, std::sync::atomic::Ordering::Relaxed);
}

/// luneo-wm runs nested (a test guest).
pub fn nested() -> bool {
    NESTED.load(std::sync::atomic::Ordering::Relaxed)
}

/// Who sees luneo_wm_v1 (window titles and pids, binds, window requests): luneod. A nested luneo-wm is a test
/// bed and shows it to every client (`luneo-wm msg`).
pub fn sees_wm_protocol(dh: &DisplayHandle, client: &Client) -> bool {
    nested() || is_luneod(dh, client)
}

/// A test switch (`VAR=1`) that opens a privileged global to every client: debug builds only (a
/// release binary doesn't even contain the names: scripts/check-test-switches-release.sh), and
/// only in a nested luneo-wm started as a test guest (`LUNEO_GUEST=1`, as lock.rs's test input).
#[cfg(debug_assertions)]
fn test_switch(var: &str) -> bool {
    let on = |k: &str| std::env::var_os(k).is_some_and(|v| v == "1");
    let t = NESTED.load(std::sync::atomic::Ordering::Relaxed) && on("LUNEO_GUEST") && on(var);
    if t {
        eprintln!("luneo-wm: test guest: {var} opens a privileged global to every client");
    }
    t
}

/// `LUNEO_WM_TEST_KEY_HELD=MS` (debug, test guest): how long `luneo-wm msg key` holds a hold-to-talk binding.
#[cfg(debug_assertions)]
pub fn test_key_held() -> Option<std::time::Duration> {
    let ms = std::env::var("LUNEO_WM_TEST_KEY_HELD").ok()?.parse().ok()?;
    let guest = std::env::var_os("LUNEO_GUEST").is_some_and(|v| v == "1");
    (guest && NESTED.load(std::sync::atomic::Ordering::Relaxed)).then(|| std::time::Duration::from_millis(ms))
}

/// `LUNEO_WM_CAPTURE_ANY=1`: capture and the toplevel list for every client (grim, gst).
#[cfg(debug_assertions)]
pub fn capture_any() -> bool {
    test_switch("LUNEO_WM_CAPTURE_ANY")
}

/// `LUNEO_WM_DATA_CONTROL_ANY=1`: the clipboard for every client (wl-paste in the guest).
#[cfg(debug_assertions)]
pub fn data_control_any() -> bool {
    test_switch("LUNEO_WM_DATA_CONTROL_ANY")
}

#[cfg(not(debug_assertions))]
pub fn capture_any() -> bool {
    false
}

#[cfg(not(debug_assertions))]
pub fn data_control_any() -> bool {
    false
}

/// Whether the client may capture the screen: luneod itself, or a child of luneod that runs
/// exactly luneo-rec or luneo-cast from beside luneod's binary, or luneo-rec under such a luneo-stream (B-183)
/// (canonical paths: a copied or
/// symlinked binary of that name elsewhere is refused); in a debug test guest [`capture_any`]
/// opens it to every client.
pub fn may_capture(dh: &DisplayHandle, client: &Client) -> bool {
    static ANY: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *ANY.get_or_init(capture_any) {
        return true;
    }
    let Ok(cred) = client.get_credentials(dh) else { return false };
    if exe_is_luneod(cred.pid) && started_as_luneod(cred.pid) {
        return true;
    }
    let stat = std::fs::read_to_string(format!("/proc/{}/stat", cred.pid)).unwrap_or_default();
    let Some(pp) = parent_pid(&stat) else { return false };
    let Some(exe) = exe_path(cred.pid) else { return false };
    if exe_is_luneod(pp) && started_as_luneod(pp) {
        let Some(luneod) = exe_path(pp) else { return false };
        return helper_exe_ok(&exe, &luneod, CAPTURE_HELPERS);
    }
    // luneo-rec started by luneo-stream (B-183), itself luneod's child from beside it.
    let pstat = std::fs::read_to_string(format!("/proc/{pp}/stat")).unwrap_or_default();
    let Some(gp) = parent_pid(&pstat).filter(|gp| exe_is_luneod(*gp) && started_as_luneod(*gp)) else { return false };
    let (Some(stream), Some(luneod)) = (exe_path(pp), exe_path(gp)) else { return false };
    helper_exe_ok(&stream, &luneod, STREAM_HOSTS) && helper_exe_ok(&exe, &luneod, STREAM_CAPTURE)
}

/// The binary is one of `names` beside luneod's binary (canonical).
fn helper_exe_ok(exe: &std::path::Path, luneod: &std::path::Path, names: &[&str]) -> bool {
    let Some(dir) = luneod.parent() else { return false };
    names.iter().any(|n| {
        let b = dir.join(n);
        std::fs::canonicalize(&b).unwrap_or(b) == exe
    })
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
    let nested = nested();
    cgroup.lines().any(|l| luneod_cgroup(l, nested)) || parent_pid(&stat) == Some(std::process::id() as i32)
}

/// A cgroup line (`0::/user.slice/…/luneod.service`) of a unit that runs luneod. The guests' units count only
/// in a nested luneo-wm: on the real session a unit of that name is not luneod.
fn luneod_cgroup(line: &str, nested: bool) -> bool {
    let unit = line.rsplit('/').next().unwrap_or("");
    let Some(name) = unit.strip_suffix(".service") else { return false };
    name == "luneod"
        || name == "luneod-dev"
        || nested && (name == "luneo-wm-guest" || name.strip_prefix("luneo-wm-guest-").is_some_and(|n| !n.is_empty() && !n.ends_with("-bus")))
}

/// The parent pid from `/proc/<pid>/stat` (after the `(comm)` field, which may hold spaces).
fn parent_pid(stat: &str) -> Option<i32> {
    stat.rsplit_once(')')?.1.split_whitespace().nth(1)?.parse().ok()
}

/// Whether the client's process is luneo-lock started by luneod (W6): its parent is luneod
/// (luneod starts it through `systemd-run --scope`, which execs in place, so the parent stays
/// luneod) and it runs exactly the binary luneod starts as its locker: `luneo-lock` next to
/// luneod's own binary, or in a test guest luneod's `LUNEO_LOCK_BIN` (read from luneod's
/// environment, like luneod's `lock::lock_bin`). Any other program luneod started (apps run
/// through its spawn) is refused, whatever it is named.
pub fn is_luneo_lock(dh: &DisplayHandle, client: &Client) -> bool {
    let Ok(cred) = client.get_credentials(dh) else { return false };
    let stat = std::fs::read_to_string(format!("/proc/{}/stat", cred.pid)).unwrap_or_default();
    let Some(pp) = parent_pid(&stat).filter(|pp| exe_is_luneod(*pp) && started_as_luneod(*pp)) else { return false };
    let (Some(exe), Some(luneod)) = (exe_path(cred.pid), exe_path(pp)) else { return false };
    let Ok(own) = std::fs::read(format!("/proc/{}/environ", cred.pid)) else {
        eprintln!("luneo-wm: lock refused: the locker's environment is unreadable");
        return false;
    };
    if injects_code(&own) {
        eprintln!("luneo-wm: lock refused: the locker's environment loads other code (LD_*/VK_*/GCONV_PATH)");
        return false;
    }
    let environ = std::fs::read(format!("/proc/{pp}/environ")).unwrap_or_default();
    lock_exe_ok(&exe, &luneod, guest_lock_bin(&environ).as_deref())
}

/// Variables that make the dynamic loader, the Vulkan loader or iconv load other code (luneod
/// strips the same list, lock::INJECTING_VARS, when it starts luneo-lock).
const INJECTING_VARS: [&str; 8] = [
    "LD_PRELOAD",
    "LD_LIBRARY_PATH",
    "LD_AUDIT",
    "VK_LAYER_PATH",
    "VK_INSTANCE_LAYERS",
    "VK_ICD_FILENAMES",
    "VK_DRIVER_FILES",
    "GCONV_PATH",
];

/// An environment (NUL-separated) that sets one of INJECTING_VARS (non-empty).
fn injects_code(environ: &[u8]) -> bool {
    environ.split(|b| *b == 0).any(|v| {
        INJECTING_VARS.iter().any(|k| {
            v.strip_prefix(k.as_bytes()).and_then(|r| r.strip_prefix(b"=")).is_some_and(|val| !val.is_empty())
        })
    })
}

/// A process's binary (`/proc/<pid>/exe`, without the " (deleted)" of a rebuilt one).
fn exe_path(pid: i32) -> Option<std::path::PathBuf> {
    let exe = std::fs::read_link(format!("/proc/{pid}/exe")).ok()?;
    let s = exe.to_str()?;
    Some(s.strip_suffix(" (deleted)").unwrap_or(s).into())
}

/// `LUNEO_LOCK_BIN` of a luneod environment (NUL-separated), honoured only with `LUNEO_GUEST=1`
/// (luneod itself ignores it outside a guest).
fn guest_lock_bin(environ: &[u8]) -> Option<std::path::PathBuf> {
    let vars: Vec<&[u8]> = environ.split(|b| *b == 0).collect();
    if !vars.iter().any(|v| *v == b"LUNEO_GUEST=1") {
        return None;
    }
    let bin = vars.iter().find_map(|v| v.strip_prefix(b"LUNEO_LOCK_BIN="))?;
    let bin = std::str::from_utf8(bin).ok().filter(|b| !b.is_empty())?;
    std::fs::canonicalize(bin).ok()
}

/// The locker's binary is the one luneod runs: `luneo-lock` beside luneod (canonical), or the
/// guest's test binary.
fn lock_exe_ok(exe: &std::path::Path, luneod: &std::path::Path, guest_bin: Option<&std::path::Path>) -> bool {
    helper_exe_ok(exe, luneod, &["luneo-lock"]) || guest_bin == Some(exe)
}

/// The filter for the session lock global: luneo-lock only (`LUNEO_WM_LOCK_ANY=1`: every
/// client, for tests with other lockers).
pub fn session_lock(dh: &DisplayHandle) -> impl Fn(&Client) -> bool + Send + Sync + 'static {
    let any = lock_any();
    let dh = dh.clone();
    move |c| any || is_luneo_lock(&dh, c)
}

/// `LUNEO_WM_LOCK_ANY=1`: any client may lock (tests with other lockers; no expect_locker), in
/// a debug test guest only.
#[cfg(debug_assertions)]
pub fn lock_any() -> bool {
    static ANY: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ANY.get_or_init(|| test_switch("LUNEO_WM_LOCK_ANY"))
}

#[cfg(not(debug_assertions))]
pub fn lock_any() -> bool {
    false
}

/// `LUNEO_WM_OUTPUTS_ANY=1`: disable_output for every client (`luneo-wm msg disable-output`), in
/// a debug test guest only.
#[cfg(debug_assertions)]
pub fn outputs_any() -> bool {
    static ANY: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ANY.get_or_init(|| test_switch("LUNEO_WM_OUTPUTS_ANY"))
}

#[cfg(not(debug_assertions))]
pub fn outputs_any() -> bool {
    false
}

/// `LUNEO_WM_WINDOWS_ANY=1`: luneo_wm_v1's luneod-only window requests (set_minimized,
/// set_window_geometry, focus_window_quiet, query_pointer; A-10) for every client (`luneo-wm
/// msg minimize|geometry|focus-quiet|where`), in a debug test guest only.
#[cfg(debug_assertions)]
pub fn windows_any() -> bool {
    static ANY: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ANY.get_or_init(|| test_switch("LUNEO_WM_WINDOWS_ANY"))
}

#[cfg(not(debug_assertions))]
pub fn windows_any() -> bool {
    false
}

/// `LUNEO_WM_KEYS_ANY=1`: capture_next_key (luneo_wm_v1 v8, A-11) for every client (`luneo-wm
/// msg capture`), in a debug test guest only.
#[cfg(debug_assertions)]
pub fn keys_any() -> bool {
    static ANY: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ANY.get_or_init(|| test_switch("LUNEO_WM_KEYS_ANY"))
}

#[cfg(not(debug_assertions))]
pub fn keys_any() -> bool {
    false
}

/// `LUNEO_WM_ZOOM_ANY=1`: set_zoom (luneo_wm_v1 v9, A-12) for every client (`luneo-wm msg zoom`), in
/// a debug test guest only.
#[cfg(debug_assertions)]
pub fn zoom_any() -> bool {
    static ANY: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ANY.get_or_init(|| test_switch("LUNEO_WM_ZOOM_ANY"))
}

#[cfg(not(debug_assertions))]
pub fn zoom_any() -> bool {
    false
}

/// `LUNEO_WM_VOUT_ANY=1`: create/remove_virtual_output (luneo_wm_v1 v10, A-13) for every client
/// (`luneo-wm msg virtual-output`: a luneo-wm guest hosting another one), in a debug test guest only.
#[cfg(debug_assertions)]
pub fn vout_any() -> bool {
    static ANY: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ANY.get_or_init(|| test_switch("LUNEO_WM_VOUT_ANY"))
}

#[cfg(not(debug_assertions))]
pub fn vout_any() -> bool {
    false
}

/// `LUNEO_WM_VKBD_ANY=1`: the virtual keyboard and pointer for every client (wtype, `luneo-wm
/// msg pointer`), in a debug test guest only.
#[cfg(debug_assertions)]
fn vkbd_any() -> bool {
    static ANY: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ANY.get_or_init(|| test_switch("LUNEO_WM_VKBD_ANY"))
}

#[cfg(not(debug_assertions))]
fn vkbd_any() -> bool {
    false
}

/// The virtual keyboard's presses count as input for latency.rs: with `LUNEO_WM_VKBD_ANY` (a debug
/// test guest), so headless runs measure something.
pub fn latency_from_vkbd() -> bool {
    vkbd_any()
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
    let any = vkbd_any();
    let dh = dh.clone();
    move |c| any || is_luneod(&dh, c)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_helpers_must_be_beside_luneod() {
        let dir = std::env::temp_dir().join(format!("luneo-wm-helpers-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        std::fs::write(dir.join("bin/luneo-cast"), b"").unwrap();
        std::fs::write(dir.join("luneo-cast"), b"").unwrap();
        let luneod = dir.join("bin/luneod");
        let beside = std::fs::canonicalize(dir.join("bin/luneo-cast")).unwrap();
        assert!(helper_exe_ok(&beside, &luneod, CAPTURE_HELPERS));
        // Same name elsewhere, or another binary beside luneod.
        assert!(!helper_exe_ok(&std::fs::canonicalize(dir.join("luneo-cast")).unwrap(), &luneod, CAPTURE_HELPERS));
        assert!(!helper_exe_ok(&dir.join("bin/luneo-wa"), &luneod, CAPTURE_HELPERS));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn test_switches_only_in_debug_guests() {
        // SAFETY: test-only variables, set before they are read (no other test reads them).
        unsafe { std::env::set_var("LUNEO_WM_DATA_CONTROL_ANY", "1") };
        set_nested(true);
        unsafe { std::env::remove_var("LUNEO_GUEST") };
        assert!(!data_control_any(), "needs the guest marker");
        unsafe { std::env::set_var("LUNEO_GUEST", "1") };
        set_nested(false);
        assert!(!data_control_any(), "needs a nested luneo-wm");
        set_nested(true);
        // Release builds never honour it.
        assert_eq!(data_control_any(), cfg!(debug_assertions));
        set_nested(false);
        unsafe {
            std::env::remove_var("LUNEO_GUEST");
            std::env::remove_var("LUNEO_WM_DATA_CONTROL_ANY");
        }
    }

    #[test]
    fn this_process_is_not_luneod() {
        assert!(!exe_is_luneod(std::process::id() as i32));
    }

    #[test]
    fn cgroups() {
        let base = "0::/user.slice/user-1000.slice/user@1000.service";
        assert!(luneod_cgroup(&format!("{base}/session.slice/session-graphical.slice/luneod.service"), true));
        assert!(luneod_cgroup(&format!("{base}/app.slice/luneod-dev.service"), true));
        assert!(luneod_cgroup(&format!("{base}/app.slice/luneo-wm-guest-a.service"), true));
        assert!(luneod_cgroup(&format!("{base}/app.slice/luneo-wm-guest.service"), true));
        assert!(!luneod_cgroup(&format!("{base}/app.slice/luneo-wm-guest-a-bus.service"), true));
        assert!(!luneod_cgroup(&format!("{base}/app.slice/app-kitty-1234.scope"), true));
        assert!(!luneod_cgroup(&format!("{base}/app.slice/run-u12.service"), true));
        assert!(!luneod_cgroup(&format!("{base}/app.slice/luneod.service/x.scope"), true));
        // On the real session only luneod's own units.
        assert!(luneod_cgroup(&format!("{base}/app.slice/luneod.service"), false));
        assert!(!luneod_cgroup(&format!("{base}/app.slice/luneo-wm-guest-a.service"), false));
        assert!(!luneod_cgroup(&format!("{base}/app.slice/luneo-wm-guest.service"), false));
    }

    #[test]
    fn lock_binary_must_be_the_one_beside_luneod() {
        use std::path::Path;
        let luneod = Path::new("/usr/bin/luneod");
        assert!(lock_exe_ok(Path::new("/usr/bin/luneo-lock"), luneod, None));
        // Named luneo-lock elsewhere (an app luneod spawned, a copy): refused.
        assert!(!lock_exe_ok(Path::new("/tmp/x/luneo-lock"), luneod, None));
        assert!(!lock_exe_ok(Path::new("/home/user/.local/bin/luneo-lock"), luneod, None));
        assert!(!lock_exe_ok(Path::new("/usr/bin/kitty"), luneod, None));
        // The guest's test binary only when luneod's environment names it.
        let dbg = Path::new("/home/user/luneo/target/debug/luneo-lock");
        assert!(lock_exe_ok(dbg, luneod, Some(dbg)));
        assert!(!lock_exe_ok(dbg, luneod, None));
    }

    #[test]
    fn guest_lock_bin_needs_a_guest_luneod() {
        // An existing path (canonicalize): this test binary stands in for luneo-lock.
        let me = std::env::current_exe().unwrap();
        let raw = |vars: &[&str]| -> Vec<u8> {
            let mut v = Vec::new();
            for s in vars {
                v.extend_from_slice(s.as_bytes());
                v.push(0);
            }
            v
        };
        let bin = format!("LUNEO_LOCK_BIN={}", me.display());
        assert_eq!(guest_lock_bin(&raw(&["LUNEO_GUEST=1", &bin])), Some(std::fs::canonicalize(&me).unwrap()));
        assert_eq!(guest_lock_bin(&raw(&[&bin])), None);
        assert_eq!(guest_lock_bin(&raw(&["LUNEO_GUEST=0", &bin])), None);
        assert_eq!(guest_lock_bin(&raw(&["LUNEO_GUEST=1", "LUNEO_LOCK_BIN="])), None);
    }

    #[test]
    fn loader_injection_is_refused() {
        assert!(injects_code(b"HOME=/home/user\0LD_PRELOAD=/tmp/x.so\0"));
        assert!(injects_code(b"LD_LIBRARY_PATH=/tmp\0"));
        assert!(injects_code(b"LD_AUDIT=/tmp/a.so"));
        assert!(injects_code(b"VK_LAYER_PATH=/tmp/layers\0"));
        assert!(injects_code(b"VK_ICD_FILENAMES=/tmp/icd.json\0"));
        assert!(injects_code(b"GCONV_PATH=/tmp\0"));
        assert!(!injects_code(b"VK_LOADER_LAYERS_DISABLE=~implicit~\0"));
        assert!(!injects_code(b"LD_PRELOAD_X=1\0"));
        assert!(!injects_code(b"HOME=/home/user\0LD_PRELOAD=\0PATH=/usr/bin\0"));
        assert!(!injects_code(b"MY_LD_PRELOAD=x\0"));
    }

    #[test]
    fn ppid() {
        assert_eq!(parent_pid("42 (a b) c) S 7 42 42 0"), Some(7));
        assert_eq!(parent_pid("42 (luneod) S 1 42"), Some(1));
        let own = std::fs::read_to_string("/proc/self/stat").unwrap();
        assert!(parent_pid(&own).is_some_and(|p| p > 0));
    }
}
