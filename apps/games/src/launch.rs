//! `luneo-games steam APPID`: starts a Steam game, stays while it runs and brings its window to the screen it belongs on.
//! Steam itself runs in a unit of its own and goes on afterwards.

use std::collections::{HashMap, HashSet};
use std::process::{Command, Stdio};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use crate::library::{self, Phase, Running};
use crate::menu::{self, Choice, Kind};
use crate::procs::{self, Frozen};
use crate::wait::{Ends, Waiter};
use crate::{MENU, STOP, WAKE, debug, screen, steam};

/// Steam may update itself or the game first, or ask something.
const PATIENCE: Duration = Duration::from_secs(20 * 60);
/// A game may start another program and end; that long nothing may run.
const GONE: Duration = Duration::from_secs(3);
/// Games go full screen by themselves, some a while after their window came. Later it is the user's doing.
const SETTLES: Duration = Duration::from_secs(10);
/// That long a game may take to go full screen by itself.
const ITSELF: Duration = Duration::from_secs(2);
/// Then quitting politely didn't work.
const POLITE: Duration = Duration::from_secs(10);

/// Whether a window has so many pixels of its own (`ratio`: `screen::pixel_ratio`). At scale 2 luneo-wm calls a game of
/// 1280x720 640x360, which would be a message.
fn at_least(w: &screen::Placed, ratio: f64, x: u32, y: u32) -> bool {
    // Halves were rounded.
    (w.size.0 + 1) as f64 * ratio > x as f64 && (w.size.1 + 1) as f64 * ratio > y as f64
}

/// The size of a window is wrong: `full` as chosen for the game, `age` since the window came.
fn wrong_size(monitor: bool, full: bool, w: &screen::Placed, ratio: f64, age: Duration) -> bool {
    // A message or a launcher keeps its size: stretched it would be hard to read.
    let at_least = |x, y| at_least(w, ratio, x, y);
    match (monitor, w.fullscreen) {
        // The TV set has no room for a window beside others.
        (false, false) => at_least(600, 400),
        (false, true) => false,
        (true, true) => !full && age < SETTLES,
        // Some games only know a window, or have it in their own settings (Dead or Alive 5).
        (true, false) => full && at_least(960, 540) && age > ITSELF && age < SETTLES,
    }
}

/// A game's window of a fixed size floats above the other apps (luneo-wm takes it for a dialog). Chosen as a window it
/// gets a place; messages and launchers keep floating.
fn wants_place(monitor: bool, full: bool, w: &screen::Placed, ratio: f64) -> bool {
    monitor && !full && w.floating && !w.fullscreen && at_least(w, ratio, 960, 540)
}

/// Hands `what` to Steam, which is started without its window if it doesn't run.
pub fn tell(what: &str) -> Result<(), String> {
    if procs::steam().is_none() {
        return start(Some(what));
    }
    // This one only passes it on.
    let mut c = Command::new("steam").arg(what).stdout(Stdio::null()).stderr(Stdio::null()).spawn().map_err(|e| format!("Steam: {e}"))?;
    std::thread::spawn(move || c.wait());
    Ok(())
}

/// Starts Steam without its window.
pub fn start(what: Option<&str>) -> Result<(), String> {
    let mut c = crate::unit("luneo-steam", "steam");
    c.arg("-silent");
    if debug::on() {
        c.arg("-cef-enable-debugging");
    }
    let done = c.args(what).output().map_err(|e| e.to_string())?;
    if done.status.success() { Ok(()) } else { Err(format!("Steam couldn't be started: {}", String::from_utf8_lossy(&done.stderr).trim())) }
}

