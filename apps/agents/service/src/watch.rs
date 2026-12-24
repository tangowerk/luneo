//! The folders in which the agents write their state (inotify: no cost while nothing happens).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::sync::{Mutex, OnceLock};

use inotify::{Inotify, WatchDescriptor, WatchMask, Watches};

use crate::{Ev, agy, claude, codex, opencode, pi};

#[derive(Clone, Copy, PartialEq)]
enum What {
    Claude,
    Other,
    Service,
}

struct Watching {
    watches: Watches,
    on: HashMap<WatchDescriptor, (What, PathBuf)>,
}

static NOW: OnceLock<Option<Mutex<Watching>>> = OnceLock::new();

/// Watches the folders that are there and aren't watched yet.
pub fn add(tx: &Sender<Ev>) {
    let Some(w) = NOW.get_or_init(|| start(tx.clone())) else { return };
    let mut w = w.lock().unwrap();
    let mut want: Vec<(What, PathBuf)> = claude::dir().into_iter().map(|d| (What::Claude, d)).collect();
    want.extend(agy::watched().into_iter().chain(codex::watched()).chain(pi::watched()).map(|d| (What::Other, d)));
    want.extend(opencode::dir().map(|d| (What::Service, d)));
    want.retain(|(_, d)| d.is_dir() && !w.on.values().any(|(_, o)| o == d));
    for (what, d) in want {
        let mask = match what {
            What::Claude | What::Service => WatchMask::CLOSE_WRITE | WatchMask::MOVED_TO | WatchMask::CREATE | WatchMask::DELETE,
            What::Other => WatchMask::MODIFY | WatchMask::CLOSE_WRITE | WatchMask::CREATE | WatchMask::DELETE,
        };
        match w.watches.add(&d, mask | WatchMask::ONLYDIR) {
            Ok(id) => drop(w.on.insert(id, (what, d))),
            Err(e) => eprintln!("luneo-lookout: {}: {e}", d.display()),
        }
    }
}

fn start(tx: Sender<Ev>) -> Option<Mutex<Watching>> {
    let mut ino = Inotify::init().map_err(|e| eprintln!("luneo-lookout: inotify: {e}")).ok()?;
    let watches = ino.watches();
    let read = move || {
        let mut buf = vec![0u8; 8192];
        while let Ok(events) = ino.read_events_blocking(&mut buf) {
            let (mut claude, mut soon, mut service) = (false, false, false);
            {
                let Some(Some(w)) = NOW.get() else { continue };
                let mut w = w.lock().unwrap();
                for e in events {
                    // The folder itself went: watched again once it is back.
                    if e.mask.contains(inotify::EventMask::IGNORED) {
                        w.on.remove(&e.wd);
                        continue;
                    }
                    let name = e.name.and_then(|n| n.to_str()).unwrap_or("");
                    match w.on.get(&e.wd).map(|x| x.0) {
                        Some(What::Claude) => claude |= name.ends_with(".json"),
                        Some(What::Other) => soon = true,
                        Some(What::Service) => service |= name.starts_with("service.json"),
                        None => {}
                    }
                }
            }
            for (_, ev) in [(claude, Ev::Claude), (soon, Ev::Soon), (service, Ev::Service)].into_iter().filter(|x| x.0) {
                if tx.send(ev).is_err() {
                    return;
                }
            }
        }
    };
    std::thread::Builder::new().name("watch".into()).spawn(read).ok()?;
    Some(Mutex::new(Watching { watches, on: HashMap::new() }))
}
