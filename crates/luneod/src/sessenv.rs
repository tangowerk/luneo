//! Autostart and environment on luneo-wm (C-17, own sections since W9-1): `[env]` and
//! `[[autostart]]` in luneo.toml (the pre-w9 step moves Hyprland-era `[hypr.env]` / `[[hypr.exec]]`).
//!
//! Environment: every program luneod starts gets the variables (`spawn::command` adds them, so
//! palette apps, binds, autostart and helpers alike, also after a Setup change without a new
//! login). A variable the user set always applies; one of luneo's defaults only fills a gap (a
//! value the session already has, e.g. `XCURSOR_SIZE` from the login manager, stays). Some names
//! are never taken (see [`why_not`]).
//!
//! Only the variables the user set in `[env]` (not luneo's defaults) also go to the systemd
//! user manager and D-Bus activation (`dbus-update-activation-environment --systemd K=V…`, never
//! `--all`), and only when the luneo session owns the manager (its WAYLAND_DISPLAY is ours and
//! LUNEO_WM=1, set by `luneo-wm --session`) and this is no guest. Before anything is exported,
//! the manager's earlier value of each name (or its absence) is written to
//! `$XDG_RUNTIME_DIR/luneo-session-env`; a name dropped from the config gets it back at once (and
//! leaves the record only when that worked), and `luneo-session` restores the rest at logout
//! (only while the manager still belongs to that session) and a leftover one at the next start.
//! D-Bus activation has no unset: a name that had no earlier value is set empty there.
//!
//! Autostart: the `[[autostart]]` commands run once per luneo-wm start (a marker in
//! `$XDG_RUNTIME_DIR` names the compositor's socket instance), not again after a luneod restart,
//! and only in the session that owns the manager: a guest or a luneo-wm nested in another session
//! must not start the user's programs a second time (2026-12-06).

use std::path::PathBuf;
use std::sync::RwLock;

use toml::{Table, Value};

use crate::app::App;

/// Variables the session or the system sets itself: `[env]` never overrides them (besides
/// `LUNEO_*`, luneo's own switches).
const OWNED: &[&str] = &[
    "WAYLAND_DISPLAY", "DISPLAY", "XDG_CURRENT_DESKTOP", "XDG_SESSION_TYPE", "HYPRLAND_INSTANCE_SIGNATURE",
    "DBUS_SESSION_BUS_ADDRESS", "XDG_RUNTIME_DIR", "PATH", "HOME",
];
/// luneo's default variables: a user `[env]` entry replaces one, `NAME = false` turns it off, and a
/// value the session already has stays.
pub const DEFAULT_ENV: &[(&str, &str)] = &[
    ("XCURSOR_SIZE", "24"),
    ("GDK_BACKEND", "wayland,x11,*"),
    ("QT_QPA_PLATFORM", "wayland;xcb"),
    // Qt's portal theme: file dialogs go through the FileChooser portal (luneo's own dialog),
    // dark/light follows the portal's color-scheme. gtk3 would open GTK 3's dialog inside the app.
    ("QT_QPA_PLATFORMTHEME", "xdgdesktopportal"),
    // GTK 3 apps open files through the FileChooser portal too (luneo's own dialog, B-173), not
    // GTK's dialog inside the app; Setup → Environment turns it off (`GTK_USE_PORTAL = false`).
    ("GTK_USE_PORTAL", "1"),
    ("MOZ_ENABLE_WAYLAND", "1"),
    ("ELECTRON_OZONE_PLATFORM_HINT", "wayland"),
    ("OZONE_PLATFORM", "wayland"),
    ("GDK_SCALE", "1"),
];

/// [`DEFAULT_ENV`] as a table (Setup lists it).
pub fn default_env() -> Table {
    DEFAULT_ENV.iter().map(|(k, v)| (k.to_string(), Value::String(v.to_string()))).collect()
}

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

/// Why luneo doesn't take `[env]` entry `name` (None: it does). Setup shows it.
pub fn why_not(name: &str) -> Option<&'static str> {
    if !valid_name(name) {
        Some("Not a valid variable name; luneo skips it.")
    } else if OWNED.contains(&name) || name.starts_with("LUNEO_") {
        Some("The session sets this itself; luneo leaves it alone.")
    } else {
        None
    }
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

