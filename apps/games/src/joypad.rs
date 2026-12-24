//! Controllers for our own windows (not for games: those are RetroArch's, `pad.rs`), by the kernel's joystick
//! interface. One thread sleeps until something is pressed; it lives as long as its [`Reader`], which a window
//! keeps only while it has the focus, so nothing wakes up while somebody plays.

use std::fs::File;
use std::io::Read;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::time::{Duration, Instant};

const DIR: &str = "/dev/input";
/// A direction repeats after this time.
const FIRST: Duration = Duration::from_millis(400);
/// Steam shows some controllers a second time: after one was used the others are quiet for a moment.
const ALONE: Duration = Duration::from_millis(300);

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Press {
    Up,
    Down,
    Left,
    Right,
    A,
    B,
    Y,
    /// The shoulder buttons.
    PrevTab,
    NextTab,
    /// The triggers.
    PageUp,
    PageDown,
}

/// Reads all controllers, also those that come later, until it is dropped.
pub struct Reader {
    _stop: OwnedFd,
}

impl Reader {
    /// `send` runs on the reader's thread; false ends it. `every`: how fast a direction repeats.
    pub fn new(every: fn(Press) -> Duration, send: impl FnMut(Press) -> bool + Send + 'static) -> Option<Reader> {
        let mut p = [0; 2];
        // SAFETY: plain syscall, the kernel writes both ends into the array.
        if unsafe { libc::pipe2(p.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
            return None;
        }
        // SAFETY: both are new and nobody else's.
        let (r, w) = unsafe { (OwnedFd::from_raw_fd(p[0]), OwnedFd::from_raw_fd(p[1])) };
        std::thread::Builder::new().name("luneo-pads".into()).spawn(move || read(&r, every, send)).ok()?;
        Some(Reader { _stop: w })
    }
}

fn read(stop: &OwnedFd, every: fn(Press) -> Duration, mut send: impl FnMut(Press) -> bool) {
    let watch = watch();
    let mut pads: Vec<Pad> = Vec::new();
    let mut leads: Option<(PathBuf, Instant)> = None;
    look(&mut pads);
    loop {
        let now = Instant::now();
        let wait = pads.iter().filter_map(|p| p.sticks.next(every)).min().map(|t| t.saturating_duration_since(now));
        // Rounded up, or the last part of a millisecond would be spent in a busy loop.
        let ms = wait.map_or(-1, |d| d.as_micros().div_ceil(1000) as i32);
        let one = |fd: RawFd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
        let mut fds = vec![one(stop.as_raw_fd()), one(watch.as_ref().map_or(-1, |w| w.as_raw_fd()))];
        fds.extend(pads.iter().map(|p| one(p.file.as_raw_fd())));
        // SAFETY: the array lives through the call and has the length given.
        let n = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, ms) };
        if fds[0].revents != 0 || (n < 0 && std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted) {
            return;
        }
        let now = Instant::now();
        let mut out = Vec::new();
        pads.retain_mut(|p| {
            let there = p.read(&mut out);
            out.extend(p.sticks.held(now, every).map(|a| (p.path.clone(), a)));
            there
        });
        for (path, a) in out {
            if leads.as_ref().is_some_and(|l| l.0 != path && now - l.1 < ALONE) {
                continue;
            }
            leads = Some((path, now));
            if !send(a) {
                return;
            }
        }
        if fds[1].revents != 0 {
            let mut buf = [0u8; 4096];
            while watch.as_ref().is_some_and(|mut w| matches!(w.read(&mut buf), Ok(n) if n > 0)) {}
            look(&mut pads);
        }
    }
}

/// Tells when something in /dev/input comes (its rights a moment later).
fn watch() -> Option<File> {
    // SAFETY: plain syscalls; the descriptor is new and nobody else's.
    unsafe {
        let fd = libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC);
        let f = (fd >= 0).then(|| File::from_raw_fd(fd))?;
        let dir = std::ffi::CString::new(DIR).ok()?;
        (libc::inotify_add_watch(fd, dir.as_ptr(), libc::IN_CREATE | libc::IN_ATTRIB) >= 0).then_some(f)
    }
}

fn look(pads: &mut Vec<Pad>) {
    for e in std::fs::read_dir(DIR).into_iter().flatten().flatten() {
        let path = e.path();
        if e.file_name().to_string_lossy().starts_with("js") && !pads.iter().any(|p| p.path == path) {
            pads.extend(Pad::open(path));
        }
    }
}

struct Pad {
    path: PathBuf,
    file: File,
    /// What the numbers of its buttons and axes are (BTN_…, ABS_…): they differ between controllers and between cable and Bluetooth.
    buttons: Vec<u16>,
    axes: Vec<u8>,
    sticks: Sticks,
}

