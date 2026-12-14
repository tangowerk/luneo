//! Annotation editor (M8i): luneod starts `luneo-edit` per image and acts on its events.
//!
//! The editor prints JSON lines: `saved` (path, copy, close) and `copy` (a temporary PNG). The
//! clipboard belongs to luneod, so a copy stays available after the editor window is gone.
//! Entry points: screenshot toast action "Edit", overlay mode E, `capture.edit` (CLI `luneo
//! edit`, palette, clipboard history), and `image.annotate` for agents (headless `--apply`).

use std::os::fd::{AsFd, AsRawFd};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use calloop::generic::Generic;
use calloop::{Interest, Mode as CMode, PostAction, RegistrationToken};
use serde_json::{Value as Json, json};

use crate::app::App;

/// App id of the editor window (window rule).
const APP_ID: &str = "luneo-edit";

pub struct Editor {
    pid: u32,
    buf: Vec<u8>,
    token: Option<RegistrationToken>,
    /// Objects file handed to the editor (removed when it exits).
    tmp: Option<PathBuf>,
}

#[derive(Default)]
pub struct Edits {
    list: Vec<Editor>,
}

/// The luneo-edit binary: next to luneod, else from PATH.
pub fn binary() -> PathBuf {
    if let Some(p) = std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.join("luneo-edit")))
        && p.exists()
    {
        return p;
    }
    PathBuf::from("luneo-edit")
}

fn theme_args(app: &App) -> Vec<String> {
    let (base, tokens) = app.core.config.theme_tokens();
    let mut v = vec!["--theme".into(), base.as_str().into()];
    for (k, t) in tokens {
        v.push("--override".into());
        v.push(format!("{k}={}", t.to_arg()));
    }
    v
}

fn command(argv0: &Path) -> Command {
    let mut cmd = crate::spawn::command(argv0);
    // Children must not inherit our blocked signal mask (calloop Signals blocks SIGTERM …).
    // SAFETY: only async-signal-safe calls between fork and exec.
    unsafe {
        use std::os::unix::process::CommandExt;
        cmd.pre_exec(|| {
            let mut set: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut set);
            libc::pthread_sigmask(libc::SIG_SETMASK, &set, std::ptr::null_mut());
            Ok(())
        });
    }
    cmd
}

/// Floating, centred, 80 % of the monitor (runtime rule; a config reload drops it, so it is
/// sent before every editor window).
fn rule(app: &App) {
    let Some(hy) = app.core.hypr.as_ref() else { return };
    let lua = format!(
        "hl.window_rule({{ match = {{ class = \"^{APP_ID}$\" }}, float = true, \
         size = {{ \"(monitor_w*0.8)\", \"(monitor_h*0.8)\" }}, move = {{ \"(monitor_w*0.1)\", \"(monitor_h*0.1)\" }} }})"
    );
    match hy.request(&format!("eval {lua}")) {
        Ok(r) if r.trim() == "ok" => {}
        Ok(r) => eprintln!("luneod: editor rule: {}", r.trim()),
        Err(e) => eprintln!("luneod: editor rule: {e}"),
    }
}

/// Opens the editor on `file`; the result goes to `out` (default: next to the file).
/// `objects`: an annotation document to start with (editable).
pub fn open(app: &mut App, file: &Path, out: Option<PathBuf>, objects: Option<Json>) -> Result<u32, String> {
    if !file.is_file() {
        return Err(format!("{}: no such file", file.display()));
    }
    let objects = match objects {
        Some(doc) => {
            let dir = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
            let p = dir.join(format!("luneo-edit-objects-{}.json", super::out::stamp()));
            std::fs::write(&p, doc.to_string()).map_err(|e| format!("{}: {e}", p.display()))?;
            Some(p)
        }
        None => None,
    };
    rule(app);
    let mut cmd = command(&binary());
    cmd.arg(file);
    if let Some(o) = &out {
        cmd.arg("--out").arg(o);
    }
    if let Some(o) = &objects {
        cmd.arg("--objects").arg(o);
    }
    cmd.args(theme_args(app));
    let focused = app.output.clone();
    let scale = app.output_scale(focused.as_deref());
    cmd.args(["--scale120", &((scale * 120.0).round() as u32).to_string()]);
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::inherit());
    let mut child = cmd.spawn().map_err(|e| format!("luneo-edit: {e}"))?;
    let pid = child.id();
    let stdout = child.stdout.take().ok_or("luneo-edit: no stdout")?;
    // SAFETY: fcntl on an fd we own.
    unsafe {
        let fd = stdout.as_raw_fd();
        let fl = libc::fcntl(fd, libc::F_GETFL);
        libc::fcntl(fd, libc::F_SETFL, fl | libc::O_NONBLOCK);
    }
    let token = app
        .handle()
        .insert_source(Generic::new(stdout, Interest::READ, CMode::Level), move |_, out, app: &mut App| {
            let mut chunk = [0u8; 4096];
            loop {
                // SAFETY: read into a local buffer from the fd we own.
                let n = unsafe { libc::read(out.as_fd().as_raw_fd(), chunk.as_mut_ptr() as *mut _, chunk.len()) };
                if n > 0 {
                    if let Some(e) = app.cap.edit.list.iter_mut().find(|e| e.pid == pid) {
                        e.buf.extend_from_slice(&chunk[..n as usize]);
                    }
                    continue;
                }
                lines(app, pid);
                if n == 0 {
                    if let Some(e) = app.cap.edit.list.iter_mut().find(|e| e.pid == pid) {
                        e.token = None;
                    }
                    return Ok(PostAction::Remove);
                }
                return Ok(PostAction::Continue);
            }
        })
        .map_err(|e| format!("luneo-edit output: {e}"))?;
    let _ = crate::spawn::watch(
        app,
        child,
        Some(Box::new(move |app: &mut App, _| {
            if let Some(i) = app.cap.edit.list.iter().position(|e| e.pid == pid) {
                let e = app.cap.edit.list.remove(i);
                if let Some(t) = e.token {
                    app.handle().remove(t);
                }
                if let Some(p) = e.tmp {
                    let _ = std::fs::remove_file(p);
                }
            }
        })),
    );
    app.cap.edit.list.push(Editor { pid, buf: Vec::new(), token: Some(token), tmp: objects });
    Ok(pid)
}

