//! The Xbox (guide) button of a controller opens the Games window. While one of its games runs the button
//! opens the app's menu over the game (the launcher does, asked with SIGUSR1; the menu then has the controllers for itself),
//! in any other full screen game it is the game's. It is the app's (apps/games) one part in
//! luneod, which knows the lock screen, the focus and other games: while the app or its setting is off, no device is
//! open and nothing listens.
//!
//! The kernel is told to pass only this button (EVIOCSMASK), so nothing wakes up while somebody plays.
//! Others read the controller as well: Steam opens Big Picture unless its "Guide Button Focuses Steam" is off.

use std::fs::File;
use std::io::Read;
use std::os::fd::AsRawFd;
use std::path::Path;
use std::time::{Duration, Instant};

use calloop::generic::Generic;
use calloop::{Interest, Mode, PostAction, RegistrationToken};
use inotify::{Inotify, WatchMask};

use crate::app::App;

const DIR: &str = "/dev/input";
const EV_KEY: u32 = 1;
const BTN_SOUTH: usize = 0x130;
const BTN_MODE: usize = 0x13c;
const KEYS: usize = 0x300 / 8;
/// type, code and value behind the time.
const EVENT: usize = 24;

#[derive(Default)]
pub struct State {
    /// The look at /dev/input for new ones.
    watch: Option<RegistrationToken>,
    /// Names in /dev/input that are listened to.
    pads: Vec<(String, RegistrationToken)>,
    /// Steam shows some controllers a second time.
    last: Option<Instant>,
}

/// Follows the Games app and its setting.
pub fn sync(app: &mut App) {
    let on = crate::optional::flag(app, "games", "guide_button");
    if on && app.core.guide.watch.is_none() {
        start(app);
    } else if !on {
        let g = std::mem::take(&mut app.core.guide);
        g.watch.into_iter().chain(g.pads.into_iter().map(|p| p.1)).for_each(|t| app.handle().remove(t));
    }
    if !crate::optional::is_on("games")
        && let Some((pid, _)) = playing()
    {
        // Its game ends as with the window's own button; the launcher puts the TV set's mode back.
        // SAFETY: plain kill of luneo's own launcher.
        unsafe { libc::kill(pid, libc::SIGTERM) };
    }
}

fn start(app: &mut App) {
    // A guest shares the devices with the desktop around it: only when asked to (LUNEO_GUEST_PADS=1).
    if crate::guest() && std::env::var_os("LUNEO_GUEST_PADS").is_none() {
        return;
    }
    // ATTRIB: the rights come a moment after the device.
    let ino = match Inotify::init().and_then(|i| i.watches().add(DIR, WatchMask::CREATE | WatchMask::ATTRIB).map(|_| i)) {
        Ok(i) => i,
        Err(e) => return eprintln!("luneod: controllers: {e}"),
    };
    let mut buf = vec![0u8; 4096];
    let r = app.handle().insert_source(Generic::new(ino, Interest::READ, Mode::Level), move |_, ino, app: &mut App| {
        // SAFETY: reading events does not move or close the fd calloop watches.
        let ino = unsafe { ino.get_mut() };
        let mut new = Vec::new();
        while let Ok(events) = ino.read_events(&mut buf) {
            let before = new.len();
            new.extend(events.map(|e| e.name.map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()));
            if new.len() == before {
                break;
            }
        }
        new.sort();
        new.dedup();
        new.iter().for_each(|n| listen(app, n));
        Ok(PostAction::Continue)
    });
    match r {
        Ok(t) => app.core.guide.watch = Some(t),
        Err(e) => return eprintln!("luneod: controllers: {e}"),
    }
    for e in std::fs::read_dir(DIR).into_iter().flatten().flatten() {
        listen(app, &e.file_name().to_string_lossy());
    }
}

