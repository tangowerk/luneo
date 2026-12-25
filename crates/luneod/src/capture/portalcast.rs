//! The portal's screen-cast streams (W7): one `luneo-cast` child per shared source.
//!
//! luneo-cast is a separate process so PipeWire's loop and threads stay out of luneod; it
//! captures through luneo-wm's ext-image-copy-capture like luneo-rec (privileged by name and
//! cgroup, see crates/wm/src/privileged.rs) and dies with luneod (PR_SET_PDEATHSIG set here and
//! again in luneo-cast, plus EOF on its stdin).

use serde_json::Value as Json;

use crate::app::App;
use crate::child::Child;

/// Called once: the PipeWire node id, or why there is none.
pub type Ready = Box<dyn FnOnce(&mut App, Result<u32, String>)>;

pub struct Cast {
    child: Child,
    session: String,
    ready: Option<Ready>,
}

#[derive(Default)]
pub struct Casts {
    list: Vec<Cast>,
}

pub fn count(app: &App) -> usize {
    app.cap.portal_casts.list.len()
}

pub fn spawn(app: &mut App, session: &str, args: Vec<String>, ready: Ready) {
    let mut cmd = crate::spawn::command(luneo_proto::apps::program("luneo-cast"));
    cmd.args(&args);
    // SAFETY: only async-signal-safe calls between fork and exec.
    unsafe {
        use std::os::unix::process::CommandExt;
        cmd.pre_exec(|| {
            // Gone with luneod.
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
            Ok(())
        });
    }
    match crate::child::start(app, "luneo-cast", cmd, said, exited) {
        Ok(child) => app.cap.portal_casts.list.push(Cast { child, session: session.to_string(), ready: Some(ready) }),
        Err(e) => ready(app, Err(e)),
    }
}

fn said(app: &mut App, pid: u32, ev: Json) {
    let Some(c) = app.cap.portal_casts.list.iter_mut().find(|c| c.child.pid == pid) else { return };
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

fn exited(app: &mut App, pid: u32, code: Option<i32>) {
    let Some(i) = app.cap.portal_casts.list.iter().position(|c| c.child.pid == pid) else { return };
    let mut c = app.cap.portal_casts.list.remove(i);
    if let Some(f) = c.ready.take() {
        f(app, Err(format!("luneo-cast ended ({})", code.map_or("signal".into(), |c| format!("exit {c}")))));
    }
    super::portal::stream_gone(app, &c.session);
}

/// Ends the streams of a session (stdin "stop"; luneo-cast also quits on EOF).
pub fn stop_session(app: &mut App, session: &str) {
    for c in app.cap.portal_casts.list.iter_mut().filter(|c| c.session == session) {
        c.child.say("stop");
        c.child.hush();
        c.child.signal(libc::SIGTERM);
    }
}
