//! Autostart and environment on luneo-wm (C-17): `[hypr.env]` and `[[hypr.exec]]` take effect
//! like on Hyprland, where the generated config hands them to `hl.env` / `hl.exec_cmd`.
//!
//! Environment: every program luneod starts gets the variables (`spawn::command` adds them, so
//! palette apps, binds, autostart and helpers alike, also after a Setup change without a new
//! login). When the luneo session owns the systemd user manager (its WAYLAND_DISPLAY is ours and
//! LUNEO_WM=1, set by `luneo-wm --session`), they also go to the manager and D-Bus activation
//! (`dbus-update-activation-environment --systemd K=V…`, never `--all`), so portals and
//! D-Bus-activated apps see them; the names are written to `$XDG_RUNTIME_DIR/luneo-session-env`
//! and `luneo-session` unsets them when the session ends. A guest never touches the manager (it is
//! the user's real one, the 2026-12-06 incident).
//!
//! Autostart: the `[[hypr.exec]]` commands run once per luneo-wm start (a marker in
//! `$XDG_RUNTIME_DIR` names the compositor's socket instance), not again after a luneod restart.
//! luneo's own Hyprland plumbing (`dbus-update-activation-environment --systemd --all` in the
//! defaults) is skipped: luneo-wm exports its display itself.

use std::path::PathBuf;
use std::sync::RwLock;

use toml::{Table, Value};

use crate::app::App;

/// Variables the luneo session sets itself (luneo-wm, the login manager): `[hypr.env]` can't
/// override them on luneo-wm.
const OWNED: &[&str] = &["WAYLAND_DISPLAY", "DISPLAY", "XDG_CURRENT_DESKTOP", "XDG_SESSION_TYPE", "LUNEO_WM", "HYPRLAND_INSTANCE_SIGNATURE"];
/// luneo's Hyprland-specific default variables: left out on luneo-wm unless the user set them.
const HYPR_DEFAULTS: &[&str] = &["XDG_SESSION_DESKTOP"];

/// The variables every child of luneod gets (empty outside luneo-wm).
static VARS: RwLock<Vec<(String, String)>> = RwLock::new(Vec::new());

/// The variables for children (see [`VARS`]).
pub fn vars() -> Vec<(String, String)> {
    VARS.read().map(|v| v.clone()).unwrap_or_default()
}

/// A name a shell and systemd accept (`[A-Za-z_][A-Za-z0-9_]*`).
fn valid_name(k: &str) -> bool {
    let mut c = k.chars();
    c.next().is_some_and(|f| f.is_ascii_alphabetic() || f == '_') && c.all(|x| x.is_ascii_alphanumeric() || x == '_')
}

fn show(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Boolean(false) => None,
        Value::Integer(i) => Some(i.to_string()),
        Value::Float(f) => Some(f.to_string()),
        Value::Boolean(true) => Some("true".into()),
        _ => None,
    }
}

/// `[hypr.env]` (luneo's defaults merged with the user's) as luneo-wm applies it.
pub fn env(user: &Table) -> Vec<(String, String)> {
    let Ok(m) = crate::hyprconf::merged(user) else { return Vec::new() };
    let mine = user.get("env").and_then(Value::as_table);
    let Some(Value::Table(env)) = m.get("env") else { return Vec::new() };
    env.iter()
        .filter(|(k, _)| valid_name(k) && !OWNED.contains(&k.as_str()))
        .filter(|(k, _)| !HYPR_DEFAULTS.contains(&k.as_str()) || mine.is_some_and(|t| t.contains_key(*k)))
        .filter_map(|(k, v)| show(v).map(|v| (k.clone(), v)))
        .collect()
}

/// `[[hypr.exec]]` commands luneo-wm runs at its start (luneo's default plumbing left out).
pub fn autostart(user: &Table) -> Vec<String> {
    let Ok(m) = crate::hyprconf::merged(user) else { return Vec::new() };
    let plumbing: Vec<Table> = crate::hyprconf::defaults().ok().and_then(|d| d.get("exec")).map(crate::hyprconf::list).unwrap_or_default();
    let skip = |c: &str| plumbing.iter().any(|d| d.get("cmd").and_then(Value::as_str) == Some(c));
    m.get("exec")
        .map(crate::hyprconf::list)
        .unwrap_or_default()
        .iter()
        .filter_map(|e| e.get("cmd").and_then(Value::as_str))
        .map(str::trim)
        .filter(|c| !c.is_empty() && !skip(c))
        .map(String::from)
        .collect()
}

