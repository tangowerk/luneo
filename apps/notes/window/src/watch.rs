//! What reaches the window from outside: changes in the notes folder, and a second start that wants a note shown.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::time::Duration;

use luneo_kit::Cx;
use luneo_notes_store::{Note, Store};

use crate::Notes;

/// Everything the folder holds.
pub struct Seen {
    pub notes: Vec<Note>,
    pub folders: Vec<String>,
    pub trash: usize,
}

pub fn look(s: &Store) -> Seen {
    Seen { notes: s.notes(), folders: s.folders(), trash: s.trashed().len() }
}

fn thread(name: &str, f: impl FnOnce() + Send + 'static) {
    if let Err(e) = std::thread::Builder::new().name(name.into()).stack_size(512 << 10).spawn(f) {
        eprintln!("luneo-notes: thread {name}: {e}");
    }
}

/// Reads the folder now and again after every change; sleeps in between.
pub fn folder(cx: &Cx<Notes>, s: Store) {
    let tx = cx.sender();
    thread("folder", move || {
        s.sweep(std::time::SystemTime::now());
        luneo_notes_store::watch::follow(&s, || {
            let seen = look(&s);
            tx.send(Box::new(move |a: &mut Notes, cx| a.seen(cx, seen))).is_ok()
        });
    });
}

/// What another start or the service asks this window to show.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Want {
    Note(u64),
    Tasks,
}

impl Want {
    fn read(l: &str) -> Option<Want> {
        match l.trim() {
            "tasks" => Some(Want::Tasks),
            l => l.strip_prefix("note ")?.parse().ok().map(Want::Note),
        }
    }
}

/// Hands it to a window that is open already.
pub fn hand_over(w: Want) -> bool {
    let s = luneo_proto::apps::socket(crate::APP_ID).ok().and_then(|p| UnixStream::connect(p).ok());
    let l = match w {
        Want::Note(id) => format!("note {id}"),
        Want::Tasks => "tasks".into(),
    };
    s.is_some_and(|mut s| writeln!(s, "{l}").is_ok())
}

/// Hears what [`hand_over`] says.
pub fn door(cx: &Cx<Notes>) {
    let Ok(path) = luneo_proto::apps::socket(crate::APP_ID) else { return };
    let _ = std::fs::remove_file(&path);
    let l = match UnixListener::bind(&path) {
        Ok(l) => l,
        Err(e) => return eprintln!("luneo-notes: {}: {e}", path.display()),
    };
    let tx = cx.sender();
    thread("door", move || {
        for s in l.incoming().flatten() {
            let _ = s.set_read_timeout(Some(Duration::from_secs(1)));
            let mut line = String::new();
            let _ = BufReader::new(s).read_line(&mut line);
            if let Some(w) = Want::read(&line)
                && tx.send(Box::new(move |a: &mut Notes, cx| a.want(cx, w))).is_err()
            {
                return;
            }
        }
    });
}
