//! Screen recording (M8g): luneod starts and steers `luneo-rec`, shows the recording pill
//! (time, pause/resume, stop) outside the recorded area, a red dot in the marker, and the
//! toast with the first frame when the file is done.
//!
//! luneo-rec talks JSON lines on stdout (`started`, `paused`, `resumed`, `camera`, `stopped`,
//! `warning`, `error`) and takes `pause` / `resume` / `camera …` / `stop` on stdin. If it dies,
//! the fragmented MP4 written so far stays playable.
//!
//! Webcam (M8i): luneo-rec composites it into the frame. luneod never opens the camera: in the
//! overlay `luneo-rec --preview` sends small frames, while paused the recorder itself; luneod
//! shows them in the box where the picture goes (drag to move, wheel to resize). The pill
//! toggles the webcam during the recording.

use std::io::Write;
use std::os::fd::{AsFd, AsRawFd};
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, Stdio};
use std::time::{Duration, Instant};

use calloop::generic::Generic;
use calloop::timer::{TimeoutAction, Timer};
use calloop::{Interest, Mode as CMode, PostAction, RegistrationToken};
use luneo_render::{Font, Rgba};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};
use smithay_client_toolkit::shell::wlr_layer::{Anchor, KeyboardInteractivity, Layer};

use super::wl::{Shot, Source};
use super::{Area, Out};
use crate::app::{App, Input, Role, Spec};
use crate::notify::{ImageHint, Request};
use crate::panel::Hits;

/// Red of the recording dot.
pub const REC_RED: Rgba = Rgba(232, 64, 56, 255);
/// Agent recordings end after this at the latest.
pub const AGENT_MAX_SECS: u64 = 300;

/// Recording choices of the overlay: audio and webcam. Kept in state, except that the webcam is on: it is
/// switched on for one recording, never silently for the next.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
#[serde(default)]
pub struct AudioChoice {
    pub desktop: bool,
    pub mic: bool,
    pub camera: bool,
    /// Webcam box: left, top and width as fractions of the recorded frame (16:9 box).
    pub cam_rect: [f32; 3],
}

impl Default for AudioChoice {
    fn default() -> Self {
        AudioChoice { desktop: true, mic: false, camera: false, cam_rect: CAM_RECT }
    }
}

/// Default webcam box: bottom right, a fifth of the frame wide.
const CAM_RECT: [f32; 3] = [0.76, 0.72, 0.2];
const CAM_MIN_W: f32 = 0.08;
const CAM_MAX_W: f32 = 0.5;

/// The webcam box inside `frame` (x, y, w, h; any unit), clamped like luneo-rec does.
pub fn cam_box(frame: (f64, f64, f64, f64), r: [f32; 3]) -> (f64, f64, f64, f64) {
    let (ax, ay, aw, ah) = frame;
    let w = (r[2] as f64 * aw).clamp(aw.min(32.0), aw);
    let h = (w * 9.0 / 16.0).min(ah);
    let x = ax + (r[0] as f64 * aw).clamp(0.0, (aw - w).max(0.0));
    let y = ay + (r[1] as f64 * ah).clamp(0.0, (ah - h).max(0.0));
    (x, y, w, h)
}

/// The box moved to (x, y) (same unit as `frame`) → fractions.
pub fn cam_moved(frame: (f64, f64, f64, f64), r: [f32; 3], x: f64, y: f64) -> [f32; 3] {
    let (ax, ay, aw, ah) = frame;
    let (_, _, w, h) = cam_box(frame, r);
    let fx = ((x - ax).clamp(0.0, (aw - w).max(0.0)) / aw.max(1.0)) as f32;
    let fy = ((y - ay).clamp(0.0, (ah - h).max(0.0)) / ah.max(1.0)) as f32;
    [fx, fy, r[2]]
}

/// Wheel on the box: grow (dy < 0) or shrink around its centre.
pub fn cam_resized(frame: (f64, f64, f64, f64), r: [f32; 3], dy: f32) -> [f32; 3] {
    let (x, y, w, h) = cam_box(frame, r);
    let k = (1.0 - dy * 0.006).clamp(0.7, 1.4);
    let nw = (r[2] * k).clamp(CAM_MIN_W, CAM_MAX_W);
    let r2 = [r[0], r[1], nw];
    let (_, _, w2, h2) = cam_box(frame, r2);
    cam_moved(frame, r2, x + (w - w2) / 2.0, y + (h - h2) / 2.0)
}

/// A guest records its own picture only: the user's desktop sound (`audio.capture`), microphone
/// (`dictate.mic`) and webcam (`capture.camera`) stay off unless LUNEO_GUEST_ALLOW lets them through.
fn guest_inputs(mut a: AudioChoice) -> AudioChoice {
    if crate::guest_gate("audio.capture").is_err() {
        a.desktop = false;
    }
    if crate::guest_gate("dictate.mic").is_err() {
        a.mic = false;
    }
    if crate::guest_gate("capture.camera").is_err() {
        a.camera = false;
    }
    a
}

/// Whether a video device exists at all (the overlay offers W then; luneo-rec picks the camera).
pub fn has_camera(app: &App) -> bool {
    let cfg = app.core.config.capture.webcam.trim();
    if cfg.eq_ignore_ascii_case("off") || crate::guest_gate("capture.camera").is_err() {
        return false;
    }
    std::fs::read_dir("/dev").is_ok_and(|d| {
        d.filter_map(|e| e.ok()).any(|e| e.file_name().to_string_lossy().starts_with("video"))
    })
}