/// `[env]` (luneo's defaults merged with the user's `user`) as luneo applies it; `present`: the
/// name already has a value there (a default then doesn't replace it).
pub fn env(user: &Table, present: impl Fn(&str) -> bool) -> Vec<(String, String)> {
    let mut all = default_env();
    all.extend(user.iter().map(|(k, v)| (k.clone(), v.clone())));
    all.iter()
        .filter(|(k, _)| why_not(k).is_none() && (user.contains_key(*k) || !present(k)))
        .filter_map(|(k, v)| show(v).map(|v| (k.clone(), v)))
        .collect()
}

/// The variables the user set in `[env]` themselves (the ones that go to the user manager).
pub fn user_env(user: &Table) -> Vec<(String, String)> {
    env(user, |_| true).into_iter().filter(|(k, _)| user.contains_key(k)).collect()
}

/// `[[autostart]]` commands luneo-wm runs at its start (`enabled = false` skipped).
pub fn autostart(entries: &[Table]) -> Vec<String> {
    entries
        .iter()
        .filter(|e| e.get("enabled").and_then(Value::as_bool) != Some(false))
        .filter_map(|e| e.get("cmd").and_then(Value::as_str))
        .map(str::trim)
        .filter(|c| !c.is_empty())
        .map(String::from)
        .collect()
}

fn runtime_dir() -> Option<PathBuf> {
    std::env::var_os("XDG_RUNTIME_DIR").filter(|d| !d.is_empty()).map(PathBuf::from)
}

/// The names luneod exported to the user manager in this session, with their earlier values.
fn record_file() -> Option<PathBuf> {
    runtime_dir().map(|d| d.join("luneo-session-env"))
}

/// The user manager's environment when the luneo session owns it (see the module docs); None in
/// a guest, in a luneo-wm nested in another session, or when systemctl fails.
fn owned_manager_env() -> Option<String> {
    if crate::guest() {
        return None;
    }
    let ours = std::env::var_os("WAYLAND_DISPLAY")?;
    let out = crate::spawn::command("systemctl").args(["--user", "show-environment"]).stderr(std::process::Stdio::null()).output().ok()?;
    let env = String::from_utf8_lossy(&out.stdout).into_owned();
    (out.status.success() && manager_is_ours(&env, &ours.to_string_lossy())).then_some(env)
}

fn manager_is_ours(env: &str, display: &str) -> bool {
    let has = |l: &str| env.lines().any(|x| x == l);
    has(&format!("WAYLAND_DISPLAY={display}")) && has("LUNEO_WM=1")
}

/// `name`'s line in `systemctl --user show-environment` output: None absent, Some(value).
fn manager_value<'a>(env: &'a str, name: &str) -> Option<&'a str> {
    env.lines().find_map(|l| l.strip_prefix(name)?.strip_prefix('='))
}

/// One recorded name: its value before luneod exported it (None: it had none).
type Record = Vec<(String, Option<String>)>;

/// The record file: `# WAYLAND_DISPLAY=<display>` (whose session wrote it; luneo-session checks it
/// before restoring), then `K=earlier` or a bare `K` per line.
fn parse_record(text: &str) -> Record {
    text.lines()
        .filter(|l| !l.starts_with('#'))
        .map(|l| match l.split_once('=') {
            Some((k, v)) => (k.to_string(), Some(v.to_string())),
            None => (l.to_string(), None),
        })
        .filter(|(k, _)| valid_name(k))
        .collect()
}

fn format_record(display: &str, r: &Record) -> String {
    let mut s = format!("# WAYLAND_DISPLAY={display}\n");
    for (k, v) in r {
        s.push_str(&match v { Some(v) => format!("{k}={v}\n"), None => format!("{k}\n") });
    }
    s
}

/// What to do with the manager for `wanted` (the user's own `[env]` variables): the new
/// record, the names to put back (earlier value or none) and the variables to export. A name
/// whose earlier value systemd prints escaped (`$'…'`, newlines and the like) can't be restored by
/// `luneo-session` and stays untouched.
fn plan(manager: &str, record: Record, wanted: &[(String, String)]) -> (Record, Record, Vec<(String, String)>) {
    let (keep, restore): (Record, Record) = record.into_iter().partition(|(k, _)| wanted.iter().any(|(n, _)| n == k));
    let mut rec = keep;
    let mut export = Vec::new();
    for (k, v) in wanted {
        if !rec.iter().any(|(n, _)| n == k) {
            let earlier = manager_value(manager, k);
            if earlier.is_some_and(|e| e.starts_with("$'")) {
                eprintln!("luneod: session env: {k} left alone (its current value can't be restored later)");
                continue;
            }
            rec.push((k.clone(), earlier.map(String::from)));
        }
        export.push((k.clone(), v.clone()));
    }
    (rec, restore, export)
}