pub fn run(id: u32) -> Result<(), String> {
    let path = steam::path(id);
    let state = crate::state_dir();
    std::fs::create_dir_all(&state).map_err(|e| format!("{}: {e}", state.display()))?;
    let _lock = crate::alone(&state)?;
    let waiter = Waiter::new();
    crate::menu_signals();
    let known = library::played().remove(&path).unwrap_or_default();
    let monitor = !known.tv;
    let full = known.full || known.tv;
    // Before the game: it asks for the screen's size at its start. Put back when dropped.
    let _tv = if !monitor && screen::tv() { Some(screen::Screen::look(luneo_wmconf::default_path(), &state, &known.look)?) } else { None };
    let to = screen::outputs().into_iter().find(|o| o.0.starts_with("NET-") != monitor);
    let to = to.ok_or(if monitor { "No monitor found." } else { "The TV set isn't on. The game's page can put it on the monitor." })?.0;
    let title = steam::name_of(id).unwrap_or_else(|| "Game".into());
    let mut running = Running::steam(path, monitor)?;
    // Steam opens its own window for a start, some time around the game's first: closed once, unless it was there before.
    let mut steam_open = screen::steam_window().is_some();
    tell(&format!("steam://rungameid/{id}"))?;
    let begun = Instant::now();
    // The game's windows, and how often each was placed: games make a new one for another resolution.
    let mut placed: HashMap<u64, (u32, Instant)> = HashMap::new();
    // Once each: afterwards the user may let it float.
    let mut given: HashSet<u64> = HashSet::new();
    // Once each as well, for the resolution chosen.
    let mut sized: HashSet<u64> = HashSet::new();
    let mut ratio = 1.0;
    let (mut top, mut seen, mut asked): (Option<i32>, Option<Instant>, Option<Instant>) = (None, None, None);
    let mut rests: Option<Frozen> = None;
    let mut ends: Option<Ends> = None;
    loop {
        // New windows come at the start, for a new resolution, and rarely later.
        let ms = match () {
            _ if top.is_none() || asked.is_some() => 100,
            _ if begun.elapsed() < Duration::from_secs(120) => 250,
            _ => 2000,
        };
        waiter.sleep(ends.as_ref().filter(|_| top.is_some()), Duration::from_millis(ms));
        // Its process while it lives, else a look at all of them.
        let before = top;
        top = top.filter(|p| procs::reaper_is(*p, id)).or_else(|| procs::reaper(id));
        if top != before {
            ends = top.and_then(Ends::of);
        }
        let Some(reaper) = top else {
            if seen.is_some_and(|t| t.elapsed() > GONE) || (seen.is_some() && asked.is_some()) {
                return Ok(());
            }
            if seen.is_none() && STOP.load(Ordering::Relaxed) {
                debug::stop(id);
                return Ok(());
            }
            if seen.is_none() && begun.elapsed() > PATIENCE {
                return Err("Steam didn't start the game.".into());
            }
            continue;
        };
        if seen.is_none() {
            running.phase(Phase::Runs)?;
        }
        seen = Some(Instant::now());
        if rests.is_none() {
            for w in screen::windows_of(id, |p| procs::is_below(p, reaper)) {
                // Only now, it may have asked something in it. Later the user may have opened it.
                if !steam_open
                    && begun.elapsed() < Duration::from_secs(120)
                    && let Some(s) = screen::steam_window()
                {
                    steam_open = true;
                    screen::close_window(s);
                    screen::focus_window(w.id);
                }
                if !placed.contains_key(&w.id) {
                    ratio = screen::pixel_ratio();
                }
                // Before its place: the game needn't draw in that one's size first.
                if monitor && !full && known.pixels != [0, 0] && at_least(&w, ratio, 960, 540) && sized.insert(w.id) {
                    screen::set_resolution(w.id, known.pixels);
                }
                let (n, came) = placed.entry(w.id).or_insert((0, Instant::now()));
                // With a place of its own the game is settled: full screen is the user's doing then (Super+F).
                let size = !given.contains(&w.id) && wrong_size(monitor, full, &w, ratio, came.elapsed());
                let wrong = !w.output.is_empty() && (w.output != to || size);
                if wrong && *n < 3 {
                    *n += 1;
                    screen::place_window(w.id, &to, full && (size || w.fullscreen));
                } else if came.elapsed() > ITSELF / 2 && wants_place(monitor, full, &w, ratio) && given.insert(w.id) {
                    screen::give_place(w.id);
                }
            }
        }
        let (wants, wake) = (MENU.swap(false, Ordering::Relaxed), WAKE.swap(false, Ordering::Relaxed));
        if asked.is_none() && (wants || (wake && rests.is_some())) {
            let frozen = rests.take().unwrap_or_else(|| Frozen::new(procs::below(reaper)));
            // The Xbox button may have opened Steam's overlay as well.
            let kind = if wants && debug::overlay(id, false) { Kind::Steam } else { Kind::Bare };
            let choice = if wants { menu::ask(&to, &title, kind, || STOP.load(Ordering::Relaxed) || !procs::reaper_is(reaper, id)) } else { None };
            // Pressed while the menu was open.
            MENU.store(false, Ordering::Relaxed);
            if choice == Some(Choice::Games) {
                rests = Some(frozen);
                running.phase(Phase::Rests)?;
                screen::show_games();
                continue;
            }
            drop(frozen);
            running.phase(Phase::Runs)?;
            screen::windows_of(id, |p| procs::is_below(p, reaper)).last().inspect(|w| screen::focus_window(w.id));
            match choice {
                Some(Choice::Overlay) => _ = debug::overlay(id, true),
                Some(Choice::Quit) => STOP.store(true, Ordering::Relaxed),
                _ => {}
            }
        }
        if STOP.swap(false, Ordering::Relaxed) {
            // A sleeping one couldn't answer.
            rests = None;
            if running.now().phase == Phase::Stuck {
                procs::signal(&procs::below(reaper), libc::SIGKILL);
            } else if asked.is_none() {
                running.phase(Phase::Ends)?;
                screen::windows_of(id, |p| procs::is_below(p, reaper)).iter().for_each(|w| screen::close_window(w.id));
                asked = Some(Instant::now());
            }
        }
        if running.now().phase == Phase::Ends && asked.is_some_and(|t| t.elapsed() > POLITE) {
            running.phase(Phase::Stuck)?;
            match menu::ask(&to, &title, Kind::Stuck, || STOP.load(Ordering::Relaxed) || !procs::reaper_is(reaper, id)) {
                Some(Choice::Force) => STOP.store(true, Ordering::Relaxed),
                // It gets its time; the next quit asks again.
                Some(_) => {
                    running.phase(Phase::Runs)?;
                    asked = None;
                }
                None => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_screen_is_the_users_choice() {
        let w = |size, fullscreen| screen::Placed { id: 1, output: "DP-2".into(), fullscreen, size, floating: true };
        let s = Duration::from_secs;
        // Chosen for a game that opens a window: it gets time to do it itself, later it is the user's doing.
        assert!(!wrong_size(true, true, &w((1280, 720), false), 1.0, s(1)));
        assert!(wrong_size(true, true, &w((1280, 720), false), 1.0, s(3)));
        assert!(!wrong_size(true, true, &w((1280, 720), false), 1.0, s(60)));
        assert!(!wrong_size(true, true, &w((2560, 1440), true), 1.0, s(3)));
        // A window chosen.
        assert!(wrong_size(true, false, &w((2560, 1440), true), 1.0, s(1)));
        assert!(!wrong_size(true, false, &w((1280, 720), false), 1.0, s(3)));
        assert!(wants_place(true, false, &w((1284, 724), false), 1.0));
        assert!(!wants_place(true, false, &w((400, 180), false), 1.0));
        assert!(!wants_place(true, true, &w((1284, 724), false), 1.0));
        // The same windows on a screen of scale 2.
        assert!(wants_place(true, false, &w((642, 362), false), 2.0));
        assert!(!wants_place(true, false, &w((200, 90), false), 2.0));
        assert!(wrong_size(true, true, &w((640, 360), false), 2.0, s(3)));
        assert!(!wrong_size(true, true, &w((200, 90), false), 2.0, s(3)));
        // Messages stay as they are, on the TV set as well.
        assert!(!wrong_size(true, true, &w((400, 180), false), 1.0, s(3)));
        assert!(!wrong_size(false, true, &w((400, 180), false), 1.0, s(3)));
        assert!(wrong_size(false, true, &w((640, 480), false), 1.0, s(1)));
    }
}