/// The webcam box: the preview picture when uploaded (`cam_upload`), else a placeholder.
#[allow(clippy::too_many_arguments)]
pub fn draw_cam_box(c: &mut luneo_render::Canvas, t: &crate::theme::Theme, x: f32, y: f32, w: f32, h: f32, live: bool) {
    let r = (h * 0.08).min(24.0);
    if live && c.image(x, y, w, h, r, CAM_KEY) {
        c.border(x, y, w, h, r, 2.0, t.accent);
        return;
    }
    c.rrect(x, y, w, h, r, t.surface.with_alpha(0.82));
    c.border(x, y, w, h, r, 2.0, t.accent);
    // Material Design glyph of the Nerd Font: video.
    let gf = crate::panel::icon((h * 0.28).clamp(14.0, 40.0));
    let gw = c.measure("\u{f0567}", gf);
    let f = Font { family: t.font_ui, size: t.fs_small, weight: 400 };
    let label = "Camera";
    let lw = c.measure(label, f);
    let with_label = h > 70.0 && lw < w - 16.0;
    let cy = if with_label { y + h / 2.0 - t.fs_small * 0.8 } else { y + h / 2.0 };
    c.text(x + (w - gw) / 2.0, cy, "\u{f0567}", gf, t.text);
    if with_label {
        c.text(x + (w - lw) / 2.0, cy + h * 0.14 + t.fs_small, label, f, t.muted);
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum State {
    Starting,
    Running,
    Paused,
}

/// Who waits for the recording to end (agent `screen_record stop`).
pub type Waiter = Box<dyn FnOnce(&mut App, Result<Json, String>)>;

pub struct Recording {
    pid: u32,
    stdin: Option<ChildStdin>,
    pub path: PathBuf,
    area: Area,
    /// Agent connection that started it.
    pub agent: Option<u64>,
    state: State,
    /// A pause (true) or resume sent to luneo-rec and not answered yet.
    asked: Option<bool>,
    /// Recorded time so far: accumulated plus the running stretch.
    acc: Duration,
    since: Option<Instant>,
    pill: Option<String>,
    pill_timer: Option<RegistrationToken>,
    /// The pill sits on another output than the recorded one: it shows no running time, as every
    /// commit there can cost the recorded output a frame (eDP-1 PSR makes DP-2 drop one).
    pill_static: bool,
    preview: Option<Shot>,
    out_token: Option<RegistrationToken>,
    buf: Vec<u8>,
    warnings: Vec<String>,
    /// Pill click targets (x from, x to) for camera, pause and stop, in logical pill coordinates.
    cam_x: (f32, f32),
    pause_x: (f32, f32),
    stop_x: (f32, f32),
    /// The webcam luneo-rec found (name), whether it is on, and where it goes.
    cam: Option<String>,
    cam_on: bool,
    cam_rect: [f32; 3],
    /// Paused: the placeholder box on screen (output) and the grab offset while dragging it.
    bubble: Option<String>,
    bubble_grab: Option<(f32, f32)>,
    pub started_waiters: Vec<Waiter>,
    pub stopped_waiters: Vec<Waiter>,
    finished: bool,
    /// Cut marks an agent set: (recorded seconds, label).
    pub marks: Vec<(f64, String)>,
}

impl Recording {
    pub fn elapsed(&self) -> Duration {
        self.acc + self.since.map_or(Duration::ZERO, |s| s.elapsed())
    }
}

#[derive(Default)]
pub struct Video {
    pub rec: Option<Recording>,
    /// The latest webcam preview frame (overlay or paused recording).
    pic: Option<CamPic>,
    /// `luneo-rec --preview` while the overlay shows the webcam box.
    preview: Option<Helper>,
}

/// A webcam preview frame and the size it is uploaded at.
struct CamPic {
    shot: Shot,
    uploaded: Option<(u32, u32)>,
    fresh: bool,
}

struct Helper {
    pid: u32,
    /// Held only: dropping it (EOF) ends the helper.
    _stdin: Option<ChildStdin>,
    buf: Vec<u8>,
}

/// Renderer key of the webcam preview image.
const CAM_KEY: u64 = 0x3c43_414d_5052_4556;

// ---------------------------------------------------------------------------------------------
// State file (audio choice)

fn state_path() -> PathBuf {
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    base.join("luneo/record.json")
}

pub fn audio_choice() -> AudioChoice {
    read_choice(&std::fs::read_to_string(state_path()).unwrap_or_default())
}

/// The stored choices, the webcam off whatever an older version stored.
fn read_choice(s: &str) -> AudioChoice {
    AudioChoice { camera: false, ..serde_json::from_str(s).unwrap_or_default() }
}

pub fn save_audio_choice(a: AudioChoice) {
    let a = AudioChoice { camera: false, ..a };
    let path = state_path();
    if let Some(d) = path.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let tmp = path.with_extension("json.tmp");
    if std::fs::write(&tmp, serde_json::to_string(&a).unwrap_or_default()).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    }
}

// ---------------------------------------------------------------------------------------------
// Files

/// `$XDG_VIDEOS_DIR/Screencasts` (or `[capture] video_dir`).
pub fn video_dir(app: &App) -> PathBuf {
    let d = app.core.config.capture.video_dir.trim();
    if !d.is_empty() {
        return crate::apptheme::expand(d);
    }
    super::out::user_dir("XDG_VIDEOS_DIR", "Videos").join("Screencasts")
}

fn file_name(prefix: &str, class: Option<&str>) -> String {
    let stamp = super::out::stamp();
    let app: String = class
        .unwrap_or("")
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '_' { c } else { '-' })
        .collect();
    let app = app.trim_matches('-');
    let suffix = if app.is_empty() { String::new() } else { format!("-{app}") };
    format!("{prefix}{stamp}{suffix}.mp4")
}

/// The luneo-rec binary: next to luneod, else from PATH.
fn rec_binary() -> PathBuf {
    if let Some(p) = std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.join("luneo-rec")))
        && p.exists()
    {
        return p;
    }
    PathBuf::from("luneo-rec")
}

// ---------------------------------------------------------------------------------------------
// Start / stop

pub fn running(app: &App) -> bool {
    app.cap.video.rec.as_ref().is_some_and(|r| !r.finished)
}

