//! The switcher (Ctrl+P): every note, folder and #tag by typing. Also picks the folder a note moves to.

use luneo_kit::input::Input;
use luneo_notes_store::{INBOX, Note, clean, text};

#[derive(Clone, Debug, PartialEq)]
pub enum Scope {
    Folder(String),
    Tag(String),
    Trash,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Row {
    Note(String),
    Into(Scope, usize),
    /// A new note with this title.
    New(String),
    /// Move the note there.
    Move(String),
    Restore(String, String),
    /// Remove what is in the trash for good.
    Empty(usize),
    /// The tasks of all notes: how many are open.
    Tasks(usize),
    Label(&'static str),
}

pub struct Switch {
    pub input: Input,
    pub scope: Option<Scope>,
    pub moving: bool,
    pub rows: Vec<Row>,
    pub sel: usize,
    pub scroll: f32,
    pub follow: bool,
}

/// How many notes a list shows.
const MOST: usize = 60;

pub struct From<'a> {
    pub notes: &'a [Note],
    pub folders: &'a [String],
    pub trashed: &'a [(String, String)],
    /// Open ones.
    pub tasks: usize,
}

impl Switch {
    pub fn new(moving: bool, scope: Option<Scope>) -> Switch {
        Switch { input: Input::new(1), scope, moving, rows: Vec::new(), sel: usize::MAX, scroll: 0.0, follow: true }
    }

    pub fn fill(&mut self, f: &From) {
        let q = self.input.text().trim().to_string();
        self.rows = if self.moving { folders_for(&q, f.folders) } else { rows(&q, self.scope.as_ref(), f) };
        if !self.rows.get(self.sel).is_some_and(|r| !matches!(r, Row::Label(_))) {
            // Enter doesn't meet what deletes first.
            self.sel = self.rows.iter().position(|r| !matches!(r, Row::Label(_) | Row::Empty(_))).unwrap_or(0);
        }
    }

    pub fn typed(&mut self, f: &From) {
        (self.sel, self.scroll, self.follow) = (usize::MAX, 0.0, true);
        self.fill(f);
    }

