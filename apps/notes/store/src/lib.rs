//! The folder luneo's notes are kept in: Markdown files, one per note, readable and writable by any other program.
//!
//! A note's first line is its title, its file is named after it. `Inbox/` holds what has no place yet, `Terminal/PATH/`
//! the notes written at a terminal in the directory `~/PATH`, `Apps/NAME/` those of any other app; every other folder is
//! the user's own. `Pictures/` has the pictures shown in notes. `.trash/` keeps deleted notes for 30 days.
//!
//! Nothing is overwritten unseen: [`Store::save`] takes the [`Stamp`] of the text the change began with. When the file
//! holds something else by now, both versions stay.

mod old;
mod pictures;
mod places;
pub mod task;
pub mod text;
pub mod watch;

use std::collections::BTreeMap;
use std::io::{ErrorKind, Write};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub use old::{Moved, move_in};
pub use pictures::PICTURES;
pub use places::place;

pub const INBOX: &str = "Inbox";
/// Beneath it a directory's notes lie as the directory does beneath the home folder.
pub const TERMINAL: &str = "Terminal";
/// Beneath [`TERMINAL`]: what lies outside the home folder.
pub const SYSTEM: &str = "_system";
pub const APPS: &str = "Apps";
/// The note tasks go into that were written without one.
pub const TASKS: &str = "Tasks";
const OWN: &str = ".luneo";
const TRASH: &str = ".trash";
/// How long a deleted note can be brought back.
pub const KEEP: Duration = Duration::from_secs(30 * 24 * 3600);
/// A larger file is no note.
const MAX: u64 = 4 << 20;
/// Folders in folders, at most.
const DEPTH: usize = 32;

/// What a file held when it was read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stamp(u64);

/// A note as lists show it.
#[derive(Clone, Debug, PartialEq)]
pub struct Note {
    /// Its file beneath the notes folder, with `/`: what it is known by.
    pub path: String,
    pub title: String,
    /// The first line of text after the title.
    pub preview: String,
    pub tags: Vec<String>,
    pub changed: SystemTime,
    pub text: String,
}

impl Note {
    /// The folder it lies in ("" at the top).
    pub fn folder(&self) -> &str {
        self.path.rsplit_once('/').map_or("", |(f, _)| f)
    }

    /// A number for it as long as its file keeps its name.
    pub fn id(&self) -> u64 {
        id(&self.path)
    }
}

/// The number of the note at `path`; small enough to be exact in JSON.
pub fn id(path: &str) -> u64 {
    hash(path.as_bytes()) >> 12
}

#[derive(Clone, Debug, PartialEq)]
pub struct Saved {
    pub path: String,
    pub stamp: Stamp,
    /// The file had been changed meanwhile: it stays as it is, and the text went into the file at `path`.
    pub conflict: bool,
}

#[derive(Clone, Debug)]
pub struct Store {
    root: PathBuf,
}

fn hash(b: &[u8]) -> u64 {
    b.iter().fold(0xcbf2_9ce4_8422_2325, |h, c| (h ^ u64::from(*c)).wrapping_mul(0x0100_0000_01b3))
}

fn fail(p: &Path, e: impl std::fmt::Display) -> String {
    format!("{}: {e}", p.display())
}