fn runtime_dir() -> Option<PathBuf> {
    std::env::var_os("XDG_RUNTIME_DIR").filter(|d| !d.is_empty()).map(PathBuf::from)
}

/// The names luneod exported to the user manager in this session.
fn keys_file() -> Option<PathBuf> {
    runtime_dir().map(|d| d.join("luneo-session-env"))
}

/// The luneo session owns the systemd user manager: its environment points at our display and
/// was exported by `luneo-wm --session`. False in any other setup (a nested luneo-wm inside
/// Hyprland, a guest), where the manager belongs to another session.
fn owns_manager() -> bool {
    if crate::guest() {
        return false;
    }
    let Some(ours) = std::env::var_os("WAYLAND_DISPLAY") else { return false };
    let Ok(out) = crate::spawn::command("systemctl").args(["--user", "show-environment"]).stderr(std::process::Stdio::null()).output() else {
        return false;
    };
    manager_is_ours(&String::from_utf8_lossy(&out.stdout), &ours.to_string_lossy())
}

fn manager_is_ours(env: &str, display: &str) -> bool {
    let has = |l: &str| env.lines().any(|x| x == l);
    has(&format!("WAYLAND_DISPLAY={display}")) && has("LUNEO_WM=1")
}

/// Applies `[hypr.env]` on luneo-wm: at start and after each config change.
pub fn apply(app: &mut App) {
    if !crate::wmc::on(app) {
        return;
    }
    let vars = env(&app.core.config.hypr);
    let changed = match VARS.write() {
        Ok(mut v) if *v != vars => {
            *v = vars.clone();
            true
        }
        _ => false,
    };
    // First apply of this luneod too: the manager may still hold an older luneod's values.
    static FIRST: std::sync::Once = std::sync::Once::new();
    let mut first = false;
    FIRST.call_once(|| first = true);
    if (changed || first) && owns_manager() {
        export(app, &vars);
    }
}

/// Puts `vars` into the user manager and D-Bus activation, unsets names we exported earlier and
/// no longer have, and records the names for `luneo-session`.
fn export(app: &mut App, vars: &[(String, String)]) {
    let Some(file) = keys_file() else { return };
    let old: Vec<String> = std::fs::read_to_string(&file).unwrap_or_default().split_whitespace().filter(|k| valid_name(k)).map(String::from).collect();
    let gone: Vec<String> = old.into_iter().filter(|k| !vars.iter().any(|(n, _)| n == k)).collect();
    if !gone.is_empty() {
        let mut argv: Vec<String> = ["systemctl", "--user", "unset-environment"].map(String::from).to_vec();
        argv.extend(gone);
        if let Err(e) = crate::spawn::spawn(app, &argv, None) {
            eprintln!("luneod: session env: {e}");
        }
    }
    if !vars.is_empty() {
        let mut argv: Vec<String> = ["dbus-update-activation-environment", "--systemd"].map(String::from).to_vec();
        argv.extend(vars.iter().map(|(k, v)| format!("{k}={v}")));
        if let Err(e) = crate::spawn::spawn(app, &argv, None) {
            eprintln!("luneod: session env: {e}");
        }
    }
    let names: Vec<&str> = vars.iter().map(|(k, _)| k.as_str()).collect();
    if let Err(e) = std::fs::write(&file, names.join("\n") + "\n") {
        eprintln!("luneod: {}: {e}", file.display());
    }
}

/// What tells this luneo-wm start from the last one: its socket's inode and change time (a new
/// start makes a new socket file).
fn instance() -> Option<(PathBuf, String)> {
    use std::os::unix::fs::MetadataExt;
    let dir = runtime_dir()?;
    let display = std::env::var("WAYLAND_DISPLAY").ok().filter(|d| !d.is_empty() && !d.contains('/'))?;
    let m = std::fs::metadata(dir.join(&display)).ok()?;
    Some((dir.join(format!("luneo-autostart-{display}")), format!("{}:{}:{}.{}", m.dev(), m.ino(), m.ctime(), m.ctime_nsec())))
}