fn lines(app: &mut App, pid: u32) {
    loop {
        let Some(e) = app.cap.edit.list.iter_mut().find(|e| e.pid == pid) else { return };
        let Some(i) = e.buf.iter().position(|&b| b == b'\n') else { return };
        let line: Vec<u8> = e.buf.drain(..=i).collect();
        let Ok(v) = serde_json::from_slice::<Json>(&line) else { continue };
        event(app, v);
    }
}

fn event(app: &mut App, v: Json) {
    let path = v["path"].as_str().map(PathBuf::from);
    match (v["event"].as_str(), path) {
        (Some("copy"), Some(p)) => {
            // A temporary file: read it now, then remove it.
            let r = std::fs::read(&p).map_err(|e| format!("{}: {e}", p.display()));
            let _ = std::fs::remove_file(&p);
            if let Err(e) = r.and_then(|data| crate::clipboard::copy_bytes(app, "image/png", data)) {
                super::out::failed(app, &e);
            }
        }
        (Some("saved"), Some(p)) => {
            let copy = v["copy"].as_bool().unwrap_or(false);
            if copy && let Err(e) = crate::clipboard::copy_file(app, "image/png", &p) {
                eprintln!("luneod: annotated image to clipboard: {e}");
            }
            if v["close"].as_bool().unwrap_or(false) {
                super::out::edited(app, p, copy);
            }
        }
        _ => {}
    }
}

/// Where an annotated clipboard image goes: the screenshot folder.
pub fn clipboard_out(app: &App) -> PathBuf {
    let dir = super::out::shot_dir(app);
    dir.join(format!("clipboard-{}-annotated.png", super::out::stamp()))
}

/// The newest screenshot in the screenshot folder (`screenshot-*.png`, also annotated ones).
pub fn last_screenshot(app: &App) -> Option<PathBuf> {
    let dir = super::out::shot_dir(app);
    std::fs::read_dir(&dir)
        .ok()?
        .filter_map(|e| e.ok())
        .filter(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            n.ends_with(".png") && (n.starts_with("screenshot-") || n.starts_with("clipboard-"))
        })
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .max_by_key(|(t, _)| *t)
        .map(|(_, p)| p)
}

/// Headless annotation for agents: `objects` (the editor's JSON document) drawn onto `file`,
/// written to `out`. Blocks briefly (the export of one image); returns the editor's reply.
pub fn annotate(file: &Path, doc: &Json, out: &Path, theme: Vec<String>) -> Result<Json, String> {
    use std::io::Write;
    let mut cmd = command(&binary());
    cmd.arg("--apply").arg(file).arg("--out").arg(out).args(theme);
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| format!("luneo-edit: {e}"))?;
    if let Some(mut i) = child.stdin.take() {
        i.write_all(doc.to_string().as_bytes()).map_err(|e| format!("luneo-edit: {e}"))?;
    }
    let o = child.wait_with_output().map_err(|e| format!("luneo-edit: {e}"))?;
    if !o.status.success() {
        let err = String::from_utf8_lossy(&o.stderr);
        return Err(err.trim().trim_start_matches("luneo-edit: ").to_string());
    }
    let line = String::from_utf8_lossy(&o.stdout);
    serde_json::from_str(line.trim()).map_err(|e| format!("luneo-edit reply: {e}"))
}

pub fn theme(app: &App) -> Vec<String> {
    theme_args(app)
}

pub fn state(app: &App) -> Json {
    json!({ "editors": app.cap.edit.list.iter().map(|e| e.pid).collect::<Vec<_>>() })
}
