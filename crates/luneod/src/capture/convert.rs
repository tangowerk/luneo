//! Converting a finished recording: "GIF" and "Small MP4" actions of the "Recording saved" toast,
//! and videos attached to a chat that are larger than WhatsApp takes ([`Kind::Chat`], driven by
//! `chatshrink`: no toasts, the chip shows the progress, the result lands in the cache).
//!
//! One ffmpeg child at a time, watched by calloop (stdout = `-progress pipe:1`, pidfd for the
//! exit). A GIF takes two passes (palette, then the GIF) so the progress is real and memory does
//! not grow with the length. The progress is one notification that is replaced; "Cancel" (or
//! closing it) kills the child. Everything a job writes lives in a private directory it created
//! next to the source (`.luneo-convert-…`, mode 0700): the output is renamed to its final free name
//! only at the end, so a failure or a cancel can only ever remove what the job made itself.

use std::collections::HashMap;
use std::os::fd::{AsFd, AsRawFd};
use std::path::{Path, PathBuf};
use std::process::Stdio;

use calloop::generic::Generic;
use calloop::{Interest, Mode as CMode, PostAction};

use crate::app::App;
use crate::notify::Request;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    Gif,
    SmallMp4,
    /// An MP4 that fits [`WA_VIDEO_MAX`] (bitrate from the length).
    Chat,
}

impl Kind {
    fn label(self) -> &'static str {
        match self {
            Kind::Gif => "GIF",
            Kind::SmallMp4 => "Small MP4",
            Kind::Chat => "WhatsApp video",
        }
    }
}

/// The largest video WhatsApp sends as a video (its FAQ: 64 MB on all platforms; larger ones only
/// as a document). Counted in decimal megabytes to stay on the safe side.
pub const WA_VIDEO_MAX: u64 = 64_000_000;
/// Share of [`WA_VIDEO_MAX`] a chat video aims at: x264's average bitrate drifts a few percent.
const WA_AIM: f64 = 0.88;

const GIF_FPS: u32 = 15;
const GIF_WIDTH: u32 = 960;

struct Job {
    /// Identifies the job in callbacks (ffprobe, ffmpeg passes).
    id: u64,
    pid: u32,
    /// Handle on the running ffmpeg: signals through it can never hit a reused pid.
    pidfd: Option<std::os::fd::OwnedFd>,
    kind: Kind,
    src: PathBuf,
    /// Private directory (created by this job) holding `out`, `palette.png`, `log` and `probe`.
    dir: PathBuf,
    /// Name shown while running (the final name is picked again at the end).
    shown: String,
    /// 1 = palette pass (GIF), 2 = the output pass (MP4 has only this one).
    pass: u8,
    /// Id of the progress notification (kept current after every replace).
    nid: u32,
    /// Seconds of the source (0 = not known yet).
    duration: f64,
    buf: Vec<u8>,
    percent: u8,
    cancelled: bool,
    /// Where the result goes (next to the source; for a chat video the cache).
    out_dir: PathBuf,
    /// A chat video: the chat it is attached to (no toasts, `chatshrink` gets the result).
    chat: Option<String>,
    /// A chat video: share of the aimed size (lowered when a pass came out too large).
    factor: f64,
}

impl Job {
    fn out(&self) -> PathBuf {
        self.dir.join("out")
    }
    fn palette(&self) -> PathBuf {
        self.dir.join("palette.png")
    }
    fn log(&self) -> PathBuf {
        self.dir.join("log")
    }
}

#[derive(Default)]
pub struct Convert {
    job: Option<Job>,
    next: u64,
    /// "… ready" toasts: notification id → converted file.
    done: HashMap<u32, PathBuf>,
}

// ---------------------------------------------------------------------------------------------
// Pure helpers (tested)

/// `name.gif` / `name-small.mp4` / `name-whatsapp.mp4` in `dir`; an existing file is never overwritten (`-2`, `-3` …).
pub fn out_path(src: &Path, dir: &Path, kind: Kind, exists: impl Fn(&Path) -> bool) -> PathBuf {
    let stem = src.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "recording".into());
    let (suffix, ext) = match kind {
        Kind::Gif => ("", "gif"),
        Kind::SmallMp4 => ("-small", "mp4"),
        Kind::Chat => ("-whatsapp", "mp4"),
    };
    let mut n = 1;
    loop {
        let num = if n == 1 { String::new() } else { format!("-{n}") };
        let p = dir.join(format!("{stem}{suffix}{num}.{ext}"));
        if !exists(&p) {
            return p;
        }
        n += 1;
    }
}

const COMMON: [&str; 6] = ["-hide_banner", "-nostdin", "-nostats", "-loglevel", "error", "-progress"];

fn base(src: &Path) -> Vec<String> {
    let mut a: Vec<String> = COMMON.iter().map(|s| s.to_string()).collect();
    a.extend(["pipe:1".into(), "-i".into(), src.to_string_lossy().into_owned()]);
    a
}

