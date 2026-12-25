//! A helper program of luneod: luneod writes lines to its stdin and reads one JSON object per line from its stdout
//! (luneo-rec, luneo-cast, luneo-stream, luneo-mind). Whoever keeps the [`Child`] hears its lines and its end; whoever
//! lets go of it closes its stdin (which ends each of them) and hears nothing more.

use std::cell::{Cell, RefCell};
use std::io::{ErrorKind, Read, Write};
use std::os::fd::{AsFd, AsRawFd};
use std::process::{ChildStdin, ChildStdout, Command, Stdio};
use std::rc::Rc;
use std::time::{Duration, Instant};

use calloop::generic::Generic;
use calloop::timer::{TimeoutAction, Timer};
use calloop::{Interest, LoopHandle, Mode, PostAction};
use serde_json::Value as Json;

use crate::app::App;

/// Read per turn of the loop: a helper that writes without end must not hold it.
const AT_ONCE: usize = 1 << 20;
/// How long a helper may take to end after SIGTERM.
const TERM_WAIT: Duration = Duration::from_secs(3);

pub struct Child {
    pub pid: u32,
    pub since: Instant,
    name: &'static str,
    stdin: Option<ChildStdin>,
    state: Rc<State>,
}

#[derive(Default)]
struct State {
    /// Nobody keeps the `Child` any more.
    left: Cell<bool>,
    /// Reaped: its number may belong to another process now.
    ended: Cell<bool>,
}

/// Starts `cmd` (from [`crate::spawn::command`]). `line` gets each object it writes, `end` its exit code (None: a signal)
/// once everything it wrote was read; both get its pid.
pub fn start(
    app: &mut App,
    name: &'static str,
    mut cmd: Command,
    mut line: impl FnMut(&mut App, u32, Json) + 'static,
    end: impl FnOnce(&mut App, u32, Option<i32>) + 'static,
) -> Result<Child, String> {
    let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit()).spawn().map_err(|e| format!("{name}: {e}"))?;
    let pid = child.id();
    let stdin = child.stdin.take();
    let state = Rc::new(State::default());
    // The loop watches a descriptor of its own: what is left is read at the end too.
    let lines = child.stdout.take().ok_or_else(|| "no stdout".to_string()).and_then(Lines::new);
    let lines = lines.and_then(|l| l.out.as_fd().try_clone_to_owned().map(|fd| (l, fd)).map_err(|e| e.to_string()));
    let (lines, ready) = match lines {
        Ok(l) => l,
        Err(e) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("{name}: {e}"));
        }
    };
    let lines = Rc::new(RefCell::new(lines));
    let (l, s) = (lines.clone(), state.clone());
    let line = Rc::new(RefCell::new(move |app: &mut App, v: Json| {
        if !s.left.get() {
            line(app, pid, v);
        }
    }));
    let say = line.clone();
    let token = app
        .handle()
        .insert_source(Generic::new(ready, Interest::READ, Mode::Level), move |_, _, app: &mut App| {
            let (got, over) = l.borrow_mut().read(AT_ONCE);
            got.into_iter().for_each(|v| (say.borrow_mut())(app, v));
            Ok(if over { PostAction::Remove } else { PostAction::Continue })
        })
        .map_err(|e| format!("{name} output: {e}"));
    let token = match token {
        Ok(t) => t,
        Err(e) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(e);
        }
    };
    let s = state.clone();
    let on_exit = move |app: &mut App, code| {
        s.ended.set(true);
        // Its last lines may still be in the pipe (both ends can become ready in one turn of the loop).
        let (got, over) = lines.borrow_mut().read(usize::MAX);
        got.into_iter().for_each(|v| (line.borrow_mut())(app, v));
        // Else the loop removed it already, or does now.
        if !over {
            app.handle().remove(token);
        }
        if !s.left.get() {
            end(app, pid, code);
        }
    };
    if !crate::spawn::watch(app, child, Some(Box::new(on_exit))) {
        app.handle().remove(token);
        // SAFETY: plain kill of our own child (a thread of `watch` reaps it).
        unsafe { libc::kill(pid as i32, libc::SIGTERM) };
        return Err(format!("{name}: can't watch it"));
    }
    Ok(Child { pid, since: Instant::now(), name, stdin, state })
}

impl Child {
    /// Writes a line. Helpers read all the time (a thread of their own), so a blocking write is fine. False: it doesn't hear any more.
    pub fn say(&mut self, line: &str) -> bool {
        let Some(s) = self.stdin.as_mut() else { return false };
        match s.write_all(format!("{line}\n").as_bytes()) {
            Ok(()) => true,
            Err(e) => {
                eprintln!("luneod: {}: {e}", self.name);
                false
            }
        }
    }

