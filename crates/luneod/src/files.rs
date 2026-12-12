//! File search in the panel (B-126, KC review 2026-12-11). From three characters on, the full
//! search also looks for files and folders by name under the configured roots (default: home) and
//! shows the best ones as the group "Files": Enter opens with the default app, Ctrl+Enter shows
//! it in its folder, Tab offers copying the path.
//!
//! No index: walking a home of ~100k entries takes ~0.1 s warm (measured 2026-12-12), so each
//! query walks on a thread (hidden folders and build trees skipped); a newer query stops the
//! older walk. Nothing runs while the panel is closed.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime};

use calloop::timer::{TimeoutAction, Timer};
use serde_json::{Value as Json, json};

use crate::app::App;

/// Shortest query that searches files.
const MIN_CHARS: usize = 3;
/// Wait for the typing to pause.
const DEBOUNCE: Duration = Duration::from_millis(90);
/// A walk stops after this many entries or this long.
const MAX_ENTRIES: usize = 400_000;
const MAX_TIME: Duration = Duration::from_millis(1500);
/// Hits kept per query (the panel shows the first few, the rest scroll).
const KEEP: usize = 30;
/// Folders that are build output, caches or tool state, never what one looks for by name.
const SKIP: &[&str] = &["node_modules", "target", "__pycache__", "venv", "site-packages", "dist-packages", "lost+found"];

#[derive(Clone, Debug)]
pub struct Hit {
    pub path: PathBuf,
    pub name: String,
    /// Its folder, home as ~.
    pub dir: String,
    pub is_dir: bool,
    /// How well the name matches (100 whole name, 60 starts with it, …).
    pub score: i32,
}

#[derive(Default)]
pub struct State {
    pub hits: Vec<Hit>,
    query: String,
    seq: Arc<AtomicU64>,
    pub searching: bool,
    /// Last walk: entries seen, ms.
    walked: (usize, u128),
}

/// The full search's query changed (empty, a prefix or too short: no file search).
pub fn query_changed(app: &mut App, q: &str) {
    let q = q.trim().to_string();
    let st = &mut app.ui.files;
    if q == st.query {
        return;
    }
    st.query = q.clone();
    let g = st.seq.fetch_add(1, Ordering::SeqCst) + 1;
    let wanted = q.chars().count() >= MIN_CHARS && !matches!(q.chars().next(), Some('=' | '>' | '?' | '<' | '@'));
    if !wanted || !app.core.config.files.enabled {
        st.searching = false;
        if !st.hits.is_empty() {
            st.hits.clear();
        }
        return;
    }
    st.searching = true;
    let seq = st.seq.clone();
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    let roots: Vec<PathBuf> =
        app.core.config.files.roots.iter().map(|r| if r == "~" { home.clone() } else { crate::background::expand(r) }).collect();
    let hidden = app.core.config.files.hidden;
    let _ = app.handle().insert_source(Timer::from_duration(DEBOUNCE), move |_, _, app: &mut App| {
        if seq.load(Ordering::SeqCst) != g {
            return TimeoutAction::Drop;
        }
        let seq2 = seq.clone();
        let q2 = q.clone();
        let roots = roots.clone();
        background(app, move || walk(&roots, &q2, hidden, &seq2, g), move |app, (hits, walked)| {
            if app.ui.files.seq.load(Ordering::SeqCst) != g {
                return;
            }
            app.ui.files.hits = hits;
            app.ui.files.walked = walked;
            app.ui.files.searching = false;
            crate::palette::files_ready(app);
        });
        TimeoutAction::Drop
    });
}

/// Runs `job` on a thread; `done` gets its result on the loop, then the channel goes away.
pub(crate) fn background<T: Send + 'static>(app: &mut App, job: impl FnOnce() -> T + Send + 'static, done: impl FnOnce(&mut App, T) + 'static) {
    let (tx, rx) = calloop::channel::channel::<T>();
    let mut done = Some(done);
    let token = std::rc::Rc::new(std::cell::Cell::new(None));
    let t2 = token.clone();
    let ok = app.handle().insert_source(rx, move |ev, _, app: &mut App| {
        if let calloop::channel::Event::Msg(v) = ev
            && let Some(f) = done.take()
        {
            f(app, v);
        }
        if let Some(t) = t2.take() {
            app.handle().remove(t);
        }
    });
    if let Ok(t) = ok {
        token.set(Some(t));
        let _ = std::thread::Builder::new().name("luneo-files".into()).spawn(move || {
            let _ = tx.send(job());
        });
    }
}