/// Starts recording `area`. `agent` marks an agent recording (prefix, time limit).
/// `file`: the agent's own target path (absolute, `.mp4`, not existing yet).
pub fn start(
    app: &mut App,
    area: Area,
    audio: AudioChoice,
    agent: Option<u64>,
    max_secs: Option<u64>,
    file: Option<PathBuf>,
    cursor: Option<bool>,
) -> Result<PathBuf, String> {
    if running(app) {
        return Err("a recording is already running".into());
    }
    let audio = guest_inputs(audio);
    let cfg = app.core.config.capture.clone();
    let path = match file {
        Some(f) => {
            if !f.is_absolute() {
                return Err(format!("file {}: needs an absolute path", f.display()));
            }
            if f.extension().and_then(|e| e.to_str()).is_none_or(|e| !e.eq_ignore_ascii_case("mp4")) {
                return Err(format!("file {}: must end in .mp4", f.display()));
            }
            if f.exists() {
                return Err(format!("file {} exists already", f.display()));
            }
            if let Some(d) = f.parent() {
                std::fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
            }
            f
        }
        None => {
            let dir = video_dir(app);
            std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
            let class = match &area {
                Area::Window(w) => Some(w.class.clone()),
                _ => None,
            };
            let prefix = if agent.is_some() { "luneo-agent-" } else { "screencast-" };
            let name = file_name(prefix, class.as_deref());
            (1..)
                .map(|i| if i == 1 { dir.join(&name) } else { dir.join(name.replace(".mp4", &format!("-{i}.mp4"))) })
                .find(|p| !p.exists())
                .expect("a free name")
        }
    };

    let mut args: Vec<String> = Vec::new();
    match &area {
        Area::Output(n) => args.extend(["--output".into(), n.clone()]),
        Area::Region(n, r) => {
            args.extend(["--output".into(), n.clone(), "--crop".into(), format!("{},{},{},{}", r.0, r.1, r.2, r.3)])
        }
        Area::Window(w) => args.extend(["--window".into(), w.stable.clone()]),
    }
    let onoff = |b: bool| if b { "on".to_string() } else { "off".to_string() };
    // A test monitor's recording always takes its own sound (its silent sink, B-211): never the
    // person's desktop sound.
    let test_sink = match &area {
        Area::Output(n) | Area::Region(n, _) => super::testsound::sink_of(app, n),
        Area::Window(_) => None,
    };
    let mut audio = audio;
    if let Some(s) = &test_sink {
        audio.desktop = true;
        args.extend(["--desktop-sink".into(), s.clone()]);
    }
    args.extend([
        "--out".into(),
        path.to_string_lossy().into_owned(),
        "--fps".into(),
        cfg.video_fps.clamp(1, 240).to_string(),
        "--quality".into(),
        cfg.video_quality.clone(),
        "--cursor".into(),
        onoff(cursor.unwrap_or(cfg.video_cursor)),
        "--codec".into(),
        if cfg.video_codec == "h265" || cfg.video_codec == "hevc" { "h265".into() } else { "h264".into() },
        "--cfr".into(),
        onoff(cfg.video_cfr),
        "--encoder".into(),
        match cfg.video_encoder.as_str() {
            e @ ("vulkan" | "vaapi" | "x264") => e.into(),
            _ => "auto".into(),
        },
        "--desktop".into(),
        onoff(audio.desktop),
        "--mic".into(),
        onoff(audio.mic),
    ]);
    if let Some(m) = max_secs {
        args.extend(["--max-seconds".into(), m.to_string()]);
    }
    // Webcam: offered to every person's recording (the pill switches it on later); agents' not.
    let webcam = cfg.webcam.trim();
    if agent.is_none() && !webcam.eq_ignore_ascii_case("off") && crate::guest_gate("capture.camera").is_ok() {
        let a = app.theme.accent;
        let r = audio.cam_rect;
        args.extend([
            "--camera".into(),
            if webcam.is_empty() { "auto".into() } else { webcam.to_string() },
            "--camera-on".into(),
            onoff(audio.camera),
            "--camera-rect".into(),
            format!("{:.4},{:.4},{:.4}", r[0], r[1], r[2]),
            "--camera-border".into(),
            format!("{:02x}{:02x}{:02x}", a.0, a.1, a.2),
        ]);
    }
    let mut cmd = crate::spawn::command(rec_binary());
    cmd.args(&args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit());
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
    let mut child = cmd.spawn().map_err(|e| format!("luneo-rec: {e}"))?;
    let pid = child.id();
    let stdin = child.stdin.take();
    let stdout = child.stdout.take().ok_or("luneo-rec: no stdout")?;
    // Non-blocking reads: lines are collected in `buf`.
    // SAFETY: fcntl on an fd we own.
    unsafe {
        let fd = stdout.as_raw_fd();
        let fl = libc::fcntl(fd, libc::F_GETFL);
        libc::fcntl(fd, libc::F_SETFL, fl | libc::O_NONBLOCK);
    }
    let src = Generic::new(stdout, Interest::READ, CMode::Level);
    let token = app
        .handle()
        .insert_source(src, |_, out, app: &mut App| {
            let mut chunk = [0u8; 4096];
            loop {
                // SAFETY: read into a local buffer from the fd we own.
                let n = unsafe { libc::read(out.as_fd().as_raw_fd(), chunk.as_mut_ptr() as *mut _, chunk.len()) };
                if n > 0 {
                    if let Some(r) = app.cap.video.rec.as_mut() {
                        r.buf.extend_from_slice(&chunk[..n as usize]);
                    }
                    continue;
                }
                let eof = n == 0;
                lines(app);
                return Ok(if eof { PostAction::Remove } else { PostAction::Continue });
            }
        })
        .map_err(|e| format!("luneo-rec output: {e}"))?;
    let _ = crate::spawn::watch(app, child, Some(Box::new(move |app: &mut App, code| exited(app, pid, code))));

    app.cap.video.rec = Some(Recording {
        pid,
        stdin,
        path: path.clone(),
        area: area.clone(),
        agent,
        state: State::Starting,
        asked: None,
        acc: Duration::ZERO,
        since: None,
        pill: None,
        pill_timer: None,
        pill_static: false,
        preview: None,
        out_token: Some(token),
        buf: Vec::new(),
        warnings: Vec::new(),
        cam_x: (0.0, 0.0),
        pause_x: (0.0, 0.0),
        stop_x: (0.0, 0.0),
        cam: None,
        cam_on: false,
        cam_rect: audio.cam_rect,
        bubble: None,
        bubble_grab: None,
        started_waiters: Vec::new(),
        stopped_waiters: Vec::new(),
        finished: false,
        marks: Vec::new(),
    });
    grab_preview(app, area);
    Ok(path)
}

/// The first frame for the toast, grabbed by luneod itself.
fn grab_preview(app: &mut App, area: Area) {
    let (src, crop) = match &area {
        Area::Output(n) => (Source::Output(n.clone()), None),
        Area::Region(n, r) => (Source::Output(n.clone()), Some(*r)),
        Area::Window(w) => (Source::Window(w.stable.clone()), None),
    };
    super::wl::grab(
        app,
        src,
        false,
        Box::new(move |app: &mut App, r| {
            let Ok(shot) = r else { return };
            let shot = match crop {
                Some(c) => super::crop_shot(&shot, c),
                None => shot,
            };
            let small = super::agent::fit(&shot, 480);
            if let Some(rec) = app.cap.video.rec.as_mut() {
                rec.preview = Some(small);
            }
        }),
    );
}

fn send(app: &mut App, cmd: &str) -> bool {
    let Some(r) = app.cap.video.rec.as_mut() else { return false };
    let Some(s) = r.stdin.as_mut() else { return false };
    s.write_all(format!("{cmd}\n").as_bytes()).and_then(|_| s.flush()).is_ok()
}

/// Stops the running recording (the toast follows when the file is done).
pub fn stop(app: &mut App) -> bool {
    if !running(app) {
        return false;
    }
    if !send(app, "stop")
        && let Some(r) = app.cap.video.rec.as_ref()
    {
        // SAFETY: plain kill of our own child; luneo-rec finishes the file on SIGTERM.
        unsafe { libc::kill(r.pid as libc::pid_t, libc::SIGTERM) };
    }
    // A helper that hangs would block every later recording: it gets a deadline.
    if let Some(pid) = app.cap.video.rec.as_ref().map(|r| r.pid) {
        end_after(app, pid, STOP_WAIT, libc::SIGTERM);
    }
    true
}

/// How long luneo-rec may take to finish its file after `stop`, and to end after SIGTERM.
const STOP_WAIT: Duration = Duration::from_secs(10);
const TERM_WAIT: Duration = Duration::from_secs(3);

/// Signals the recorder `pid` after `wait` if it is still the running one: SIGTERM, then SIGKILL.
fn end_after(app: &mut App, pid: u32, wait: Duration, sig: i32) {
    let _ = app.handle().insert_source(Timer::from_duration(wait), move |_, _, app: &mut App| {
        // Still our child (not reaped while `rec` holds it), so the number is not reused.
        if app.cap.video.rec.as_ref().is_some_and(|r| r.pid == pid) {
            eprintln!("luneod: luneo-rec did not end in time, signal {sig}");
            // SAFETY: plain kill of our own child.
            unsafe { libc::kill(pid as libc::pid_t, sig) };
            if sig != libc::SIGKILL {
                end_after(app, pid, TERM_WAIT, libc::SIGKILL);
            }
        }
        TimeoutAction::Drop
    });
}