fn gif_scale() -> String {
    format!("fps={GIF_FPS},scale='min({GIF_WIDTH},iw)':-2:flags=lanczos")
}

/// GIF pass 1: writes the palette (ffmpeg reports no progress while palettegen collects: "Preparing colours").
pub fn gif_palette_args(src: &Path, palette: &Path) -> Vec<String> {
    let mut a = base(src);
    let vf = format!("{},palettegen=stats_mode=diff", gif_scale());
    a.extend(["-an", "-vf", &vf, "-frames:v", "1", "-update", "1", "-f", "image2", "-y"].map(String::from));
    a.push(palette.to_string_lossy().into_owned());
    a
}

/// GIF pass 2: the palette applied, looping forever.
pub fn gif_args(src: &Path, palette: &Path, out: &Path) -> Vec<String> {
    let mut a = base(src);
    a.extend(["-i".into(), palette.to_string_lossy().into_owned()]);
    let graph = format!("[0:v:0]{}[x];[x][1:v]paletteuse=dither=bayer:bayer_scale=5", gif_scale());
    a.extend(["-filter_complex".into(), graph, "-loop".into(), "0".into(), "-f".into(), "gif".into(), "-y".into()]);
    a.push(out.to_string_lossy().into_owned());
    a
}

/// H.264 CRF 28, at most 1920x1080 (aspect kept, even sides), AAC 96k, moov at the front.
pub fn mp4_args(src: &Path, out: &Path) -> Vec<String> {
    let mut a = base(src);
    let vf = "scale='min(1920,iw)':'min(1080,ih)':force_original_aspect_ratio=decrease:force_divisible_by=2";
    a.extend(["-map", "0:v:0", "-map", "0:a:0?"].map(String::from));
    a.extend(["-vf", vf, "-c:v", "libx264", "-crf", "28", "-preset", "medium", "-pix_fmt", "yuv420p"].map(String::from));
    a.extend(["-c:a", "aac", "-b:a", "96k", "-movflags", "+faststart", "-f", "mp4", "-y"].map(String::from));
    a.push(out.to_string_lossy().into_owned());
    a
}

/// A chat video's encoding for `secs` of length: (video kbit/s, audio kbit/s, longest side), the
/// sizes summing to `factor` × [`WA_AIM`] × [`WA_VIDEO_MAX`]. None: too long to look like anything.
pub fn chat_plan(secs: f64, factor: f64) -> Option<(u32, u32, u32)> {
    if secs <= 0.0 {
        return None;
    }
    let total = WA_VIDEO_MAX as f64 * WA_AIM * factor * 8.0 / 1000.0 / secs;
    let audio = if total >= 1500.0 { 96 } else if total >= 500.0 { 64 } else { 48 };
    // ~3 % for the MP4 container.
    let video = ((total - audio as f64) * 0.97).floor();
    if video < 120.0 {
        return None;
    }
    let side = match video as u32 {
        3000.. => 1920,
        1400.. => 1280,
        600.. => 960,
        _ => 640,
    };
    Some((video as u32, audio, side))
}

/// The longest chat video [`chat_plan`] still encodes, in minutes (for the message).
pub fn chat_max_minutes() -> u32 {
    (1..=600).take_while(|m| chat_plan(*m as f64 * 60.0, 1.0).is_some()).last().unwrap_or(0)
}

/// H.264 at the bitrate of [`chat_plan`], at most 30 fps, AAC, moov at the front.
pub fn chat_args(src: &Path, out: &Path, secs: f64, factor: f64) -> Option<Vec<String>> {
    let (v, au, side) = chat_plan(secs, factor)?;
    let mut a = base(src);
    let vf = format!("scale='min({side},iw)':'min({side},ih)':force_original_aspect_ratio=decrease:force_divisible_by=2");
    a.extend(["-map", "0:v:0", "-map", "0:a:0?", "-fpsmax", "30"].map(String::from));
    a.extend(["-vf".into(), vf, "-c:v".into(), "libx264".into(), "-preset".into(), "fast".into()]);
    a.extend(["-b:v".into(), format!("{v}k"), "-maxrate".into(), format!("{}k", v * 3 / 2), "-bufsize".into(), format!("{}k", v * 2)]);
    a.extend(["-pix_fmt", "yuv420p", "-c:a", "aac", "-ac", "2"].map(String::from));
    a.extend(["-b:a".into(), format!("{au}k"), "-movflags".into(), "+faststart".into(), "-f".into(), "mp4".into(), "-y".into()]);
    a.push(out.to_string_lossy().into_owned());
    Some(a)
}

/// Seconds of media time in a `-progress` block line (`out_time_us=…`, microseconds), if it is one.
pub fn progress_secs(line: &str) -> Option<f64> {
    let v = line.strip_prefix("out_time_us=").or_else(|| line.strip_prefix("out_time_ms="))?;
    v.trim().parse::<i64>().ok().filter(|&n| n >= 0).map(|n| n as f64 / 1e6)
}

