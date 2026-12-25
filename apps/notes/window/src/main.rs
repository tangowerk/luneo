//! luneo-notes: the notes in their own window. The text is in the middle, at the right what belongs to it; everything else
//! is a switcher away (Ctrl+P). The notes are Markdown files (luneo-notes-store); there is no service: what another
//! program changes is seen through the folder.
//!
//! `luneo-notes [--note ID | --tasks 1] [--theme T] [--override K=V]… [--scale120 N]`, `luneo-notes --quick`: the small popup

mod bar;
mod format;
mod md;
mod page;
mod pictures;
mod quick;
mod side;
mod switch;
mod tasks;
mod view;
mod watch;

use std::collections::BTreeSet;
use std::time::{Duration, Instant, SystemTime};

use luneo_kit::desk;
use luneo_kit::input::{Edit, Input};
use luneo_kit::window::Shape;
use luneo_kit::window::keyboard::{KeyEvent, Keysym};
use luneo_kit::{Cx, Hits, Options, Paste, Pointer, ThemeArgs};
use luneo_notes_store::{INBOX, Note, Saved, Stamp, Store, task};
use luneo_render::Canvas;
use serde_json::json;

use crate::bar::Tool;
use crate::page::{Did, In, Page};
use crate::switch::{From, Row, Scope, Switch};
use crate::tasks::Tasks;
use crate::watch::Want;

pub const APP_ID: &str = "luneo-notes";
/// How long after the last key the note is written.
const SAVE: Duration = Duration::from_millis(700);

/// What a click hits.
#[derive(Clone, PartialEq, Debug)]
pub enum Hit {
    Text,
    In(In),
    Open(String),
    /// A task of the note: the byte its line begins at.
    Task(usize),
    New,
    Switch(Option<Scope>),
    Move,
    Delete,
    Help,
    Row(usize),
    Field,
    /// Beside the switcher.
    Beside,
    Undo,
    /// The tasks of all notes; a row of them, its box, the field for a new one.
    Tasks,
    TaskRow(usize),
    TaskBox(usize),
    TaskField,
    ClearNote,
    /// A button over the text.
    Tool(Tool),
    /// A folder in the list of all notes.
    Fold(String),
    /// The question before the trash is emptied, and its answers.
    Asked,
    Yes,
    No,
}

/// The question before the trash is emptied.
pub struct Ask {
    pub notes: usize,
    /// Which answer Enter gives.
    pub yes: bool,
}

/// The note on the page.
pub struct Open {
    /// None: a new one that has no file yet.
    pub path: Option<String>,
    /// Where a new one goes.
    pub folder: String,
    stamp: Option<Stamp>,
    /// Its text as it is in the file.
    saved: String,
    pub changed: SystemTime,
}

pub struct Notes {
    pub store: Store,
    pub all: Vec<Note>,
    pub folders: Vec<String>,
    pub trash: usize,
    pub ready: bool,
    pub open: Open,
    pub page: Page,
    pub scroll: f32,
    pub max: f32,
    pub side_scroll: f32,
    pub side_max: f32,
    /// What is in the open note, under the list: where it begins, how far it scrolls, how far it is.
    pub low: (f32, f32, f32),
    /// The cursor moved: it is brought into view.
    pub follow: bool,
    /// Which change a timer was set for.
    typed: u64,
    pub switch: Option<Switch>,
    pub hits: Hits<Hit>,
    pub hover: Option<Hit>,
    press: Option<(f32, f32, Hit)>,
    pub note: Option<String>,
    note_at: Instant,
    /// What the message offers to take back.
    pub undo: Option<Undo>,
    pub help: bool,
    pub focused: bool,
    /// Asked for before the folder was read.
    want: Option<Want>,
    /// Shown instead of the note.
    pub tasks: Option<Tasks>,
    pub ask: Option<Ask>,
    /// Folders whose notes the right column doesn't list.
    pub folded: BTreeSet<String>,
    /// Goes up with every other note on the page.
    pub seat: u64,
}

/// What a message offers to take back.
pub enum Undo {
    /// A deleted note, by its key in the trash.
    Delete(String),
    /// A ticked task: note, byte, line.
    Tick(String, usize, String),
}

