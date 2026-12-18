//! Desktop entries for the palette: `applications/` under `$XDG_DATA_HOME` and
//! `$XDG_DATA_DIRS` (earlier dirs win for the same desktop id). The index is rebuilt only when
//! a directory's mtime changed since the last palette open.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[derive(Clone, Debug)]
pub struct Entry {
    /// Desktop file id, e.g. `org.gnome.Nautilus.desktop`.
    pub id: String,
    pub name: String,
    pub generic: String,
    pub comment: String,
    pub keywords: String,
    pub exec: String,
    /// Icon name or path (`Icon=`).
    pub icon: String,
    /// `StartupWMClass=`, to match windows.
    pub wm_class: String,
    /// Desktop actions: (id, name).
    pub actions: Vec<(String, String)>,
    /// `Categories=` has TerminalEmulator: Enter opens a new window rather than focusing one.
    pub terminal: bool,
    /// `MimeType=`: the file types it opens (B-121).
    pub mimes: Vec<String>,
    /// `Terminal=true`: runs inside a terminal.
    pub term_app: bool,
    /// `Categories=` has Game (Moonlight's app list, B-183).
    pub game: bool,
}

#[derive(Default)]
pub struct Index {
    pub apps: Vec<Entry>,
    stamp: Vec<(PathBuf, Option<SystemTime>)>,
}

fn data_dirs() -> Vec<PathBuf> {
    let mut v = Vec::new();
    match std::env::var_os("XDG_DATA_HOME") {
        Some(d) if !d.is_empty() => v.push(PathBuf::from(d)),
        _ => {
            if let Some(h) = std::env::var_os("HOME") {
                v.push(PathBuf::from(h).join(".local/share"));
            }
        }
    }
    let dirs = std::env::var("XDG_DATA_DIRS").ok().filter(|s| !s.is_empty()).unwrap_or("/usr/local/share:/usr/share".into());
    v.extend(dirs.split(':').filter(|s| !s.is_empty()).map(PathBuf::from));
    let mut seen = Vec::new();
    v.into_iter().map(|d| d.join("applications")).filter(|d| !seen.contains(d) && { seen.push(d.clone()); true }).collect()
}

/// Directories to stamp: each applications dir and its direct subdirectories.
fn stamp_dirs(roots: &[PathBuf]) -> Vec<PathBuf> {
    let mut v = Vec::new();
    for r in roots {
        v.push(r.clone());
        if let Ok(rd) = std::fs::read_dir(r) {
            v.extend(rd.flatten().map(|e| e.path()).filter(|p| p.is_dir()));
        }
    }
    v
}

fn mtime(p: &Path) -> Option<SystemTime> {
    std::fs::metadata(p).and_then(|m| m.modified()).ok()
}

impl Index {
    /// Rebuilds if anything changed. Returns whether it did.
    pub fn refresh(&mut self) -> bool {
        let roots = data_dirs();
        let stamp: Vec<_> = stamp_dirs(&roots).into_iter().map(|d| { let m = mtime(&d); (d, m) }).collect();
        if stamp == self.stamp && !self.apps.is_empty() {
            return false;
        }
        self.stamp = stamp;
        self.apps = scan(&roots);
        true
    }

    pub fn get(&self, id: &str) -> Option<&Entry> {
        self.apps.iter().find(|a| a.id == id)
    }

    /// The app a window class (or notification app id / name) belongs to: desktop id,
    /// StartupWMClass, the id's last dotted part, or the name.
    pub fn for_class(&self, class: &str) -> Option<&Entry> {
        if class.is_empty() {
            return None;
        }
        let c = class.to_lowercase();
        let c = c.strip_suffix(".desktop").unwrap_or(&c);
        let id_of = |a: &Entry| a.id.trim_end_matches(".desktop").to_lowercase();
        self.apps
            .iter()
            .find(|a| id_of(a) == c)
            .or_else(|| self.apps.iter().find(|a| a.wm_class.eq_ignore_ascii_case(c)))
            .or_else(|| self.apps.iter().find(|a| id_of(a).rsplit('.').next() == Some(c)))
            .or_else(|| self.apps.iter().find(|a| a.name.eq_ignore_ascii_case(c)))
    }
}

fn scan(roots: &[PathBuf]) -> Vec<Entry> {
    let desktops: Vec<String> = std::env::var("XDG_CURRENT_DESKTOP")
        .unwrap_or_default()
        .split(':')
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase)
        .collect();
    let mut ids: Vec<String> = Vec::new();
    let mut out = Vec::new();
    for root in roots {
        let mut files = Vec::new();
        collect(root, root, &mut files);
        files.sort();
        for (id, path) in files {
            if ids.contains(&id) {
                continue; // shadowed by an earlier dir (also when hidden there)
            }
            ids.push(id.clone());
            let Ok(text) = std::fs::read_to_string(&path) else { continue };
            if let Some(e) = parse(&id, &text, &desktops) {
                out.push(e);
            }
        }
    }
    out.sort_by_key(|a| a.name.to_lowercase());
    out
}