fn listen(app: &mut App, name: &str) {
    if !name.starts_with("event") || app.core.guide.pads.iter().any(|p| p.0 == name) {
        return;
    }
    use std::os::unix::fs::OpenOptionsExt;
    let Ok(f) = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC).open(Path::new(DIR).join(name)) else { return };
    if !is_pad(&f) {
        return;
    }
    if !only_guide(&f) {
        return eprintln!("luneod: controller {name}: {}", std::io::Error::last_os_error());
    }
    let own = name.to_string();
    let r = app.handle().insert_source(Generic::new(f, Interest::READ, Mode::Level), move |_, f, app: &mut App| {
        let mut buf = [0u8; EVENT * 16];
        loop {
            // SAFETY: reading does not move or close the fd calloop watches.
            match unsafe { f.get_mut() }.read(&mut buf) {
                Ok(n) if n > 0 => {
                    if buf[..n].chunks_exact(EVENT).any(pressed) {
                        button(app);
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return Ok(PostAction::Continue),
                // Unplugged or switched off.
                _ => {
                    app.core.guide.pads.retain(|p| p.0 != own);
                    return Ok(PostAction::Remove);
                }
            }
        }
    });
    if let Ok(t) = r {
        app.core.guide.pads.push((name.to_string(), t));
    }
}

fn is_pad(f: &File) -> bool {
    let mut bits = [0u8; KEYS];
    // EVIOCGBIT(EV_KEY, KEYS)
    let get = 0x8000_4520u32 | EV_KEY | (KEYS as u32) << 16;
    // SAFETY: the kernel writes at most KEYS bytes into the buffer.
    let ok = unsafe { libc::ioctl(f.as_raw_fd(), get as libc::Ioctl, bits.as_mut_ptr()) } >= 0;
    let has = |k: usize| bits[k / 8] >> (k % 8) & 1 == 1;
    ok && has(BTN_SOUTH) && has(BTN_MODE)
}

#[repr(C)]
struct InputMask {
    kind: u32,
    size: u32,
    codes: u64,
}

/// Lets only the guide button through to this reader; others get everything as before.
fn only_guide(f: &File) -> bool {
    let mut keys = [0u8; KEYS];
    keys[BTN_MODE / 8] = 1 << (BTN_MODE % 8);
    // The kernel refuses sizes that aren't whole longs.
    let kinds = [1u8 << EV_KEY, 0, 0, 0, 0, 0, 0, 0];
    [(EV_KEY, keys.as_slice()), (0, kinds.as_slice())].into_iter().all(|(kind, bits)| {
        let m = InputMask { kind, size: bits.len() as u32, codes: bits.as_ptr() as u64 };
        // SAFETY: EVIOCSMASK reads the struct and `size` bytes behind `codes`, both alive here.
        unsafe { libc::ioctl(f.as_raw_fd(), 0x4010_4593u32 as libc::Ioctl, &m) == 0 }
    })
}

fn pressed(e: &[u8]) -> bool {
    let n = |i: usize| u16::from_ne_bytes([e[i], e[i + 1]]);
    n(16) == EV_KEY as u16 && usize::from(n(18)) == BTN_MODE && i32::from_ne_bytes([e[20], e[21], e[22], e[23]]) == 1
}

/// The launcher of the Games window's game that runs, and whether it can open its menu now.
fn playing() -> Option<(i32, bool)> {
    let now = std::fs::read(luneo_proto::apps::dir("games").join("running.json")).ok()?;
    let now: serde_json::Value = serde_json::from_slice(&now).ok()?;
    let pid = i32::try_from(now["pid"].as_i64()?).ok().filter(|p| *p > 1)?;
    std::fs::read_to_string(format!("/proc/{pid}/comm")).is_ok_and(|n| n.trim() == "luneo-games").then_some((pid, now["menu"] == true))
}

fn button(app: &mut App) {
    let twice = app.core.guide.last.is_some_and(|t| t.elapsed() < Duration::from_millis(600));
    app.core.guide.last = Some(Instant::now());
    if twice || crate::lock::is_locked(app) {
        return;
    }
    if let Some((pid, menu)) = playing() {
        if menu {
            // SAFETY: plain kill of luneo's own launcher, which handles this signal (`menu`).
            unsafe { libc::kill(pid, libc::SIGUSR1) };
        }
        return;
    }
    if crate::games::in_game(app) {
        return;
    }
    if crate::palette::is_open(app) {
        crate::card::close(app);
    }
    crate::wmc::open_own(app, "luneo-games", "");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_press_of_this_button() {
        let e = |kind: u16, code: u16, value: i32| [&[0u8; 16][..], &kind.to_ne_bytes(), &code.to_ne_bytes(), &value.to_ne_bytes()].concat();
        assert!(pressed(&e(1, 0x13c, 1)));
        assert!(!pressed(&e(1, 0x13c, 0)) && !pressed(&e(1, 0x130, 1)) && !pressed(&e(3, 0x13c, 1)));
    }
}