/// `name` as a file or folder name: no separators, nothing hidden, not too long.
pub fn clean(name: &str) -> String {
    let s: String = name.chars().map(|c| if c.is_control() || "/\\:*?\"<>|".contains(c) { ' ' } else { c }).collect();
    let mut out = String::new();
    for w in s.split_whitespace() {
        // 80 characters, and far from the 255 bytes a name may have.
        if out.chars().count() + w.chars().count() > 80 || out.len() + w.len() > 180 {
            if out.is_empty() {
                out = w.chars().take(45).collect();
            }
            break;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(w);
    }
    let out = out.trim_matches(|c: char| c == '.' || c == ' ').to_string();
    if out.is_empty() { "Note".into() } else { out }
}

/// The file name of a note, after its title.
fn named(text: &str) -> String {
    clean(&text::plain(text::title(text)))
}

/// Where the notes are: the user's choice (`~/…` or a whole path), else `Notes` in their documents. A test desktop has its
/// own and never gets near the user's.
pub fn root(chosen: &str) -> Result<PathBuf, String> {
    let home = std::env::var_os("HOME").map(PathBuf::from).ok_or("HOME isn't set")?;
    let chosen = chosen.trim();
    if std::env::var_os("LUNEO_GUEST").is_some() {
        return std::env::var_os("XDG_STATE_HOME").map(|d| PathBuf::from(d).join("luneo/notes-folder")).ok_or("a test desktop without a state folder".into());
    }
    if chosen.is_empty() {
        let dirs = std::env::var_os("XDG_CONFIG_HOME").map_or_else(|| home.join(".config"), PathBuf::from).join("user-dirs.dirs");
        return Ok(documents(&std::fs::read_to_string(dirs).unwrap_or_default(), &home).join("Notes"));
    }
    match chosen.strip_prefix("~/") {
        Some(r) => Ok(home.join(r)),
        None if chosen.starts_with('/') => Ok(chosen.into()),
        None => Err(format!("{chosen}: the notes folder needs a whole path or ~/…")),
    }
}

/// The documents folder as `user-dirs.dirs` names it.
fn documents(dirs: &str, home: &Path) -> PathBuf {
    let v = dirs.lines().find_map(|l| l.trim().strip_prefix("XDG_DOCUMENTS_DIR=")).map(|v| v.trim_matches('"'));
    match v {
        Some(v) if v.starts_with('/') => v.into(),
        // `$HOME/` alone means there is none.
        Some(v) => v.strip_prefix("$HOME/").filter(|r| !r.is_empty()).map_or_else(|| home.join("Documents"), |r| home.join(r)),
        None => home.join("Documents"),
    }
}

impl Store {
    pub fn new(root: impl Into<PathBuf>) -> Store {
        Store { root: root.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The file of a path from outside: only beneath the notes folder, nothing hidden, and not through a link.
    fn file(&self, rel: &str) -> Result<PathBuf, String> {
        let p = self.dir(rel)?;
        if rel.is_empty() || p.extension().is_none_or(|e| e != "md") {
            return Err(format!("{rel}: not a note"));
        }
        Ok(p)
    }

    fn dir(&self, rel: &str) -> Result<PathBuf, String> {
        let mut p = self.root.clone();
        for c in Path::new(rel).components() {
            match c {
                Component::Normal(n) if !n.to_string_lossy().starts_with('.') => p.push(n),
                _ => return Err(format!("{rel}: not a place in the notes folder")),
            }
            if p.is_symlink() {
                return Err(format!("{rel}: is a link"));
            }
        }
        Ok(p)
    }

    /// All notes, the newest first. A folder that isn't there yet has none.
    pub fn notes(&self) -> Vec<Note> {
        let mut out = Vec::new();
        self.walk("", DEPTH, &mut |_| {}, &mut |rel| out.extend(self.note(rel).ok()));
        sort(&mut out);
        out
    }

    /// The notes right in `folder`, the newest first.
    pub fn notes_in(&self, folder: &str) -> Vec<Note> {
        let mut out = Vec::new();
        self.walk(folder, 0, &mut |_| {}, &mut |rel| out.extend(self.note(rel).ok()));
        sort(&mut out);
        out
    }

    /// Every folder, by name.
    pub fn folders(&self) -> Vec<String> {
        let mut out = Vec::new();
        self.walk("", DEPTH, &mut |d| out.push(d.to_string()), &mut |_| {});
        // The pictures' own folder is none for notes, unless the user has some there.
        out.retain(|f| f != PICTURES || !self.notes_in(f).is_empty());
        out.sort_by_key(|f| f.to_lowercase());
        out
    }

    fn walk(&self, rel: &str, deep: usize, dir: &mut dyn FnMut(&str), file: &mut dyn FnMut(&str)) {
        let Ok(p) = self.dir(rel) else { return };
        for e in std::fs::read_dir(p).into_iter().flatten().flatten() {
            let (Ok(name), Ok(t)) = (e.file_name().into_string(), e.file_type()) else { continue };
            if name.starts_with('.') {
                continue;
            }
            let sub = if rel.is_empty() { name } else { format!("{rel}/{name}") };
            if t.is_dir() {
                dir(&sub);
                if deep > 0 {
                    self.walk(&sub, deep - 1, dir, file);
                }
            } else if t.is_file() && sub.ends_with(".md") {
                file(&sub);
            }
        }
    }

    /// One note as lists show it.
    pub fn note(&self, rel: &str) -> Result<Note, String> {
        let (text, _) = self.read(rel)?;
        let p = self.file(rel)?;
        let changed = p.metadata().and_then(|m| m.modified()).map_err(|e| fail(&p, e))?;
        let title = match text::title(&text) {
            "" => p.file_stem().unwrap_or_default().to_string_lossy().into_owned(),
            t => text::plain(t),
        };
        Ok(Note { path: rel.into(), title, preview: text::preview(&text), tags: text::tags(&text), changed, text })
    }

    pub fn read(&self, rel: &str) -> Result<(String, Stamp), String> {
        let p = self.file(rel)?;
        if p.metadata().map_err(|e| fail(&p, e))?.len() > MAX {
            return Err(format!("{rel}: too large for a note"));
        }
        let b = std::fs::read(&p).map_err(|e| fail(&p, e))?;
        let stamp = Stamp(hash(&b));
        // Saving something that isn't text would destroy it.
        Ok((String::from_utf8(b).map_err(|_| format!("{rel}: not UTF-8 text"))?, stamp))
    }

    /// A new note in `folder`, named after its title.
    pub fn create(&self, folder: &str, text: &str) -> Result<Saved, String> {
        if text.trim().is_empty() {
            return Err("the note is empty".into());
        }
        self.put_new(folder, &named(text), text, false)
    }

    fn put_new(&self, folder: &str, name: &str, text: &str, conflict: bool) -> Result<Saved, String> {
        let dir = self.dir(folder)?;
        private_dirs(&dir)?;
        let tmp = write_beside(&dir, text.as_bytes())?;
        let r = free(&dir, name, "md", |to| std::fs::hard_link(&tmp, to));
        let _ = std::fs::remove_file(&tmp);
        let name = r?;
        let path = if folder.is_empty() { name } else { format!("{folder}/{name}") };
        Ok(Saved { path, stamp: Stamp(hash(text.as_bytes())), conflict })
    }

    /// Writes a changed note. `from`: what it held when the change began. A new title gives the file a new name.
    pub fn save(&self, rel: &str, text: &str, from: Stamp) -> Result<Saved, String> {
        let p = self.file(rel)?;
        let folder = rel.rsplit_once('/').map_or("", |(f, _)| f);
        let stem = p.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        let stamp = Stamp(hash(text.as_bytes()));
        let old = match std::fs::read(&p) {
            Ok(b) => b,
            // Deleted elsewhere: what is being written isn't lost with it.
            Err(e) if e.kind() == ErrorKind::NotFound => return self.put_new(folder, &stem, text, true),
            Err(e) => return Err(fail(&p, e)),
        };
        let now = Stamp(hash(&old));
        if now == stamp {
            return Ok(Saved { path: rel.into(), stamp, conflict: false });
        }
        if now != from {
            return self.put_new(folder, &format!("{stem} (other version {})", text::day(SystemTime::now())), text, true);
        }
        let dir = p.parent().unwrap_or(&self.root);
        let tmp = write_beside(dir, text.as_bytes())?;
        if let Err(e) = std::fs::rename(&tmp, &p) {
            let _ = std::fs::remove_file(&tmp);
            return Err(fail(&p, e));
        }
        // Only a file luneo named follows its title: one the user named keeps its name.
        let before = String::from_utf8(old).map(|t| named(&t)).unwrap_or_default();
        let after = named(text);
        if !text::title(text).is_empty() && before != after && numbered(&stem, &before) {
            return Ok(Saved { path: self.move_file(rel, folder, &after)?, stamp, conflict: false });
        }
        Ok(Saved { path: rel.into(), stamp, conflict: false })
    }

    /// Puts `new` in the place of a line of a note: the one at byte `at` when it still says `old`, else the first that does.
    pub fn change_line(&self, rel: &str, at: usize, old: &str, new: &str) -> Result<Saved, String> {
        let (t, stamp) = self.read(rel)?;
        let is = |i: usize| (i == 0 || t.as_bytes()[i - 1] == b'\n') && t.get(i..).is_some_and(|r| r.strip_prefix(old).is_some_and(|r| r.is_empty() || r.starts_with(['\n', '\r'])));
        let at = Some(at).filter(|i| *i <= t.len() && is(*i)).or_else(|| t.match_indices(old).map(|m| m.0).find(|i| is(*i)));
        let at = at.ok_or("this task isn't there any more")?;
        self.save(rel, &format!("{}{new}{}", &t[..at], &t[at + old.len()..]), stamp)
    }

    /// Adds a task to the note `Tasks` of a folder, which is made when there is none.
    pub fn add_task(&self, folder: &str, text: &str) -> Result<Saved, String> {
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        if text.is_empty() {
            return Err("the task is empty".into());
        }
        let line = format!("- [ ] {text}");
        let line = task::settle(&line, task::now()).unwrap_or(line);
        let rel = if folder.is_empty() { format!("{TASKS}.md") } else { format!("{folder}/{TASKS}.md") };
        if !self.file(&rel)?.exists() {
            return self.put_new(folder, TASKS, &format!("# {TASKS}\n\n{line}\n"), false);
        }
        let (t, stamp) = self.read(&rel)?;
        let gap = if t.is_empty() || t.ends_with('\n') { "" } else { "\n" };
        self.save(&rel, &format!("{t}{gap}{line}\n"), stamp)
    }

    /// Puts a note into another folder; returns its new path.
    pub fn move_to(&self, rel: &str, folder: &str) -> Result<String, String> {
        let p = self.file(rel)?;
        let from = rel.rsplit_once('/').map_or("", |(f, _)| f);
        if from == folder {
            return Ok(rel.into());
        }
        let to = self.move_file(rel, folder, &p.file_stem().unwrap_or_default().to_string_lossy())?;
        if let Ok((t, stamp)) = self.read(&to)
            && let Some(t) = self.relinked(&t, from, folder)
        {
            return self.save(&to, &t, stamp).map(|s| s.path);
        }
        Ok(to)
    }

    fn move_file(&self, rel: &str, folder: &str, name: &str) -> Result<String, String> {
        let (from, dir) = (self.file(rel)?, self.dir(folder)?);
        private_dirs(&dir)?;
        let name = free(&dir, name, "md", |to| rename_new(&from, to))?;
        Ok(if folder.is_empty() { name } else { format!("{folder}/{name}") })
    }

    pub fn make_folder(&self, rel: &str) -> Result<(), String> {
        private_dirs(&self.dir(rel)?)
    }

    /// Deletes a note: into the trash. What it returns brings it back with [`Store::restore`].
    pub fn trash(&self, rel: &str) -> Result<String, String> {
        let from = self.file(rel)?;
        let dir = self.root.join(TRASH);
        private_dirs(&dir)?;
        // The day it was deleted and where it was are in its name.
        let secs = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
        for n in 0..1000u64 {
            let sub = dir.join(format!("{secs}-{n}"));
            match std::fs::create_dir(&sub) {
                Ok(()) => {
                    let to = sub.join(rel);
                    let r = private_dirs(to.parent().unwrap_or(&sub)).and_then(|()| std::fs::rename(&from, &to).map_err(|e| fail(&from, e)));
                    if r.is_err() {
                        let _ = std::fs::remove_dir_all(&sub);
                    }
                    return r.map(|()| format!("{secs}-{n}/{rel}"));
                }
                Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
                Err(e) => return Err(fail(&sub, e)),
            }
        }
        Err("the trash is full".into())
    }

    /// Brings a deleted note back to where it was; returns its path (another name when that one is taken).
    pub fn restore(&self, key: &str) -> Result<String, String> {
        let (sub, rel) = key.split_once('/').ok_or("not in the trash")?;
        if !sub.chars().all(|c| c.is_ascii_digit() || c == '-') {
            return Err("not in the trash".into());
        }
        self.file(rel)?;
        let from = self.root.join(TRASH).join(sub).join(rel);
        let (folder, name) = rel.rsplit_once('/').unwrap_or(("", rel));
        let dir = self.dir(folder)?;
        private_dirs(&dir)?;
        let name = free(&dir, name.trim_end_matches(".md"), "md", |to| rename_new(&from, to))?;
        let _ = std::fs::remove_dir_all(self.root.join(TRASH).join(sub));
        Ok(if folder.is_empty() { name } else { format!("{folder}/{name}") })
    }

    /// What is in the trash, the last deleted first: its key and its title.
    pub fn trashed(&self) -> Vec<(String, String)> {
        let mut subs: Vec<(u64, String)> = self.trash_entries();
        subs.sort_by(|a, b| b.cmp(a));
        let mut out = Vec::new();
        for (_, sub) in subs {
            let base = self.trash_entry(&sub);
            out.extend(base.notes().into_iter().map(|n| (format!("{sub}/{}", n.path), n.title)));
        }
        out
    }

    fn trash_entry(&self, sub: &str) -> Store {
        Store::new(self.root.join(TRASH).join(sub))
    }

    fn trash_entries(&self) -> Vec<(u64, String)> {
        let d = std::fs::read_dir(self.root.join(TRASH)).into_iter().flatten().flatten();
        d.filter_map(|e| e.file_name().into_string().ok()).filter_map(|n| Some((n.split_once('-')?.0.parse().ok()?, n))).collect()
    }

    /// Removes for good what was deleted longer than [`KEEP`] before `now`.
    pub fn sweep(&self, now: SystemTime) {
        let now = now.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
        let old = self.trash_entries().into_iter().filter(|e| now.saturating_sub(e.0) > KEEP.as_secs()).map(|e| e.1).collect();
        let _ = self.purge(old);
    }

    /// Removes for good all that is in the trash.
    pub fn empty_trash(&self) -> Result<(), String> {
        self.purge(self.trash_entries().into_iter().map(|e| e.1).collect())
    }

    /// Removes entries of the trash, and the pictures only their notes showed.
    fn purge(&self, subs: Vec<String>) -> Result<(), String> {
        let (mut gone, mut r) = (Vec::new(), Ok(()));
        for sub in subs {
            let base = self.trash_entry(&sub);
            let texts: Vec<(String, String)> = base.notes().into_iter().map(|n| (n.folder().to_string(), n.text)).collect();
            match std::fs::remove_dir_all(base.root()) {
                Ok(()) => gone.extend(texts),
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                Err(e) => r = Err(fail(base.root(), e)),
            }
        }
        self.drop_pictures(&gone);
        r
    }
}

impl Store {
    fn lists(&self) -> BTreeMap<String, String> {
        std::fs::read_to_string(self.root.join(OWN).join("lists.json")).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
    }

    /// The note that is the checklist of `key`, as long as its file is there.
    pub fn list(&self, key: &str) -> Option<String> {
        self.lists().remove(key).filter(|p| self.file(p).is_ok_and(|p| p.is_file()))
    }

    pub fn set_list(&self, key: &str, path: Option<&str>) -> Result<(), String> {
        let mut all = self.lists();
        let before = all.clone();
        match path {
            Some(p) => _ = all.insert(key.into(), p.into()),
            None => _ = all.remove(key),
        }
        if all == before { Ok(()) } else { self.write_own("lists.json", &all) }
    }

    fn write_own(&self, name: &str, all: &BTreeMap<String, String>) -> Result<(), String> {
        let dir = self.root.join(OWN);
        private_dirs(&dir)?;
        let tmp = write_beside(&dir, serde_json::to_string_pretty(all).map_err(|e| e.to_string())?.as_bytes())?;
        std::fs::rename(&tmp, dir.join(name)).map_err(|e| fail(&dir, e))
    }
}

fn sort(n: &mut [Note]) {
    n.sort_by(|a, b| b.changed.cmp(&a.changed).then_with(|| a.path.cmp(&b.path)));
}

/// `stem` is `name`, or `name 2` and so on.
fn numbered(stem: &str, name: &str) -> bool {
    stem.strip_prefix(name).is_some_and(|r| r.is_empty() || r.strip_prefix(' ').is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit())))
}

/// Notes are the user's alone.
fn private_dirs(p: &Path) -> Result<(), String> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(p).map_err(|e| fail(p, e))
}