impl Notes {
    fn new(store: Store, want: Option<Want>) -> Notes {
        let mut page = Page::default();
        page.pics.store = Some(store.clone());
        Notes {
            store, all: Vec::new(), folders: Vec::new(), trash: 0, ready: false, open: fresh(INBOX), page, scroll: 0.0, max: 0.0,
            side_scroll: 0.0, side_max: 0.0, low: (0.0, 0.0, 0.0), follow: false, typed: 0, switch: None, hits: Hits::default(), hover: None, press: None, note: None,
            note_at: Instant::now(), undo: None, help: false, focused: true, want, tasks: None, ask: None, folded: side::folded(), seat: 0,
        }
    }

    pub fn say(&mut self, cx: &mut Cx<Self>, s: impl Into<String>) {
        (self.note, self.note_at, self.undo) = (Some(s.into()), Instant::now(), None);
        cx.after(Duration::from_millis(8100), |a: &mut Notes, cx| {
            if a.note_at.elapsed() >= Duration::from_secs(8) {
                (a.note, a.undo) = (None, None);
                cx.redraw();
            }
        });
        cx.redraw();
    }

    fn dirty(&self) -> bool {
        self.page.text() != self.open.saved
    }

    /// The folder was read (again).
    fn seen(&mut self, cx: &mut Cx<Self>, s: watch::Seen) {
        (self.all, self.folders, self.trash) = (s.notes, s.folders, s.trash);
        if !self.ready {
            self.ready = true;
            let want = self.want.take();
            let first = self.all.iter().find(|n| want == Some(Want::Note(n.id()))).or(self.all.first()).map(|n| n.path.clone());
            if want == Some(Want::Tasks) {
                self.tasks = Some(Tasks::new(&self.all));
            }
            if let Some(p) = first {
                self.load(cx, &p);
            }
            cx.show();
        } else if let Some(p) = self.open.path.clone() {
            match self.store.read(&p) {
                Ok((t, stamp)) if t != self.open.saved => {
                    // Written elsewhere. What is being typed here is kept apart when it is saved.
                    if !self.dirty() {
                        self.page.follow(&t);
                        (self.open.saved, self.open.stamp) = (t, Some(stamp));
                    }
                }
                Err(_) if !self.store.root().join(&p).exists() && !self.dirty() => self.leave(cx),
                _ => {}
            }
            if let Some(n) = self.all.iter().find(|n| Some(&n.path) == self.open.path.as_ref()) {
                self.open.changed = n.changed;
            }
        }
        self.page.retry();
        self.fill();
        if let Some(t) = self.tasks.as_mut() {
            t.fill(&self.all);
        }
        self.title(cx);
        cx.redraw();
    }

    /// The open note is gone: the newest one, or an empty page.
    fn leave(&mut self, cx: &mut Cx<Self>) {
        let gone = self.open.path.take();
        match self.all.iter().find(|n| Some(&n.path) != gone.as_ref()).map(|n| n.path.clone()) {
            Some(p) => self.load(cx, &p),
            None => self.blank(cx, INBOX),
        }
    }

    fn fill(&mut self) {
        let trashed = if self.trash > 0 && self.switch.is_some() { self.store.trashed() } else { Vec::new() };
        if let Some(s) = self.switch.as_mut() {
            s.fill(&From { notes: &self.all, folders: &self.folders, trashed: &trashed, tasks: tasks::count(&self.all, task::now()).0 });
        }
    }

    /// Another start or the service asks for it.
    pub fn want(&mut self, cx: &mut Cx<Self>, w: Want) {
        match w {
            _ if !self.ready => self.want = Some(w),
            Want::Note(id) => self.show_id(cx, id),
            Want::Tasks => self.show_tasks(cx),
        }
    }

    fn show_tasks(&mut self, cx: &mut Cx<Self>) {
        self.switch = None;
        // What was typed last counts too.
        self.page.settle();
        if !self.save(cx) {
            return;
        }
        self.reread();
        self.tasks = Some(Tasks::new(&self.all));
        self.title(cx);
        cx.redraw();
    }

    /// The open note as it is in the file now, without waiting for the folder's news.
    fn reread(&mut self) {
        let Some(p) = self.open.path.clone() else { return };
        self.again(&p);
    }

