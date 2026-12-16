//! GTK's `settings.ini` (gtk-3.0 and gtk-4.0): the theme for GTK apps that don't read gsettings.
//! GTK on X11/XWayland takes its settings from XSETTINGS, else from settings.ini, so without it
//! such apps (Chrome's in-process GTK file dialog) fall back to light Adwaita: dark text on the
//! dark window backgrounds of luneo's gtk.css. The same holds on Wayland: gsettings'
//! `gtk-theme` 'Adwaita-dark' names a theme from gnome-themes-extra, which isn't installed, so
//! GTK 3 falls back to light Adwaita there too; only `gtk-application-prefer-dark-theme` (no
//! gsettings key of its own) makes it dark. luneod sets `gtk-theme-name=Adwaita` (built into
//! GTK) and `gtk-application-prefer-dark-theme` in `[Settings]`, each below `MARKER` (`luneo uninstall`
//! drops marked lines, or puts back the oldest `settings.ini.luneo-bak-*`). An existing file is
//! backed up once, before luneo's first change.

use std::path::Path;

/// The line above each key luneod manages (restore.rs `INI_MARKER`).
pub const MARKER: &str = "# luneo's colours (luneo uninstall removes this line)";

/// Writes both settings.ini files for a dark or light theme; returns what was written.
pub fn sync(config_home: &Path, dark: bool) -> (Vec<String>, Vec<String>) {
    let keys = [
        ("gtk-theme-name", "Adwaita"),
        ("gtk-application-prefer-dark-theme", if dark { "true" } else { "false" }),
    ];
    let (mut written, mut errors) = (Vec::new(), Vec::new());
    for v in ["3.0", "4.0"] {
        let path = config_home.join(format!("gtk-{v}/settings.ini"));
        let cur = std::fs::read_to_string(&path).ok();
        let next = set_keys(cur.as_deref().unwrap_or(""), &keys);
        if cur.as_deref() == Some(next.as_str()) {
            continue;
        }
        match write(&path, cur.is_some(), &next) {
            Ok(()) => written.push(format!("gtk-{v}/settings.ini")),
            Err(e) => errors.push(format!("{}: {e}", path.display())),
        }
    }
    (written, errors)
}

fn write(path: &Path, exists: bool, text: &str) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    if exists && !has_backup(path) {
        let bak = format!("{}.luneo-bak-{}", path.display(), crate::config::bak_stamp());
        std::fs::copy(path, &bak).map_err(|e| format!("{bak}: {e}"))?;
    }
    let real = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    std::fs::write(&real, text).map_err(|e| e.to_string())
}

fn has_backup(path: &Path) -> bool {
    let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else { return false };
    let prefix = format!("{}.luneo-bak-", name.to_string_lossy());
    std::fs::read_dir(dir).is_ok_and(|rd| rd.flatten().any(|e| e.file_name().to_string_lossy().starts_with(&prefix)))
}

/// `text` with `keys` set in its `[Settings]` section (added when missing), each below `MARKER`.
pub fn set_keys(text: &str, keys: &[(&str, &str)]) -> String {
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    let section = |l: &str| l.trim().starts_with('[');
    let start = match lines.iter().position(|l| l.trim() == "[Settings]") {
        Some(i) => i + 1,
        None => {
            if lines.last().is_some_and(|l| !l.trim().is_empty()) {
                lines.push(String::new());
            }
            lines.push("[Settings]".into());
            lines.len()
        }
    };
    for (k, v) in keys {
        let end = lines[start..].iter().position(|l| section(l)).map_or(lines.len(), |i| start + i);
        let line = format!("{k}={v}");
        let found = lines[start..end].iter().position(|l| l.split_once('=').is_some_and(|(a, _)| a.trim() == *k));
        match found.map(|i| start + i) {
            Some(i) => {
                lines[i] = line;
                if i == 0 || lines[i - 1].trim() != MARKER {
                    lines.insert(i, MARKER.into());
                }
            }
            None => {
                // After the section's last non-empty line.
                let at = (start..end).rev().find(|&i| !lines[i].trim().is_empty()).map_or(start, |i| i + 1);
                lines.insert(at, line);
                lines.insert(at, MARKER.into());
            }
        }
    }
    let mut out = lines.join("\n");
    out.push('\n');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEYS: [(&str, &str); 2] = [("gtk-theme-name", "Adwaita"), ("gtk-application-prefer-dark-theme", "true")];

    #[test]
    fn new_file() {
        let t = set_keys("", &KEYS);
        assert_eq!(t, format!("[Settings]\n{MARKER}\ngtk-theme-name=Adwaita\n{MARKER}\ngtk-application-prefer-dark-theme=true\n"));
        assert_eq!(set_keys(&t, &KEYS), t, "stable");
    }

    #[test]
    fn keeps_user_keys_and_other_sections() {
        let t = set_keys("[Settings]\ngtk-icon-theme-name=Papirus\ngtk-theme-name = Arc\n\n[Other]\nx=1\n", &KEYS);
        assert_eq!(
            t,
            format!(
                "[Settings]\ngtk-icon-theme-name=Papirus\n{MARKER}\ngtk-theme-name=Adwaita\n{MARKER}\n\
                 gtk-application-prefer-dark-theme=true\n\n[Other]\nx=1\n"
            )
        );
        let light = set_keys(&t, &[("gtk-theme-name", "Adwaita"), ("gtk-application-prefer-dark-theme", "false")]);
        assert_eq!(light.matches(MARKER).count(), 2);
        assert!(light.contains("gtk-theme-name=Adwaita\n") && light.contains("prefer-dark-theme=false\n"));
    }

    #[test]
    fn no_settings_section() {
        let t = set_keys("[Other]\nx=1", &KEYS);
        assert!(t.starts_with("[Other]\nx=1\n\n[Settings]\n"), "{t}");
    }
}
