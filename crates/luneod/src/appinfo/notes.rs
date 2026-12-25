//! The notes of the Notes feature as the frame, the search and agents have them: the ones of a directory or an app
//! (`app.note`, `app.notes`, `app.checklist`), and the general ones. A terminal's belong to the directory it is in (`~/…`),
//! any other app's to `app:<app id>`. They are the Markdown files of `luneo-notes-store`, the same ones the Notes window
//! writes; luneod reads only the folders it shows and remembers them until something in them changes.

use std::collections::HashMap;
use std::path::PathBuf;

use calloop::generic::Generic;
use calloop::{Interest, Mode, PostAction, RegistrationToken};
use inotify::{Inotify, WatchMask, Watches};
use luneo_notes_store::Store;
use luneo_proto::Call;
use serde_json::{Value as Json, json};

use crate::app::App;

/// The feature.
pub const ID: &str = "notes";
/// Notes that belong to no app: the inbox.
pub const GENERAL: &str = "general";
/// The longest note an action writes, in characters.
pub const MAX: usize = 20_000;

#[derive(Default)]
pub struct State {
    store: Option<Store>,
    /// The notes of the folders that were asked for.
    read: HashMap<String, Notes>,
    watch: Option<(RegistrationToken, Watches)>,
}

/// Those of one app, the newest first.
#[derive(Default, Clone, Debug, PartialEq)]
pub struct Notes {
    pub notes: Vec<Note>,
    pub list: Option<List>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Note {
    pub id: u64,
    /// Its file beneath the notes folder.
    pub path: String,
    pub title: String,
    pub text: String,
}

/// The checklist: a note that `app.checklist` wrote.
#[derive(Clone, Debug, PartialEq)]
pub struct List {
    pub id: u64,
    pub title: String,
    pub items: Vec<String>,
}

pub(crate) fn state_dir() -> PathBuf {
    std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))
        .unwrap_or_else(|| PathBuf::from("/tmp"))
        .join("luneo")
}

/// Follows the feature and its folder: at luneod's start and when a setting changes.
pub fn sync(app: &mut App) {
    let chosen = crate::optional::text(app, ID, "folder").unwrap_or_default();
    let on = crate::optional::is_on(ID);
    let store = match luneo_notes_store::root(&chosen) {
        Ok(r) if on => Some(Store::new(r)),
        Err(e) if on => {
            eprintln!("luneod: notes: {e}");
            None
        }
        _ => None,
    };
    let st = &mut app.ui.appinfo.notes;
    if st.store.as_ref().map(Store::root) == store.as_ref().map(Store::root) {
        return;
    }
    let old = std::mem::replace(st, State { store: store.clone(), ..State::default() });
    if let Some((t, _)) = old.watch {
        app.handle().remove(t);
    }
    if let Some(s) = store {
        // What luneo kept in one file before there was the feature.
        match luneo_notes_store::move_in(&s, &state_dir().join("workspace-notes.json"), GENERAL) {
            Ok(Some(m)) => eprintln!("luneod: notes: {} moved into the notes folder", m.notes),
            Ok(None) => {}
            Err(e) => eprintln!("luneod: notes: the old ones stay where they are: {e}"),
        }
        match s.settle_places(&state_dir().join("notes-before-terminal-folders")) {
            Ok(Some(n)) => eprintln!("luneod: notes: {n} moved to the folder of their directory"),
            Ok(None) => {}
            Err(e) => eprintln!("luneod: notes: not all are where they belong: {e}"),
        }
        watch(app);
    }
    super::changed(app);
}

fn watch(app: &mut App) {
    let ino = match Inotify::init() {
        Ok(i) => i,
        Err(e) => return eprintln!("luneod: notes: {e}"),
    };
    let watches = ino.watches();
    let mut buf = vec![0u8; 4096];
    let r = app.handle().insert_source(Generic::new(ino, Interest::READ, Mode::Level), move |_, ino, app: &mut App| {
        // SAFETY: reading events does not move or close the fd calloop watches.
        let ino = unsafe { ino.get_mut() };
        let mut hit = false;
        while let Ok(ev) = ino.read_events(&mut buf) {
            let mut any = false;
            for e in ev {
                any = true;
                // luneo's own files on their way are none.
                hit |= e.name.is_none_or(|n| !n.to_string_lossy().starts_with(".luneo-"));
            }
            if !any {
                break;
            }
        }
        if hit {
            forget(app);
        }
        Ok(PostAction::Continue)
    });
    match r {
        Ok(t) => app.ui.appinfo.notes.watch = Some((t, watches)),
        Err(e) => eprintln!("luneod: notes: {e}"),
    }
}

