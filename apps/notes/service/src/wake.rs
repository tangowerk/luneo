//! Wakes the service at a time of day. The clock on the wall counts, not the time that passed: after a night asleep
//! what came due meanwhile is said at once, and a clock that was set is noticed.

use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::Arc;
use std::sync::mpsc::Sender;

use crate::Ev;

pub struct Clock(Arc<OwnedFd>);

impl Clock {
    pub fn start(tx: Sender<Ev>) -> Result<Clock, String> {
        // SAFETY: a new fd or -1.
        let fd = unsafe { libc::timerfd_create(libc::CLOCK_REALTIME, libc::TFD_CLOEXEC) };
        if fd < 0 {
            return Err(format!("timerfd: {}", std::io::Error::last_os_error()));
        }
        // SAFETY: just made, owned here only.
        let fd = Arc::new(unsafe { OwnedFd::from_raw_fd(fd) });
        let mine = fd.clone();
        std::thread::spawn(move || {
            loop {
                let mut n = 0u64;
                // SAFETY: eight bytes into an u64. It fails with ECANCELED when the clock was set: time to look, too.
                let r = unsafe { libc::read(mine.as_raw_fd(), (&raw mut n).cast(), 8) };
                let e = std::io::Error::last_os_error();
                if r < 0 && e.raw_os_error() == Some(libc::EINTR) {
                    continue;
                }
                if r < 0 && e.raw_os_error() != Some(libc::ECANCELED) {
                    return eprintln!("luneo-remind: timer: {e}");
                }
                if tx.send(Ev::Time).is_err() {
                    return;
                }
            }
        });
        Ok(Clock(fd))
    }

    /// At `epoch`; None: only when the clock is set.
    pub fn set(&self, epoch: Option<i64>) {
        // Far away instead of never, so that a set clock is still noticed.
        let at = epoch.unwrap_or(i64::from(u32::MAX));
        let zero = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        let t = libc::itimerspec { it_interval: zero, it_value: libc::timespec { tv_sec: at.max(1) as libc::time_t, tv_nsec: 0 } };
        // SAFETY: a valid fd and a valid itimerspec.
        if unsafe { libc::timerfd_settime(self.0.as_raw_fd(), libc::TFD_TIMER_ABSTIME | libc::TFD_TIMER_CANCEL_ON_SET, &t, std::ptr::null_mut()) } < 0 {
            let e = std::io::Error::last_os_error();
            // The clock was set a moment ago: the timer is set all the same.
            if e.raw_os_error() != Some(libc::ECANCELED) {
                eprintln!("luneo-remind: timer: {e}");
            }
        }
    }
}
