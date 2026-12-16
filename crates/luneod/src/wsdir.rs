//! Folder names (B-159, SPEC 2026-12-16): a workspace bound to a folder by hand (workspace.dir)
//! has that folder's name in `~` form ("~/projects/luneo", "~" for Home). luneo places no window
//! by its folder any more (R2, KC 2026-12-16); other names stay possible, a workspace without one
//! has an empty name.
//!
//! The folder of a working directory: the root of its git repository (a worktree or submodule
//! belongs to its main repository), without git the folder right under ~/projects, else the
//! directory itself.

use std::path::{Path, PathBuf};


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
}