    fn again(&mut self, path: &str) {
        if let Ok(n) = self.store.note(path) {
            match self.all.iter_mut().find(|x| x.path == path) {
                Some(x) => *x = n,
                None => self.all.insert(0, n),
            }
        }
        if let Some(t) = self.tasks.as_mut() {
            t.fill(&self.all);
        }
    }

    /// Writes a task's line; the open note follows it.
    fn change(&mut self, cx: &mut Cx<Self>, path: &str, at: usize, old: &str, new: &str) -> bool {
        match self.store.change_line(path, at, old, new) {
            Ok(_) => {
                if self.open.path.as_deref() == Some(path)
                    && let Ok((t, stamp)) = self.store.read(path)
                {
                    self.page.follow(&t);
                    (self.open.saved, self.open.stamp) = (t, Some(stamp));
                }
                self.again(path);
                true
            }
            Err(e) => {
                self.say(cx, format!("Not changed: {e}"));
                false
            }
        }
    }

    fn tick_row(&mut self, cx: &mut Cx<Self>, i: usize) {
        let Some(tasks::Row::Task { path, task: t, .. }) = self.tasks.as_ref().and_then(|t| t.rows.get(i)).cloned() else { return };
        let new = task::ticked(&t.line, true);
        if self.change(cx, &path, t.at, &t.line, &new) {
            self.say(cx, format!("Done: {}", t.text));
            self.undo = Some(Undo::Tick(path, t.at, new));
        }
    }

    /// Shows a task in its note.
    fn open_row(&mut self, cx: &mut Cx<Self>, i: usize) {
        let Some(tasks::Row::Task { path, task: t, .. }) = self.tasks.as_ref().and_then(|t| t.rows.get(i)).cloned() else { return };
        self.go(cx, &path);
        if self.open.path.as_deref() == Some(&path) {
            self.page.go(t.at + t.line.len());
            self.follow = true;
        }
    }

    fn add_task(&mut self, cx: &mut Cx<Self>) {
        let Some(t) = self.tasks.as_mut() else { return };
        let text = t.input.text().trim().to_string();
        if text.is_empty() {
            return;
        }
        match self.store.add_task(INBOX, &text) {
            Ok(s) => {
                t.input = Input::new(1);
                // It may be the note that is open.
                if self.open.path.as_ref() == Some(&s.path)
                    && let Ok((t, stamp)) = self.store.read(&s.path)
                {
                    self.page.follow(&t);
                    (self.open.saved, self.open.stamp) = (t, Some(stamp));
                }
                self.again(&s.path);
            }
            Err(e) => self.say(cx, format!("Not kept: {e}")),
        }
    }

    /// A key while the tasks are shown.
    fn task_key(&mut self, cx: &mut Cx<Self>, e: &KeyEvent) {
        let Some(t) = self.tasks.as_mut() else { return };
        match (e.keysym, t.sel) {
            (Keysym::Escape, _) => {
                self.tasks = None;
                self.title(cx);
            }
            (Keysym::Up | Keysym::Down, _) => t.step(e.keysym == Keysym::Down),
            (Keysym::Return | Keysym::KP_Enter, None) => self.add_task(cx),
            (Keysym::Return | Keysym::KP_Enter, Some(i)) if cx.mods.ctrl => self.tick_row(cx, i),
            (Keysym::Return | Keysym::KP_Enter, Some(i)) => self.open_row(cx, i),
            (Keysym::space, Some(i)) => self.tick_row(cx, i),
            _ => {
                // Typing goes into the field.
                if e.utf8.as_deref().is_some_and(|s| !s.is_empty() && !s.chars().any(char::is_control)) || t.sel.is_none() {
                    t.sel = None;
                    match t.input.key(e, cx.mods) {
                        Edit::Copy(s) | Edit::Cut(s) => cx.copy_text(s),
                        Edit::Paste => cx.paste(),
                        _ => {}
                    }
                }
            }
        }
    }

    pub fn show_id(&mut self, cx: &mut Cx<Self>, id: u64) {
        // It may be newer than what was read last.
        if !self.all.iter().any(|n| n.id() == id) {
            let s = watch::look(&self.store);
            (self.all, self.folders, self.trash) = (s.notes, s.folders, s.trash);
        }
        match self.all.iter().find(|n| n.id() == id).map(|n| n.path.clone()) {
            Some(p) => self.go(cx, &p),
            None => self.say(cx, "This note isn't there any more"),
        }
    }

