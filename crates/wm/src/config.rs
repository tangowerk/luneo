//! luneo-wm's own sections of luneo.toml (W8, docs/w8-luneo-wm.md): `[[output]]`, `[input]`,
//! `[look]` and `[[window_rule]]`, parsed by the shared crate luneo-wmconf. luneo-wm only reads
//! the file (luneod writes it: Setup, the migration from `[hypr]`) and works without luneod.
//!
//! The file is `$LUNEO_CONFIG`, else `$XDG_CONFIG_HOME/luneo/luneo.toml` (luneod's path). Its
//! folder is watched with inotify (an editor's or luneod's atomic rename counts as well as a
//! write); a burst of events is read once, `DEBOUNCE` after the last one. A file that doesn't parse
//! keeps the last good config and is logged once per distinct error; so does a file that is missing
//! or empty on reload (mid-save); at start a missing file is the default config. A folder that doesn't exist yet is waited for on the nearest existing parent.

use std::path::{Path, PathBuf};
use std::time::Duration;

use inotify::{EventMask, Inotify, WatchDescriptor, WatchMask};
use luneo_wmconf::WmConfig;
use smithay::reexports::calloop::generic::Generic;
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::reexports::calloop::{Interest, Mode, PostAction, RegistrationToken};

use crate::state::Wm;

const DEBOUNCE: Duration = Duration::from_millis(120);

pub struct Config {
    pub path: PathBuf,
    pub cur: WmConfig,
    /// The last error logged (the same one is not logged again).
    last_error: Option<String>,
    /// The armed debounce timer: every event re-arms it, so the reload comes after the last one.
    pending: Option<RegistrationToken>,
    /// Folders watched: the config's folder, or (while it is missing) the nearest parent.
    watched: Vec<(PathBuf, WatchDescriptor)>,
    watches: Option<inotify::Watches>,
}

impl Config {
    /// Reads the config at start (before the seat exists: the keyboard needs `[input]`).
    pub fn load() -> Config {
        let path = luneo_wmconf::default_path();
        let mut c = Config { path, cur: WmConfig::default(), last_error: None, pending: None, watched: Vec::new(), watches: None };
        match luneo_wmconf::load(&c.path) {
            Ok(cfg) => {
                eprintln!("luneo-wm: config {}", c.path.display());
                c.cur = cfg;
            }
            // No luneo.toml yet (a first login): defaults, nothing to warn about (os-tester S4).
            Err(_) if !c.path.exists() => eprintln!("luneo-wm: no {} yet: defaults", c.path.display()),
            Err(e) => c.error(e.0),
        }
        c
    }

    fn error(&mut self, msg: String) {
        // Before the first setting is saved there is no file: nothing to report.
        if !self.path.exists() && self.last_error.is_none() {
            return;
        }
        if self.last_error.as_deref() != Some(&msg) {
            eprintln!("luneo-wm: {msg} (keeping the last good config)");
            self.last_error = Some(msg);
        }
    }
}

/// The folder to watch for `path`: its own, else the nearest one that exists.
fn watch_dir(path: &Path) -> Option<PathBuf> {
    let mut d = path.parent()?.to_path_buf();
    loop {
        if d.is_dir() {
            return Some(d);
        }
        d = d.parent()?.to_path_buf();
    }
}

