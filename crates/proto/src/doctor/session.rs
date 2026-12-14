//! The luneo session's files (W8): login manager entry, portal backend, luneo-wm's user units. They come
//! with the package, or from `scripts/install-user.sh`, which installs luneo-wm to ~/.local/bin and stages
//! the root-owned files in ~/.local/share/luneo/system for the user to copy with sudo.

use std::path::{Path, PathBuf};

use super::Level;

/// Where the checks look; `root` prefixes /usr and /etc (tests).
pub struct Dirs {
    pub home: PathBuf,
    /// `$XDG_CONFIG_HOME` or ~/.config.
    pub config: PathBuf,
    pub root: PathBuf,
}

impl Dirs {
    pub fn from_env() -> Dirs {
        let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
        let config = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or_else(|| home.join(".config"));
        Dirs { home, config, root: PathBuf::from("/") }
    }

    fn sys(&self, p: &str) -> PathBuf {
        self.root.join(p.trim_start_matches('/'))
    }

    /// A program a unit or entry starts: under home as it is, else below `root`.
    fn program(&self, p: &Path) -> bool {
        if p.starts_with(&self.home) { p.is_file() } else { self.sys(&p.to_string_lossy()).is_file() }
    }
}

pub struct Row {
    pub id: &'static str,
    pub label: &'static str,
    pub what: &'static str,
    pub level: Level,
    pub detail: String,
}

const STAGED: &str = ".local/share/luneo/system";
const UNINSTALL: &str = "scripts/install-user.sh --uninstall-wm";

/// `p` as one shell word (single quotes where needed), for lines to copy into a terminal.
fn sh(p: &str) -> String {
    if !p.is_empty() && p.bytes().all(|b| b.is_ascii_alphanumeric() || b"/._-+:,@%=".contains(&b)) {
        p.to_string()
    } else {
        format!("'{}'", p.replace('\'', "'\\''"))
    }
}

/// The first absolute path of `key=` in a desktop entry or unit (`Exec=`, `ExecStart=-/usr/bin/x --flag`).
fn exec_path(text: &str, key: &str) -> Option<PathBuf> {
    let v = text.lines().find_map(|l| l.trim().strip_prefix(key)?.strip_prefix('='))?;
    let v = v.trim().trim_start_matches(['-', '@', ':', '+', '!']);
    // `"/home/a b/.local/bin/luneo-wm" --session` (install-user.sh quotes a home with spaces).
    let word = match v.strip_prefix('"') {
        Some(q) => q.split('"').next()?,
        None => v.split_whitespace().next()?,
    };
    word.starts_with('/').then(|| PathBuf::from(word))
}

/// One row for root-owned files (`staged` relative to ~/.local/share/luneo/system, `system` absolute).
/// `local`: luneo-wm runs from ~/.local/bin, so the staged copies are what belongs there.
fn system_row(d: &Dirs, local: bool, files: &[(&str, &str)]) -> (Level, String) {
    let mut fix = Vec::new();
    let mut gone = Vec::new();
    for (staged, system) in files {
        let at = d.sys(system);
        let ours = d.home.join(STAGED).join(staged);
        let text = std::fs::read(&at).ok();
        // An entry that starts a program which isn't there (luneo-wm removed from ~/.local/bin).
        if let Some(p) = text.as_deref().and_then(|t| exec_path(&String::from_utf8_lossy(t), "Exec")).filter(|p| !d.program(p)) {
            gone.push(format!("{system} starts {}, which is gone", p.display()));
        }
        let differs = match (&text, std::fs::read(&ours).ok()) {
            (None, _) => true,
            (Some(t), Some(o)) if local => *t != o,
            _ => false,
        };
        if differs {
            fix.push(if local && ours.is_file() { format!("sudo install -Dm644 {} {}", sh(&ours.to_string_lossy()), sh(system)) } else { system.to_string() });
        }
    }
    if fix.is_empty() && gone.is_empty() {
        let names: Vec<&str> = files.iter().map(|(_, s)| *s).collect();
        return (Level::Ok, names.join(", "));
    }
    let mut parts = gone;
    if !fix.is_empty() {
        if fix.iter().all(|f| f.starts_with("sudo ")) {
            parts.push(format!("missing or outdated: {}", fix.join("; ")));
        } else if local {
            parts.push(format!("missing: {} (scripts/install-user.sh stages them and prints the sudo lines)", fix.join(", ")));
        } else {
            parts.push(format!("missing: {} (the package installs them)", fix.join(", ")));
        }
    }
    (Level::Missing, parts.join("; "))
}

/// The unit `name` as systemd --user finds it first: ~/.config, /etc, /usr/lib.
fn user_unit(d: &Dirs, name: &str) -> Option<PathBuf> {
    [d.config.join("systemd/user"), d.sys("etc/systemd/user"), d.sys("usr/lib/systemd/user")].into_iter().map(|p| p.join(name)).find(|p| p.is_file())
}