    /// Writes the note now. False: it could not, and the page still has what the file lacks.
    fn save(&mut self, cx: &mut Cx<Self>) -> bool {
        if !self.dirty() {
            return true;
        }
        let text = self.page.text().to_string();
        let r = match (&self.open.path, self.open.stamp) {
            // An empty new note is none.
            (None, _) if text.trim().is_empty() => return true,
            (Some(p), Some(st)) => self.store.save(p, &text, st),
            _ => self.store.create(&self.open.folder, &text),
        };
        match r {
            Ok(Saved { path, stamp, conflict }) => {
                if conflict {
                    self.say(cx, "Changed elsewhere meanwhile: both versions are kept, this is yours");
                }
                self.open.folder = path.rsplit_once('/').map_or("", |f| f.0).to_string();
                (self.open.path, self.open.stamp, self.open.saved, self.open.changed) = (Some(path), Some(stamp), text, SystemTime::now());
                self.title(cx);
                true
            }
            Err(e) => {
                self.say(cx, format!("Not saved: {e}"));
                false
            }
        }
    }

    /// Something was typed: written once the keys are quiet.
    fn changed(&mut self, cx: &mut Cx<Self>) {
        self.typed += 1;
        self.follow = true;
        let n = self.typed;
        cx.after(SAVE, move |a: &mut Notes, cx| {
            if a.typed == n {
                a.save(cx);
                cx.redraw();
            }
        });
    }

    fn title(&self, cx: &Cx<Self>) {
        if self.tasks.is_some() {
            return cx.set_title("Tasks · Notes");
        }
        let t = luneo_notes_store::text::plain(luneo_notes_store::text::title(self.page.text()));
        cx.set_title(&if t.is_empty() { "Notes".to_string() } else { format!("{t} · Notes") });
    }

    /// Puts a note on the page.
    fn load(&mut self, cx: &mut Cx<Self>, path: &str) {
        match self.store.read(path) {
            Ok((t, stamp)) => {
                self.seat += 1;
                self.page.set(&t);
                let changed = self.all.iter().find(|n| n.path == path).map_or_else(SystemTime::now, |n| n.changed);
                let folder = path.rsplit_once('/').map_or("", |f| f.0).to_string();
                self.open = Open { path: Some(path.into()), folder, stamp: Some(stamp), saved: t, changed };
                self.page.look_again(&self.open.folder);
                (self.scroll, self.low.2, self.follow) = (0.0, 0.0, false);
                self.title(cx);
            }
            Err(e) => self.say(cx, e),
        }
    }

    fn go(&mut self, cx: &mut Cx<Self>, path: &str) {
        (self.switch, self.tasks) = (None, None);
        self.page.settle();
        if self.open.path.as_deref() != Some(path) && self.save(cx) {
            self.load(cx, path);
        }
        self.title(cx);
        cx.redraw();
    }

    fn blank(&mut self, cx: &mut Cx<Self>, folder: &str) {
        self.seat += 1;
        self.open = fresh(folder);
        self.page.set("");
        self.page.look_again(folder);
        self.scroll = 0.0;
        self.title(cx);
    }

    /// A new note beside the one that is open.
    fn new_note(&mut self, cx: &mut Cx<Self>, title: &str) {
        let folder = match self.switch.take().and_then(|s| s.scope) {
            Some(Scope::Folder(f)) => f,
            _ if self.open.folder.is_empty() => INBOX.into(),
            _ => self.open.folder.clone(),
        };
        if !self.save(cx) {
            return;
        }
        self.tasks = None;
        self.blank(cx, &folder);
        if !title.is_empty() {
            self.page.insert(&format!("# {title}\n\n"));
            self.changed(cx);
        }
    }

    fn delete(&mut self, cx: &mut Cx<Self>) {
        // What was typed last goes into the trash with it.
        if !self.save(cx) {
            return;
        }
        let Some(p) = self.open.path.clone() else { return self.leave(cx) };
        match self.store.trash(&p) {
            Ok(key) => {
                self.all.retain(|n| n.path != p);
                self.leave(cx);
                self.say(cx, "Note deleted");
                self.undo = Some(Undo::Delete(key));
            }
            Err(e) => self.say(cx, format!("Not deleted: {e}")),
        }
    }

