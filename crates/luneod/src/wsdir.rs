//! Workspaces bound to folders (B-159, SPEC 2026-12-16): a workspace with windows of a folder
//! takes that folder's name in `~` form ("~/projects/luneo", "~" for Home). Names that are no
//! folder stay possible (a workspace named by hand); a workspace without one has an empty name.
//!
//! The folder of a working directory: the root of its git repository (a worktree or submodule
//! belongs to its main repository), without git the folder right under ~/projects, else the
//! directory itself.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The workspace name of the home folder.
pub const HOME: &str = "~";

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").filter(|h| !h.is_empty()).map(PathBuf::from)
}

/// `p` in `~` form when it lies in the home folder.
pub fn tilde(p: &Path) -> String {
    tilde_in(p, home().as_deref())
}

fn tilde_in(p: &Path, home: Option<&Path>) -> String {
    match home.and_then(|h| p.strip_prefix(h).ok()) {
        Some(r) if r.as_os_str().is_empty() => HOME.into(),
        Some(r) => format!("~/{}", r.display()),
        None => p.display().to_string(),
    }
}

/// A folder name (`~…` or absolute) as a path.
pub fn expand(name: &str) -> PathBuf {
    match (name.strip_prefix('~'), home()) {
        (Some(r), Some(h)) => h.join(r.trim_start_matches('/')),
        _ => PathBuf::from(name),
    }
}

/// Whether a workspace name is a folder.
pub fn is_dir(name: &str) -> bool {
    name == HOME || name.starts_with("~/") || name.starts_with('/')
}

/// What a workspace is called on screen: a folder's last part ("Home" for ~), luneo-wm's
/// placeholder as nothing, any other name as it is.
pub fn label(name: &str) -> String {
    if name.starts_with('#') {
        return String::new();
    }
    if name == HOME {
        return "Home".into();
    }
    if is_dir(name) {
        return name.trim_end_matches('/').rsplit('/').next().unwrap_or(name).to_string();
    }
    name.to_string()
}

/// The main repository of the git checkout `dir` is in: the folder holding `.git`, for a
/// worktree or a submodule (`.git` is a file pointing into another `.git`) the folder of that one.
fn git_main(dir: &Path) -> Option<PathBuf> {
    for a in dir.ancestors() {
        let g = a.join(".git");
        if g.is_dir() {
            return Some(a.to_path_buf());
        }
        if g.is_file() {
            let text = std::fs::read_to_string(&g).ok()?;
            let gd = text.lines().find_map(|l| l.strip_prefix("gitdir:")).map(str::trim)?;
            let gd = a.join(gd);
            // …/main/.git/worktrees/x, …/super/.git/modules/sub: the part before the first .git.
            let mut main = PathBuf::new();
            for c in gd.components() {
                if c.as_os_str() == ".git" {
                    return Some(normal(&main));
                }
                main.push(c);
            }
            return Some(a.to_path_buf());
        }
    }
    None
}

/// `..` and `.` resolved by hand (no symlinks followed).
fn normal(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            c => out.push(c),
        }
    }
    out
}

/// The workspace folder of working directory `dir`.
pub fn root(dir: &Path) -> PathBuf {
    if let Some(g) = git_main(dir) {
        return g;
    }
    if let Some(h) = home()
        && let Ok(r) = dir.strip_prefix(h.join("projects"))
        && let Some(first) = r.components().next()
    {
        return h.join("projects").join(first);
    }
    dir.to_path_buf()
}

/// The workspace name a working directory found by luneo itself gives (terminal, agent, title,
/// open files): its folder in `~` form; None for the home folder and ~/projects themselves (a
/// shell's start, no statement about a project: the window stays on the active workspace).
pub fn auto(dir: &Path) -> Option<String> {
    let r = root(dir);
    let name = tilde(&r);
    (name != HOME && name != "~/projects" && r.parent().is_some()).then_some(name)
}