/// Percent of the output pass (a GIF's palette pass reports none), at most 99 until ffmpeg exits.
pub fn percent(secs: f64, duration: f64) -> u8 {
    if duration <= 0.0 {
        return 0;
    }
    ((secs / duration).clamp(0.0, 1.0) * 100.0).floor().min(99.0) as u8
}

pub fn size_text(bytes: u64) -> String {
    let b = bytes as f64;
    if b >= 1e6 { format!("{:.1} MB", b / 1e6) } else { format!("{:.0} kB", (b / 1e3).max(1.0)) }
}

// ---------------------------------------------------------------------------------------------
// Running

fn toast(app: &mut App, replaces: u32, summary: &str, body: &str, actions: Vec<(&str, &str)>, value: Option<u8>, resident: bool) -> u32 {
    let req = Request {
        app: "luneo".into(),
        replaces,
        summary: summary.into(),
        body: crate::notify::markup::escape(body),
        actions: actions.into_iter().map(|(k, l)| (k.to_string(), l.to_string())).collect(),
        icon: "org.gnome.Screenshot".into(),
        timeout: if value.is_some() { 0 } else { -1 },
        value,
        resident,
        ..Default::default()
    };
    crate::notify::notify(app, req)
}

/// The progress notification (replaces the previous one; its id may change when the old one was gone).
fn show_progress(app: &mut App) {
    let Some(j) = app.cap.convert.job.as_ref() else { return };
    if j.chat.is_some() {
        crate::card::refresh(app);
        return;
    }
    let body = if j.duration <= 0.0 || j.pass == 1 {
        format!("{}\nPreparing …\nClose to cancel", j.shown)
    } else {
        format!("{}\nClose to cancel", j.shown)
    };
    let (nid, label, p) = (j.nid, j.kind.label(), j.percent);
    let id = toast(app, nid, &format!("Creating {label}"), &body, vec![("cancel", "Cancel")], Some(p), true);
    if let Some(j) = app.cap.convert.job.as_mut() {
        j.nid = id;
    }
}

/// A private directory in `parent` that this call created (`create_dir` fails on anything existing).
fn private_dir(parent: &Path) -> Result<PathBuf, String> {
    use std::os::unix::fs::DirBuilderExt;
    for n in 0..100 {
        let d = parent.join(format!(".luneo-convert-{}-{n}", std::process::id()));
        match std::fs::DirBuilder::new().mode(0o700).create(&d) {
            Ok(()) => return Ok(d),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("{}: {e}", parent.display())),
        }
    }
    Err("no free temporary directory".into())
}

/// Starts converting `src` next to it. Errors are shown as a toast by `start_or_toast`.
pub fn start(app: &mut App, src: &Path, kind: Kind) -> Result<(), String> {
    let out_dir = src.parent().unwrap_or(Path::new(".")).to_path_buf();
    start_job(app, src, kind, out_dir, None)
}

/// Starts shrinking a video attached to `chat` into `~/.cache/luneo/whatsapp`; the result (or the
/// error) goes to `chatshrink::done`.
pub fn start_chat(app: &mut App, src: &Path, chat: &str) -> Result<(), String> {
    let out_dir = crate::chatshrink::cache_dir().ok_or("no cache directory")?;
    std::fs::create_dir_all(&out_dir).map_err(|e| format!("{}: {e}", out_dir.display()))?;
    start_job(app, src, Kind::Chat, out_dir, Some(chat.to_string()))
}

/// True while a conversion runs (one at a time).
pub fn busy(app: &App) -> bool {
    app.cap.convert.job.is_some()
}

/// The chat video being shrunk from `src`: its percent.
pub fn chat_progress(app: &App, src: &Path) -> Option<u8> {
    app.cap.convert.job.as_ref().filter(|j| j.chat.is_some() && j.src == src).map(|j| j.percent)
}

/// Stops shrinking `src` (its chip was removed). True when it was running.
pub fn cancel_chat(app: &mut App, src: &Path) -> bool {
    if app.cap.convert.job.as_ref().is_some_and(|j| j.chat.is_some() && j.src == src) {
        cancel(app);
        return true;
    }
    false
}