    fn restore(&mut self, cx: &mut Cx<Self>, key: &str) {
        match self.store.restore(key) {
            Ok(p) => {
                (self.note, self.undo) = (None, None);
                self.go(cx, &p);
            }
            Err(e) => self.say(cx, format!("Not brought back: {e}")),
        }
    }

    fn move_to(&mut self, cx: &mut Cx<Self>, folder: &str) {
        self.switch = None;
        if !self.save(cx) {
            return;
        }
        let Some(p) = &self.open.path else {
            // The links of its pictures begin at its folder.
            let old = std::mem::replace(&mut self.open.folder, folder.into());
            if let Some(t) = self.store.relinked(self.page.text(), &old, folder) {
                self.page.follow(&t);
            }
            self.page.look_again(folder);
            return;
        };
        match self.store.move_to(p, folder) {
            Ok(p) => {
                if let Ok((t, stamp)) = self.store.read(&p) {
                    if t != self.open.saved {
                        self.page.follow(&t);
                    }
                    (self.open.saved, self.open.stamp) = (t, Some(stamp));
                }
                (self.open.path, self.open.folder) = (Some(p), folder.into());
                self.page.look_again(folder);
            }
            Err(e) => self.say(cx, format!("Not moved: {e}")),
        }
    }

    fn open_switch(&mut self, moving: bool, scope: Option<Scope>) {
        self.switch = Some(Switch::new(moving, scope));
        self.fill();
    }

    fn pick(&mut self, cx: &mut Cx<Self>, row: Row) {
        match row {
            Row::Note(p) => self.go(cx, &p),
            Row::Into(s, _) => self.open_switch(false, Some(s)),
            Row::New(t) => self.new_note(cx, &t),
            Row::Move(f) => self.move_to(cx, &f),
            Row::Restore(k, _) => {
                self.switch = None;
                self.restore(cx, &k);
            }
            Row::Tasks(_) => self.show_tasks(cx),
            Row::Empty(n) => self.ask = Some(Ask { notes: n, yes: false }),
            Row::Label(_) => {}
        }
    }

    fn click(&mut self, cx: &mut Cx<Self>, h: Hit) {
        match h {
            Hit::Open(p) => self.go(cx, &p),
            Hit::Task(at) | Hit::In(In::Tick(at)) => {
                self.page.tick(at);
                self.changed(cx);
                self.follow = false;
            }
            Hit::In(In::Tag(t)) => self.open_switch(false, Some(Scope::Tag(t))),
            Hit::In(In::Link(u)) => open_link(u.as_ref()),
            Hit::Tool(t) => self.tool(cx, t),
            Hit::Fold(f) => side::fold(self, f),
            Hit::Yes => self.empty_trash(cx),
            Hit::No => self.ask = None,
            Hit::New => self.new_note(cx, ""),
            Hit::Switch(s) => self.open_switch(false, s),
            Hit::Move => self.open_switch(true, None),
            Hit::Delete => self.delete(cx),
            Hit::Help => self.help = true,
            Hit::Row(i) => {
                if let Some(r) = self.switch.as_ref().and_then(|s| s.rows.get(i)).cloned() {
                    self.pick(cx, r);
                }
            }
            Hit::Beside => self.switch = None,
            Hit::Undo => match self.undo.take() {
                Some(Undo::Delete(k)) => self.restore(cx, &k),
                Some(Undo::Tick(p, at, l)) => {
                    if self.change(cx, &p, at, &l, &task::ticked(&l, false)) {
                        self.note = None;
                    }
                }
                None => {}
            },
            Hit::ClearNote => (self.note, self.undo) = (None, None),
            Hit::Tasks => self.show_tasks(cx),
            Hit::TaskRow(i) => self.open_row(cx, i),
            Hit::TaskBox(i) => self.tick_row(cx, i),
            Hit::Text | Hit::Field | Hit::TaskField | Hit::Asked | Hit::In(In::Picture(_)) => {}
        }
    }

    /// A button over the text.
    fn tool(&mut self, cx: &mut Cx<Self>, t: Tool) {
        match t {
            Tool::Format(f) if !self.page.format(f) => return,
            Tool::Format(_) => {}
            Tool::Rule => self.page.put_line("---", true),
            Tool::Picture => return self.pick_pictures(cx),
        }
        self.changed(cx);
    }