/// The command that gives `k` its earlier value back in the manager and D-Bus activation (none:
/// unset in the manager, empty in D-Bus activation, which has no unset). luneo-session's
/// teardown does the same.
fn restore_argv(k: &str, earlier: Option<&str>) -> Vec<String> {
    match earlier {
        Some(v) => vec!["dbus-update-activation-environment".into(), "--systemd".into(), format!("{k}={v}")],
        None => vec![
            "sh".into(),
            "-c".into(),
            "systemctl --user unset-environment \"$1\" && dbus-update-activation-environment \"$1=\"".into(),
            "sh".into(),
            k.into(),
        ],
    }
}

/// Qt's icon theme under the portal theme (its generic base theme has none): luneo's icon theme.
const QT_ICONS: &str = "QT_QPA_SYSTEM_ICON_THEME";

/// [`env`] plus [`QT_ICONS`] = `icons` (the user's `[env]` value or `false` wins, so does the session's).
fn env_with_icons(user: &Table, present: impl Fn(&str) -> bool, icons: Option<&str>) -> Vec<(String, String)> {
    let mut vars = env(user, &present);
    let icons = icons.filter(|t| !t.is_empty() && *t != "hicolor").unwrap_or("Adwaita");
    if !user.contains_key(QT_ICONS) && !present(QT_ICONS) {
        vars.push((QT_ICONS.into(), icons.into()));
    }
    vars
}

/// Applies `[env]` on luneo-wm: at start and after each config change.
pub fn apply(app: &mut App) {
    let vars = env_with_icons(&app.core.config.env, |k| std::env::var_os(k).is_some(), app.images.theme());
    let changed = match VARS.write() {
        Ok(mut v) if *v != vars => {
            *v = vars.clone();
            true
        }
        _ => false,
    };
    // First apply of this luneod too: the config may have changed while no luneod ran.
    static FIRST: std::sync::Once = std::sync::Once::new();
    let mut first = false;
    FIRST.call_once(|| first = true);
    if !(changed || first) {
        return;
    }
    let Some(manager) = owned_manager_env() else { return };
    export(app, &manager);
}

fn write_record(file: &std::path::Path, rec: &Record) -> bool {
    let display = std::env::var("WAYLAND_DISPLAY").unwrap_or_default();
    let res = if rec.is_empty() {
        std::fs::remove_file(file).or_else(|e| if e.kind() == std::io::ErrorKind::NotFound { Ok(()) } else { Err(e) })
    } else {
        std::fs::write(file, format_record(&display, rec))
    };
    res.map_err(|e| eprintln!("luneod: {}: {e}", file.display())).is_ok()
}