/// Something changed: what is shown is read again.
fn forget(app: &mut App) {
    let st = &mut app.ui.appinfo.notes;
    st.read.clear();
    super::changed(app);
}

impl State {
    /// Watches a folder; false: nothing would tell of a change, so nothing may be remembered.
    fn hears(&self, dir: PathBuf) -> bool {
        let what = WatchMask::CREATE | WatchMask::DELETE | WatchMask::MOVE | WatchMask::CLOSE_WRITE | WatchMask::DELETE_SELF | WatchMask::MOVE_SELF;
        self.watch.as_ref().is_some_and(|(_, w)| w.clone().add(dir, what).is_ok())
    }

    /// The same for a folder that may not be there yet: then the last one on the way tells of it.
    fn hears_of(&self, root: &std::path::Path, folder: &str) -> bool {
        let mut p = root.to_path_buf();
        let mut ok = self.hears(p.clone());
        let own = root.join(".luneo");
        ok &= !own.exists() || self.hears(own);
        for d in folder.split('/') {
            p.push(d);
            // Watched before anybody looks into it, so nothing slips through between.
            if !p.exists() {
                break;
            }
            ok &= self.hears(p.clone());
        }
        ok
    }

    fn notes(&mut self, key: &str) -> Notes {
        let Some(s) = self.store.clone() else { return Notes::default() };
        let folder = place(key);
        if let Some(n) = self.read.get(&folder) {
            return n.clone();
        }
        let known = self.hears_of(s.root(), &folder);
        let list = s.list(key);
        let mut out = Notes::default();
        for n in s.notes_in(&folder) {
            if Some(&n.path) == list.as_ref() {
                out.list = Some(List { id: n.id(), title: n.title, items: items(&n.text) });
            } else {
                out.notes.push(Note { id: n.id(), title: n.title, text: n.text, path: n.path });
            }
        }
        if known {
            self.read.insert(folder, out.clone());
        }
        out
    }
}

/// The lines of a list, without their boxes; ticked ones are done.
fn items(text: &str) -> Vec<String> {
    text.lines().filter_map(|l| l.trim_start().strip_prefix("- [ ] ")).map(str::to_string).collect()
}

fn store(app: &App) -> Result<Store, String> {
    app.ui.appinfo.notes.store.clone().ok_or_else(|| "Notes is switched off (Setup → Features)".into())
}

fn place(key: &str) -> String {
    luneo_notes_store::place(if key == GENERAL { "" } else { key })
}

/// The key an app's notes are kept under (B-199 S4): a terminal's directory, else
/// `app:<app id>`.
pub fn app_key(app: &mut App, id: u32) -> String {
    let term = app.core.wm.windows.iter().find(|w| w.id == id && crate::launch::is_terminal(&w.app_id)).cloned();
    if let Some(d) = term.and_then(|w| super::folder::here(app, &w)) {
        return d;
    }
    match crate::frame::key(app, id) {
        // The Notes window itself has none of its own.
        Some(k) if k == "app:luneo-notes" => GENERAL.into(),
        Some(k) if k.starts_with("dir:") => k["dir:".len()..].to_string(),
        Some(k) if !k.is_empty() => k,
        _ => {
            let a = app.core.wm.windows.iter().find(|w| w.id == id).map(|w| w.app_id.to_lowercase()).unwrap_or_default();
            format!("app:{a}")
        }
    }
}

fn checked(text: &str) -> Result<String, String> {
    match text.trim() {
        "" => Err("the note is empty".into()),
        t if t.chars().count() > MAX => Err(format!("the note is longer than {MAX} characters")),
        t => Ok(format!("{t}\n")),
    }
}

/// Adds a note to `key`; returns its id.
pub fn add_note(app: &mut App, key: &str, text: &str) -> Result<u64, String> {
    let (s, text) = (store(app)?, checked(text)?);
    let n = s.create(&place(key), &text)?;
    forget(app);
    Ok(luneo_notes_store::id(&n.path))
}

fn find(app: &mut App, key: &str, id: u64) -> Result<String, String> {
    let n = notes_of(app, key);
    n.notes.into_iter().find(|n| n.id == id).map(|n| n.path).ok_or_else(|| format!("no note {id} on {key}"))
}

/// Replaces a note's text; returns its id (a new title gives it another one) and the old text.
pub fn edit_note(app: &mut App, key: &str, id: u64, text: &str) -> Result<(u64, String), String> {
    let (s, text) = (store(app)?, checked(text)?);
    let path = find(app, key, id)?;
    let (old, stamp) = s.read(&path)?;
    let n = s.save(&path, &text, stamp)?;
    forget(app);
    Ok((luneo_notes_store::id(&n.path), old))
}