/// Pauses (`pause`) or resumes the running recording. Returns the recorded time so far.
pub fn set_paused(app: &mut App, pause: bool) -> Result<Duration, String> {
    let r = app.cap.video.rec.as_ref().filter(|r| !r.finished).ok_or("no recording is running")?;
    // A pause or resume on its way counts (Take 10 #90: a sequence resumed, failed at once and
    // paused again before luneo-rec answered).
    let paused = r.asked.unwrap_or(r.state == State::Paused);
    match (r.state, pause) {
        (State::Starting, _) => return Err("the recording is still starting".into()),
        (_, true) if paused => return Err("the recording is paused already".into()),
        (_, false) if !paused => return Err("the recording is not paused".into()),
        _ => {}
    }
    let t = r.elapsed();
    if !send(app, if pause { "pause" } else { "resume" }) {
        return Err("luneo-rec does not answer".into());
    }
    if let Some(r) = app.cap.video.rec.as_mut() {
        r.asked = Some(pause);
    }
    Ok(t)
}

/// Pauses or resumes. Returns the new paused state.
pub fn toggle_pause(app: &mut App) -> Option<bool> {
    let r = app.cap.video.rec.as_ref().filter(|r| !r.finished)?;
    let pause = r.state == State::Running;
    if r.state == State::Starting {
        return None;
    }
    send(app, if pause { "pause" } else { "resume" });
    Some(pause)
}

// ---------------------------------------------------------------------------------------------
// Events from luneo-rec

fn lines(app: &mut App) {
    loop {
        let Some(r) = app.cap.video.rec.as_mut() else { return };
        let Some(i) = r.buf.iter().position(|&b| b == b'\n') else { return };
        let line: Vec<u8> = r.buf.drain(..=i).collect();
        let Ok(v) = serde_json::from_slice::<Json>(&line) else { continue };
        event(app, v);
    }
}

fn event(app: &mut App, v: Json) {
    let kind = v["event"].as_str().unwrap_or("").to_string();
    match kind.as_str() {
        "started" => {
            let Some(r) = app.cap.video.rec.as_mut() else { return };
            r.state = State::Running;
            r.since = Some(Instant::now());
            r.cam = v["camera"].as_str().map(String::from);
            let waiters = std::mem::take(&mut r.started_waiters);
            let path = r.path.clone();
            show_pill(app);
            super::control::recording_changed(app);
            crate::ipc::broadcast(app, "capture", json!({ "recording": "started", "path": path }));
            for w in waiters {
                w(app, Ok(v.clone()));
            }
        }
        "paused" | "resumed" => {
            let Some(r) = app.cap.video.rec.as_mut() else { return };
            r.asked = None;
            if kind == "paused" {
                if let Some(s) = r.since.take() {
                    r.acc += s.elapsed();
                }
                r.state = State::Paused;
            } else {
                r.since = Some(Instant::now());
                r.state = State::Running;
            }
            draw_pill_now(app);
            update_bubble(app);
            crate::ipc::broadcast(app, "capture", json!({ "recording": kind }));
        }
        "preview" => preview_frame(app, &v),
        "camera" => {
            let on = v["on"].as_bool().unwrap_or(false);
            let Some(r) = app.cap.video.rec.as_mut() else { return };
            r.cam_on = on;
            if let Some(d) = v["device"].as_str() {
                r.cam = Some(d.to_string());
            }
            let person = r.agent.is_none();
            let rect = r.cam_rect;
            if person {
                let mut c = audio_choice();
                c.cam_rect = rect;
                save_audio_choice(c);
            }
            draw_pill_now(app);
            update_bubble(app);
        }
        "warning" => {
            let msg = v["message"].as_str().unwrap_or("").to_string();
            eprintln!("luneod: luneo-rec: {msg}");
            if let Some(r) = app.cap.video.rec.as_mut() {
                r.warnings.push(msg);
            }
        }
        "error" => {
            let msg = v["message"].as_str().unwrap_or("").to_string();
            eprintln!("luneod: luneo-rec: {msg}");
            if let Some(r) = app.cap.video.rec.as_mut() {
                r.warnings.push(msg);
            }
        }
        "stopped" => {
            eprintln!(
                "luneod: recording stopped ({}): {:.1} s, {} fps, frames {}, max gap {} ms, encode avg {:.1} ms",
                v["reason"].as_str().unwrap_or("?"),
                v["duration"].as_f64().unwrap_or(0.0),
                v["fps"],
                v["stats"]["frames"],
                v["stats"]["max_gap_ms"].as_f64().map_or(0, |g| g.round() as i64),
                v["encode_ms_avg"].as_f64().unwrap_or(0.0)
            );
            finished(app, Ok(v))
        }
        _ => {}
    }
}

/// luneo-rec exited (after `stopped`, or crashed).
fn exited(app: &mut App, pid: u32, code: Option<i32>) {
    let Some(r) = app.cap.video.rec.as_ref() else { return };
    if r.pid != pid {
        return;
    }
    // Pick up anything still in the pipe.
    lines(app);
    if app.cap.video.rec.as_ref().is_some_and(|r| !r.finished) {
        let why = app
            .cap
            .video
            .rec
            .as_ref()
            .and_then(|r| r.warnings.last().cloned())
            .unwrap_or_else(|| format!("luneo-rec ended ({})", code.map_or("signal".into(), |c| format!("exit {c}"))));
        finished(app, Err(why));
    }
    if let Some(r) = app.cap.video.rec.take()
        && let Some(t) = r.out_token
    {
        app.handle().remove(t);
    }
}

fn finished(app: &mut App, r: Result<Json, String>) {
    let Some(rec) = app.cap.video.rec.as_mut() else { return };
    if rec.finished {
        return;
    }
    rec.finished = true;
    rec.stdin = None;
    let path = rec.path.clone();
    let preview = rec.preview.take();
    let started = std::mem::take(&mut rec.started_waiters);
    let stopped = std::mem::take(&mut rec.stopped_waiters);
    let agent = rec.agent;
    let marks = std::mem::take(&mut rec.marks);
    hide_pill(app);
    hide_bubble(app);
    super::control::recording_changed(app);
    for w in started {
        w(app, r.clone().and_then(|_| Err("the recording ended before it started".to_string())));
    }
    let exists = std::fs::metadata(&path).is_ok_and(|m| m.len() > 0);
    let result = match &r {
        Ok(v) if exists => Ok(json!({
            "path": path,
            "duration": v["duration"],
            "fps": v["fps"],
            "bytes": v["stats"]["bytes"],
            "reason": v["reason"],
            "marks": write_marks(&path, &marks),
        })),
        Ok(v) => Err(v["reason"].as_str().unwrap_or("recording failed").to_string()),
        Err(e) if exists => Ok(json!({ "path": path, "crashed": e })),
        Err(e) => Err(e.clone()),
    };
    crate::ipc::broadcast(app, "capture", json!({ "recording": "stopped", "result": result.clone().unwrap_or_else(|e| json!({ "error": e })) }));
    match &result {
        Ok(info) => {
            // Agents get the path back; no toast actions for their files unless a person started it.
            if agent.is_none() || stopped.is_empty() {
                toast_done(app, &path, info, preview);
            }
        }
        Err(e) => {
            if let Some(p) = Some(&path).filter(|p| p.exists() && std::fs::metadata(p).is_ok_and(|m| m.len() == 0)) {
                let _ = std::fs::remove_file(p);
            }
            toast(app, "Recording failed", e, None, Vec::new());
        }
    }
    for w in stopped {
        w(app, result.clone());
    }
}

