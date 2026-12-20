//! Restarting the luneo session (`luneo restart-wm`, luneod's system.restart_wm).

/// Holds logind's lid switch while luneo-wm restarts. logind ignores a closed lid only while an
/// external monitor is on ("docked"); between the old luneo-wm and the new one no output is on,
/// and a laptop working with its lid closed on an external monitor was suspended mid-restart
/// (2026-12-20). A transient user unit (it outlives luneod, which the restart stops too) blocks
/// `handle-lid-switch` until the new luneo-wm.service is active with another main pid (Type=notify:
/// its outputs are on), plus a few seconds for luneod's lid handling; at most 60 s. Released,
/// logind checks the closed lid again and sees the external monitor. Call before stopping
/// luneo-wm.service; a failure only means no hold (said on stderr).
pub fn hold_lid_switch(command: impl Fn(&str) -> std::process::Command) {
    let old = command("systemctl")
        .args(["--user", "show", "-p", "MainPID", "--value", "luneo-wm.service"])
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();
    let wait = format!(
        "while :; do p=$(systemctl --user show -p MainPID --value luneo-wm.service); \
         [ \"$p\" != 0 ] && [ \"$p\" != '{old}' ] && systemctl --user -q is-active luneo-wm.service && break; \
         sleep 0.5; done; sleep 5"
    );
    let r = command("systemd-run")
        .args(["--user", "--collect", "--quiet", "--unit=luneo-restart-lid", "-p", "RuntimeMaxSec=60"])
        .args(["systemd-inhibit", "--what=handle-lid-switch", "--mode=block", "--who=luneo"])
        .args(["--why=luneo-wm restarts", "sh", "-c", &wait])
        .status();
    match r {
        Ok(s) if s.success() => {}
        Ok(s) => eprintln!("luneo: no lid switch hold for the restart (systemd-run: {s})"),
        Err(e) => eprintln!("luneo: no lid switch hold for the restart: {e}"),
    }
}
