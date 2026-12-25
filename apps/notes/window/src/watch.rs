//! What reaches the window from outside: changes in the notes folder, and a second start that wants a note shown.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::time::Duration;

use inotify::{Inotify, WatchMask};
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
        loop {
            // The watches first: what changes while the folder is read is seen in the next round.
            let ino = Inotify::init().and_then(|i| {
                let what = WatchMask::CREATE | WatchMask::DELETE | WatchMask::MOVE | WatchMask::CLOSE_WRITE | WatchMask::DELETE_SELF | WatchMask::MOVE_SELF;
                i.watches().add(s.root(), what)?;
                for f in s.folders() {
                    let _ = i.watches().add(s.root().join(f), what);
                }
                Ok(i)
            });
            let seen = look(&s);
            if tx.send(Box::new(move |a: &mut Notes, cx| a.seen(cx, seen))).is_err() {
                return;
            }
            let mut buf = [0; 4096];
            match ino {
                Ok(mut i) => loop {
                    match i.read_events_blocking(&mut buf) {
                        // luneo's own files on their way are none.
                        Ok(mut ev) => {
                            if ev.any(|e| e.name.is_none_or(|n| !n.to_string_lossy().starts_with(".luneo-"))) {
                                break;
                            }
                        }
                        Err(e) => {
                            eprintln!("luneo-notes: {e}");
                            std::thread::sleep(Duration::from_secs(5));
                            break;
                        }
                    }
                },
                Err(e) => {
                    eprintln!("luneo-notes: {}: {e}", s.root().display());
                    std::thread::sleep(Duration::from_secs(5));
                }
            }
            // Several changes at once are one.
            std::thread::sleep(Duration::from_millis(80));
        }
    });
}

/// Hands note `id` to a window that is open already.
pub fn hand_over(id: u64) -> bool {
    let s = luneo_proto::apps::socket(crate::APP_ID).ok().and_then(|p| UnixStream::connect(p).ok());
    s.is_some_and(|mut s| writeln!(s, "{id}").is_ok())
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
            if let Ok(id) = line.trim().parse()
                && tx.send(Box::new(move |a: &mut Notes, cx| a.show_id(cx, id))).is_err()
            {
                return;
            }
        }
    });
}