/// Cut marks next to the video (`x.mp4` → `x.marks.json`, seconds of the file); returns them.
fn write_marks(path: &Path, marks: &[(f64, String)]) -> Json {
    if marks.is_empty() {
        return json!([]);
    }
    let list: Vec<Json> = marks.iter().map(|(t, l)| json!({ "t": (t * 10.0).round() / 10.0, "label": l })).collect();
    let side = path.with_extension("marks.json");
    if let Err(e) = std::fs::write(&side, serde_json::to_string_pretty(&list).unwrap_or_default()) {
        eprintln!("luneod: {}: {e}", side.display());
    }
    json!({ "file": side, "list": list })
}

/// Sets a cut mark at the current recorded time (`label` or "mark N"); returns (time, label).
pub fn mark(app: &mut App, label: Option<String>) -> Result<(f64, String), String> {
    let r = app.cap.video.rec.as_mut().filter(|r| !r.finished).ok_or("no recording is running")?;
    if r.state == State::Starting {
        return Err("the recording is still starting".into());
    }
    let t = r.elapsed().as_secs_f64();
    let label = label.map(|l| l.trim().chars().take(80).collect::<String>()).filter(|l| !l.is_empty()).unwrap_or_else(|| format!("mark {}", r.marks.len() + 1));
    r.marks.push((t, label.clone()));
    Ok((t, label))
}

fn toast(app: &mut App, summary: &str, body: &str, image: Option<ImageHint>, actions: Vec<(String, String)>) -> u32 {
    let req = Request {
        app: "luneo".into(),
        summary: summary.into(),
        body: crate::notify::markup::escape(body),
        image,
        actions,
        icon: "org.gnome.Screenshot".into(),
        timeout: -1,
        ..Default::default()
    };
    crate::notify::notify(app, req)
}

fn toast_done(app: &mut App, path: &Path, info: &Json, preview: Option<Shot>) {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let secs = info["duration"].as_f64().unwrap_or(0.0);
    let size = super::convert::size_text(info["bytes"].as_u64().unwrap_or(0));
    let mut body = format!("{name}\n{} · {size}", clock(Duration::from_secs_f64(secs)));
    if let Some(c) = info["crashed"].as_str() {
        body = format!("{name}\nended early: {c}");
    }
    let note = format!("{} · {size}", clock(Duration::from_secs_f64(secs)));
    super::kept::add(app, path, super::kept::Kind::Recording, "Recording saved", &body, &note, preview, true);
}

/// A recording toast's action. Returns false when `nid` is not one of ours.
pub fn action(app: &mut App, nid: u32, key: &str) -> bool {
    let Some(path) = app.cap.kept.path(nid, true) else { return false };
    let r = match key {
        "default" => open(app, &path),
        "folder" => open(app, path.parent().unwrap_or(Path::new("/"))),
        "copy" => crate::clipboard::copy_text(app, &path.to_string_lossy()),
        "gif" | "mp4" => {
            let kind = if key == "gif" { super::convert::Kind::Gif } else { super::convert::Kind::SmallMp4 };
            super::convert::start_or_toast(app, &path, kind);
            Ok(())
        }
        "delete" => {
            let r = std::fs::remove_file(&path).map_err(|e| format!("{}: {e}", path.display()));
            crate::notify::close(app, nid, 2);
            r
        }
        _ => Ok(()),
    };
    if let Err(e) = r {
        toast(app, "Recording", &e, None, Vec::new());
    }
    true
}

fn open(app: &mut App, path: &Path) -> Result<(), String> {
    crate::spawn::spawn(app, &["xdg-open".to_string(), path.to_string_lossy().into_owned()], None).map(|_| ())
}

pub fn clock(d: Duration) -> String {
    let s = d.as_secs();
    if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) }
}

// ---------------------------------------------------------------------------------------------
// Pill

/// The recorded area: its output and the rectangle on it (output-local, logical).
fn area_frame(outs: &[Out], area: &Area) -> Option<(String, (f64, f64, f64, f64))> {
    match area {
        Area::Output(n) => {
            let o = outs.iter().find(|o| &o.name == n)?;
            Some((n.clone(), (0.0, 0.0, o.w, o.h)))
        }
        Area::Region(n, r) => {
            let o = outs.iter().find(|o| &o.name == n)?;
            Some((n.clone(), (r.0 as f64 / o.scale, r.1 as f64 / o.scale, r.2 as f64 / o.scale, r.3 as f64 / o.scale)))
        }
        Area::Window(w) => {
            let o = outs.iter().find(|o| o.contains(w.x + w.w / 2.0, w.y + w.h / 2.0))?;
            Some((o.name.clone(), (w.x - o.x, w.y - o.y, w.w, w.h)))
        }
    }
}

/// Whether a rect (logical, relative to output `out`) lies in what the running recording
/// captures: luneo's own overlays (the agent pill) keep out of it.
pub(crate) fn records(app: &App, out: &str, r: (f64, f64, f64, f64)) -> bool {
    let Some(rec) = app.cap.video.rec.as_ref().filter(|r| !r.finished && r.state != State::Starting) else { return false };
    let Some((name, a)) = area_frame(&super::user_outputs(app), &rec.area) else { return false };
    name == out && r.0 < a.0 + a.2 && r.0 + r.2 > a.0 && r.1 < a.1 + a.3 && r.1 + r.3 > a.1
}

/// Where the pill goes: an output, top/bottom and whether that output is another one than the
/// recorded; outside the recorded area. None = only the marker dot.
fn pill_place(app: &App, area: &Area, size: (f32, f32), margin: f32) -> Option<(String, bool, bool)> {
    let outs: Vec<Out> = super::user_outputs(app);
    let other = |name: &str| outs.iter().find(|o| o.name != name).map(|o| (o.name.clone(), true, true));
    if let Area::Output(n) = area {
        return other(n);
    }
    let (name, rect) = area_frame(&outs, area)?;
    let o = outs.iter().find(|o| o.name == name)?;
    let (pw, ph) = (size.0 as f64, size.1 as f64);
    let px = (o.w - pw) / 2.0;
    let hits = |py: f64| {
        px < rect.0 + rect.2 && px + pw > rect.0 && py < rect.1 + rect.3 && py + ph > rect.1
    };
    let m = margin as f64;
    if !hits(m) {
        return Some((name, true, false));
    }
    if !hits(o.h - m - ph) {
        return Some((name, false, false));
    }
    other(&name)
}

const PILL_H: f32 = 34.0;
const BTN: f32 = 30.0;

