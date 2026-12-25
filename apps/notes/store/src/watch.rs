//! Follows the notes folder without asking it again and again.

use std::time::Duration;

use inotify::{Inotify, WatchMask};

use crate::Store;

/// Calls `f` now and after every change in the folder, until it says false. Blocks in between: for a thread of its own.
pub fn follow(s: &Store, mut f: impl FnMut() -> bool) {
    loop {
        // The watches first: what changes while `f` reads is seen in the next round.
        let ino = Inotify::init().and_then(|i| {
            let what = WatchMask::CREATE | WatchMask::DELETE | WatchMask::MOVE | WatchMask::CLOSE_WRITE | WatchMask::DELETE_SELF | WatchMask::MOVE_SELF;
            i.watches().add(s.root(), what)?;
            for f in s.folders() {
                let _ = i.watches().add(s.root().join(f), what);
            }
            Ok(i)
        });
        if !f() {
            return;
        }
        match ino.map_err(|e| e.to_string()).and_then(|mut i| changed(&mut i)) {
            // Several changes at once are one.
            Ok(()) => std::thread::sleep(Duration::from_millis(80)),
            Err(e) => {
                eprintln!("notes: {}: {e}", s.root().display());
                std::thread::sleep(Duration::from_secs(5));
            }
        }
    }
}

fn changed(i: &mut Inotify) -> Result<(), String> {
    let mut buf = [0; 4096];
    loop {
        // luneo's own files on their way are none.
        if i.read_events_blocking(&mut buf).map_err(|e| e.to_string())?.any(|e| e.name.is_none_or(|n| !n.to_string_lossy().starts_with(".luneo-"))) {
            return Ok(());
        }
    }
}
