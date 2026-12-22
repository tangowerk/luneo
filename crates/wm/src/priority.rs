//! Precedence for the threads that have to be on time for a luneo-beam receiver (beam.rs), given by rtkit, the system
//! service that PipeWire uses too. Without it everything works as before, only less evenly on a busy computer.
//!
//! - The sending threads become real-time threads: they do little and wait most of the time. The compositor's own thread
//!   doesn't, it may be busy for long; it gets a better nice level.
//! - rtkit wants a limit on how long a real-time thread may run without a pause; the kernel kills a process beyond it.
//!   Shortly before that it sends SIGXCPU: all of them become normal threads then.
//! - Programs started from here don't inherit any of it (rtkit sets SCHED_RESET_ON_FORK).

use std::process::{Command, Stdio};
use std::sync::Once;
use std::sync::atomic::{AtomicI32, Ordering};

/// Below PipeWire's, whose sound is more urgent. rtkit allows up to 20.
const REALTIME: u32 = 10;
const NICE: i32 = -10;
/// Running without a pause, us: the warning, and rtkit's upper limit.
const WARN_US: u64 = 150_000;
const LIMIT_US: u64 = 200_000;

/// The real-time threads; 0: free.
static THREADS: [AtomicI32; 16] = [const { AtomicI32::new(0) }; 16];

/// While it lives its thread has real-time priority, if the system gives it.
pub struct Realtime(Option<usize>);

/// For the calling thread. Waits for rtkit's answer.
pub fn realtime() -> Realtime {
    static LIMIT: Once = Once::new();
    LIMIT.call_once(|| {
        // SAFETY: a handler that only makes async-signal-safe calls, and plain syscalls.
        unsafe {
            let handler: extern "C" fn(libc::c_int) = give_up;
            libc::signal(libc::SIGXCPU, handler as libc::sighandler_t);
            let limit = libc::rlimit { rlim_cur: WARN_US, rlim_max: LIMIT_US };
            libc::setrlimit(libc::RLIMIT_RTTIME, &limit);
        }
    });
    let tid = tid();
    // Known before it is real-time, so that the handler never misses one.
    let slot = THREADS.iter().position(|t| t.compare_exchange(0, tid, Ordering::SeqCst, Ordering::SeqCst).is_ok());
    let Some(slot) = slot else { return Realtime(None) };
    ask("MakeThreadRealtimeWithPID", "ttu", tid, &REALTIME.to_string());
    Realtime(Some(slot))
}

impl Drop for Realtime {
    fn drop(&mut self) {
        if let Some(i) = self.0 {
            normal(THREADS[i].load(Ordering::SeqCst));
            THREADS[i].store(0, Ordering::SeqCst);
        }
    }
}

/// A better nice level for the calling thread, without waiting for it.
pub fn high() {
    let tid = tid();
    let _ = std::thread::Builder::new().name("priority".into()).spawn(move || ask("MakeThreadHighPriorityWithPID", "tti", tid, &NICE.to_string()));
}

fn tid() -> i32 {
    // SAFETY: plain syscall.
    unsafe { libc::gettid() }
}

fn normal(tid: i32) {
    let p = libc::sched_param { sched_priority: 0 };
    // SAFETY: plain syscall with a valid pointer.
    unsafe { libc::sched_setscheduler(tid, libc::SCHED_OTHER | libc::SCHED_RESET_ON_FORK, &p) };
}

extern "C" fn give_up(_: libc::c_int) {
    for t in &THREADS {
        let tid = t.load(Ordering::SeqCst);
        if tid != 0 {
            normal(tid);
        }
    }
}

fn ask(method: &str, types: &str, tid: i32, value: &str) {
    const NAME: &str = "org.freedesktop.RealtimeKit1";
    let mut c = Command::new("busctl");
    c.args(["--system", "--quiet", "--timeout=2", "call", NAME, "/org/freedesktop/RealtimeKit1", NAME, method, types, "--"])
        .args([&std::process::id().to_string(), &tid.to_string(), value])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    crate::state::unblock_signals(&mut c);
    let error = match c.output() {
        Ok(o) if o.status.success() => return,
        Ok(o) => String::from_utf8_lossy(&o.stderr).trim().to_string(),
        Err(e) => e.to_string(),
    };
    static TOLD: Once = Once::new();
    TOLD.call_once(|| eprintln!("luneo-wm: no precedence for network displays (rtkit): {error}"));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_thread_that_never_pauses_becomes_normal_again() {
        std::thread::spawn(|| {
            let _rt = realtime();
            // SAFETY: plain syscall.
            let policy = || unsafe { libc::sched_getscheduler(0) } & !libc::SCHED_RESET_ON_FORK;
            if policy() == libc::SCHED_OTHER {
                return; // no rtkit here
            }
            let start = std::time::Instant::now();
            while start.elapsed().as_millis() < 400 {
                std::hint::spin_loop();
            }
            assert_eq!(policy(), libc::SCHED_OTHER);
        })
        .join()
        .unwrap();
    }
}