/// Runs the autostart commands once per luneo-wm start (call after [`apply`]).
pub fn autostart_once(app: &mut App) {
    if !crate::wmc::on(app) {
        return;
    }
    let Some((marker, id)) = instance() else {
        eprintln!("luneod: autostart: no Wayland socket to tell this session from the last; skipped");
        return;
    };
    if std::fs::read_to_string(&marker).is_ok_and(|s| s.trim() == id) {
        return;
    }
    if let Err(e) = std::fs::write(&marker, &id) {
        // Without the marker a luneod restart would start everything again.
        eprintln!("luneod: autostart: {}: {e}; skipped", marker.display());
        return;
    }
    let scopes = app.core.config.desktop.app_scopes;
    for cmd in autostart(&app.core.config.hypr) {
        let line = crate::spawn::scoped(&cmd, None, scopes);
        match crate::spawn::spawn(app, &["sh".into(), "-c".into(), line], None) {
            Ok(_) => eprintln!("luneod: autostart: {cmd}"),
            Err(e) => eprintln!("luneod: autostart {cmd}: {e}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(s: &str) -> Table {
        toml::from_str(s).unwrap()
    }

    #[test]
    fn env_keeps_useful_defaults_and_drops_the_sessions_own() {
        let e = env(&Table::new());
        let get = |k: &str| e.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
        assert_eq!(get("QT_QPA_PLATFORM"), Some("wayland;xcb"));
        assert_eq!(get("XCURSOR_SIZE"), Some("24"));
        for k in ["XDG_CURRENT_DESKTOP", "XDG_SESSION_TYPE", "XDG_SESSION_DESKTOP"] {
            assert_eq!(get(k), None, "{k}");
        }
    }

    #[test]
    fn env_user_values_win_and_false_turns_off() {
        let e = env(&t("[env]\nFOO = 'bar baz'\nGDK_SCALE = 2\nMOZ_ENABLE_WAYLAND = false\nXDG_SESSION_DESKTOP = 'mine'\nXDG_CURRENT_DESKTOP = 'X'\n'BAD NAME' = '1'"));
        let get = |k: &str| e.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
        assert_eq!(get("FOO"), Some("bar baz"));
        assert_eq!(get("GDK_SCALE"), Some("2"));
        assert_eq!(get("MOZ_ENABLE_WAYLAND"), None);
        assert_eq!(get("XDG_SESSION_DESKTOP"), Some("mine"));
        assert_eq!(get("XDG_CURRENT_DESKTOP"), None);
        assert_eq!(get("BAD NAME"), None);
    }

    #[test]
    fn autostart_skips_luneos_plumbing() {
        assert!(autostart(&Table::new()).is_empty());
        let a = autostart(&t("[[exec]]\ncmd = 'waybar'\n[[exec]]\ncmd = 'x'\nenabled = false\n[[exec]]\ncmd = '  '"));
        assert_eq!(a, vec!["waybar".to_string()]);
    }

    #[test]
    fn manager_check_needs_our_display_and_luneo_wm() {
        let env = "HOME=/home/user\nWAYLAND_DISPLAY=wayland-1\nLUNEO_WM=1\n";
        assert!(manager_is_ours(env, "wayland-1"));
        assert!(!manager_is_ours(env, "wayland-2"));
        assert!(!manager_is_ours("WAYLAND_DISPLAY=wayland-1\n", "wayland-1"));
        // A Hyprland session's manager (no LUNEO_WM).
        assert!(!manager_is_ours("WAYLAND_DISPLAY=wayland-1\nHYPRLAND_INSTANCE_SIGNATURE=x\n", "wayland-1"));
    }

    #[test]
    fn names() {
        assert!(valid_name("A_1") && valid_name("_x"));
        assert!(!valid_name("1A") && !valid_name("") && !valid_name("A-B") && !valid_name("A B"));
    }
}