/// Writes a hidden file next to where it belongs, on the disk before it gets its name.
fn write_beside(dir: &Path, data: &[u8]) -> Result<PathBuf, String> {
    use std::os::unix::fs::OpenOptionsExt;
    use std::sync::atomic::{AtomicU32, Ordering};
    static N: AtomicU32 = AtomicU32::new(0);
    let p = dir.join(format!(".luneo-{}-{}.tmp", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
    let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&p).map_err(|e| fail(&p, e))?;
    match f.write_all(data).and_then(|()| f.sync_all()) {
        Ok(()) => Ok(p),
        Err(e) => {
            let _ = std::fs::remove_file(&p);
            Err(fail(&p, e))
        }
    }
}

/// Tries `name`, `name 2`, … until `put` finds one that is free; returns the file name.
fn free(dir: &Path, name: &str, ext: &str, put: impl Fn(&Path) -> std::io::Result<()>) -> Result<String, String> {
    // A picture's name stands in links: no blank.
    let gap = if ext == "md" { ' ' } else { '-' };
    for n in 1..10_000 {
        let f = if n == 1 { format!("{name}.{ext}") } else { format!("{name}{gap}{n}.{ext}") };
        match put(&dir.join(&f)) {
            Ok(()) => return Ok(f),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
            Err(e) => return Err(fail(&dir.join(&f), e)),
        }
    }
    Err(format!("{name}: too many files of this name"))
}

/// A rename that never replaces a file.
fn rename_new(from: &Path, to: &Path) -> std::io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let c = |p: &Path| std::ffi::CString::new(p.as_os_str().as_bytes()).map_err(|_| std::io::Error::from(ErrorKind::InvalidInput));
    let (f, t) = (c(from)?, c(to)?);
    // SAFETY: two valid C strings.
    match unsafe { libc::renameat2(libc::AT_FDCWD, f.as_ptr(), libc::AT_FDCWD, t.as_ptr(), libc::RENAME_NOREPLACE) } {
        0 => Ok(()),
        _ => Err(std::io::Error::last_os_error()),
    }
}

#[cfg(test)]
mod tests;
