//! Git facts of a folder for the headers (R3): branch, changed files, commits to push. Read in the
//! background with `git status`, at most every `AGE` per folder, and only when a header is drawn
//! (a title change, the focus, a window moving): nothing polls.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use crate::app::App;

/// How old git facts may be before a repaint asks again.
const AGE: Duration = Duration::from_secs(15);

#[derive(Clone, Debug, PartialEq, Eq, Hash, Default)]
pub struct Git {
    pub branch: String,
    pub changed: usize,
    /// Commits to push, -1 without an upstream.
    pub ahead: i64,
}

#[derive(Default)]
pub struct Cache {
    known: HashMap<String, (Instant, Option<Git>)>,
    busy: HashSet<String>,
    pub reads: u64,
}

pub fn parse(text: &str) -> Git {
    let mut g = Git { branch: String::new(), changed: 0, ahead: -1 };
    for l in text.lines() {
        if let Some(b) = l.strip_prefix("# branch.head ") {
            g.branch = b.to_string();
        } else if let Some(ab) = l.strip_prefix("# branch.ab ") {
            g.ahead = ab.split_whitespace().next().and_then(|a| a.trim_start_matches('+').parse().ok()).unwrap_or(-1);
        } else if !l.starts_with('#') && !l.is_empty() {
            g.changed += 1;
        }
    }
    g
}

fn read(dir: &std::path::Path) -> Option<Git> {
    let o = crate::spawn::command("git").arg("-C").arg(dir).args(["status", "--porcelain=v2", "--branch"]).output().ok()?;
    o.status.success().then(|| parse(&String::from_utf8_lossy(&o.stdout)))
}

/// The git facts of a folder (`~` form) as known now; asks again in the background when they are
/// old (a change repaints the headers).
pub fn of(app: &mut App, folder: &str) -> Option<Git> {
    let c = &mut app.ui.appinfo.git;
    let fresh = c.known.get(folder).is_some_and(|(t, _)| t.elapsed() < AGE);
    let known = c.known.get(folder).and_then(|(_, g)| g.clone());
    if !fresh && !c.busy.contains(folder) {
        c.busy.insert(folder.to_string());
        c.reads += 1;
        let dir = crate::wsdir::expand(folder);
        let key = folder.to_string();
        crate::files::background(app, move || read(&dir), move |app, g| {
            let c = &mut app.ui.appinfo.git;
            c.busy.remove(&key);
            let old = c.known.insert(key, (Instant::now(), g.clone()));
            if old.is_none_or(|(_, o)| o != g) {
                super::changed(app);
            }
        });
    }
    known
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_lines() {
        let g = parse("# branch.oid abc\n# branch.head main\n# branch.upstream origin/main\n# branch.ab +2 -0\n1 .M N... x\n? y\n");
        assert_eq!(g, Git { branch: "main".into(), changed: 2, ahead: 2 });
        assert_eq!(parse("# branch.head feat\n").ahead, -1);
    }
}