    fn empty_trash(&mut self, cx: &mut Cx<Self>) {
        (self.ask, self.switch) = (None, None);
        // A picture that was just put in counts as shown.
        if !self.save(cx) {
            return;
        }
        let r = self.store.empty_trash();
        self.trash = self.store.trashed().len();
        self.page.look_again(&self.open.folder);
        match r {
            Ok(()) => self.say(cx, "The trash is empty"),
            Err(e) => self.say(cx, format!("Not all could be deleted: {e}")),
        }
    }

    /// A key while the question is open.
    fn ask_key(&mut self, cx: &mut Cx<Self>, e: &KeyEvent, repeat: bool) {
        let Some(q) = self.ask.as_mut() else { return };
        match e.keysym {
            Keysym::Escape => self.ask = None,
            Keysym::Left | Keysym::Right | Keysym::Tab | Keysym::ISO_Left_Tab => q.yes = !q.yes,
            // Held down since the list, it answers nothing.
            Keysym::Return | Keysym::KP_Enter if !repeat => {
                if q.yes { self.empty_trash(cx) } else { self.ask = None }
            }
            _ => {}
        }
    }

    /// A key while the switcher is open.
    fn switch_key(&mut self, cx: &mut Cx<Self>, e: &KeyEvent) {
        let Some(s) = self.switch.as_mut() else { return };
        match e.keysym {
            Keysym::Escape => self.switch = None,
            Keysym::Up | Keysym::Down => s.step(e.keysym == Keysym::Down),
            Keysym::BackSpace if s.input.text().is_empty() => {
                if s.scope.take().is_some() {
                    self.fill();
                }
            }
            Keysym::Return | Keysym::KP_Enter => {
                if let Some(r) = s.rows.get(s.sel).cloned() {
                    self.pick(cx, r);
                }
            }
            _ => {
                let r = s.input.key(e, cx.mods);
                let changed = matches!(r, Edit::Changed | Edit::Cut(_));
                match r {
                    Edit::Copy(t) | Edit::Cut(t) => cx.copy_text(t),
                    Edit::Paste => cx.paste(),
                    _ => {}
                }
                if changed {
                    self.search();
                }
            }
        }
    }

    fn search(&mut self) {
        if let Some(s) = self.switch.as_mut() {
            s.typed(&From { notes: &self.all, folders: &self.folders, trashed: &[], tasks: 0 });
        }
        self.fill();
    }
}

fn fresh(folder: &str) -> Open {
    Open { path: None, folder: folder.into(), stamp: None, saved: String::new(), changed: SystemTime::now() }
}

fn open_link(u: &std::ffi::OsStr) {
    if let Err(e) = luneo_proto::spawn::command("xdg-open").arg(u).spawn() {
        eprintln!("luneo-notes: xdg-open: {e}");
    }
}

impl luneo_kit::App for Notes {
    fn paint(&mut self, cx: &mut Cx<Self>, c: &mut Canvas, w: f32, h: f32) {
        view::paint(self, cx, c, w, h);
    }

    fn key(&mut self, cx: &mut Cx<Self>, e: &KeyEvent, repeat: bool) {
        cx.redraw();
        if std::mem::take(&mut self.help) {
            return;
        }
        if self.ask.is_some() {
            return self.ask_key(cx, e, repeat);
        }
        let m = cx.mods;
        match e.keysym {
            Keysym::F1 => {
                self.help = true;
                return;
            }
            Keysym::p | Keysym::k | Keysym::f if m.ctrl => {
                let open = self.switch.as_ref().is_some_and(|s| !s.moving);
                if open { self.switch = None } else { self.open_switch(false, None) }
                return;
            }
            Keysym::n if m.ctrl => return self.new_note(cx, ""),
            Keysym::t if m.ctrl => {
                if self.tasks.take().is_none() { self.show_tasks(cx) } else { self.title(cx) }
                return;
            }
            Keysym::m if m.ctrl && self.tasks.is_none() => return self.open_switch(true, None),
            Keysym::D | Keysym::d if m.ctrl && m.shift && self.tasks.is_none() => return self.delete(cx),
            Keysym::s if m.ctrl => {
                self.save(cx);
                return;
            }
            _ => {}
        }
        if self.switch.is_some() {
            return self.switch_key(cx, e);
        }
        if self.tasks.is_some() {
            return self.task_key(cx, e);
        }
        match self.page.key(e, m, cx.size().1 - 80.0) {
            Did::No => {}
            Did::Moved => self.follow = true,
            Did::Changed => self.changed(cx),
            Did::Copy(s) => cx.copy_text(s),
            Did::Cut(s) => {
                cx.copy_text(s);
                self.changed(cx);
            }
            Did::Paste => cx.paste(),
        }
    }