impl Pad {
    fn open(path: PathBuf) -> Option<Pad> {
        let file = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC).open(&path).ok()?;
        let (mut buttons, mut axes) = (vec![0u16; 512], vec![0u8; 64]);
        let fd = file.as_raw_fd();
        // JSIOCGBTNMAP and JSIOCGAXMAP.
        // SAFETY: the kernel writes at most 1024 and 64 bytes, the sizes of the two.
        let ok = unsafe { libc::ioctl(fd, 0x8400_6a34u32 as libc::Ioctl, buttons.as_mut_ptr()) >= 0 && libc::ioctl(fd, 0x8040_6a32u32 as libc::Ioctl, axes.as_mut_ptr()) >= 0 };
        let sticks = Sticks::new(&axes);
        // Mice and tablets are joysticks to some kernels: a controller has the lower button of the four.
        (ok && buttons.contains(&0x130)).then_some(Pad { path, file, buttons, axes, sticks })
    }

    /// False: it is gone.
    fn read(&mut self, out: &mut Vec<(PathBuf, Press)>) -> bool {
        let mut e = [0u8; 8];
        loop {
            match self.file.read(&mut e) {
                Ok(8) => {}
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return true,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                _ => return false,
            }
            let (value, kind, number) = (i16::from_ne_bytes([e[4], e[5]]), e[6], e[7] as usize);
            // 0x80: how things were when it was opened.
            let press = match kind {
                1 if value == 1 => self.buttons.get(number).and_then(|b| button(*b)),
                2 | 0x82 => self.axes.get(number).and_then(|a| self.sticks.axis(*a, value, kind == 0x82)),
                _ => None,
            };
            out.extend(press.map(|p| (self.path.clone(), p)));
        }
    }
}

fn button(code: u16) -> Option<Press> {
    Some(match code {
        0x130 => Press::A,
        0x131 => Press::B,
        0x134 => Press::Y,
        0x136 => Press::PrevTab,
        0x137 => Press::NextTab,
        0x220 => Press::Up,
        0x221 => Press::Down,
        0x222 => Press::Left,
        0x223 => Press::Right,
        _ => return None,
    })
}

/// The left stick, the cross and the triggers.
#[derive(Default)]
struct Sticks {
    /// ABS codes of the triggers.
    triggers: [u8; 2],
    pulled: [bool; 2],
    stick: [i16; 2],
    cross: [i16; 2],
    /// The direction held, since when, and when it was reported last.
    held: Option<(Press, Instant, Instant)>,
    /// Held when it was opened (the press that brought the window up): counts once it was let go.
    stale: bool,
}

impl Sticks {
    fn new(axes: &[u8]) -> Sticks {
        // By Bluetooth GAS and BRAKE, and the right stick has the triggers' usual codes.
        Sticks { triggers: if axes.contains(&9) && axes.contains(&10) { [10, 9] } else { [2, 5] }, stale: true, ..Default::default() }
    }

    fn axis(&mut self, code: u8, value: i16, first: bool) -> Option<Press> {
        match code {
            0 | 1 => self.stick[code as usize] = value,
            16 | 17 => self.cross[code as usize - 16] = value,
            _ => {
                let i = self.triggers.iter().position(|t| *t == code)?;
                let was = self.pulled[i];
                self.pulled[i] = if was { value > -8000 } else { value > 8000 };
                return (self.pulled[i] && !was && !first).then_some([Press::PageUp, Press::PageDown][i]);
            }
        }
        None
    }

    fn direction(&self) -> Option<Press> {
        let [x, y] = if self.cross != [0, 0] { self.cross } else { self.stick }.map(i32::from);
        let far = 18_000;
        match () {
            _ if x.abs().max(y.abs()) < far => None,
            _ if y.abs() >= x.abs() => Some(if y < 0 { Press::Up } else { Press::Down }),
            _ => Some(if x < 0 { Press::Left } else { Press::Right }),
        }
    }

    /// What the held direction does now.
    fn held(&mut self, now: Instant, every: fn(Press) -> Duration) -> Option<Press> {
        let Some(want) = self.direction() else {
            (self.held, self.stale) = (None, false);
            return None;
        };
        if self.stale {
            return None;
        }
        match self.held {
            Some((a, since, _)) if a == want => {
                if self.next(every)? > now {
                    return None;
                }
                self.held = Some((a, since, now));
            }
            _ => self.held = Some((want, now, now)),
        }
        Some(want)
    }

    fn next(&self, every: fn(Press) -> Duration) -> Option<Instant> {
        self.held.map(|(a, since, last)| (since + FIRST).max(last + every(a)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn every(_: Press) -> Duration {
        Duration::from_millis(100)
    }

    #[test]
    fn directions_repeat() {
        let (mut s, t) = (Sticks::new(&[0, 1, 2, 5]), Instant::now());
        let at = |ms| t + Duration::from_millis(ms);
        // Held while it was opened.
        s.axis(1, 32767, true);
        assert_eq!((s.held(at(0), every), s.next(every)), (None, None));
        s.axis(1, 0, false);
        assert_eq!(s.held(at(1), every), None);
        s.axis(1, 32767, false);
        assert_eq!(s.held(at(10), every), Some(Press::Down));
        assert_eq!((s.held(at(300), every), s.next(every)), (None, Some(at(410))));
        assert_eq!((s.held(at(410), every), s.next(every)), (Some(Press::Down), Some(at(510))));
        // The cross goes first, and a new direction counts at once.
        s.axis(16, -32767, false);
        assert_eq!(s.held(at(420), every), Some(Press::Left));
        s.axis(16, 0, false);
        s.axis(1, 9000, false);
        assert_eq!((s.held(at(430), every), s.next(every)), (None, None));
    }

    #[test]
    fn triggers_once_per_pull() {
        let mut s = Sticks::new(&[0, 1, 2, 3, 4, 5]);
        assert_eq!(s.axis(5, -32767, true), None);
        assert_eq!([9000, 32767, 0, -32767, 32767].map(|v| s.axis(5, v, false).is_some()), [true, false, false, false, true]);
        // Bluetooth: Z and RZ are the right stick.
        let mut s = Sticks::new(&[0, 1, 2, 5, 9, 10]);
        assert_eq!((s.axis(5, 32767, false), s.axis(10, 32767, false)), (None, Some(Press::PageUp)));
    }
}