fn collect(root: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            collect(root, &p, out);
        } else if p.extension().is_some_and(|x| x == "desktop")
            && let Ok(rel) = p.strip_prefix(root)
        {
            out.push((rel.to_string_lossy().replace('/', "-"), p));
        }
    }
}

/// Parses one desktop file; None when it should not be shown.
pub fn parse(id: &str, text: &str, desktops: &[String]) -> Option<Entry> {
    let mut section = String::new();
    let mut e = Entry {
        id: id.into(),
        name: String::new(),
        generic: String::new(),
        comment: String::new(),
        keywords: String::new(),
        exec: String::new(),
        icon: String::new(),
        wm_class: String::new(),
        terminal: false,
        actions: Vec::new(),
        mimes: Vec::new(),
        term_app: false,
        game: false,
    };
    let (mut kind, mut hidden, mut only, mut not) = (String::new(), false, None::<String>, None::<String>);
    let mut action_ids: Vec<String> = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            section = line[1..line.len() - 1].to_string();
            continue;
        }
        let Some((k, v)) = line.split_once('=') else { continue };
        let (k, v) = (k.trim(), v.trim());
        if section == "Desktop Entry" {
            match k {
                "Type" => kind = v.into(),
                "Name" => e.name = v.into(),
                "GenericName" => e.generic = v.into(),
                "Comment" => e.comment = v.into(),
                "Keywords" => e.keywords = v.replace(';', " ").trim().into(),
                "Exec" => e.exec = v.into(),
                "Icon" => e.icon = v.into(),
                "StartupWMClass" => e.wm_class = v.into(),
                "MimeType" => e.mimes = v.split(';').map(str::trim).filter(|s| !s.is_empty()).map(String::from).collect(),
                "Terminal" => e.term_app = v == "true",
                "Categories" => {
                    e.terminal = v.split(';').any(|c| c == "TerminalEmulator");
                    e.game = v.split(';').any(|c| c == "Game");
                }
                "NoDisplay" | "Hidden" if v == "true" => hidden = true,
                "OnlyShowIn" => only = Some(v.to_lowercase()),
                "NotShowIn" => not = Some(v.to_lowercase()),
                "Actions" => action_ids = v.split(';').filter(|s| !s.is_empty()).map(String::from).collect(),
                _ => {}
            }
        } else if let Some(a) = section.strip_prefix("Desktop Action ")
            && k == "Name"
            && action_ids.iter().any(|x| x == a)
        {
            e.actions.push((a.to_string(), v.to_string()));
        }
    }
    let shown_in = |list: &str| list.split(';').any(|d| desktops.iter().any(|x| x == d));
    if kind != "Application" || hidden || e.name.is_empty() || e.exec.is_empty() {
        return None;
    }
    if only.as_deref().is_some_and(|l| !shown_in(l)) || not.as_deref().is_some_and(shown_in) {
        return None;
    }
    Some(e)
}

/// Exec line without field codes (%f, %U …), for starting without uwsm.
pub fn exec_line(exec: &str) -> String {
    let mut out = String::new();
    let mut it = exec.chars().peekable();
    while let Some(c) = it.next() {
        if c == '%' {
            if it.next() == Some('%') {
                out.push('%');
            }
        } else {
            out.push(c);
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = "[Desktop Entry]\nType=Application\nName=Firefox\nName[de]=Feuerfuchs\nGenericName=Web Browser\nKeywords=web;internet;\nExec=firefox %u\nActions=new-window;private;\n\n[Desktop Action private]\nName=New Private Window\nExec=firefox --private-window %u\n[Desktop Action new-window]\nName=New Window\n";

    #[test]
    fn parses_entry_and_actions() {
        let e = parse("firefox.desktop", FILE, &["hyprland".into()]).unwrap();
        assert_eq!(e.name, "Firefox");
        assert_eq!(e.keywords, "web internet");
        assert_eq!(e.actions, vec![("private".into(), "New Private Window".into()), ("new-window".into(), "New Window".into())]);
        assert_eq!(exec_line(&e.exec), "firefox");
    }

    #[test]
    fn hides_entries() {
        let f = FILE.replace("Type=Application", "Type=Application\nNoDisplay=true");
        assert!(parse("x.desktop", &f, &[]).is_none());
        let f = FILE.replace("Type=Application", "Type=Application\nOnlyShowIn=GNOME;");
        assert!(parse("x.desktop", &f, &["hyprland".into()]).is_none());
        let f = FILE.replace("Type=Application", "Type=Application\nNotShowIn=Hyprland;");
        assert!(parse("x.desktop", &f, &["hyprland".into()]).is_none());
    }
}