    pub fn step(&mut self, down: bool) {
        let n = self.rows.len();
        let mut i = self.sel;
        for _ in 0..n {
            i = if down { (i + 1) % n } else { (i + n - 1) % n };
            if !matches!(self.rows[i], Row::Label(_)) {
                break;
            }
        }
        (self.sel, self.follow) = (i, true);
    }
}

fn within(folder: &str, f: &str) -> bool {
    folder.strip_prefix(f).is_some_and(|r| r.is_empty() || r.starts_with('/'))
}

fn rows(q: &str, scope: Option<&Scope>, f: &From) -> Vec<Row> {
    let mut out = Vec::new();
    if scope == Some(&Scope::Trash) {
        let l = q.to_lowercase();
        if q.is_empty() && !f.trashed.is_empty() {
            out.push(Row::Empty(f.trashed.len()));
        }
        out.extend(f.trashed.iter().filter(|t| t.1.to_lowercase().contains(&l)).map(|t| Row::Restore(t.0.clone(), t.1.clone())));
        return out;
    }
    let here = |n: &&Note| match scope {
        Some(Scope::Folder(f)) => within(n.folder(), f),
        Some(Scope::Tag(t)) => n.tags.contains(t),
        _ => true,
    };
    let mut hits: Vec<(u32, &Note)> = f.notes.iter().filter(here).filter_map(|n| Some((text::score(q, n)?, n))).collect();
    // The newest stay first among equals.
    hits.sort_by_key(|h| std::cmp::Reverse(h.0));
    let notes = hits.iter().take(MOST).map(|h| Row::Note(h.1.path.clone()));
    if scope.is_some() {
        out.extend(notes);
    } else {
        let l = q.to_lowercase();
        let count = |d: &str| f.notes.iter().filter(|n| within(n.folder(), d)).count();
        let mut tags: Vec<(String, usize)> = Vec::new();
        for t in f.notes.iter().flat_map(|n| &n.tags) {
            match tags.iter_mut().find(|x| x.0 == *t) {
                Some(x) => x.1 += 1,
                None => tags.push((t.clone(), 1)),
            }
        }
        tags.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let mut inbox = vec![INBOX.to_string()];
        inbox.extend(f.folders.iter().filter(|d| *d != INBOX && count(d) > 0).cloned());
        let folders = inbox.into_iter().filter(|d| !q.starts_with('#') && d.to_lowercase().contains(&l)).map(|d| (count(&d), d)).map(|(n, d)| Row::Into(Scope::Folder(d), n));
        let tag = l.trim_start_matches('#');
        let tags = tags.iter().filter(|t| t.0.contains(tag)).map(|t| Row::Into(Scope::Tag(t.0.clone()), t.1));
        if q.is_empty() {
            // Where to look comes under the latest notes.
            out.push(Row::Label("Recent"));
            out.extend(notes.take(6));
            out.push(Row::Label("Folders"));
            out.push(Row::Tasks(f.tasks));
            out.extend(folders);
            let tags: Vec<Row> = tags.take(12).collect();
            if !tags.is_empty() {
                out.push(Row::Label("Tags"));
                out.extend(tags);
            }
            if !f.trashed.is_empty() {
                out.push(Row::Label("Trash"));
                out.push(Row::Into(Scope::Trash, f.trashed.len()));
            }
        } else {
            out.extend(notes);
            if ["tasks", "aufgaben", "todo"].iter().any(|w| w.starts_with(&l)) {
                out.push(Row::Tasks(f.tasks));
            }
            out.extend(folders.take(5));
            out.extend(tags.take(5));
        }
    }
    if !q.is_empty() && !q.starts_with('#') {
        out.push(Row::New(q.to_string()));
    }
    out
}

/// Folders to move to; a name there is none of makes one.
fn folders_for(q: &str, folders: &[String]) -> Vec<Row> {
    let l = q.to_lowercase();
    let mut all = vec![INBOX.to_string()];
    all.extend(folders.iter().filter(|d| *d != INBOX).cloned());
    let mut out: Vec<Row> = all.iter().filter(|d| d.to_lowercase().contains(&l)).map(|d| Row::Move(d.clone())).collect();
    let new = q.split('/').map(str::trim).filter(|p| !p.is_empty()).map(clean).collect::<Vec<_>>().join("/");
    if !new.is_empty() && !all.iter().any(|d| d.to_lowercase() == new.to_lowercase()) {
        out.push(Row::Move(new));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note(path: &str, text: &str) -> Note {
        Note { path: path.into(), title: text::title(text).into(), preview: String::new(), tags: text::tags(text), changed: std::time::UNIX_EPOCH, text: text.into() }
    }

    #[test]
    fn finds_notes_folders_and_tags() {
        let notes = [note("Haus/a.md", "Balkon #garten"), note("Haus/Keller/b.md", "Regal"), note("Inbox/c.md", "Haus kaufen")];
        let folders = ["Haus".to_string(), "Haus/Keller".into(), "Inbox".into(), "Leer".into()];
        let f = From { notes: &notes, folders: &folders, trashed: &[], tasks: 0 };
        let n = |p: &str| Row::Note(p.into());
        assert_eq!(rows("haus", None, &f), [
            n("Inbox/c.md"), n("Haus/a.md"), n("Haus/Keller/b.md"), Row::Into(Scope::Folder("Haus".into()), 2),
            Row::Into(Scope::Folder("Haus/Keller".into()), 1), Row::New("haus".into()),
        ]);
        assert_eq!(rows("#gar", None, &f), [n("Haus/a.md"), Row::Into(Scope::Tag("garten".into()), 1)]);
        assert_eq!(rows("", Some(&Scope::Folder("Haus".into())), &f), [n("Haus/a.md"), n("Haus/Keller/b.md")]);
        assert!(rows("", None, &f).contains(&Row::Into(Scope::Folder(INBOX.into()), 1)));
        assert_eq!(folders_for("kel", &folders), [Row::Move("Haus/Keller".into()), Row::Move("kel".into())]);
        assert_eq!(folders_for("../x", &folders), [Row::Move("Note/x".into())]);
        let trashed = [("1-0/a.md".to_string(), "Alt".to_string())];
        let f = From { trashed: &trashed, ..f };
        assert_eq!(rows("", Some(&Scope::Trash), &f), [Row::Empty(1), Row::Restore("1-0/a.md".into(), "Alt".into())]);
        let mut s = Switch::new(false, Some(Scope::Trash));
        s.fill(&f);
        assert_eq!(s.sel, 1, "Enter brings back, it doesn't empty");
        assert_eq!(rows("x", Some(&Scope::Trash), &f), []);
        let mut s = Switch::new(false, None);
        s.fill(&f);
        assert!(matches!(s.rows[s.sel], Row::Note(_)), "a label is never picked");
    }
}