/// The folder a window title names ("main.rs - ~/projects/x/src", "/home/user/notes.md"): the
/// first path in it that exists (as written or cut back to an existing folder), in the home
/// folder or a git checkout.
pub fn of_title(title: &str) -> Option<PathBuf> {
    let h = home();
    let cut = |c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '(' | ')' | '[' | ']' | '<' | '>' | '|' | '—' | '–' | '•' | '·');
    for tok in title.split(cut) {
        let tok = tok.strip_prefix("file://").unwrap_or(tok);
        let tok = tok.trim_end_matches([':', ',', ';', '.', '!', '?']);
        // "user@host:~/x" (a shell's title): the path after the colon.
        let tok = match tok.find(":~/").or_else(|| tok.find(":/")) {
            Some(i) => &tok[i + 1..],
            None => tok,
        };
        if !(tok.starts_with("~/") || tok.starts_with('/')) || tok.len() < 3 {
            continue;
        }
        let mut p = expand(tok);
        while !p.exists() {
            if !p.pop() {
                break;
            }
        }
        let dir = if p.is_dir() { p } else { p.parent().map(Path::to_path_buf).unwrap_or_default() };
        let in_home = h.as_ref().is_some_and(|h| dir.starts_with(h) && dir != *h);
        if dir.parent().is_some() && (in_home || git_main(&dir).is_some()) {
            return Some(dir);
        }
    }
    None
}

/// The folder most of a process's open files in the home folder lie in (hidden folders such as
/// ~/.cache or ~/.config don't count: every program keeps its own things there).
pub fn of_open_files(pid: i64) -> Option<PathBuf> {
    let h = home()?;
    let rd = std::fs::read_dir(format!("/proc/{pid}/fd")).ok()?;
    let mut count: HashMap<PathBuf, usize> = HashMap::new();
    for e in rd.flatten().take(512) {
        let Ok(p) = std::fs::read_link(e.path()) else { continue };
        let Ok(rel) = p.strip_prefix(&h) else { continue };
        if rel.components().any(|c| c.as_os_str().to_string_lossy().starts_with('.')) || !p.is_file() {
            continue;
        }
        let Some(dir) = p.parent() else { continue };
        *count.entry(root(dir)).or_default() += 1;
    }
    count.into_iter().max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(&a.0))).map(|(d, _)| d)
}

/// `[[workspace.rule]]`: windows by app id (exact) and/or title (part of it) go to a folder's
/// workspace, the active workspace or Home. The first rule that matches wins, before luneo's own
/// guesses.
#[derive(Deserialize, Serialize, JsonSchema, Debug, Clone, PartialEq, Default)]
#[serde(default, deny_unknown_fields)]
pub struct Rule {
    /// The window's app id (Wayland) or class (X11), exactly.
    pub app: String,
    /// A part of the window's title.
    pub title: String,
    /// "~/…" or "/…" (a folder: its workspace), "focused", "home", or any other name (a workspace
    /// of that name, no folder).
    pub dir: String,
    /// The monitor a new workspace for it opens on (a connector like DP-2, or desc:make model
    /// serial) when that monitor is connected and has a free one.
    pub monitor: String,
    /// The layout a new workspace for it starts with (master, grid, dwindle, columns; empty:
    /// `[look] layout`).
    pub layout: String,
}

impl Rule {
    pub fn applies(&self, app_id: &str, title: &str) -> bool {
        (!self.app.is_empty() || !self.title.is_empty())
            && (self.app.is_empty() || self.app == app_id)
            && (self.title.is_empty() || title.contains(self.title.as_str()))
    }
}

/// Where a rule sends a window.
#[derive(Debug, PartialEq)]
pub enum Choice {
    /// The workspace of this folder name.
    Dir(String),
    /// Where luneo-wm put it (the active workspace).
    Focused,
}

/// The plain rule (app id only) of an app: its dir.
pub fn app_rule<'a>(rules: &'a [Rule], app_id: &str) -> Option<&'a str> {
    rules.iter().find(|r| r.app == app_id && r.title.is_empty() && !app_id.is_empty()).map(|r| r.dir.as_str())
}

/// The first rule that applies to this window.
pub fn rule_of<'a>(rules: &'a [Rule], app_id: &str, title: &str) -> Option<&'a Rule> {
    rules.iter().find(|r| r.applies(app_id, title))
}

/// Where the first rule for this window sends it.
pub fn rule(rules: &[Rule], app_id: &str, title: &str) -> Option<Choice> {
    let r = rules.iter().find(|r| r.applies(app_id, title))?;
    Some(match r.dir.trim() {
        "focused" | "" => Choice::Focused,
        "home" | "~" => Choice::Dir(HOME.into()),
        d if is_dir(d) => Choice::Dir(tilde(&root(&expand(d)))),
        d => Choice::Dir(d.to_string()),
    })
}