fn start_job(app: &mut App, src: &Path, kind: Kind, out_dir: PathBuf, chat: Option<String>) -> Result<(), String> {
    if app.cap.convert.job.is_some() {
        return Err("A conversion is already running".into());
    }
    if !crate::spawn::has("ffmpeg") || !crate::spawn::has("ffprobe") {
        return Err("Converting needs ffmpeg (install the package \"ffmpeg\")".into());
    }
    if !src.is_file() {
        return Err(format!("{} does not exist any more", src.display()));
    }
    let shown = out_path(src, &out_dir, kind, |p| p.exists()).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let dir = private_dir(&out_dir)?;
    remember_dir(&out_dir);
    app.cap.convert.next += 1;
    let id = app.cap.convert.next;
    app.cap.convert.job = Some(Job {
        id,
        pid: 0,
        pidfd: None,
        kind,
        src: src.to_path_buf(),
        dir,
        shown,
        // A chat video waits for its length (pass 0): the bitrate depends on it.
        pass: match kind {
            Kind::Gif => 1,
            Kind::SmallMp4 => 2,
            Kind::Chat => 0,
        },
        nid: 0,
        duration: 0.0,
        buf: Vec::new(),
        percent: 0,
        cancelled: false,
        out_dir,
        chat,
        factor: 1.0,
    });
    show_progress(app);
    if !probe_duration(app, id) && kind == Kind::Chat {
        finish_failed(app, "ffprobe could not be started");
        return Ok(());
    }
    if kind != Kind::Chat
        && let Err(e) = run_pass(app)
    {
        finish_failed(app, &e);
    }
    Ok(())
}

/// ffprobe as a watched child (stdout into the job's directory): the percent appears once it is
/// known; a chat video starts its pass then. False: it did not start.
fn probe_duration(app: &mut App, id: u64) -> bool {
    let Some(j) = app.cap.convert.job.as_ref().filter(|j| j.id == id) else { return false };
    let file = j.dir.join("probe");
    let Ok(out) = std::fs::File::create(&file) else { return false };
    let mut cmd = crate::spawn::command("ffprobe");
    cmd.args(["-v", "error", "-show_entries", "format=duration", "-of", "csv=p=0"])
        .arg(&j.src)
        .stdin(Stdio::null())
        .stdout(Stdio::from(out))
        .stderr(Stdio::null());
    let Ok(child) = cmd.spawn() else { return false };
    crate::spawn::watch(
        app,
        child,
        Some(Box::new(move |app: &mut App, code| {
            let Some(j) = app.cap.convert.job.as_mut().filter(|j| j.id == id) else { return };
            if code == Some(0)
                && let Some(d) = std::fs::read_to_string(j.dir.join("probe")).ok().and_then(|t| t.trim().parse::<f64>().ok())
            {
                j.duration = d.max(0.0);
            }
            if j.pass == 0 && !j.cancelled {
                let (secs, src) = (j.duration, j.src.clone());
                if secs <= 0.0 {
                    finish_failed(app, &format!("{}: not a video ffmpeg can read", src.display()));
                } else if chat_plan(secs, 1.0).is_none() {
                    finish_failed(app, &format!("too long to fit {} MB (at most about {} minutes)", WA_VIDEO_MAX / 1_000_000, chat_max_minutes()));
                } else {
                    if let Some(j) = app.cap.convert.job.as_mut() {
                        j.pass = 2;
                    }
                    if let Err(e) = run_pass(app) {
                        finish_failed(app, &e);
                    }
                }
            } else if j.pass == 0 {
                remove_job(app, "cancelled");
            }
        })),
    )
}

