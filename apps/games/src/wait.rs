//! Waits without looking again and again: a game's launcher sleeps until its game ends or a signal comes.

use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::atomic::{AtomicI32, Ordering};
use std::time::Duration;

/// The write end of the pipe the signal handlers knock on; -1: nobody waits.
static KNOCK: AtomicI32 = AtomicI32::new(-1);

/// For signal handlers: ends the `Waiter`'s sleep, also one that is only about to begin.
pub fn knock() {
    let fd = KNOCK.load(Ordering::Relaxed);
    if fd >= 0 {
        // SAFETY: write is async-signal-safe, the pipe is never closed; errno belongs to what was interrupted.
        unsafe {
            let errno = *libc::__errno_location();
            libc::write(fd, [1u8].as_ptr().cast(), 1);
            *libc::__errno_location() = errno;
        }
    }
}

/// Notices the end of a process that needn't be our child.
pub struct Ends(OwnedFd);

impl Ends {
    pub fn of(pid: i32) -> Option<Ends> {
        // SAFETY: plain syscall; the descriptor is new and nobody else's.
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) } as RawFd;
        (fd >= 0).then(|| Ends(unsafe { OwnedFd::from_raw_fd(fd) }))
    }
}

/// One per process: `new` before the signal handlers are set.
pub struct Waiter(RawFd);

impl Waiter {
    pub fn new() -> Waiter {
        let mut p = [-1; 2];
        // SAFETY: the kernel writes both ends into the array. They stay open for good, a handler may use them any time.
        if unsafe { libc::pipe2(p.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) } == 0 {
            KNOCK.store(p[1], Ordering::Relaxed);
        }
        Waiter(p[0])
    }

    /// Sleeps until a signal knocks or `game` ends, at most `most`.
    pub fn sleep(&self, game: Option<&Ends>, most: Duration) {
        let one = |fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
        // A negative descriptor is left out.
        let mut fds = [one(self.0), one(game.map_or(-1, |g| g.0.as_raw_fd()))];
        // SAFETY: the array lives through the call and has the length given.
        unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, most.as_millis() as i32) };
        if fds[0].revents != 0 {
            let mut buf = [0u8; 64];
            // SAFETY: the kernel writes at most the buffer's length; the pipe doesn't block.
            while unsafe { libc::read(self.0, buf.as_mut_ptr().cast(), buf.len()) } > 0 {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn a_knock_or_the_end_of_the_game_wakes() {
        let long = Duration::from_secs(20);
        let w = Waiter::new();
        // Before the sleep began: not lost.
        knock();
        let t = Instant::now();
        w.sleep(None, long);
        assert!(t.elapsed() < Duration::from_secs(5));
        // Heard once.
        let t = Instant::now();
        w.sleep(None, Duration::from_millis(50));
        assert!(t.elapsed() >= Duration::from_millis(50));
        let mut c = std::process::Command::new("sleep").arg("0.1").spawn().unwrap();
        let e = Ends::of(c.id() as i32);
        assert!(e.is_some());
        let t = Instant::now();
        w.sleep(e.as_ref(), long);
        assert!(t.elapsed() < Duration::from_secs(5));
        c.wait().unwrap();
        assert!(Ends::of(-5).is_none());
    }
}