fn pill_size(app: &mut App) -> (f32, f32) {
    let t = app.theme;
    let f = Font { family: t.font_num, size: t.fs_label, weight: t.weight_strong };
    let tw = app.measure(1.0, |_, c| c.measure("00:00:00", f));
    let btns = if app.cap.video.rec.as_ref().is_some_and(|r| r.cam.is_some()) { 3.0 } else { 2.0 };
    (12.0 + 10.0 + 8.0 + tw + 8.0 + BTN * btns + 10.0, PILL_H)
}

fn show_pill(app: &mut App) {
    let Some(r) = app.cap.video.rec.as_ref() else { return };
    let area = r.area.clone();
    let size = pill_size(app);
    let margin = app.theme.pad * 1.5 + 34.0;
    // In a frame column outside the recorded area (the recorded monitor's first), else the old
    // place: top or bottom centre, or another monitor.
    let (out, anchor, psize, pmargin, elsewhere) = match column_place(app, &area, size) {
        Some((out, x, y, w, elsewhere)) => (out, Anchor::TOP | Anchor::LEFT, (w.max(size.0).ceil() as u32, size.1 as u32), [y as i32, 0, 0, x as i32], elsewhere),
        None => {
            let Some((out, top, elsewhere)) = pill_place(app, &area, size, margin) else { return };
            let m = if top { [margin as i32, 0, 0, 0] } else { [0, 0, margin as i32, 0] };
            (out, if top { Anchor::TOP } else { Anchor::BOTTOM }, (size.0.ceil() as u32, size.1 as u32), m, elsewhere)
        }
    };
    let spec = Spec {
        layer: Layer::Overlay,
        anchor,
        size: psize,
        margin: pmargin,
        keyboard: KeyboardInteractivity::None,
        input: true,
        namespace: "luneo-capture",
        output: Some(out.clone()),
        tiny: false,
    };
    let role = Role::RecPill(out.clone());
    if let Some(r) = app.cap.video.rec.as_mut() {
        r.pill = Some(out);
        r.pill_static = elsewhere;
    }
    app.place(role.clone(), spec);
    if app.is_mapped(&role) {
        draw_pill(app, &role);
    }
    schedule_tick(app);
    crate::frame::pills_changed(app);
}

/// A frame column whose pill slot lies outside the recorded area: (output, x, y, width, whether it
/// is another monitor than the recorded one).
fn column_place(app: &App, area: &Area, size: (f32, f32)) -> Option<(String, f32, f32, f32, bool)> {
    let outs: Vec<Out> = super::user_outputs(app);
    let first = match area {
        Area::Output(n) => Some(n.clone()),
        _ => area_frame(&outs, area).map(|(n, _)| n),
    };
    let mut order: Vec<String> = first.iter().cloned().collect();
    order.extend(outs.iter().map(|o| o.name.clone()).filter(|n| Some(n) != first.as_ref()));
    order.into_iter().find_map(|o| {
        let (x, y, w) = crate::frame::pill_slot(app, &o, size.1, 0.0)?;
        if records(app, &o, (x as f64, y as f64, w.max(size.0) as f64, size.1 as f64)) {
            return None;
        }
        let elsewhere = first.as_ref().is_some_and(|f| *f != o);
        Some((o, x, y, w, elsewhere))
    })
}

/// The frame's bottom block moved: a shown pill follows it.
pub(crate) fn frame_moved(app: &mut App) {
    if app.cap.video.rec.as_ref().is_some_and(|r| r.pill.is_some()) {
        show_pill(app);
    }
}

fn schedule_tick(app: &mut App) {
    let Some(r) = app.cap.video.rec.as_ref() else { return };
    if r.pill_timer.is_some() || r.finished || r.pill_static {
        return;
    }
    // Next full second of recorded time.
    let e = r.elapsed();
    let wait = Duration::from_secs(1) - Duration::from_nanos((e.as_nanos() % 1_000_000_000) as u64) + Duration::from_millis(5);
    let t = app.handle().insert_source(Timer::from_duration(wait), |_, _, app: &mut App| {
        if let Some(r) = app.cap.video.rec.as_mut() {
            r.pill_timer = None;
            if r.state == State::Running {
                draw_pill_now(app);
            }
        }
        schedule_tick(app);
        TimeoutAction::Drop
    });
    if let Some(r) = app.cap.video.rec.as_mut() {
        r.pill_timer = t.ok();
    }
}

fn draw_pill_now(app: &mut App) {
    let Some(out) = app.cap.video.rec.as_ref().and_then(|r| r.pill.clone()) else { return };
    let role = Role::RecPill(out);
    if app.is_mapped(&role) {
        draw_pill(app, &role);
    }
}

fn hide_pill(app: &mut App) {
    if let Some(r) = app.cap.video.rec.as_mut() {
        r.pill = None;
        if let Some(t) = r.pill_timer.take() {
            app.handle().remove(t);
        }
    }
    for role in app.roles() {
        if matches!(role, Role::RecPill(_)) {
            app.unmap(&role);
        }
    }
    crate::frame::pills_changed(app);
}

fn draw_pill(app: &mut App, role: &Role) {
    let Some(r) = app.cap.video.rec.as_ref() else { return };
    let paused = r.state == State::Paused;
    let time = if r.pill_static { "REC".to_string() } else { clock(r.elapsed()) };
    let cam = r.cam.is_some().then_some(r.cam_on);
    let t = app.theme;
    let mut xs = ((0.0, 0.0), (0.0, 0.0), (0.0, 0.0));
    app.present(role, |_, c, w, h| {
        let rad = t.radius_pill.min(h / 2.0);
        c.rrect(0.0, 0.0, w, h, rad, t.surface);
        c.border(0.0, 0.0, w, h, rad, t.border.max(1.0), if paused { t.line_strong } else { REC_RED });
        let d = 10.0;
        let dot = if paused { t.muted } else { REC_RED };
        c.rrect(12.0, (h - d) / 2.0, d, d, d / 2.0, dot);
        let f = Font { family: t.font_num, size: t.fs_label, weight: t.weight_strong };
        c.text(12.0 + d + 8.0, h / 2.0, &time, f, if paused { t.muted } else { t.text });
        // Buttons: pause/resume, stop.
        let bx = w - 10.0 - BTN * 2.0;
        let cy = h / 2.0;
        // Material Design glyphs of the Nerd Font: play / pause.
        let glyph = if paused { "\u{f040a}" } else { "\u{f03e4}" };
        let gf = crate::panel::icon(18.0);
        let gw = c.measure(glyph, gf);
        c.text(bx + (BTN - gw) / 2.0, cy, glyph, gf, t.text);
        c.rrect(bx + BTN + BTN / 2.0 - 5.5, cy - 5.5, 11.0, 11.0, 2.0, REC_RED);
        xs = ((bx, bx + BTN), (bx + BTN, bx + 2.0 * BTN), (0.0, 0.0));
        if let Some(on) = cam {
            // Webcam on / off (video, video-off).
            let cx = bx - BTN;
            let glyph = if on { "\u{f0567}" } else { "\u{f0568}" };
            let gw = c.measure(glyph, gf);
            c.text(cx + (BTN - gw) / 2.0, cy, glyph, gf, if on { t.text } else { t.muted });
            xs.2 = (cx, cx + BTN);
        }
        Hits::default()
    });
    if let Some(r) = app.cap.video.rec.as_mut() {
        r.pause_x = xs.0;
        r.stop_x = xs.1;
        r.cam_x = xs.2;
    }
}