/// Exports the user's own `[env]` variables to the user manager and D-Bus activation and
/// restores names exported earlier and no longer set. The record is written first (it already
/// holds the names being restored); a restored name leaves it only once its restore succeeded.
fn export(app: &mut App, manager: &str) {
    let Some(file) = record_file() else { return };
    let record = parse_record(&std::fs::read_to_string(&file).unwrap_or_default());
    let wanted = user_env(&app.core.config.env);
    let (rec, restore, vars) = plan(manager, record, &wanted);
    let mut all = rec.clone();
    all.extend(restore.iter().cloned());
    if !write_record(&file, &all) {
        // Without the record nothing could be taken back: export nothing.
        return;
    }
    for (k, v) in restore {
        let argv = restore_argv(&k, v.as_deref());
        let f = file.clone();
        let done = Box::new(move |_: &mut App, code: Option<i32>| {
            if code != Some(0) {
                eprintln!("luneod: session env: restoring {k} failed; luneo-session tries again at logout");
                return;
            }
            let mut r = parse_record(&std::fs::read_to_string(&f).unwrap_or_default());
            r.retain(|(n, _)| *n != k);
            write_record(&f, &r);
        });
        if let Err(e) = crate::spawn::spawn(app, &argv, Some(done)) {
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

/// An autostart command in its own scope: uwsm's, else always a transient systemd scope (also
/// with `app_scopes = false`), so a luneod restart doesn't take it along. None without either.
fn autostart_argv(cmd: &str, uwsm: bool, systemd_run: bool) -> Option<Vec<String>> {
    if uwsm {
        Some(crate::spawn::session_argv(&["sh".into(), "-c".into(), cmd.into()]))
    } else if systemd_run {
        Some(["sh".into(), "-c".into(), crate::spawn::scoped(cmd, None, true)].to_vec())
    } else {
        None
    }
}

/// Runs the autostart commands once per luneo-wm start (call after [`apply`]); only in the
/// session that owns the user manager, never in a guest or a nested luneo-wm.
pub fn autostart_once(app: &mut App) {
    if crate::guest() {
        return;
    }
    let cmds = autostart(&app.core.config.autostart);
    if cmds.is_empty() || owned_manager_env().is_none() {
        return;
    }
    let Some((marker, id)) = instance() else {
        eprintln!("luneod: autostart: no Wayland socket to tell this session from the last; skipped");
        return;
    };
    if std::fs::read_to_string(&marker).is_ok_and(|s| s.trim() == id) {
        return;
    }
    let (uwsm, systemd_run) = (crate::spawn::uwsm(), crate::spawn::has("systemd-run"));
    if !uwsm && !systemd_run {
        eprintln!("luneod: autostart: neither uwsm nor systemd-run; skipped (a luneod restart would end the programs)");
        return;
    }
    if let Err(e) = std::fs::write(&marker, &id) {
        // Without the marker a luneod restart would start everything again.
        eprintln!("luneod: autostart: {}: {e}; skipped", marker.display());
        return;
    }
    for cmd in cmds {
        let Some(argv) = autostart_argv(&cmd, uwsm, systemd_run) else { continue };
        match crate::spawn::spawn(app, &argv, None) {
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
        let e = env(&Table::new(), |_| false);
        let get = |k: &str| e.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
        assert_eq!(get("QT_QPA_PLATFORM"), Some("wayland;xcb"));
        assert_eq!(get("XCURSOR_SIZE"), Some("24"));
        for k in ["XDG_CURRENT_DESKTOP", "XDG_SESSION_TYPE", "XDG_SESSION_DESKTOP", "HYPRCURSOR_SIZE"] {
            assert_eq!(get(k), None, "{k}");
        }
    }

    #[test]
    fn env_user_values_win_and_false_turns_off() {
        let e = env(&t("FOO = 'bar baz'\nGDK_SCALE = 2\nMOZ_ENABLE_WAYLAND = false\nXDG_SESSION_DESKTOP = 'mine'\nXDG_CURRENT_DESKTOP = 'X'\n'BAD NAME' = '1'\nPATH = '/x'\nLUNEO_GUEST = '1'\nDBUS_SESSION_BUS_ADDRESS = 'x'"), |_| true);
        let get = |k: &str| e.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
        assert_eq!(get("FOO"), Some("bar baz"));
        assert_eq!(get("GDK_SCALE"), Some("2"));
        assert_eq!(get("MOZ_ENABLE_WAYLAND"), None);
        assert_eq!(get("XDG_SESSION_DESKTOP"), Some("mine"));
        assert_eq!(get("XDG_CURRENT_DESKTOP"), None);
        assert_eq!(get("BAD NAME"), None);
        for k in ["PATH", "LUNEO_GUEST", "DBUS_SESSION_BUS_ADDRESS"] {
            assert_eq!(get(k), None, "{k}");
        }
        // A default doesn't replace a value the session has; with no value it fills the gap.
        assert_eq!(get("XCURSOR_SIZE"), None);
        assert_eq!(env(&Table::new(), |k| k != "XCURSOR_SIZE").iter().find(|(k, _)| k == "XCURSOR_SIZE").map(|(_, v)| v.as_str()), Some("24"));
    }

    #[test]
    fn qt_gets_the_portal_theme_and_luneos_icons() {
        let get = |e: &[(String, String)], k: &str| e.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
        let e = env_with_icons(&Table::new(), |_| false, Some("Papirus"));
        assert_eq!(get(&e, "QT_QPA_PLATFORMTHEME").as_deref(), Some("xdgdesktopportal"));
        assert_eq!(get(&e, "GTK_USE_PORTAL").as_deref(), Some("1"));
        assert_eq!(get(&env_with_icons(&t("GTK_USE_PORTAL = false"), |_| false, None), "GTK_USE_PORTAL"), None);
        assert_eq!(get(&e, QT_ICONS).as_deref(), Some("Papirus"));
        assert_eq!(get(&env_with_icons(&Table::new(), |_| false, Some("hicolor")), QT_ICONS).as_deref(), Some("Adwaita"));
        assert_eq!(get(&env_with_icons(&Table::new(), |_| false, None), QT_ICONS).as_deref(), Some("Adwaita"));
        assert_eq!(get(&env_with_icons(&t("QT_QPA_SYSTEM_ICON_THEME = false"), |_| false, Some("X")), QT_ICONS), None);
        assert_eq!(get(&env_with_icons(&t("QT_QPA_SYSTEM_ICON_THEME = 'Y'"), |_| false, Some("X")), QT_ICONS).as_deref(), Some("Y"));
        assert_eq!(get(&env_with_icons(&Table::new(), |k| k == QT_ICONS, Some("X")), QT_ICONS), None);
    }

    #[test]
    fn autostart_skips_off_and_empty() {
        assert!(autostart(&[]).is_empty());
        let a = t("[[a]]\ncmd = 'waybar'\n[[a]]\ncmd = 'x'\nenabled = false\n[[a]]\ncmd = '  '")["a"].as_array().unwrap().iter().map(|v| v.as_table().unwrap().clone()).collect::<Vec<_>>();
        let a = autostart(&a);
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
    fn plan_records_earlier_values_and_restores_dropped_names() {
        let mgr = "HOME=/home/user\nFOO=old\nODD=$'a\\nb'\nGONE=ours\n";
        let rec = parse_record("GONE\nKEEP=was\n");
        let wanted = vec![("FOO".to_string(), "new".to_string()), ("NEW".into(), "1".into()), ("KEEP".into(), "2".into()), ("ODD".into(), "x".into())];
        let (rec, restore, export) = plan(mgr, rec, &wanted);
        assert_eq!(parse_record(&format_record("wayland-1", &rec)), rec);
        assert_eq!(restore, vec![("GONE".to_string(), None)]);
        assert_eq!(rec, vec![("KEEP".to_string(), Some("was".to_string())), ("FOO".into(), Some("old".into())), ("NEW".into(), None)]);
        let names: Vec<&str> = export.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(names, ["FOO", "NEW", "KEEP"]);
    }

    #[test]
    fn only_user_set_names_go_to_the_manager() {
        let u = user_env(&t("FOO = 'x'\nPATH = '/x'\nMOZ_ENABLE_WAYLAND = '1'"));
        assert_eq!(u, vec![("FOO".to_string(), "x".to_string()), ("MOZ_ENABLE_WAYLAND".into(), "1".into())]);
        assert!(user_env(&Table::new()).is_empty());
    }

    #[test]
    fn restore_and_autostart_commands() {
        assert_eq!(restore_argv("A", Some("b c")), ["dbus-update-activation-environment", "--systemd", "A=b c"]);
        let u = restore_argv("A", None);
        assert_eq!(u.last().map(String::as_str), Some("A"));
        assert!(u[2].contains("unset-environment") && u[2].contains("\"$1=\""));
        assert_eq!(autostart_argv("x", false, false), None);
        let s = autostart_argv("x", false, true).unwrap();
        assert!(s[2].contains("--scope") || !crate::spawn::has("systemd-run"), "{s:?}");
    }

    #[test]
    fn why_not_explains() {
        assert!(why_not("PATH").is_some() && why_not("LUNEO_X").is_some() && why_not("A B").is_some());
        assert!(why_not("XDG_SESSION_DESKTOP").is_none() && why_not("FOO").is_none());
    }

    #[test]
    fn names() {
        assert!(valid_name("A_1") && valid_name("_x"));
        assert!(!valid_name("1A") && !valid_name("") && !valid_name("A-B") && !valid_name("A B"));
    }
}
