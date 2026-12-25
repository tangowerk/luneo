//! Fingerprints (B-025): list, enroll and delete the user's fingers. Runs fprintd's own tools
//! (`fprintd-list`, `fprintd-enroll`, `fprintd-delete`) as children and reads their output:
//! enrolling and deleting ask polkit, and luneod is the polkit agent, so a blocking D-Bus call
//! from luneod would wait for its own dialog.

use std::cell::RefCell;
use std::io::Read;
use std::os::fd::AsRawFd;
use std::process::{Child, ChildStdout, Stdio};
use std::rc::Rc;

use calloop::generic::Generic;
use calloop::{Interest, Mode, PostAction};
use serde::Serialize;
use serde_json::{Value as Json, json};

use crate::app::App;

/// fprintd's finger names, in the order Setup offers them.
pub const FINGERS: [&str; 10] = [
    "right-index-finger",
    "left-index-finger",
    "right-thumb",
    "left-thumb",
    "right-middle-finger",
    "left-middle-finger",
    "right-ring-finger",
    "left-ring-finger",
    "right-little-finger",
    "left-little-finger",
];

/// "right-index-finger" → "Right index finger".
pub fn label(f: &str) -> String {
    let s = f.replace('-', " ");
    let mut c = s.chars();
    c.next().map(|h| h.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
}

#[derive(Serialize, Clone, Debug, Default)]
pub struct Enroll {
    pub finger: String,
    /// Scans accepted so far.
    pub scans: u32,
    /// What the sensor said last, for the user ("lift and touch again" …).
    pub last: String,
    /// Some(true): enrolled; Some(false): failed or cancelled.
    pub done: Option<bool>,
    #[serde(skip)]
    pid: u32,
}

#[derive(Serialize, Default)]
pub struct State {
    /// fprintd-list ran at least once.
    pub loaded: bool,
    /// The reader's name (None: no reader or no fprintd).
    pub device: Option<String>,
    pub fingers: Vec<String>,
    pub error: Option<String>,
    pub enroll: Option<Enroll>,
    /// A list or delete is running.
    pub busy: bool,
}

fn user() -> String {
    std::env::var("USER").unwrap_or_default()
}

/// Runs `argv` with stdout and stderr in one line-buffered pipe (glib tools buffer a pipe fully); `on_line` sees each line, `on_exit` the exit
/// code and all output once the pipe closes.
pub(crate) fn run(app: &mut App, argv: &[&str], on_line: Option<fn(&mut App, &str)>, on_exit: Box<dyn FnOnce(&mut App, Option<i32>, String)>) -> Result<u32, String> {
    let mut cmd = crate::spawn::command("sh");
    cmd.arg("-c").arg("exec stdbuf -oL \"$@\" 2>&1").arg("sh").args(argv).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    // Children must not inherit our blocked signal mask.
    unsafe {
        use std::os::unix::process::CommandExt;
        cmd.pre_exec(|| {
            let mut set: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut set);
            libc::pthread_sigmask(libc::SIG_SETMASK, &set, std::ptr::null_mut());
            Ok(())
        });
    }
    let mut child: Child = cmd.spawn().map_err(|e| format!("{}: {e}", argv[0]))?;
    let pid = child.id();
    let out: ChildStdout = child.stdout.take().ok_or("no pipe")?;
    // SAFETY: fcntl on a pipe fd we own.
    unsafe {
        let fd = out.as_raw_fd();
        libc::fcntl(fd, libc::F_SETFL, libc::fcntl(fd, libc::F_GETFL) | libc::O_NONBLOCK);
    }
    let pending = Rc::new(RefCell::new(String::new()));
    let all = Rc::new(RefCell::new(String::new()));
    let mut child = Some(child);
    let mut on_exit = Some(on_exit);
    let src = Generic::new(out, Interest::READ, Mode::Level);
    app.handle()
        .insert_source(src, move |_, out, app: &mut App| {
            let mut buf = [0u8; 4096];
            // SAFETY: the source owns the pipe; reading doesn't move it.
            let r = unsafe { out.get_mut() }.read(&mut buf);
            let eof = match r {
                Ok(0) => true,
                Ok(n) => {
                    pending.borrow_mut().push_str(&String::from_utf8_lossy(&buf[..n]));
                    false
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return Ok(PostAction::Continue),
                Err(_) => true,
            };
            loop {
                let line = {
                    let mut p = pending.borrow_mut();
                    match p.find('\n') {
                        Some(i) => {
                            let l = p[..i].to_string();
                            p.drain(..=i);
                            l
                        }
                        None if eof && !p.is_empty() => std::mem::take(&mut *p),
                        None => break,
                    }
                };
                all.borrow_mut().push_str(&line);
                all.borrow_mut().push('\n');
                if let Some(f) = on_line {
                    f(app, &line);
                }
            }
            if !eof {
                return Ok(PostAction::Continue);
            }
            let code = child.take().and_then(|mut c| c.wait().ok()).and_then(|s| s.code());
            if let Some(f) = on_exit.take() {
                f(app, code, all.take());
            }
            Ok(PostAction::Remove)
        })
        .map_err(|e| e.to_string())?;
    Ok(pid)
}

/// The reader and the enrolled fingers from `fprintd-list` output.
fn parse_list(out: &str) -> (Option<String>, Vec<String>) {
    let mut device = None;
    let mut fingers = Vec::new();
    for l in out.lines() {
        let l = l.trim();
        if let Some(rest) = l.strip_prefix("Fingerprints for user ").or_else(|| l.strip_prefix("User ")) {
            // "Fingerprints for user sam on Goodix MOC Fingerprint Sensor (press):"
            // "User sam has no fingers enrolled for Goodix MOC Fingerprint Sensor."
            let name = rest.split_once(" on ").or_else(|| rest.split_once(" for ")).map(|(_, d)| d.trim_end_matches([':', '.']).to_string());
            device = name.or(device);
        } else if let Some(f) = l.strip_prefix("- #").and_then(|r| r.split_once(": ")).map(|(_, f)| f.to_string()) {
            fingers.push(f);
        }
    }
    (device, fingers)
}

pub fn refresh(app: &mut App) {
    if app.core.fingerprint.busy {
        return;
    }
    if !crate::spawn::has("fprintd-list") {
        let st = &mut app.core.fingerprint;
        st.loaded = true;
        st.device = None;
        st.error = Some("fprintd isn't installed".into());
        return;
    }
    app.core.fingerprint.busy = true;
    let u = user();
    let r = run(
        app,
        &["fprintd-list", &u],
        None,
        Box::new(|app, _, out| {
            let (device, fingers) = parse_list(&out);
            let st = &mut app.core.fingerprint;
            st.busy = false;
            st.loaded = true;
            st.error = if device.is_none() { Some(if out.contains("No devices") { "no fingerprint reader".into() } else { out.lines().last().unwrap_or("fprintd didn't answer").to_string() }) } else { None };
            st.device = device;
            st.fingers = fingers;
            repaint(app);
        }),
    );
    if let Err(e) = r {
        app.core.fingerprint.busy = false;
        app.core.fingerprint.error = Some(e);
    }
}

fn repaint(app: &mut App) {
    if crate::panel::is_open(app) {
        crate::panel::refresh(app);
    }
}

/// What a line of `fprintd-enroll` means for the user, and whether it ends the run.
fn enroll_line(line: &str) -> Option<(&'static str, Option<bool>, bool)> {
    let r = line.trim().strip_prefix("Enroll result: ")?;
    // (text, done, counts as a scan)
    Some(match r {
        "enroll-stage-passed" => ("good, lift and touch again", None, true),
        "enroll-retry-scan" => ("again, please", None, false),
        "enroll-swipe-too-short" => ("too short, again", None, false),
        "enroll-finger-not-centered" => ("not centred, again", None, false),
        "enroll-remove-and-retry" => ("lift the finger and try again", None, false),
        // Match-on-chip readers keep prints fprintd forgot (e.g. from before a reinstall).
        "enroll-duplicate" => ("the reader already holds this finger (an old print?): sudo scripts/fprint-orphans.py", Some(false), false),
        "enroll-completed" => ("enrolled", Some(true), true),
        "enroll-data-full" => ("the reader is full", Some(false), false),
        "enroll-disconnected" => ("the reader went away", Some(false), false),
        _ => ("enrolling failed", Some(false), false),
    })
}

fn on_enroll_line(app: &mut App, line: &str) {
    let Some((text, done, scan)) = enroll_line(line) else { return };
    if let Some(e) = app.core.fingerprint.enroll.as_mut() {
        if scan {
            e.scans += 1;
        }
        e.last = text.to_string();
        if done.is_some() {
            e.done = done;
        }
    }
    repaint(app);
}

/// Starts enrolling `finger` (the reader then waits for touches; fprintd asks for the password).
pub fn enroll(app: &mut App, finger: &str) -> Result<(), String> {
    if crate::guest() {
        return Err("not on a guest desktop: the reader is the real one".into());
    }
    if !FINGERS.contains(&finger) {
        return Err(format!("unknown finger {finger}"));
    }
    if app.core.fingerprint.enroll.as_ref().is_some_and(|e| e.done.is_none()) {
        return Err("already enrolling".into());
    }
    let r = run(
        app,
        &["fprintd-enroll", "-f", finger],
        Some(on_enroll_line),
        Box::new(|app, code, out| {
            if let Some(e) = app.core.fingerprint.enroll.as_mut()
                && e.done.is_none()
            {
                e.done = Some(code == Some(0));
                if code != Some(0) {
                    e.last = out.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("stopped").trim().to_string();
                }
            }
            refresh(app);
        }),
    )?;
    app.core.fingerprint.enroll = Some(Enroll { finger: finger.to_string(), last: "touch the reader".into(), pid: r, ..Default::default() });
    Ok(())
}

/// Stops a running enrollment.
pub fn cancel(app: &mut App) {
    if let Some(e) = app.core.fingerprint.enroll.as_mut()
        && e.done.is_none()
    {
        // SAFETY: plain kill of our own child.
        unsafe {
            libc::kill(e.pid as i32, libc::SIGTERM);
        }
        e.done = Some(false);
        e.last = "cancelled".into();
    }
}

/// Deletes one enrolled finger (fprintd asks for the password).
pub fn delete(app: &mut App, finger: &str) -> Result<(), String> {
    if crate::guest() {
        return Err("not on a guest desktop: the reader is the real one".into());
    }
    if !app.core.fingerprint.fingers.iter().any(|f| f == finger) {
        return Err(format!("{finger} isn't enrolled"));
    }
    let u = user();
    app.core.fingerprint.busy = true;
    let r = run(
        app,
        &["fprintd-delete", &u, "-f", finger],
        None,
        Box::new(|app, code, out| {
            app.core.fingerprint.busy = false;
            if code != Some(0) {
                app.core.fingerprint.error = Some(out.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("could not delete").trim().to_string());
            }
            refresh(app);
        }),
    );
    if let Err(e) = r {
        app.core.fingerprint.busy = false;
        return Err(e);
    }
    Ok(())
}

pub fn state(app: &App) -> Json {
    json!(app.core.fingerprint)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_output() {
        let out = "found 1 devices\nDevice at /net/reactivated/Fprint/Device/0\nUsing device /net/reactivated/Fprint/Device/0\nFingerprints for user sam on Goodix MOC Fingerprint Sensor (press):\n - #0: right-index-finger\n - #1: left-index-finger\n";
        let (d, f) = parse_list(out);
        assert_eq!(d.as_deref(), Some("Goodix MOC Fingerprint Sensor (press)"));
        assert_eq!(f, ["right-index-finger", "left-index-finger"]);
        let (d, f) = parse_list("User sam has no fingers enrolled for Goodix MOC Fingerprint Sensor (press).\n");
        assert_eq!(d.as_deref(), Some("Goodix MOC Fingerprint Sensor (press)"));
        assert!(f.is_empty());
    }

    #[test]
    fn enroll_lines() {
        assert_eq!(enroll_line("Enroll result: enroll-stage-passed").map(|e| e.2), Some(true));
        assert_eq!(enroll_line("Enroll result: enroll-completed").map(|e| e.1), Some(Some(true)));
        assert!(enroll_line("Enrolling right-index-finger finger.").is_none());
        assert_eq!(label("right-index-finger"), "Right index finger");
    }
}