fn run_pass(app: &mut App) -> Result<(), String> {
    let job = app.cap.convert.job.as_ref().ok_or("no job")?;
    let args = match (job.kind, job.pass) {
        (Kind::Gif, 1) => gif_palette_args(&job.src, &job.palette()),
        (Kind::Gif, _) => gif_args(&job.src, &job.palette(), &job.out()),
        (Kind::Chat, _) => chat_args(&job.src, &job.out(), job.duration, job.factor).ok_or("the video is too long")?,
        _ => mp4_args(&job.src, &job.out()),
    };
    let stderr = std::fs::File::create(job.log()).map(Stdio::from).unwrap_or_else(|_| Stdio::null());
    let id = job.id;
    let mut cmd = crate::spawn::command("ffmpeg");
    cmd.args(&args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(stderr);
    let mut child = cmd.spawn().map_err(|e| format!("ffmpeg: {e}"))?;
    let pid = child.id();
    let Some(stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return Err("ffmpeg: no stdout".into());
    };
    // Our own handle: all signals go through it (never a raw pid). Without one nothing can watch it.
    let Some(pidfd) = pidfd_open(pid) else {
        let _ = child.kill();
        let _ = child.wait();
        return Err("cannot watch ffmpeg (no pidfd)".into());
    };
    // SAFETY: fcntl on an fd we own.
    unsafe {
        let fd = stdout.as_raw_fd();
        let fl = libc::fcntl(fd, libc::F_GETFL);
        libc::fcntl(fd, libc::F_SETFL, fl | libc::O_NONBLOCK);
    }
    if let Some(j) = app.cap.convert.job.as_mut() {
        j.pid = pid;
        j.pidfd = Some(pidfd);
        j.buf.clear();
    }
    let src = Generic::new(stdout, Interest::READ, CMode::Level);
    let r = app.handle().insert_source(src, move |_, out, app: &mut App| {
        let mut chunk = [0u8; 4096];
        loop {
            // SAFETY: read into a local buffer from the fd we own.
            let n = unsafe { libc::read(out.as_fd().as_raw_fd(), chunk.as_mut_ptr() as *mut _, chunk.len()) };
            if n > 0 {
                if let Some(j) = app.cap.convert.job.as_mut().filter(|j| j.pid == pid) {
                    j.buf.extend_from_slice(&chunk[..n as usize]);
                }
                continue;
            }
            progress(app, pid);
            return Ok(if n == 0 { PostAction::Remove } else { PostAction::Continue });
        }
    });
    if let Err(e) = r {
        eprintln!("luneod: ffmpeg output: {e}");
    }
    // `watch` takes the child over; when it cannot watch it, the child must not keep running.
    if !crate::spawn::watch(app, child, Some(Box::new(move |app: &mut App, code| exited(app, id, pid, code)))) {
        kill_job(app);
        return Err("cannot watch ffmpeg".into());
    }
    Ok(())
}

/// Reads the complete `-progress` lines in the buffer and updates the notification when the percent moved.
fn progress(app: &mut App, pid: u32) {
    let Some(j) = app.cap.convert.job.as_mut().filter(|j| j.pid == pid) else { return };
    let mut secs = None;
    while let Some(i) = j.buf.iter().position(|&b| b == b'\n') {
        let line: Vec<u8> = j.buf.drain(..=i).collect();
        if let Some(s) = progress_secs(&String::from_utf8_lossy(&line)) {
            secs = Some(s);
        }
    }
    let Some(s) = secs else { return };
    let p = percent(s, j.duration).max(j.percent);
    if p == j.percent {
        return;
    }
    j.percent = p;
    show_progress(app);
}

fn exited(app: &mut App, id: u64, pid: u32, code: Option<i32>) {
    let Some(j) = app.cap.convert.job.as_ref().filter(|j| j.id == id && j.pid == pid) else { return };
    if j.cancelled {
        remove_job(app, "cancelled");
        return;
    }
    if code != Some(0) {
        let tail = std::fs::read_to_string(j.log()).unwrap_or_default();
        let msg = tail.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("ffmpeg failed").trim().to_string();
        finish_failed(app, &msg);
        return;
    }
    if j.kind == Kind::Gif && j.pass == 1 {
        let j = app.cap.convert.job.as_mut().expect("checked");
        j.pass = 2;
        j.percent = 0;
        show_progress(app);
        if let Err(e) = run_pass(app) {
            finish_failed(app, &e);
        }
        return;
    }
    // A chat video over the limit: again, smaller by the overshoot (twice at most).
    let size = std::fs::metadata(j.out()).map_or(0, |m| m.len());
    if j.kind == Kind::Chat && size > WA_VIDEO_MAX {
        let j = app.cap.convert.job.as_mut().expect("checked");
        if j.factor < 0.6 {
            finish_failed(app, &format!("still {} after shrinking", size_text(size)));
            return;
        }
        j.factor *= (WA_VIDEO_MAX as f64 * WA_AIM / size as f64).min(0.9);
        j.percent = 0;
        show_progress(app);
        if let Err(e) = run_pass(app) {
            finish_failed(app, &e);
        }
        return;
    }
    finish_ok(app);
}

/// Moves the finished temp output to its final free name (never replacing a file) and reports it.
fn finish_ok(app: &mut App) {
    let Some(j) = app.cap.convert.job.as_ref() else { return };
    let (src, kind, tmp, out_dir) = (j.src.clone(), j.kind, j.out(), j.out_dir.clone());
    let mut linked = Err("no free file name".to_string());
    for _ in 0..100 {
        let out = out_path(&src, &out_dir, kind, |p| p.symlink_metadata().is_ok());
        match place(&tmp, &out) {
            Ok(()) => {
                linked = Ok(out);
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                linked = Err(format!("{}: {e}", out.display()));
                break;
            }
        }
    }
    match linked {
        Ok(out) => {
            let j = app.cap.convert.job.take().expect("checked");
            let _ = std::fs::remove_dir_all(&j.dir);
            if let Some(chat) = j.chat {
                crate::chatshrink::done(app, &chat, &j.src, Ok(out));
                return;
            }
            let bytes = std::fs::metadata(&out).map(|m| m.len()).unwrap_or(0);
            let name = out.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let actions = vec![("default", "Open"), ("folder", "Folder"), ("copyfile", "Copy file")];
            let id = toast(app, j.nid, &format!("{} ready", kind.label()), &format!("{name}\n{}", size_text(bytes)), actions, None, false);
            if id != 0 {
                app.cap.convert.done.insert(id, out);
                if app.cap.convert.done.len() > 50 {
                    let min = *app.cap.convert.done.keys().min().expect("not empty");
                    app.cap.convert.done.remove(&min);
                }
            }
            crate::chatshrink::pump(app);
        }
        Err(e) => finish_failed(app, &e),
    }
}

/// Ends the job and removes its private directory (only files the job made), then tells the user.
fn remove_job(app: &mut App, what: &str) {
    let Some(j) = app.cap.convert.job.take() else { return };
    let _ = std::fs::remove_dir_all(&j.dir);
    if let Some(chat) = j.chat {
        crate::chatshrink::done(app, &chat, &j.src, Err(what.to_string()));
        return;
    }
    toast(app, j.nid, &format!("{} {what}", j.kind.label()), "", Vec::new(), None, false);
    crate::chatshrink::pump(app);
}

fn finish_failed(app: &mut App, msg: &str) {
    let Some(j) = app.cap.convert.job.take() else { return };
    let _ = std::fs::remove_dir_all(&j.dir);
    if let Some(chat) = j.chat {
        crate::chatshrink::done(app, &chat, &j.src, Err(msg.to_string()));
        return;
    }
    toast(app, j.nid, &format!("{} failed", j.kind.label()), msg, Vec::new(), None, false);
    // A chat video may have waited for this one.
    crate::chatshrink::pump(app);
}

/// Kills the running conversion at once (SIGKILL: ffmpeg would flush first, and the output is
/// discarded anyway); the job's directory goes when the child is reaped.
fn cancel(app: &mut App) {
    let Some(j) = app.cap.convert.job.as_mut() else { return };
    if j.cancelled {
        return;
    }
    j.cancelled = true;
    kill_job(app);
}

/// SIGKILL through the job's pidfd (a no-op once the child is gone).
fn kill_job(app: &mut App) {
    if let Some(fd) = app.cap.convert.job.as_ref().and_then(|j| j.pidfd.as_ref()) {
        // SAFETY: pidfd_send_signal on a pidfd we own, no siginfo.
        unsafe { libc::syscall(libc::SYS_pidfd_send_signal, fd.as_raw_fd(), libc::SIGKILL, std::ptr::null::<libc::c_void>(), 0) };
    }
}

fn pidfd_open(pid: u32) -> Option<std::os::fd::OwnedFd> {
    use std::os::fd::FromRawFd;
    // SAFETY: plain syscall; a non-negative result is a new fd we own.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid as libc::pid_t, 0) };
    (fd >= 0).then(|| unsafe { std::os::fd::OwnedFd::from_raw_fd(fd as i32) })
}

/// luneod is exiting: stop ffmpeg and remove the job's directory.
pub fn shutdown(app: &mut App) {
    kill_job(app);
    if let Some(j) = app.cap.convert.job.take() {
        let _ = std::fs::remove_dir_all(&j.dir);
    }
}

/// The notification `nid` was closed: only the user dismissing the progress one cancels the job
/// (not trimming, expiry or "Clear all").
pub fn closed(app: &mut App, nid: u32, reason: u32, by_clear_all: bool) {
    if reason == crate::notify::DISMISSED && !by_clear_all && app.cap.convert.job.as_ref().is_some_and(|j| j.nid == nid) {
        cancel(app);
    }
}

/// A conversion toast's action. Returns false when `nid` is not one of ours.
pub fn action(app: &mut App, nid: u32, key: &str) -> bool {
    if app.cap.convert.job.as_ref().is_some_and(|j| j.nid == nid) {
        if key == "cancel" {
            cancel(app);
        }
        return true;
    }
    let Some(path) = app.cap.convert.done.get(&nid).cloned() else { return false };
    let r = match key {
        "default" => crate::spawn::spawn(app, &["xdg-open".to_string(), path.to_string_lossy().into_owned()], None).map(|_| ()),
        "folder" => {
            let dir = path.parent().unwrap_or(Path::new("/")).to_string_lossy().into_owned();
            crate::spawn::spawn(app, &["xdg-open".to_string(), dir], None).map(|_| ())
        }
        "copyfile" => crate::clipboard::copy_files(app, std::slice::from_ref(&path)),
        _ => Ok(()),
    };
    if let Err(e) = r {
        toast(app, 0, "Conversion", &e, Vec::new(), None, false);
    }
    true
}

/// Toast for a refused start.
pub fn start_or_toast(app: &mut App, src: &Path, kind: Kind) {
    if let Err(e) = start(app, src, kind) {
        toast(app, 0, kind.label(), &e, Vec::new(), None, false);
    }
}


/// Gives `tmp` the name `out` without ever replacing a file: a hard link, else renameat2(NOREPLACE)
/// (exFAT, FUSE and SMB have no hard links), else a `create_new` copy. Only `AlreadyExists` means
/// "the name is taken".
fn place(tmp: &Path, out: &Path) -> std::io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    match std::fs::hard_link(tmp, out) {
        Ok(()) => return Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => return Err(e),
        Err(_) => {}
    }
    let c = |p: &Path| std::ffi::CString::new(p.as_os_str().as_bytes()).map_err(|_| std::io::ErrorKind::InvalidInput);
    let (from, to) = (c(tmp)?, c(out)?);
    // SAFETY: renameat2 with valid NUL-terminated paths; RENAME_NOREPLACE = 1.
    let r = unsafe { libc::syscall(libc::SYS_renameat2, libc::AT_FDCWD, from.as_ptr(), libc::AT_FDCWD, to.as_ptr(), 1u32) };
    if r == 0 {
        return Ok(());
    }
    let e = std::io::Error::last_os_error();
    if e.kind() == std::io::ErrorKind::AlreadyExists {
        return Err(e);
    }
    copy_new(tmp, out)
}