/// Rows of the luneo session; none where luneo-wm isn't installed at all. `in_use`: the luneo session runs
/// or ran before; until then its files are optional (a Hyprland-only user isn't told something is missing).
pub fn checks(d: &Dirs, wm_on_path: bool, in_use: impl FnOnce() -> bool) -> Vec<Row> {
    let local = d.home.join(".local/bin/luneo-wm").is_file();
    let packaged = d.sys("usr/bin/luneo-wm").is_file();
    let home_unit = d.config.join("systemd/user/luneo-wm.service");
    if !local && !packaged && !wm_on_path && !home_unit.is_file() {
        return Vec::new();
    }
    let mut v = Vec::new();
    let mut row = |id, label, what, (level, detail): (Level, String)| v.push(Row { id, label, what, level, detail });

    // Where the package has luneo-wm, the session files are the package's: never a hint to overwrite them.
    let staged_ours = local && !packaged;
    if local && packaged {
        row("wm-twice", "luneo-wm installed twice", "the package and ~/.local/bin (install-user.sh) both have it", (
            Level::Warn,
            format!("~/.local/bin/luneo-wm and its user units shadow the package's: {UNINSTALL}, then the sudo rm it prints"),
        ));
    }
    row("wm-session-entry", "Login entry", "'luneo' in the login manager (wayland-sessions/luneo.desktop)", system_row(d, staged_ours, &[(
        "wayland-sessions/luneo.desktop",
        "/usr/share/wayland-sessions/luneo.desktop",
    )]));
    row("wm-portal", "Portal backend", "screen sharing and screenshots for apps in the luneo session", system_row(d, staged_ours, &[
        ("xdg-desktop-portal/portals/luneo.portal", "/usr/share/xdg-desktop-portal/portals/luneo.portal"),
        ("xdg-desktop-portal/luneo-portals.conf", "/usr/share/xdg-desktop-portal/luneo-portals.conf"),
    ]));

    let units = match (user_unit(d, "luneo-wm.service"), user_unit(d, "luneo-wm-shutdown.target")) {
        (Some(s), Some(_)) => {
            let exec = std::fs::read_to_string(&s).ok().and_then(|t| exec_path(&t, "ExecStart"));
            match exec {
                Some(p) if !d.program(&p) => {
                    let how = if s.starts_with(&d.config) { format!("left over in {}: {UNINSTALL}", s.parent().map_or(String::new(), |p| p.display().to_string())) } else { "reinstall luneo".into() };
                    (Level::Missing, format!("{} starts {}, which is gone; {how}", s.display(), p.display()))
                }
                _ => (Level::Ok, s.display().to_string()),
            }
        }
        _ => (Level::Missing, "luneo-wm.service or luneo-wm-shutdown.target missing: scripts/install-user.sh installs them (or the package)".into()),
    };
    row("wm-units", "luneo-wm service", "luneo-session starts luneo-wm as a user service", units);
    if v.iter().any(|r| r.level == Level::Missing) && !in_use() {
        for r in v.iter_mut().filter(|r| r.level == Level::Missing) {
            r.level = Level::Optional;
        }
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Tmp(PathBuf);
    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    fn tmp(name: &str) -> (Tmp, Dirs) {
        let p = std::env::temp_dir().join(format!("luneo-doctor-session-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        let home = p.join("home/user");
        let d = Dirs { config: home.join(".config"), home, root: p.join("root") };
        (Tmp(p), d)
    }
    fn write(p: &Path, text: &str) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }
    fn level(rows: &[Row], id: &str) -> (Level, String) {
        rows.iter().find(|r| r.id == id).map(|r| (r.level, r.detail.clone())).unwrap_or((Level::Optional, "absent".into()))
    }

    #[test]
    fn nothing_without_luneo_wm() {
        let (_t, d) = tmp("none");
        assert!(checks(&d, false, || true).is_empty());
    }

    #[test]
    fn install_user_then_sudo_then_uninstall() {
        let (_t, d) = tmp("local");
        let bin = d.home.join(".local/bin");
        // What install-user.sh writes.
        write(&bin.join("luneo-wm"), "");
        write(&bin.join("luneo-session"), "");
        let entry = format!("[Desktop Entry]\nExec={}/luneo-session\nTryExec={}/luneo-wm\n", bin.display(), bin.display());
        let staged = d.home.join(STAGED);
        write(&staged.join("wayland-sessions/luneo.desktop"), &entry);
        write(&staged.join("xdg-desktop-portal/portals/luneo.portal"), "[portal]\n");
        write(&staged.join("xdg-desktop-portal/luneo-portals.conf"), "[preferred]\n");
        let units = d.config.join("systemd/user");
        write(&units.join("luneo-wm.service"), &format!("[Service]\nExecStart={}/luneo-wm --session\n", bin.display()));
        write(&units.join("luneo-wm-shutdown.target"), "[Unit]\n");

        let rows = checks(&d, false, || true);
        let (l, detail) = level(&rows, "wm-session-entry");
        assert_eq!(l, Level::Missing);
        assert_eq!(detail, format!("missing or outdated: sudo install -Dm644 {} /usr/share/wayland-sessions/luneo.desktop", staged.join("wayland-sessions/luneo.desktop").display()));
        assert!(level(&rows, "wm-portal").1.matches("sudo install -Dm644").count() == 2);
        assert_eq!(level(&rows, "wm-units").0, Level::Ok);
        assert_eq!(level(&rows, "wm-twice").1, "absent");

        // KC ran the sudo lines.
        write(&d.sys("usr/share/wayland-sessions/luneo.desktop"), &entry);
        write(&d.sys("usr/share/xdg-desktop-portal/portals/luneo.portal"), "[portal]\n");
        write(&d.sys("usr/share/xdg-desktop-portal/luneo-portals.conf"), "[preferred]\n");
        let rows = checks(&d, false, || true);
        assert!(rows.iter().all(|r| r.level == Level::Ok), "{:?}", rows.iter().map(|r| &r.detail).collect::<Vec<_>>());

        // A newer install-user.sh staged another entry: outdated.
        write(&staged.join("wayland-sessions/luneo.desktop"), &format!("{entry}Comment=new\n"));
        assert_eq!(level(&checks(&d, false, || true), "wm-session-entry").0, Level::Missing);

        // Binary and staged files removed, unit and system entry left: both point at nothing.
        std::fs::remove_file(bin.join("luneo-wm")).unwrap();
        std::fs::remove_dir_all(&staged).unwrap();
        std::fs::remove_file(bin.join("luneo-session")).unwrap();
        let rows = checks(&d, false, || true);
        let (l, detail) = level(&rows, "wm-units");
        assert_eq!(l, Level::Missing);
        assert!(detail.contains("which is gone") && detail.contains(UNINSTALL), "{detail}");
        let (l, detail) = level(&rows, "wm-session-entry");
        assert_eq!(l, Level::Missing);
        assert!(detail.contains("luneo-session, which is gone"), "{detail}");
    }

    #[test]
    fn package_and_home_copy() {
        let (_t, d) = tmp("both");
        write(&d.sys("usr/bin/luneo-wm"), "");
        write(&d.sys("usr/bin/luneo-session"), "");
        write(&d.sys("usr/share/wayland-sessions/luneo.desktop"), "Exec=luneo-session\nTryExec=luneo-wm\n");
        write(&d.sys("usr/lib/systemd/user/luneo-wm.service"), "ExecStart=/usr/bin/luneo-wm --session\n");
        write(&d.sys("usr/lib/systemd/user/luneo-wm-shutdown.target"), "");
        let rows = checks(&d, true, || true);
        assert_eq!(level(&rows, "wm-session-entry").0, Level::Ok);
        assert_eq!(level(&rows, "wm-units"), (Level::Ok, d.sys("usr/lib/systemd/user/luneo-wm.service").display().to_string()));
        let (l, detail) = level(&rows, "wm-portal");
        assert_eq!(l, Level::Missing);
        assert!(detail.ends_with("(the package installs them)"), "{detail}");

        write(&d.home.join(".local/bin/luneo-wm"), "");
        // install-user.sh staged its own entry too: the package's file is still the one that counts.
        write(&d.home.join(STAGED).join("wayland-sessions/luneo.desktop"), "Exec=/home/user/.local/bin/luneo-session\n");
        let rows = checks(&d, true, || true);
        assert_eq!(level(&rows, "wm-twice").0, Level::Warn);
        assert_eq!(level(&rows, "wm-session-entry").0, Level::Ok);
        assert!(!level(&rows, "wm-portal").1.contains("sudo"));
    }

    #[test]
    fn optional_until_used() {
        let (_t, d) = tmp("unused");
        write(&d.home.join(".local/bin/luneo-wm"), "");
        let rows = checks(&d, false, || false);
        assert_eq!(rows.len(), 3);
        assert!(rows.iter().all(|r| r.level == Level::Optional));
        // Nothing missing: whether it ran isn't even asked.
        let (_t2, d2) = tmp("unused-pkg");
        write(&d2.sys("usr/bin/luneo-wm"), "");
        write(&d2.home.join(".local/bin/luneo-wm"), "");
        let rows = checks(&d2, false, || false);
        assert_eq!(level(&rows, "wm-twice").0, Level::Warn);
    }

    #[test]
    fn quoting() {
        assert_eq!(sh("/home/user/.local/share/luneo/system/x.desktop"), "/home/user/.local/share/luneo/system/x.desktop");
        assert_eq!(sh("/home/a b/it's"), "'/home/a b/it'\\''s'");
    }

    #[test]
    fn exec_paths() {
        assert_eq!(exec_path("[Service]\nExecStart=-/usr/bin/luneo-wm --session\n", "ExecStart"), Some(PathBuf::from("/usr/bin/luneo-wm")));
        assert_eq!(exec_path("Exec=luneo-session\n", "Exec"), None);
        assert_eq!(exec_path("ExecStart=\"/home/a b/luneo-wm\" --session\n", "ExecStart"), Some(PathBuf::from("/home/a b/luneo-wm")));
        // TryExec= isn't Exec=.
        assert_eq!(exec_path("TryExec=/x/luneo-wm\nExec=/y/luneo-session\n", "Exec"), Some(PathBuf::from("/y/luneo-session")));
    }
}
