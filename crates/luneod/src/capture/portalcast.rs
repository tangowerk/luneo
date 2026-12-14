//! The portal's screen-cast streams (W7): one `luneo-cast` child per shared source.
//!
//! luneo-cast is a separate process so PipeWire's loop and threads stay out of luneod; it
//! captures through luneo-wm's ext-image-copy-capture like luneo-rec (privileged by name and
//! cgroup, see crates/wm/src/privileged.rs) and dies with luneod (PR_SET_PDEATHSIG set here and
//! again in luneo-cast, plus EOF on its stdin).

use std::io::Write;
use std::os::fd::{AsFd, AsRawFd};
use std::path::PathBuf;
use std::process::{ChildStdin, Stdio};

use calloop::generic::Generic;
use calloop::{Interest, Mode, PostAction};
use serde_json::Value as Json;

use crate::app::App;

/// Called once: the PipeWire node id, or why there is none.
pub type Ready = Box<dyn FnOnce(&mut App, Result<u32, String>)>;

pub struct Cast {
    pid: u32,
    session: String,
    stdin: Option<ChildStdin>,
    buf: Vec<u8>,
    ready: Option<Ready>,
}

#[derive(Default)]
pub struct Casts {
    list: Vec<Cast>,
}

pub fn count(app: &App) -> usize {
    app.cap.portal_casts.list.len()
}

/// luneo-cast: next to luneod, else from PATH.
fn binary() -> PathBuf {
    if let Some(p) = std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.join("luneo-cast")))
        && p.exists()
    {
        return p;
    }
    PathBuf::from("luneo-cast")
}

pub fn spawn(app: &mut App, session: &str, args: Vec<String>, ready: Ready) {
    let mut cmd = crate::spawn::command(binary());
    cmd.args(&args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit());
    // SAFETY: only async-signal-safe calls between fork and exec.
    unsafe {
        use std::os::unix::process::CommandExt;
        cmd.pre_exec(|| {
            // Not our blocked signal mask (calloop blocks SIGTERM …); gone with luneod.
            let mut set: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut set);
            libc::pthread_sigmask(libc::SIG_SETMASK, &set, std::ptr::null_mut());
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
            Ok(())
        });
    }
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return ready(app, Err(format!("luneo-cast: {e}"))),
    };
    let pid = child.id();
    let stdin = child.stdin.take();
    let Some(stdout) = child.stdout.take() else { return ready(app, Err("luneo-cast: no stdout".into())) };
    // SAFETY: fcntl on an fd we own.
    unsafe {
        let fd = stdout.as_raw_fd();
        let fl = libc::fcntl(fd, libc::F_GETFL);
        libc::fcntl(fd, libc::F_SETFL, fl | libc::O_NONBLOCK);
    }
    let src = Generic::new(stdout, Interest::READ, Mode::Level);
    let r = app.handle().insert_source(src, move |_, out, app: &mut App| {
        let mut chunk = [0u8; 4096];
        loop {
            // SAFETY: read into a local buffer from the fd we own.
            let n = unsafe { libc::read(out.as_fd().as_raw_fd(), chunk.as_mut_ptr() as *mut _, chunk.len()) };
            if n > 0 {
                if let Some(c) = app.cap.portal_casts.list.iter_mut().find(|c| c.pid == pid) {
                    c.buf.extend_from_slice(&chunk[..n as usize]);
                }
                continue;
            }
            lines(app, pid);
            return Ok(if n == 0 { PostAction::Remove } else { PostAction::Continue });
        }
    });
    if let Err(e) = r {
        eprintln!("luneod: luneo-cast output: {e}");
    }
    let _ = crate::spawn::watch(app, child, Some(Box::new(move |app: &mut App, code| exited(app, pid, code))));
    app.cap.portal_casts.list.push(Cast { pid, session: session.to_string(), stdin, buf: Vec::new(), ready: Some(ready) });
}

fn lines(app: &mut App, pid: u32) {
    loop {
        let Some(c) = app.cap.portal_casts.list.iter_mut().find(|c| c.pid == pid) else { return };
        let Some(nl) = c.buf.iter().position(|&b| b == b'\n') else { return };
        let line: Vec<u8> = c.buf.drain(..=nl).collect();
        let Ok(ev) = serde_json::from_slice::<Json>(&line) else { continue };
        match ev["event"].as_str() {
            Some("node") => {
                let id = ev["id"].as_u64().unwrap_or(0) as u32;
                if let Some(f) = c.ready.take() {
                    f(app, Ok(id));
                }
            }
            Some("error") => {
                let msg = ev["message"].as_str().unwrap_or("error").to_string();
                eprintln!("luneod: luneo-cast: {msg}");
                if let Some(f) = c.ready.take() {
                    f(app, Err(msg));
                }
            }
            _ => {}
        }
    }
}

fn exited(app: &mut App, pid: u32, code: Option<i32>) {
    lines(app, pid);
    let Some(i) = app.cap.portal_casts.list.iter().position(|c| c.pid == pid) else { return };
    let mut c = app.cap.portal_casts.list.remove(i);
    if let Some(f) = c.ready.take() {
        f(app, Err(format!("luneo-cast ended ({})", code.map_or("signal".into(), |c| format!("exit {c}")))));
    }
    super::portal::stream_gone(app, &c.session);
}

/// Ends the streams of a session (stdin "stop"; luneo-cast also quits on EOF).
pub fn stop_session(app: &mut App, session: &str) {
    for c in app.cap.portal_casts.list.iter_mut().filter(|c| c.session == session) {
        if let Some(mut s) = c.stdin.take() {
            let _ = s.write_all(b"stop\n");
        }
        // SAFETY: plain kill of our own child.
        unsafe { libc::kill(c.pid as i32, libc::SIGTERM) };
    }
}