/// Copies `from` to a new file `to` (fails with `AlreadyExists` instead of overwriting; a partial copy is removed).
fn copy_new(from: &Path, to: &Path) -> std::io::Result<()> {
    let mut src = std::fs::File::open(from)?;
    let mut dst = std::fs::OpenOptions::new().write(true).create_new(true).open(to)?;
    if let Err(e) = std::io::copy(&mut src, &mut dst) {
        drop(dst);
        let _ = std::fs::remove_file(to);
        return Err(e);
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Leftover job directories (crash, kill -9): only in directories luneo converted in

fn dirs_file() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))?;
    Some(base.join("luneo/convert-dirs"))
}

/// Adds `dir` to the remembered directories (at most 20, newest last).
fn remember_dir(dir: &Path) {
    let Some(file) = dirs_file() else { return };
    let mut list: Vec<String> = std::fs::read_to_string(&file).unwrap_or_default().lines().map(String::from).collect();
    let d = dir.to_string_lossy().into_owned();
    list.retain(|l| *l != d);
    list.push(d);
    let skip = list.len().saturating_sub(20);
    if let Some(p) = file.parent() {
        let _ = std::fs::create_dir_all(p);
    }
    let _ = std::fs::write(&file, list[skip..].join("\n") + "\n");
}

/// The pid in a job directory name `.luneo-convert-<pid>-<n>`.
fn dir_pid(name: &str) -> Option<u32> {
    let rest = name.strip_prefix(".luneo-convert-")?;
    let (pid, n) = rest.split_once('-')?;
    n.parse::<u32>().ok()?;
    pid.parse().ok()
}