/// How well `name` (lowercase) matches the query's last word, or None.
fn name_score(name: &str, word: &str) -> Option<i32> {
    let at = name.find(word)?;
    let boundary = at == 0 || !name[..at].chars().next_back().is_some_and(char::is_alphanumeric);
    let stem = name.rsplit_once('.').map_or(name, |(s, _)| s);
    Some(if name == word || stem == word {
        100
    } else if at == 0 {
        60
    } else if boundary {
        35
    } else {
        10
    })
}

/// Walks the roots for entries whose name contains the query's last word and whose path holds
/// the other words; the best [`KEEP`] by score. Stops when `seq` moves on.
pub fn walk(roots: &[PathBuf], q: &str, hidden: bool, seq: &AtomicU64, g: u64) -> (Vec<Hit>, (usize, u128)) {
    let t0 = Instant::now();
    let words: Vec<String> = q.to_lowercase().split_whitespace().map(str::to_string).collect();
    let Some(last) = words.last().cloned() else { return (Vec::new(), (0, 0)) };
    let rest = &words[..words.len() - 1];
    let now = SystemTime::now();
    let mut found: Vec<(i32, Hit)> = Vec::new();
    let mut seen = 0usize;
    for root in roots {
        let mut stack: Vec<(PathBuf, u32)> = vec![(root.clone(), 0)];
        while let Some((dir, depth)) = stack.pop() {
            let Ok(rd) = std::fs::read_dir(&dir) else { continue };
            for e in rd.flatten() {
                seen += 1;
                if seen.is_multiple_of(4096) && (seq.load(Ordering::Relaxed) != g || t0.elapsed() > MAX_TIME) {
                    return (Vec::new(), (seen, t0.elapsed().as_millis()));
                }
                if seen > MAX_ENTRIES {
                    break;
                }
                let name = e.file_name().to_string_lossy().into_owned();
                if !hidden && name.starts_with('.') {
                    continue;
                }
                let Ok(ft) = e.file_type() else { continue };
                let is_dir = ft.is_dir();
                if is_dir && SKIP.contains(&name.as_str()) {
                    continue;
                }
                let lower = name.to_lowercase();
                if let Some(mut score) = name_score(&lower, &last) {
                    let path = e.path();
                    let rel = path.strip_prefix(root).unwrap_or(&path).to_string_lossy().to_lowercase();
                    if rest.iter().all(|w| rel.contains(w.as_str())) {
                        score -= 3 * depth as i32;
                        if is_dir {
                            score -= 5;
                        }
                        // Touched lately: likelier what one means.
                        if let Ok(m) = e.metadata().and_then(|m| m.modified())
                            && now.duration_since(m).is_ok_and(|d| d < Duration::from_secs(7 * 86400))
                        {
                            score += 15;
                        }
                        let dir = short(path.parent().unwrap_or(Path::new("/")));
                        let name_s = name_score(&lower, &last).unwrap_or(0);
                        found.push((score, Hit { path, name, dir, is_dir, score: name_s }));
                    }
                }
                if is_dir && !ft.is_symlink() {
                    stack.push((e.path(), depth + 1));
                }
            }
        }
    }
    found.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.path.as_os_str().len().cmp(&b.1.path.as_os_str().len())));
    found.truncate(KEEP);
    (found.into_iter().map(|(_, h)| h).collect(), (seen, t0.elapsed().as_millis()))
}

fn short(p: &Path) -> String {
    let s = p.to_string_lossy().into_owned();
    match std::env::var("HOME") {
        Ok(h) if !h.is_empty() && s.starts_with(&h) => format!("~{}", &s[h.len()..]),
        _ => s,
    }
}