    fn pointer(&mut self, cx: &mut Cx<Self>, x: f32, y: f32, p: Pointer) {
        match p {
            Pointer::Move => {
                match self.press.as_ref().map(|p| &p.2) {
                    Some(Hit::Text) => {
                        self.page.drag(x, y);
                        self.follow = true;
                        return cx.redraw();
                    }
                    Some(Hit::TaskField) => {
                        if let Some(t) = self.tasks.as_mut() {
                            t.input.drag(x, y);
                        }
                        return cx.redraw();
                    }
                    Some(Hit::Field) => {
                        if let Some(s) = self.switch.as_mut() {
                            s.input.drag(x, y);
                        }
                        return cx.redraw();
                    }
                    _ => {}
                }
                let h = self.hits.at(x, y).map(|h| h.1.clone());
                if h != self.hover {
                    cx.cursor(match h {
                        None | Some(Hit::Beside | Hit::Asked) => Shape::Default,
                        Some(Hit::Text | Hit::Field | Hit::TaskField | Hit::In(In::Picture(_))) => Shape::Text,
                        Some(_) => Shape::Pointer,
                    });
                    self.hover = h;
                    cx.redraw();
                }
            }
            Pointer::Leave => {
                self.hover = None;
                cx.redraw();
            }
            Pointer::Press { button: 0x110, clicks } => {
                self.help = false;
                let h = self.hits.at(x, y).map(|h| h.1.clone());
                match &h {
                    Some(Hit::In(In::Picture(p))) if clicks == 2 => open_link(p.as_os_str()),
                    Some(Hit::Text | Hit::In(In::Picture(_))) => {
                        if self.page.settle() {
                            self.changed(cx);
                        }
                        self.page.press(x, y, clicks, cx.mods.shift);
                    }
                    Some(Hit::TaskField) => {
                        if let Some(t) = self.tasks.as_mut() {
                            t.sel = None;
                            t.input.press(x, y, clicks, cx.mods.shift);
                        }
                    }
                    Some(Hit::Field) => {
                        if let Some(s) = self.switch.as_mut() {
                            s.input.press(x, y, clicks, cx.mods.shift);
                        }
                    }
                    _ => {}
                }
                self.press = h.map(|h| (x, y, h));
                cx.redraw();
            }
            Pointer::Release { button: 0x110 } => {
                cx.redraw();
                let Some((px, py, h)) = self.press.take() else { return };
                let moved = (x - px).abs().max((y - py).abs()) > 6.0;
                if !moved && self.hits.at(x, y).is_some_and(|q| q.1 == h) {
                    self.click(cx, h);
                }
            }
            Pointer::Scroll { dy, .. } => {
                if let Some(s) = self.switch.as_mut() {
                    s.scroll += dy;
                } else if let Some(t) = self.tasks.as_mut().filter(|_| x <= cx.size().0 - view::side_width(cx.size().0)) {
                    t.scroll += dy;
                } else if x > cx.size().0 - view::side_width(cx.size().0) && self.low.1 > 0.0 && y > self.low.0 {
                    self.low.2 = (self.low.2 + dy).clamp(0.0, self.low.1);
                } else if x > cx.size().0 - view::side_width(cx.size().0) {
                    self.side_scroll = (self.side_scroll + dy).clamp(0.0, self.side_max);
                } else {
                    self.scroll = (self.scroll + dy).clamp(0.0, self.max);
                }
                cx.redraw();
            }
            _ => {}
        }
    }