/// `[workspace]`: workspaces bound to folders.
#[derive(Deserialize, Serialize, JsonSchema, Debug, Clone, PartialEq, Default)]
#[serde(default, deny_unknown_fields)]
pub struct WorkspaceCfg {
    /// Which workspace a window opens on (`[[workspace.rule]]`), before luneo's own guesses (the
    /// terminal's folder, the agent's, a path in the title, open files, where it came from).
    pub rule: Vec<Rule>,
}

/// Old notes were kept under an island's project name ("luneo"); now under its folder: the key a
/// name moves to (`~/projects/<name>` when that folder exists).
pub fn migrated_key(name: &str) -> Option<String> {
    if name.is_empty() || name.starts_with('#') || is_dir(name) || name.contains('/') {
        return None;
    }
    let to = format!("~/projects/{name}");
    expand(&to).is_dir().then_some(to)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels() {
        assert_eq!(label("~/projects/luneo"), "luneo");
        assert_eq!(label("~"), "Home");
        assert_eq!(label("#4"), "");
        assert_eq!(label("/srv/data/"), "data");
        assert_eq!(label("Mail"), "Mail");
        assert!(is_dir("~/x") && is_dir("/x") && is_dir("~") && !is_dir("~x") && !is_dir("x"));
    }

    #[test]
    fn tilde_form() {
        let h = Path::new("/home/user");
        assert_eq!(tilde_in(Path::new("/home/user"), Some(h)), "~");
        assert_eq!(tilde_in(Path::new("/home/user/projects/a"), Some(h)), "~/projects/a");
        assert_eq!(tilde_in(Path::new("/home/username/a"), Some(h)), "/home/username/a");
        assert_eq!(tilde_in(Path::new("/srv"), None), "/srv");
    }

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("luneo-wsdir-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn git_roots_lead_to_the_main_repo() {
        let d = scratch("git");
        let main = d.join("main");
        std::fs::create_dir_all(main.join(".git/worktrees/wt")).unwrap();
        std::fs::create_dir_all(main.join("src/deep")).unwrap();
        assert_eq!(git_main(&main.join("src/deep")), Some(main.clone()));
        // A worktree elsewhere: its .git file points into main's .git.
        let wt = d.join("wt");
        std::fs::create_dir_all(wt.join("crates")).unwrap();
        std::fs::write(wt.join(".git"), format!("gitdir: {}\n", main.join(".git/worktrees/wt").display())).unwrap();
        assert_eq!(git_main(&wt.join("crates")), Some(main.clone()));
        // A submodule: relative gitdir into the superproject's .git/modules.
        let sub = main.join("vendor/lib");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(sub.join(".git"), "gitdir: ../../.git/modules/vendor/lib\n").unwrap();
        assert_eq!(git_main(&sub), Some(main.clone()));
        assert_eq!(root(&sub), main);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn rules_pick_the_first_match() {
        let rules = vec![
            Rule { app: "firefox".into(), title: String::new(), dir: "focused".into(), ..Default::default() },
            Rule { app: String::new(), title: "Notes".into(), dir: "home".into(), ..Default::default() },
            Rule { app: String::new(), title: String::new(), dir: "~/x".into(), ..Default::default() },
        ];
        assert_eq!(rule(&rules, "firefox", "Notes"), Some(Choice::Focused));
        assert_eq!(rule(&rules, "kitty", "My Notes"), Some(Choice::Dir("~".into())));
        // A rule matching nothing (no app, no title) never applies.
        assert_eq!(rule(&rules, "kitty", "shell"), None);
    }

    #[test]
    fn titles_name_folders() {
        let d = scratch("title");
        std::fs::create_dir_all(d.join(".git")).unwrap();
        std::fs::create_dir_all(d.join("src")).unwrap();
        std::fs::write(d.join("src/a.rs"), "").unwrap();
        let t = format!("a.rs - {}/src/a.rs - Editor", d.display());
        assert_eq!(of_title(&t), Some(d.join("src")));
        let t = format!("user@host:{}/src/gone/x", d.display());
        assert_eq!(of_title(&t), Some(d.join("src")));
        assert_eq!(of_title("Mozilla Firefox"), None);
        assert_eq!(of_title("/ (root)"), None);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn home_and_projects_are_no_statement() {
        if let Some(h) = home() {
            assert_eq!(auto(&h), None);
        }
        assert_eq!(auto(Path::new("/")), None);
    }
}
