//! What luneo's features (`apps/NAME`) share with luneod: where their data lives and how their service is
//! reached and started. `docs/apps.md` describes the whole interface.

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::Stdio;

/// The version of the interface (`api` in app.toml).
pub const API: u32 = 1;

/// Where app `id` keeps its data, and `publish.json`, what luneod shows of it.
pub fn dir(id: &str) -> PathBuf {
    let state = std::env::var_os("XDG_STATE_HOME").map(PathBuf::from).filter(|p| p.is_absolute());
    let state = state.unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/state"));
    state.join("luneo").join(id)
}

/// The guest's display name; None outside a guest.
fn guest_display() -> Option<String> {
    std::env::var_os("LUNEO_GUEST").filter(|v| !v.is_empty() && v != "0")?;
    let display = std::env::var("WAYLAND_DISPLAY").unwrap_or_else(|_| "guest".into());
    Some(display.rsplit('/').next().unwrap_or("guest").to_string())
}

/// Name of the unit and of the socket of `service`: a guest has its own.
fn instance(service: &str) -> String {
    guest_display().map_or_else(|| service.to_string(), |d| format!("{service}-{d}"))
}

/// The socket `service` listens on (JSON lines).
pub fn socket(service: &str) -> Result<PathBuf, String> {
    let dir = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").ok_or("XDG_RUNTIME_DIR is not set")?);
    Ok(dir.join(format!("{}.sock", instance(service))))
}

/// Program `name` of luneo: the one beside the running program, else the one on PATH.
pub fn program(name: &str) -> PathBuf {
    let beside = std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.join(name))).filter(|p| p.exists());
    beside.unwrap_or_else(|| PathBuf::from(name))
}

/// Starts `service` as a transient user service: it outlives the window and luneod and ends by itself when it
/// has nothing to do. Does nothing when it runs already. `keep`: it comes back after a crash.
pub fn start(service: &str, keep: bool) -> Result<(), String> {
    if keep && replaced(service) {
        stop(service);
    }
    let mut c = crate::spawn::command("systemd-run");
    c.args(["--user", "--quiet", "--collect"]).arg(format!("--description={service}")).arg(format!("--unit={}", instance(service)));
    // What an app keeps is the user's alone, and never goes into a core dump.
    c.args(["-p", "UMask=0077", "-p", "LimitCORE=0"]);
    // It ends with the session, not only with the user manager (which another login, a keyring … keep alive).
    c.args(["-p", "PartOf=graphical-session.target"]);
    if keep {
        c.args(["-p", "Restart=on-failure", "-p", "RestartSec=2"]);
    }
    // The user manager's environment isn't the guest's.
    const PASSED: [&str; 10] = ["CLAUDE_CONFIG_DIR", "CODEX_HOME", "PI_CODING_AGENT_DIR", "PI_CODING_AGENT_SESSION_DIR", "WAYLAND_DISPLAY", "XDG_STATE_HOME", "XDG_RUNTIME_DIR", "DBUS_SESSION_BUS_ADDRESS", "PULSE_SINK", "LANG"];
    for (k, v) in std::env::vars_os() {
        if k.to_str().is_some_and(|k| PASSED.contains(&k) || k.starts_with("LUNEO_")) {
            let mut a = OsString::from("--setenv=");
            a.push(k);
            a.push("=");
            a.push(v);
            c.arg(a);
        }
    }
    let out = c.arg("--").arg(program(service)).stdin(Stdio::null()).output().map_err(|e| format!("systemd-run: {e}"))?;
    let err = String::from_utf8_lossy(&out.stderr);
    if out.status.success() || err.contains("already") { Ok(()) } else { Err(err.trim().to_string()) }
}

/// Whether the program that runs as `service` was replaced by an update: the new one takes over.
fn replaced(service: &str) -> bool {
    let mut c = crate::spawn::command("systemctl");
    c.args(["--user", "show", "--value", "-p", "MainPID"]).arg(format!("{}.service", instance(service)));
    let Ok(out) = c.stdin(Stdio::null()).output() else { return false };
    let pid = String::from_utf8_lossy(&out.stdout).trim().to_string();
    pid != "0" && std::fs::read_link(format!("/proc/{pid}/exe")).is_ok_and(|p| p.to_string_lossy().ends_with(" (deleted)"))
}

/// Ends `service` in order (SIGTERM), when it runs.
pub fn stop(service: &str) {
    let mut c = crate::spawn::command("systemctl");
    let _ = c.args(["--user", "--quiet", "stop"]).arg(format!("{}.service", instance(service))).stdin(Stdio::null()).stderr(Stdio::null()).status();
}