/// Removes job directories of dead luneods directly inside `dir` (no recursion into other
/// directories; only real directories of ours).
fn sweep_dir(dir: &Path, alive: &dyn Fn(u32) -> bool) -> usize {
    use std::os::unix::fs::MetadataExt;
    let Ok(rd) = std::fs::read_dir(dir) else { return 0 };
    // SAFETY: getuid has no preconditions.
    let me = unsafe { libc::getuid() };
    let mut n = 0;
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let Some(pid) = dir_pid(&name) else { continue };
        if alive(pid) {
            continue;
        }
        let Ok(m) = std::fs::symlink_metadata(e.path()) else { continue };
        if m.is_dir() && m.uid() == me && std::fs::remove_dir_all(e.path()).is_ok() {
            n += 1;
        }
    }
    n
}

/// At luneod start: sweeps the remembered directories.
pub fn sweep() {
    let Some(file) = dirs_file() else { return };
    let own = std::process::id();
    let alive = |pid: u32| {
        pid == own
            || std::fs::read_to_string(format!("/proc/{pid}/comm")).is_ok_and(|c| c.trim() == "luneod")
    };
    for d in std::fs::read_to_string(&file).unwrap_or_default().lines() {
        sweep_dir(Path::new(d), &alive);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_never_overwrite() {
        let src = Path::new("/home/user/Videos/rec 1.mp4");
        let dir = Path::new("/home/user/Videos");
        assert_eq!(out_path(src, dir, Kind::Chat, |_| false), PathBuf::from("/home/user/Videos/rec 1-whatsapp.mp4"));
        assert_eq!(out_path(src, dir, Kind::Gif, |_| false), PathBuf::from("/home/user/Videos/rec 1.gif"));
        assert_eq!(out_path(src, dir, Kind::SmallMp4, |_| false), PathBuf::from("/home/user/Videos/rec 1-small.mp4"));
        let taken = ["/home/user/Videos/rec 1.gif", "/home/user/Videos/rec 1-2.gif"];
        let p = out_path(src, dir, Kind::Gif, |p| taken.contains(&p.to_str().unwrap()));
        assert_eq!(p, PathBuf::from("/home/user/Videos/rec 1-3.gif"));
        let p = out_path(src, dir, Kind::SmallMp4, |p| p.to_str() == Some("/home/user/Videos/rec 1-small.mp4"));
        assert_eq!(p, PathBuf::from("/home/user/Videos/rec 1-small-2.mp4"));
    }

    #[test]
    fn progress_lines() {
        assert_eq!(progress_secs("out_time_us=1500000"), Some(1.5));
        assert_eq!(progress_secs("out_time_ms=2000000"), Some(2.0));
        assert_eq!(progress_secs("out_time_us=N/A"), None);
        assert_eq!(progress_secs("out_time_us=-9223372036854775807"), None);
        assert_eq!(progress_secs("progress=end"), None);
    }

    #[test]
    fn percent_spans() {
        assert_eq!(percent(5.0, 10.0), 50);
        assert_eq!(percent(50.0, 10.0), 99);
        assert_eq!(percent(5.0, 0.0), 0);
    }

    #[test]
    fn argument_builders() {
        let src = Path::new("/v/a.mp4");
        let g1 = gif_palette_args(src, Path::new("/r/pal.png"));
        assert!(g1.iter().any(|a| a.contains("palettegen") && a.contains("fps=15") && a.contains("min(960,iw)")));
        assert!(g1.contains(&"-an".to_string()));
        assert_eq!(g1.last().unwrap(), "/r/pal.png");
        let g2 = gif_args(src, Path::new("/r/pal.png"), Path::new("/v/a.gif"));
        assert!(g2.iter().any(|a| a.contains("paletteuse")));
        assert!(g2.windows(2).any(|w| w == ["-loop", "0"]));
        assert!(g2.windows(2).any(|w| w == ["-f", "gif"]));
        let m = mp4_args(src, Path::new("/v/a-small.mp4"));
        for want in ["libx264", "28", "aac", "96k", "+faststart", "0:a:0?", "mp4"] {
            assert!(m.contains(&want.to_string()), "{want}");
        }
        assert!(m.iter().any(|a| a.contains("min(1080,ih)")));
        assert_eq!(m.last().unwrap(), "/v/a-small.mp4");
        assert!(m.windows(2).any(|w| w == ["-progress", "pipe:1"]));
    }

    #[test]
    fn sizes() {
        assert_eq!(size_text(2_500_000), "2.5 MB");
        assert_eq!(size_text(1500), "2 kB");
        assert_eq!(size_text(0), "1 kB");
    }

    #[test]
    fn private_dirs_are_new_and_closed() {
        use std::os::unix::fs::PermissionsExt;
        let base = std::env::temp_dir().join(format!("luneo-convert-test-{}", std::process::id()));
        std::fs::create_dir_all(&base).unwrap();
        let d1 = private_dir(&base).unwrap();
        let d2 = private_dir(&base).unwrap();
        assert_eq!(d1.parent(), Some(base.as_path()));
        assert_ne!(d1, d2);
        assert_eq!(std::fs::metadata(&d1).unwrap().permissions().mode() & 0o777, 0o700);
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn placing_never_replaces() {
        let base = std::env::temp_dir().join(format!("luneo-place-test-{}", std::process::id()));
        std::fs::create_dir_all(&base).unwrap();
        let tmp = base.join("tmp");
        std::fs::write(&tmp, "new").unwrap();
        let taken = base.join("taken");
        std::fs::write(&taken, "user").unwrap();
        assert_eq!(place(&tmp, &taken).unwrap_err().kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read_to_string(&taken).unwrap(), "user");
        let free = base.join("free");
        place(&tmp, &free).unwrap();
        assert_eq!(std::fs::read_to_string(&free).unwrap(), "new");
        // The copy fallback (file systems without links or renameat2).
        let copy = base.join("copy");
        copy_new(&tmp, &copy).unwrap();
        assert_eq!(std::fs::read_to_string(&copy).unwrap(), "new");
        assert_eq!(copy_new(&tmp, &taken).unwrap_err().kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read_to_string(&taken).unwrap(), "user");
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn sweep_removes_only_dead_job_dirs() {
        assert_eq!(dir_pid(".luneo-convert-123-0"), Some(123));
        assert_eq!(dir_pid(".luneo-convert-x-0"), None);
        assert_eq!(dir_pid("other-123-0"), None);
        let base = std::env::temp_dir().join(format!("luneo-sweep-test-{}", std::process::id()));
        std::fs::create_dir_all(base.join(".luneo-convert-111-0")).unwrap();
        std::fs::write(base.join(".luneo-convert-111-0/out"), "x").unwrap();
        std::fs::create_dir_all(base.join(".luneo-convert-222-0")).unwrap();
        std::fs::create_dir_all(base.join("keep/.luneo-convert-111-0")).unwrap();
        std::fs::write(base.join(".luneo-convert-111-1"), "a file").unwrap();
        let n = sweep_dir(&base, &|pid| pid == 222);
        assert_eq!(n, 1);
        assert!(!base.join(".luneo-convert-111-0").exists());
        assert!(base.join(".luneo-convert-222-0").exists());
        assert!(base.join("keep/.luneo-convert-111-0").exists());
        assert!(base.join(".luneo-convert-111-1").exists());
        std::fs::remove_dir_all(&base).unwrap();
    }
}