    fn pasted(&mut self, cx: &mut Cx<Self>, p: Paste) {
        if self.ask.is_some() {
            return;
        }
        let writes = self.switch.is_none() && self.tasks.is_none();
        let text = match p {
            Paste::Text(t) => t,
            Paste::Files(f) if writes && f.iter().all(|f| pictures::is_picture(f)) => return self.put_pictures(cx, f.into_iter().map(pictures::From::File).collect()),
            Paste::Picture(_, d) if writes => return self.put_pictures(cx, vec![pictures::From::Data(d)]),
            Paste::Picture(..) => return,
            Paste::Files(f) => f.iter().map(|f| f.to_string_lossy().into_owned()).collect::<Vec<_>>().join("\n"),
        };
        if let Some(s) = self.switch.as_mut() {
            s.input.insert(text.trim());
            self.search();
        } else if let Some(t) = self.tasks.as_mut() {
            t.sel = None;
            t.input.insert(text.trim());
        } else {
            let u = text.trim();
            // An address over a selection makes it a link.
            let link = ["https://", "http://"].iter().any(|p| u.starts_with(p)) && !u.contains(|c: char| c.is_whitespace() || "()<>".contains(c));
            if !(link && self.page.link_to(u)) {
                self.page.insert(&text);
            }
            self.changed(cx);
        }
        cx.redraw();
    }

    fn drag_over(&mut self, cx: &mut Cx<Self>, at: Option<(f32, f32)>) -> bool {
        let w = cx.size().0;
        at.is_some_and(|p| p.0 < w - view::side_width(w)) && self.switch.is_none() && self.tasks.is_none() && self.ask.is_none()
    }

    fn dropped(&mut self, cx: &mut Cx<Self>, x: f32, y: f32, p: Paste) {
        self.page.press(x, y, 1, false);
        self.pasted(cx, p);
    }

    fn focus(&mut self, cx: &mut Cx<Self>, on: bool) {
        self.focused = on;
        if !on {
            self.page.settle();
            self.save(cx);
        }
        cx.redraw();
    }

    fn themed(&mut self, _: &mut Cx<Self>) {
        self.page.themed();
    }

    /// The window stays while it holds what couldn't be written.
    fn close(&mut self, cx: &mut Cx<Self>) -> bool {
        self.page.settle();
        self.save(cx)
    }

    fn first_size(&self, _: f32) -> (u32, u32) {
        (1180, 820)
    }
}

/// The notes folder of the settings; the old notes of luneo come in once, here or in luneod, whoever is first.
fn store() -> Result<Store, String> {
    let v = desk::luneod("app.hello", json!({ "app": "notes" }), Some(Duration::from_millis(500))).unwrap_or_default();
    luneo_notes_store::root(v["settings"]["folder"].as_str().unwrap_or("")).map(Store::new)
}

fn run() -> Result<(), String> {
    let mut theme = ThemeArgs::default();
    let (mut given, mut scale120, mut want, mut small) = (false, 120, None, false);
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        if theme.take(&a, || args.next())? {
            given = true;
            continue;
        }
        match a.as_str() {
            "--scale120" => scale120 = args.next().and_then(|s| s.parse().ok()).ok_or("--scale120 needs a number")?,
            "--note" => want = Some(Want::Note(args.next().and_then(|s| s.parse().ok()).ok_or("--note needs a number")?)),
            // The number is luneod's: it says nothing.
            "--tasks" => (_, want) = (args.next(), Some(Want::Tasks)),
            "--quick" => small = true,
            "-h" | "--help" => {
                println!("usage: luneo-notes [--note ID | --tasks 1 | --quick] [--theme T] [--override K=V]… [--scale120 N]");
                return Ok(());
            }
            _ => return Err(format!("unknown argument {a}")),
        }
    }
    if want.is_some_and(watch::hand_over) {
        return Ok(());
    }
    if !given {
        theme = desk::theme().unwrap_or_default();
    }
    let store = store()?;
    let o = Options {
        app_id: if small { "luneo-notes-quick" } else { APP_ID },
        title: "Notes".into(),
        min_size: Some((380, 320)),
        theme: theme.theme(),
        scale120,
        image_budget: 24 << 20,
    };
    if small {
        return quick::run(o, store);
    }
    luneo_kit::run(o, |cx| {
        cx.hold(Duration::from_millis(200));
        store.make_folder("")?;
        watch::door(cx);
        watch::folder(cx, store.clone());
        Ok(Notes::new(store, want))
    })
    .map(|_| ())
}

fn main() {
    if let Err(e) = run() {
        eprintln!("luneo-notes: {e}");
        std::process::exit(1);
    }
}