/// Starts watching the config's folder.
pub fn watch(wm: &mut Wm) {
    let ino = match Inotify::init() {
        Ok(i) => i,
        Err(e) => {
            eprintln!("luneo-wm: config watch: {e}");
            return;
        }
    };
    wm.conf.watches = Some(ino.watches());
    rewatch(wm);
    let mut buf = vec![0u8; 4096];
    let res = wm.handle.insert_source(Generic::new(ino, Interest::READ, Mode::Level), move |_, ino, wm: &mut Wm| {
        // SAFETY: reading events does not move or close the fd calloop watches.
        let ino = unsafe { ino.get_mut() };
        let name = wm.conf.path.file_name().map(|n| n.to_os_string());
        let parent = wm.conf.path.parent().map(Path::to_path_buf);
        let own_dir = parent.as_ref().is_some_and(|p| wm.conf.watched.iter().any(|(d, _)| d == p));
        let mut hit = false;
        let mut gone = Vec::new();
        while let Ok(events) = ino.read_events(&mut buf) {
            let mut any = false;
            for ev in events {
                any = true;
                // A watched folder deleted or moved away: its watch is dead (IGNORED follows);
                // forget it so `rewatch` watches the folder again (or a parent) when it is back.
                if ev.mask.intersects(EventMask::DELETE_SELF | EventMask::MOVE_SELF | EventMask::IGNORED) {
                    gone.push(ev.wd.clone());
                    hit = true;
                    continue;
                }
                // In the config's own folder only the file counts; in a parent anything may be
                // the missing folder appearing.
                hit |= !own_dir || ev.name.is_none() || ev.name.map(|n| n.to_os_string()) == name;
            }
            if !any {
                break;
            }
        }
        for wd in gone {
            if let Some(i) = wm.conf.watched.iter().position(|(_, w)| *w == wd) {
                let (_, wd) = wm.conf.watched.remove(i);
                // Already gone for a deleted folder; for a moved one it would still report.
                if let Some(w) = wm.conf.watches.as_mut() {
                    let _ = w.remove(wd);
                }
            }
        }
        if hit {
            // Now, not at the reload: a folder created and filled within the debounce is seen.
            rewatch(wm);
        }
        if hit {
            schedule(wm);
        }
        Ok(PostAction::Continue)
    });
    if let Err(e) = res {
        eprintln!("luneo-wm: config watch: {e}");
    }
}

/// Watches the config's folder (or its nearest existing parent while it is missing).
fn rewatch(wm: &mut Wm) {
    let Some(dir) = watch_dir(&wm.conf.path) else { return };
    if wm.conf.watched.iter().any(|(d, _)| *d == dir) {
        return;
    }
    let Some(w) = wm.conf.watches.as_mut() else { return };
    let mask = WatchMask::CLOSE_WRITE
        | WatchMask::MOVED_TO
        | WatchMask::MOVED_FROM
        | WatchMask::CREATE
        | WatchMask::DELETE
        | WatchMask::DELETE_SELF
        | WatchMask::MOVE_SELF;
    match w.add(&dir, mask) {
        Ok(wd) => wm.conf.watched.push((dir, wd)),
        Err(e) => eprintln!("luneo-wm: config watch {}: {e}", dir.display()),
    }
}

/// A reload `DEBOUNCE` after the last event of a burst.
fn schedule(wm: &mut Wm) {
    if let Some(t) = wm.conf.pending.take() {
        wm.handle.remove(t);
    }
    let t = wm.handle.insert_source(Timer::from_duration(DEBOUNCE), |_, _, wm| {
        wm.conf.pending = None;
        rewatch(wm);
        reload(wm);
        TimeoutAction::Drop
    });
    wm.conf.pending = t.ok();
}

/// Reads the file again and applies what changed.
pub fn reload(wm: &mut Wm) {
    // Missing or empty: a save in progress (or the file removed): keep what runs. Only the start
    // takes a missing file as the defaults.
    match std::fs::metadata(&wm.conf.path) {
        Ok(m) if m.len() > 0 => {}
        Ok(_) => return wm.conf.error(format!("{} is empty", wm.conf.path.display())),
        Err(e) => return wm.conf.error(format!("{}: {e}", wm.conf.path.display())),
    }
    let new = match luneo_wmconf::load(&wm.conf.path) {
        Ok(c) => c,
        Err(e) => {
            wm.conf.error(e.0);
            return;
        }
    };
    wm.conf.last_error = None;
    if new == wm.conf.cur {
        return;
    }
    let old = std::mem::replace(&mut wm.conf.cur, new);
    let new = &wm.conf.cur;
    let mut what = Vec::new();
    let (input, outputs, look, rules) =
        (old.input != new.input, old.outputs != new.outputs, old.look != new.look, old.window_rules != new.window_rules);
    let (games, focus, beams) = (old.games != new.games, old.focus != new.focus, old.beams != new.beams);
    for (changed, name) in
        [(input, "input"), (outputs, "output"), (look, "look"), (rules, "window_rule"), (games, "games"), (focus, "focus"), (beams, "beam")]
    {
        if changed {
            what.push(name);
        }
    }
    eprintln!("luneo-wm: config reloaded ({})", what.join(", "));
    if input {
        crate::input::config_changed(wm, &old.input);
    }
    if outputs {
        crate::screens::config_changed(wm);
    }
    if look {
        crate::look::config_changed(wm, &old.look);
    }
    if beams {
        crate::beam::config_changed(wm);
    }
    if focus {
        // Grey / darker windows change at once.
        wm.schedule_redraw();
    }
}