pub fn redraw(app: &mut App, role: &Role) {
    match role {
        Role::RecPill(_) => draw_pill(app, role),
        Role::CamBubble(_) => draw_bubble(app, role),
        _ => {}
    }
}

/// Webcam on or off during the recording (pill button).
pub fn toggle_camera(app: &mut App) -> Option<bool> {
    let r = app.cap.video.rec.as_ref().filter(|r| !r.finished && r.cam.is_some())?;
    let on = !r.cam_on;
    send(app, if on { "camera on" } else { "camera off" });
    Some(on)
}

// ---------------------------------------------------------------------------------------------
// Webcam box while paused

fn update_bubble(app: &mut App) {
    let Some(r) = app.cap.video.rec.as_ref() else { return };
    if r.state != State::Paused || !r.cam_on || r.finished {
        hide_bubble(app);
        return;
    }
    let Some((out, frame)) = area_frame(&super::outputs(app), &r.area) else { return };
    let (x, y, w, h) = cam_box(frame, r.cam_rect);
    let spec = Spec {
        layer: Layer::Overlay,
        anchor: Anchor::TOP | Anchor::LEFT,
        size: (w.round().max(1.0) as u32, h.round().max(1.0) as u32),
        margin: [y.round() as i32, 0, 0, x.round() as i32],
        keyboard: KeyboardInteractivity::None,
        input: true,
        namespace: "luneo-capture",
        output: Some(out.clone()),
        tiny: false,
    };
    let role = Role::CamBubble(out.clone());
    if let Some(old) = app.cap.video.rec.as_ref().and_then(|r| r.bubble.clone()).filter(|o| *o != out) {
        app.unmap(&Role::CamBubble(old));
    }
    if let Some(r) = app.cap.video.rec.as_mut() {
        r.bubble = Some(out);
    }
    app.place(role.clone(), spec);
    if app.is_mapped(&role) {
        draw_bubble(app, &role);
    }
}

fn hide_bubble(app: &mut App) {
    end_drag(app);
    if let Some(out) = app.cap.video.rec.as_mut().and_then(|r| r.bubble.take()) {
        app.unmap(&Role::CamBubble(out));
        cam_drop(app);
    }
}

/// Ends a drag of the box; stores where it is.
fn end_drag(app: &mut App) {
    let held = app.cap.video.rec.as_mut().and_then(|r| r.bubble_grab.take().map(|_| r.cam_rect));
    if let Some(rect) = held {
        set_cam_rect(app, rect);
    }
}

fn draw_bubble(app: &mut App, role: &Role) {
    let t = app.theme;
    let live = app.surface_px(role).is_some_and(|px| cam_upload_px(app, px));
    app.present(role, |_, c, w, h| {
        draw_cam_box(c, &t, 0.0, 0.0, w, h, live);
        Hits::default()
    });
}

// ---------------------------------------------------------------------------------------------
// Webcam preview pictures

/// Uploads the preview picture for a box of `w`×`h` logical at `scale` (the size `Canvas::image`
/// looks up). Returns whether a picture is there.
pub fn cam_upload(app: &mut App, scale: f32, w: f32, h: f32) -> bool {
    let px = (((w * scale).round() as u32).max(1), ((h * scale).round() as u32).max(1));
    cam_upload_px(app, px)
}

fn cam_upload_px(app: &mut App, size: (u32, u32)) -> bool {
    let Some(mut p) = app.cap.video.pic.take() else { return false };
    if p.fresh || p.uploaded != Some(size) {
        let img = super::agent::resample(&p.shot, size.0, size.1);
        if let Some((w, h)) = p.uploaded.take() {
            app.drop_image((CAM_KEY, w, h));
        }
        app.put_image((CAM_KEY, size.0, size.1), img.px);
        app.pin_image((CAM_KEY, size.0, size.1));
        p.uploaded = Some(size);
        p.fresh = false;
    }
    app.cap.video.pic = Some(p);
    true
}

/// Forgets the preview picture (frees the image).
pub fn cam_drop(app: &mut App) {
    if let Some((w, h)) = app.cap.video.pic.take().and_then(|p| p.uploaded) {
        app.drop_image((CAM_KEY, w, h));
    }
}

/// A `preview` event: read the frame file, show it where the box is.
fn preview_frame(app: &mut App, v: &Json) {
    let (Some(path), Some(w), Some(h)) = (v["path"].as_str(), v["w"].as_u64(), v["h"].as_u64()) else { return };
    let Ok(px) = std::fs::read(path) else { return };
    if px.len() as u64 != w * h * 4 {
        return;
    }
    let uploaded = app.cap.video.pic.as_mut().and_then(|p| p.uploaded.take());
    app.cap.video.pic = Some(CamPic { shot: Shot { w: w as u32, h: h as u32, px }, uploaded, fresh: true });
    if let Some(out) = app.cap.video.rec.as_ref().and_then(|r| r.bubble.clone()) {
        let role = Role::CamBubble(out);
        if app.is_mapped(&role) {
            draw_bubble(app, &role);
        }
    } else {
        super::cam_pic_changed(app);
    }
}

/// Starts or stops `luneo-rec --preview` (the overlay wants the live picture or not).
pub fn preview_want(app: &mut App, want: bool) {
    let running = app.cap.video.preview.is_some();
    if want == running {
        return;
    }
    if !want {
        // Closing stdin ends it; its exit cleans up.
        app.cap.video.preview = None;
        cam_drop(app);
        return;
    }
    if let Err(e) = crate::guest_gate("capture.camera") {
        eprintln!("luneod: webcam preview: {e}");
        return;
    }
    let webcam = app.core.config.capture.webcam.trim().to_string();
    let mut cmd = crate::spawn::command(rec_binary());
    cmd.arg("--preview");
    if !webcam.is_empty() {
        cmd.args(["--camera", &webcam]);
    }
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit());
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
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("luneod: webcam preview: {e}");
            return;
        }
    };
    let pid = child.id();
    let stdin = child.stdin.take();
    let Some(stdout) = child.stdout.take() else { return };
    // SAFETY: fcntl on an fd we own.
    unsafe {
        let fd = stdout.as_raw_fd();
        let fl = libc::fcntl(fd, libc::F_GETFL);
        libc::fcntl(fd, libc::F_SETFL, fl | libc::O_NONBLOCK);
    }
    let src = Generic::new(stdout, Interest::READ, CMode::Level);
    let r = app.handle().insert_source(src, move |_, out, app: &mut App| {
        let mut chunk = [0u8; 4096];
        loop {
            // SAFETY: read into a local buffer from the fd we own.
            let n = unsafe { libc::read(out.as_fd().as_raw_fd(), chunk.as_mut_ptr() as *mut _, chunk.len()) };
            if n > 0 {
                if let Some(h) = app.cap.video.preview.as_mut().filter(|h| h.pid == pid) {
                    h.buf.extend_from_slice(&chunk[..n as usize]);
                }
                continue;
            }
            loop {
                let Some(h) = app.cap.video.preview.as_mut().filter(|h| h.pid == pid) else { break };
                let Some(i) = h.buf.iter().position(|&b| b == b'\n') else { break };
                let line: Vec<u8> = h.buf.drain(..=i).collect();
                let Ok(v) = serde_json::from_slice::<Json>(&line) else { continue };
                match v["event"].as_str() {
                    Some("preview") => preview_frame(app, &v),
                    Some("warning" | "error") => eprintln!("luneod: webcam preview: {}", v["message"].as_str().unwrap_or("")),
                    _ => {}
                }
            }
            return Ok(if n == 0 { PostAction::Remove } else { PostAction::Continue });
        }
    });
    if let Err(e) = r {
        eprintln!("luneod: webcam preview output: {e}");
    }
    let _ = crate::spawn::watch(
        app,
        child,
        Some(Box::new(move |app: &mut App, _| {
            if app.cap.video.preview.as_ref().is_some_and(|h| h.pid == pid) {
                app.cap.video.preview = None;
            }
        })),
    );
    app.cap.video.preview = Some(Helper { pid, _stdin: stdin, buf: Vec::new() });
}