/// Opens a file with its default app, or its folder (`folder`).
pub fn open(app: &App, path: &str, folder: bool) -> Result<String, String> {
    let p = Path::new(path);
    if !p.exists() {
        return Err(format!("{path} doesn't exist (any more)"));
    }
    let target = if folder && !p.is_dir() { p.parent().unwrap_or(p) } else { p };
    let q = quote(&target.to_string_lossy());
    // A terminal app as the default (vim.desktop for text): xdg-open would start it without a
    // terminal and it ends at once, so it gets one here.
    let cmd = match terminal_default(target) {
        Some(exec) => crate::spawn::terminal_cmd(&format!("xdg-terminal-exec {}", fill(&exec, &q))),
        None => format!("xdg-open {q}"),
    };
    crate::ui::exec(app, &cmd)?;
    Ok(format!("opened {}", short(target)))
}

fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// The desktop entry's Exec with the file in place of its field codes.
fn fill(exec: &str, q: &str) -> String {
    let mut placed = false;
    let mut out: Vec<String> = Vec::new();
    for w in exec.split_whitespace() {
        match w {
            "%f" | "%F" | "%u" | "%U" => {
                out.push(q.to_string());
                placed = true;
            }
            w if w.len() == 2 && w.starts_with('%') => {}
            w => out.push(w.to_string()),
        }
    }
    if !placed {
        out.push(q.to_string());
    }
    out.join(" ")
}

/// Exec of the default app for the file's type when that app runs in a terminal.
fn terminal_default(path: &Path) -> Option<String> {
    let run = |args: &[&std::ffi::OsStr]| {
        let o = std::process::Command::new("xdg-mime").args(args).output().ok()?;
        let s = String::from_utf8_lossy(&o.stdout).trim().to_string();
        (o.status.success() && !s.is_empty()).then_some(s)
    };
    let mime = run(&["query".as_ref(), "filetype".as_ref(), path.as_os_str()])?;
    let id = run(&["query".as_ref(), "default".as_ref(), mime.as_ref()])?;
    let id = id.split(';').next()?.to_string();
    let file = crate::notify::data_dirs().into_iter().map(|d| d.join("applications").join(&id)).find(|f| f.is_file())?;
    let text = std::fs::read_to_string(file).ok()?;
    let mut in_entry = false;
    let (mut term, mut exec) = (false, None);
    for line in text.lines() {
        let l = line.trim();
        if l.starts_with('[') {
            in_entry = l == "[Desktop Entry]";
        } else if in_entry {
            if let Some(v) = l.strip_prefix("Terminal=") {
                term = v.trim() == "true";
            } else if let Some(v) = l.strip_prefix("Exec=") {
                exec = Some(v.trim().to_string());
            }
        }
    }
    if term { exec } else { None }
}

pub fn state(app: &App) -> Json {
    let st = &app.ui.files;
    json!({
        "query": st.query,
        "searching": st.searching,
        "hits": st.hits.len(),
        "walked": { "entries": st.walked.0, "ms": st.walked.1 },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_rank_and_folders_filter() {
        assert_eq!(name_score("readme.md", "readme"), Some(100));
        assert!(name_score("readme-old.md", "readme").unwrap() > name_score("myreadme.md", "readme").unwrap());
        assert!(name_score("old-readme.md", "readme").unwrap() > name_score("myreadme.md", "readme").unwrap());
        assert_eq!(name_score("notes.txt", "readme"), None);

        let d = std::env::temp_dir().join(format!("luneo-files-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        for f in ["proj/a/report.pdf", "proj/target/report.pdf", "other/report-2025.pdf", ".hidden/report.pdf", "proj/notes.txt"] {
            let p = d.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, b"x").unwrap();
        }
        let seq = AtomicU64::new(1);
        let (hits, _) = walk(std::slice::from_ref(&d), "report", false, &seq, 1);
        let names: Vec<String> = hits.iter().map(|h| h.path.strip_prefix(&d).unwrap().to_string_lossy().into_owned()).collect();
        assert_eq!(names.len(), 2, "target/ and hidden skipped: {names:?}");
        assert_eq!(names[0], "proj/a/report.pdf", "whole name first");
        // Earlier words narrow by path.
        let (hits, _) = walk(std::slice::from_ref(&d), "other report", false, &seq, 1);
        assert_eq!(hits.len(), 1);
        let _ = std::fs::remove_dir_all(&d);
    }
}
