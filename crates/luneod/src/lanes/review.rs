//! What a lane changed (B-196 step 3), shown when it is done: in a git repository the commits
//! since the lane started (its `base`, HEAD at the first start) and the diff against it
//! (committed and not, new files counted); elsewhere the files changed since the lane was made.
//! Worked out off the event loop, once per result.

use std::path::{Path, PathBuf};
use std::process::Stdio;

use crate::app::App;

/// Git's empty tree: the base of a repository that had no commit when the lane started.
const EMPTY_TREE: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";
const SHOW: usize = 6;

#[derive(Clone, Debug, Default)]
pub struct Review {
    pub git: bool,
    /// Newest first (one line each), at most [`SHOW`]; `commits_n` counts all.
    pub commits: Vec<String>,
    pub commits_n: usize,
    /// Changed files (paths relative to the folder), at most [`SHOW`]; `files_n` counts all.
    pub files: Vec<String>,
    pub files_n: usize,
    pub added: u64,
    pub removed: u64,
}

impl Review {
    /// "3 commits · 5 files, +120 −8" / "4 files changed" / "no changes".
    pub fn summary(&self) -> String {
        let mut s = Vec::new();
        if self.commits_n > 0 {
            s.push(format!("{} commit{}", self.commits_n, if self.commits_n == 1 { "" } else { "s" }));
        }
        if self.files_n > 0 {
            let f = format!("{} file{}", self.files_n, if self.files_n == 1 { "" } else { "s" });
            s.push(if self.git { format!("{f}, +{} −{}", self.added, self.removed) } else { format!("{f} changed") });
        }
        if s.is_empty() { "no changes".into() } else { s.join(" · ") }
    }
}

fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let o = crate::spawn::command("git").arg("-C").arg(dir).args(args).stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
    o.status.success().then(|| String::from_utf8_lossy(&o.stdout).into_owned())
}

/// HEAD of the folder's repository now ("" when it is none or has no commit yet).
pub fn base(dir: &Path) -> String {
    git(dir, &["rev-parse", "--verify", "-q", "HEAD"]).map(|s| s.trim().to_string()).unwrap_or_default()
}

fn work(dir: &Path, base: &str, since_ms: u64) -> Review {
    if git(dir, &["rev-parse", "--is-inside-work-tree"]).is_some_and(|s| s.trim() == "true") {
        let from = if base.is_empty() { EMPTY_TREE } else { base };
        let log = if base.is_empty() { git(dir, &["log", "--oneline", "HEAD"]) } else { git(dir, &["log", "--oneline", &format!("{base}..HEAD")]) };
        let commits: Vec<String> = log.unwrap_or_default().lines().map(str::to_string).collect();
        let mut files: Vec<String> = Vec::new();
        let (mut added, mut removed) = (0, 0);
        for l in git(dir, &["diff", "--numstat", from]).unwrap_or_default().lines() {
            let mut p = l.splitn(3, '\t');
            let (a, d, f) = (p.next().unwrap_or(""), p.next().unwrap_or(""), p.next().unwrap_or(""));
            added += a.parse::<u64>().unwrap_or(0);
            removed += d.parse::<u64>().unwrap_or(0);
            files.push(f.to_string());
        }
        for f in git(dir, &["ls-files", "--others", "--exclude-standard"]).unwrap_or_default().lines() {
            files.push(f.to_string());
        }
        return Review {
            git: true,
            commits_n: commits.len(),
            commits: commits.into_iter().take(SHOW).collect(),
            files_n: files.len(),
            files: files.into_iter().take(SHOW).collect(),
            added,
            removed,
        };
    }
    // No repository: files modified since the lane was made (a bounded walk).
    let since = std::time::UNIX_EPOCH + std::time::Duration::from_millis(since_ms);
    let mut files = Vec::new();
    let mut stack: Vec<(PathBuf, usize)> = vec![(dir.to_path_buf(), 0)];
    let mut seen = 0;
    while let Some((d, depth)) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            seen += 1;
            if seen > 5000 {
                break;
            }
            let p = e.path();
            let name = e.file_name();
            if name.to_string_lossy().starts_with('.') || matches!(name.to_str(), Some("node_modules" | "target")) {
                continue;
            }
            let Ok(m) = e.metadata() else { continue };
            if m.is_dir() {
                if depth < 6 {
                    stack.push((p, depth + 1));
                }
            } else if m.modified().is_ok_and(|t| t >= since) {
                files.push(p.strip_prefix(dir).unwrap_or(&p).to_string_lossy().into_owned());
            }
        }
    }
    files.sort();
    Review { git: false, commits: Vec::new(), commits_n: 0, files_n: files.len(), files: files.into_iter().take(SHOW).collect(), added: 0, removed: 0 }
}

/// Works out lane `id`'s review in a thread; it lands on the lane (and repaints) when done.
pub fn request(app: &mut App, id: u64) {
    let Some(l) = app.core.lanes.list.iter().find(|l| l.id == id) else { return };
    let (dir, base, since) = (l.dir.clone(), l.base.clone(), l.created);
    let (tx, rx) = calloop::channel::channel::<Review>();
    let ok = app.handle().insert_source(rx, move |ev, _, app: &mut App| {
        if let calloop::channel::Event::Msg(r) = ev
            && let Some(l) = super::lane_mut(app, id)
        {
            l.review = Some(r);
            super::changed(app);
        }
    });
    if let Err(e) = ok {
        eprintln!("luneod: lane review: {e}");
        return;
    }
    std::thread::spawn(move || {
        let _ = tx.send(work(&dir, &base, since));
    });
}

/// Opens the lane's diff in a terminal (git only).
pub fn show_diff(app: &mut App, id: u64) -> Result<String, String> {
    let l = app.core.lanes.list.iter().find(|l| l.id == id).ok_or_else(|| format!("no lane {id}"))?;
    if !l.review.as_ref().is_some_and(|r| r.git) {
        return Err("the lane's folder is no git repository".into());
    }
    let from = if l.base.is_empty() { EMPTY_TREE.to_string() } else { l.base.clone() };
    let (dir, name) = (l.dir.to_string_lossy().into_owned(), l.name());
    // With less if it is installed, else straight into the terminal, held until Enter.
    let script = r#"{ git -C "$1" log --color=always --stat "$2..HEAD" 2>/dev/null; git -C "$1" diff --color=always --stat -p "$2"; printf '\n(new files not in git are not shown)\n'; }"#;
    let line = format!(
        "{script} | if command -v less >/dev/null; then less -R -+F; else cat; printf '\\nEnter closes this window'; read -r _ </dev/tty; fi"
    );
    let argv = crate::spawn::terminal_argv(&["sh".into(), "-c".into(), line, "sh".into(), dir, from]);
    crate::spawn::spawn(app, &argv, None)?;
    Ok(format!("diff of lane {name} opened"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summaries() {
        assert_eq!(Review::default().summary(), "no changes");
        let r = Review { git: true, commits_n: 3, files_n: 5, added: 120, removed: 8, ..Review::default() };
        assert_eq!(r.summary(), "3 commits · 5 files, +120 −8");
        let r = Review { git: false, files_n: 1, ..Review::default() };
        assert_eq!(r.summary(), "1 file changed");
    }
}