/// The held box follows the pointer (keeping the grab offset).
fn drag_bubble(app: &mut App) {
    let Some(r) = app.cap.video.rec.as_ref() else { return };
    let Some((gx, gy)) = r.bubble_grab else { return };
    let rect = r.cam_rect;
    let outs = super::outputs(app);
    let Some((name, frame)) = area_frame(&outs, &r.area) else { return };
    let Some(o) = outs.iter().find(|o| o.name == name) else { return };
    let Some((px, py)) = super::control::cursor_pos(app) else { return };
    let (x, y) = (px as f64 - o.x - gx as f64, py as f64 - o.y - gy as f64);
    let moved = cam_moved(frame, rect, x, y);
    if moved != rect {
        set_cam_rect(app, moved);
    }
}

/// New webcam box: luneo-rec, the box on screen, the stored choice (on release / wheel only).
fn set_cam_rect(app: &mut App, rect: [f32; 3]) {
    let Some(r) = app.cap.video.rec.as_mut() else { return };
    r.cam_rect = rect;
    let dragging = r.bubble_grab.is_some();
    let person = r.agent.is_none();
    send(app, &format!("camera rect {:.4},{:.4},{:.4}", rect[0], rect[1], rect[2]));
    update_bubble(app);
    if !dragging && person {
        let mut c = audio_choice();
        c.cam_rect = rect;
        save_audio_choice(c);
    }
}

/// Clicks on the pill: pause/resume, stop.
pub fn input(app: &mut App, ev: &Input) -> bool {
    match ev {
        Input::Click(Role::RecPill(_), x, _) => {
            let Some(r) = app.cap.video.rec.as_ref() else { return true };
            let x = *x;
            if x >= r.stop_x.0 && x < r.stop_x.1 {
                stop(app);
            } else if x >= r.pause_x.0 && x < r.pause_x.1 {
                toggle_pause(app);
            } else if x >= r.cam_x.0 && x < r.cam_x.1 {
                toggle_camera(app);
            }
            true
        }
        Input::Click(Role::CamBubble(_), x, y) => {
            if let Some(r) = app.cap.video.rec.as_mut() {
                r.bubble_grab = Some((*x, *y));
            }
            true
        }
        // The box moves under the held pointer: Hyprland reports positions relative to wherever
        // it has the surface at that moment, so the drag follows its global cursor position.
        Input::Motion(Role::CamBubble(_), ..) => {
            drag_bubble(app);
            true
        }
        Input::Release(Role::CamBubble(_), ..) => {
            drag_bubble(app);
            end_drag(app);
            true
        }
        Input::Scroll(Role::CamBubble(_), dy) => {
            let Some(r) = app.cap.video.rec.as_ref() else { return true };
            let Some((_, frame)) = area_frame(&super::outputs(app), &r.area) else { return true };
            let rect = cam_resized(frame, r.cam_rect, *dy);
            set_cam_rect(app, rect);
            true
        }
        Input::Enter(Role::CamBubble(_)) | Input::Leave(Role::CamBubble(_)) => true,
        Input::Enter(Role::RecPill(_))
        | Input::Leave(Role::RecPill(_))
        | Input::Motion(Role::RecPill(_), ..)
        | Input::Release(Role::RecPill(_), ..)
        | Input::Scroll(Role::RecPill(_), _) => true,
        _ => false,
    }
}

pub fn state(app: &App) -> Json {
    let Some(r) = app.cap.video.rec.as_ref() else { return Json::Null };
    json!({
        "path": r.path,
        "state": format!("{:?}", r.state).to_lowercase(),
        "seconds": r.elapsed().as_secs_f64(),
        "agent": r.agent,
        "pill": r.pill,
        "pid": r.pid,
        "warnings": r.warnings,
        "camera": r.cam,
        "camera_on": r.cam_on,
        "camera_rect": r.cam_rect,
        "camera_box": r.bubble,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn near<const N: usize>(a: [f64; N], b: [f64; N]) -> bool {
        a.iter().zip(b).all(|(a, b)| (a - b).abs() < 0.01)
    }

    #[test]
    fn the_webcam_is_never_kept_on() {
        let c = read_choice(r#"{"desktop":false,"mic":true,"camera":true,"cam_rect":[0.5,0.4,0.2]}"#);
        assert_eq!(c, AudioChoice { desktop: false, mic: true, camera: false, cam_rect: [0.5, 0.4, 0.2] });
        assert_eq!(read_choice(""), AudioChoice::default());
    }

    #[test]
    fn webcam_box() {
        let f = (100.0, 50.0, 1600.0, 900.0);
        // Default: bottom right, 16:9.
        let (x, y, w, h) = cam_box(f, CAM_RECT);
        assert!(near([x, y, w, h], [100.0 + 1216.0, 50.0 + 648.0, 320.0, 180.0]));
        // Clamped inside the frame.
        let (x, y, ..) = cam_box(f, [0.95, 0.95, 0.2]);
        assert!(near([x, y], [100.0 + 1280.0, 50.0 + 720.0]));
        // Moving gives fractions back; outside is clamped.
        assert!(near(cam_moved(f, CAM_RECT, 100.0 + 400.0, 50.0 + 90.0).map(f64::from), [0.25, 0.1, 0.2]));
        assert!(near(cam_moved(f, CAM_RECT, -500.0, 5000.0).map(f64::from), [0.0, 0.8, 0.2]));
        // The wheel keeps the centre and the limits.
        let r = cam_resized(f, [0.25, 0.25, 0.2], -15.0);
        let (a, b) = (cam_box(f, [0.25, 0.25, 0.2]), cam_box(f, r));
        assert!(r[2] > 0.2);
        assert!(((a.0 + a.2 / 2.0) - (b.0 + b.2 / 2.0)).abs() < 0.01);
        assert!(((a.1 + a.3 / 2.0) - (b.1 + b.3 / 2.0)).abs() < 0.01);
        assert_eq!(cam_resized(f, [0.0, 0.0, 0.5], -100.0)[2], CAM_MAX_W);
    }
}