/// Removes a note (into the trash); returns its text.
pub fn remove_note(app: &mut App, key: &str, id: u64) -> Result<String, String> {
    let s = store(app)?;
    let path = find(app, key, id)?;
    let (old, _) = s.read(&path)?;
    s.trash(&path)?;
    forget(app);
    Ok(old)
}

/// Sets (or with no items removes) the checklist of `key`; returns the previous one. That goes into the trash: the user may
/// have written more into it.
pub fn set_list(app: &mut App, key: &str, title: &str, items: &[String]) -> Result<Option<List>, String> {
    let s = store(app)?;
    let old = notes_of(app, key).list;
    if let Some(p) = s.list(key) {
        s.trash(&p)?;
    }
    let line = |i: &String| format!("- [ ] {}\n", i.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(200).collect::<String>());
    let path = if items.is_empty() {
        None
    } else {
        let title = if title.trim().is_empty() { "List" } else { title.trim() };
        let body: String = items.iter().take(12).map(line).collect();
        Some(s.create(&place(key), &format!("# {title}\n\n{body}"))?.path)
    };
    let r = s.set_list(key, path.as_deref());
    forget(app);
    r.map(|()| old)
}

pub fn notes_of(app: &mut App, key: &str) -> Notes {
    app.ui.appinfo.notes.notes(key)
}

/// The key as it is now, for a note that is about to be written: a `cd` a moment ago counts.
pub fn app_key_now(app: &mut App, id: u32) -> String {
    super::folder::forget(app, id);
    app_key(app, id)
}

/// Whether a key is a directory's.
pub fn is_dir(key: &str) -> bool {
    key.starts_with('~') || key.starts_with('/')
}

/// Whether `call` only reads the notes of the directory the coding agent `pid` works in, or adds one there: that needs no
/// grant. A call that names no app means that directory then, never the app in front.
pub fn own_project(pid: i32, call: &mut Call) -> bool {
    let dir = std::fs::read_link(format!("/proc/{pid}/cwd")).ok().map(|d| crate::folders::tilde(&d));
    dir.is_some_and(|d| of_project(&d, call))
}

fn of_project(own: &str, call: &mut Call) -> bool {
    let p = &call.params;
    let free = call.name == "app.notes" || call.name == "app.note" && p["id"].is_null();
    let named = match &p["app"] {
        Json::Null => true,
        Json::String(s) => {
            let s = s.trim();
            s.is_empty() || s.strip_prefix("dir:").unwrap_or(s).trim_end_matches('/') == own
        }
        _ => false,
    };
    if !free || !named || !(p.is_object() || p.is_null()) {
        return false;
    }
    if call.params.is_null() {
        call.params = json!({});
    }
    call.params["app"] = json!(own);
    true
}

/// What introspection shows: how many of each app that was asked for, no texts.
pub fn state(app: &App) -> Json {
    let st = &app.ui.appinfo.notes;
    json!({
        "on": st.store.is_some(),
        "folders": st.read.iter().map(|(k, n)| (k.clone(), json!({ "notes": n.notes.len(), "list": n.list.as_ref().map(|l| l.items.len()) }))).collect::<serde_json::Map<_, _>>(),
    })
}

/// Opens the Notes window at a note.
pub fn open(app: &mut App, id: u64) {
    let call = Call { name: "notes.open".into(), params: json!({ "note": id }) };
    if let Err(e) = crate::actions::run(app, call, false, false, true) {
        eprintln!("luneod: notes: {}", e.message);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agents_reach_their_own_project_only() {
        let ask = |name: &str, params: Json| {
            let mut c = Call { name: name.into(), params };
            of_project("~/projects/x", &mut c).then_some(c.params)
        };
        let own = json!({ "app": "~/projects/x" });
        assert_eq!(ask("app.notes", Json::Null), Some(own.clone()));
        assert_eq!(ask("app.notes", json!({ "app": "dir:~/projects/x/" })), Some(own));
        assert_eq!(ask("app.note", json!({ "text": "a" })), Some(json!({ "text": "a", "app": "~/projects/x" })));
        for app in ["~/projects/y", "~/projects/x/../y", "general", "1", "0x5", "app:firefox"] {
            assert_eq!(ask("app.notes", json!({ "app": app })), None, "{app}");
        }
        assert_eq!(ask("app.notes", json!({ "app": 1 })), None);
        // Changing and removing what is there needs the grant.
        assert_eq!(ask("app.note", json!({ "text": "a", "id": 4 })), None);
        assert_eq!(ask("app.unnote", json!({ "id": 4 })), None);
        assert_eq!(ask("app.checklist", json!({ "items": [] })), None);
    }

    #[test]
    fn open_lines_of_a_list() {
        assert_eq!(items("# Todo\n\n- [ ] one\n- [x] done\n  - [ ] two\n"), ["one", "two"]);
    }
}