    /// Closes its stdin: nothing more is said to it.
    pub fn hush(&mut self) {
        self.stdin = None;
    }

    pub fn signal(&self, sig: i32) {
        self.state.signal(self.pid, sig);
    }

    /// It has to end within `wait`: then SIGTERM, a little later SIGKILL.
    pub fn deadline(&self, on: &LoopHandle<'static, App>, wait: Duration) {
        end_after(on, self.name, self.pid, self.state.clone(), wait, libc::SIGTERM);
    }
}

impl Drop for Child {
    fn drop(&mut self) {
        self.state.left.set(true);
    }
}

impl State {
    fn signal(&self, pid: u32, sig: i32) {
        if !self.ended.get() {
            // SAFETY: plain kill of our own child; not reaped yet, so the number is still its own.
            unsafe { libc::kill(pid as i32, sig) };
        }
    }
}

fn end_after(on: &LoopHandle<'static, App>, name: &'static str, pid: u32, state: Rc<State>, wait: Duration, sig: i32) {
    let _ = on.insert_source(Timer::from_duration(wait), move |_, _, app: &mut App| {
        if !state.ended.get() {
            eprintln!("luneod: {name} did not end in time, signal {sig}");
            state.signal(pid, sig);
            if sig != libc::SIGKILL {
                end_after(&app.handle(), name, pid, state.clone(), TERM_WAIT, libc::SIGKILL);
            }
        }
        TimeoutAction::Drop
    });
}

/// The JSON lines of a pipe, read without waiting.
struct Lines {
    out: ChildStdout,
    buf: Vec<u8>,
}

impl Lines {
    fn new(out: ChildStdout) -> Result<Lines, String> {
        let fd = out.as_raw_fd();
        // SAFETY: fcntl on a descriptor we own.
        let ok = unsafe { libc::fcntl(fd, libc::F_SETFL, libc::fcntl(fd, libc::F_GETFL) | libc::O_NONBLOCK) } == 0;
        if ok { Ok(Lines { out, buf: Vec::new() }) } else { Err(std::io::Error::last_os_error().to_string()) }
    }

    /// The whole lines there are (about `most` bytes at once), and whether the pipe is over. What isn't JSON is left out.
    fn read(&mut self, most: usize) -> (Vec<Json>, bool) {
        let mut chunk = [0u8; 16384];
        let mut n = 0;
        let mut over = false;
        while n < most {
            match self.out.read(&mut chunk) {
                Ok(0) => {
                    over = true;
                    break;
                }
                Ok(k) => {
                    self.buf.extend_from_slice(&chunk[..k]);
                    n += k;
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) => {
                    over = e.kind() != ErrorKind::WouldBlock;
                    break;
                }
            }
        }
        // Only what is new can end a line.
        let new = self.buf.len() - n;
        let Some(end) = self.buf[new..].iter().rposition(|&b| b == b'\n').map(|i| new + i + 1) else { return (Vec::new(), over) };
        let rest = self.buf.split_off(end);
        let whole = std::mem::replace(&mut self.buf, rest);
        (whole.split(|&b| b == b'\n').filter_map(|l| serde_json::from_slice(l).ok()).collect(), over)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sh(script: &str) -> (std::process::Child, Lines) {
        let mut c = crate::spawn::command("sh").args(["-c", script]).stdin(Stdio::null()).stdout(Stdio::piped()).spawn().unwrap();
        let l = Lines::new(c.stdout.take().unwrap()).unwrap();
        (c, l)
    }

    #[test]
    fn last_lines_after_the_end() {
        let (mut c, mut l) = sh(r#"echo '{"a":1}'; echo no json; printf '{"b":'; echo '2}'; printf '{"half":'"#);
        c.wait().unwrap();
        assert_eq!(l.read(usize::MAX), (vec![json!({ "a": 1 }), json!({ "b": 2 })], true));
        assert_eq!(l.read(usize::MAX), (vec![], true));
    }

    #[test]
    fn a_line_in_two_pieces() {
        let (mut c, mut l) = sh(r#"printf '{"b":'; sleep 0.2; echo '2}'; sleep 0.2; echo '{"c":3}'"#);
        let mut got = Vec::new();
        loop {
            let (v, over) = l.read(4);
            got.extend(v);
            if over {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        c.wait().unwrap();
        assert_eq!(got, [json!({ "b": 2 }), json!({ "c": 3 })]);
    }
}
