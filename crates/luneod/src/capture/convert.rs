//! Converting a finished recording: "GIF" and "Small MP4" actions of the "Recording saved" toast.
//!
//! One ffmpeg child at a time, watched by calloop (stdout = `-progress pipe:1`, pidfd for the
//! exit). A GIF takes two passes (palette, then the GIF) so the progress is real and memory does
//! not grow with the length. The progress is one notification that is replaced; "Cancel" kills
//! the child and removes everything it wrote.

use std::collections::HashMap;
use std::os::fd::{AsFd, AsRawFd};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use calloop::generic::Generic;
use calloop::{Interest, Mode as CMode, PostAction};

use crate::app::App;
use crate::notify::Request;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    Gif,
    SmallMp4,
}

impl Kind {
    fn label(self) -> &'static str {
        match self {
            Kind::Gif => "GIF",
            Kind::SmallMp4 => "Small MP4",
        }
    }
}

const GIF_FPS: u32 = 15;
const GIF_WIDTH: u32 = 960;

struct Job {
    pid: u32,
    kind: Kind,
    src: PathBuf,
    out: PathBuf,
    /// GIF: the palette file of pass 1 (None for MP4).
    palette: Option<PathBuf>,
    /// 1 = palette pass, 2 = the output (MP4 has only 2).
    pass: u8,
    nid: u32,
    /// Seconds of the source (0 = unknown).
    duration: f64,
    buf: Vec<u8>,
    percent: u8,
    cancelled: bool,
    /// ffmpeg's stderr (errors only), for the failure toast.
    log: PathBuf,
}

#[derive(Default)]
pub struct Convert {
    job: Option<Job>,
    /// "… ready" toasts: notification id → converted file.
    done: HashMap<u32, PathBuf>,
}

// ---------------------------------------------------------------------------------------------
// Pure helpers (tested)

/// `name.gif` / `name-small.mp4` next to the source; an existing file is never overwritten (`-2`, `-3` …).
pub fn out_path(src: &Path, kind: Kind, exists: impl Fn(&Path) -> bool) -> PathBuf {
    let stem = src.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "recording".into());
    let (suffix, ext) = match kind {
        Kind::Gif => ("", "gif"),
        Kind::SmallMp4 => ("-small", "mp4"),
    };
    let dir = src.parent().unwrap_or(Path::new("."));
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
    a.extend(["-filter_complex".into(), graph, "-loop".into(), "0".into(), "-n".into()]);
    a.push(out.to_string_lossy().into_owned());
    a
}

/// H.264 CRF 28, at most 1920x1080 (aspect kept, even sides), AAC 96k, moov at the front.
pub fn mp4_args(src: &Path, out: &Path) -> Vec<String> {
    let mut a = base(src);
    let vf = "scale='min(1920,iw)':'min(1080,ih)':force_original_aspect_ratio=decrease:force_divisible_by=2";
    a.extend(["-map", "0:v:0", "-map", "0:a:0?"].map(String::from));
    a.extend(["-vf", vf, "-c:v", "libx264", "-crf", "28", "-preset", "medium", "-pix_fmt", "yuv420p"].map(String::from));
    a.extend(["-c:a", "aac", "-b:a", "96k", "-movflags", "+faststart", "-n"].map(String::from));
    a.push(out.to_string_lossy().into_owned());
    a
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

fn duration_of(src: &Path) -> f64 {
    let out = Command::new("ffprobe")
        .args(["-v", "error", "-show_entries", "format=duration", "-of", "csv=p=0"])
        .arg(src)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output();
    out.ok().and_then(|o| String::from_utf8_lossy(&o.stdout).trim().parse::<f64>().ok()).filter(|d| *d > 0.0).unwrap_or(0.0)
}

/// Starts converting `src`. Errors (and "already running") are shown as a toast by the caller of `action`.
pub fn start(app: &mut App, src: &Path, kind: Kind) -> Result<(), String> {
    if app.cap.convert.job.is_some() {
        return Err("A conversion is already running".into());
    }
    if !crate::spawn::has("ffmpeg") || !crate::spawn::has("ffprobe") {
        return Err("Converting needs ffmpeg (install the package \"ffmpeg\")".into());
    }
    if !src.is_file() {
        return Err(format!("{} does not exist any more", src.display()));
    }
    let out = out_path(src, kind, |p| p.exists());
    let tag = std::process::id();
    let dir = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    let palette = (kind == Kind::Gif).then(|| dir.join(format!("luneo-palette-{tag}.png")));
    let log = dir.join(format!("luneo-convert-{tag}.log"));
    let name = out.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let first = if kind == Kind::Gif { format!("{name}\nPreparing colours …") } else { name.clone() };
    let nid = toast(app, 0, &format!("Creating {}", kind.label()), &first, vec![("cancel", "Cancel")], Some(0), true);
    let job = Job {
        pid: 0,
        kind,
        src: src.to_path_buf(),
        out,
        palette,
        pass: if kind == Kind::Gif { 1 } else { 2 },
        nid,
        duration: duration_of(src),
        buf: Vec::new(),
        percent: 0,
        cancelled: false,
        log,
    };
    app.cap.convert.job = Some(job);
    if let Err(e) = run_pass(app) {
        finish_failed(app, &e);
    }
    Ok(())
}

fn run_pass(app: &mut App) -> Result<(), String> {
    let job = app.cap.convert.job.as_ref().ok_or("no job")?;
    let args = match (job.kind, job.pass) {
        (Kind::Gif, 1) => gif_palette_args(&job.src, job.palette.as_ref().expect("gif has a palette")),
        (Kind::Gif, _) => gif_args(&job.src, job.palette.as_ref().expect("gif has a palette"), &job.out),
        _ => mp4_args(&job.src, &job.out),
    };
    let stderr = std::fs::File::create(&job.log).map(Stdio::from).unwrap_or_else(|_| Stdio::null());
    let mut cmd = Command::new("ffmpeg");
    cmd.args(&args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(stderr);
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
    let mut child = cmd.spawn().map_err(|e| format!("ffmpeg: {e}"))?;
    let pid = child.id();
    let stdout = child.stdout.take().ok_or("ffmpeg: no stdout")?;
    // SAFETY: fcntl on an fd we own.
    unsafe {
        let fd = stdout.as_raw_fd();
        let fl = libc::fcntl(fd, libc::F_GETFL);
        libc::fcntl(fd, libc::F_SETFL, fl | libc::O_NONBLOCK);
    }
    if let Some(j) = app.cap.convert.job.as_mut() {
        j.pid = pid;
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
    let watched = crate::spawn::watch(app, child, Some(Box::new(move |app: &mut App, code| exited(app, pid, code))));
    if !watched {
        return Err("cannot watch ffmpeg (no pidfd)".into());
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
    let (nid, kind, name) = (j.nid, j.kind, j.out.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
    toast(app, nid, &format!("Creating {}", kind.label()), &name, vec![("cancel", "Cancel")], Some(p), true);
}

fn exited(app: &mut App, pid: u32, code: Option<i32>) {
    if !app.cap.convert.job.as_ref().is_some_and(|j| j.pid == pid) {
        return;
    }
    let j = app.cap.convert.job.as_ref().expect("checked");
    if j.cancelled {
        cleanup(app);
        return;
    }
    if code != Some(0) {
        let tail = std::fs::read_to_string(&j.log).unwrap_or_default();
        let msg = tail.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("ffmpeg failed").trim().to_string();
        finish_failed(app, &msg);
        return;
    }
    if j.kind == Kind::Gif && j.pass == 1 {
        let j = app.cap.convert.job.as_mut().expect("checked");
        j.pass = 2;
        j.percent = 0;
        let (nid, name) = (j.nid, j.out.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
        toast(app, nid, "Creating GIF", &name, vec![("cancel", "Cancel")], Some(0), true);
        if let Err(e) = run_pass(app) {
            finish_failed(app, &e);
        }
        return;
    }
    let (nid, kind, out) = (j.nid, j.kind, j.out.clone());
    cleanup_files(app);
    app.cap.convert.job = None;
    let bytes = std::fs::metadata(&out).map(|m| m.len()).unwrap_or(0);
    let name = out.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let actions = vec![("default", "Open"), ("folder", "Folder"), ("copyfile", "Copy file")];
    let id = toast(app, nid, &format!("{} ready", kind.label()), &format!("{name}\n{}", size_text(bytes)), actions, None, false);
    if id != 0 {
        app.cap.convert.done.insert(id, out);
        if app.cap.convert.done.len() > 50 {
            let min = *app.cap.convert.done.keys().min().expect("not empty");
            app.cap.convert.done.remove(&min);
        }
    }
}

/// Removes the partial output, the palette and the log.
fn cleanup_files(app: &mut App) {
    if let Some(j) = app.cap.convert.job.as_ref() {
        let _ = std::fs::remove_file(&j.log);
        if let Some(p) = &j.palette {
            let _ = std::fs::remove_file(p);
        }
    }
}

fn cleanup(app: &mut App) {
    let Some(j) = app.cap.convert.job.take() else { return };
    let _ = std::fs::remove_file(&j.out);
    let _ = std::fs::remove_file(&j.log);
    if let Some(p) = &j.palette {
        let _ = std::fs::remove_file(p);
    }
    toast(app, j.nid, &format!("{} cancelled", j.kind.label()), "", Vec::new(), None, false);
}

fn finish_failed(app: &mut App, msg: &str) {
    let Some(j) = app.cap.convert.job.take() else { return };
    let _ = std::fs::remove_file(&j.out);
    let _ = std::fs::remove_file(&j.log);
    if let Some(p) = &j.palette {
        let _ = std::fs::remove_file(p);
    }
    toast(app, j.nid, &format!("{} failed", j.kind.label()), msg, Vec::new(), None, false);
}

/// Kills the running conversion at once (SIGKILL: ffmpeg would flush first, and the output is discarded anyway); the partial files go when the child is reaped.
fn cancel(app: &mut App) {
    let Some(j) = app.cap.convert.job.as_mut() else { return };
    j.cancelled = true;
    // SAFETY: signalling our own child.
    unsafe { libc::kill(j.pid as libc::pid_t, libc::SIGKILL) };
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
        toast(app, 0, &format!("{}", kind.label()), &e, Vec::new(), None, false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_never_overwrite() {
        let src = Path::new("/home/user/Videos/rec 1.mp4");
        assert_eq!(out_path(src, Kind::Gif, |_| false), PathBuf::from("/home/user/Videos/rec 1.gif"));
        assert_eq!(out_path(src, Kind::SmallMp4, |_| false), PathBuf::from("/home/user/Videos/rec 1-small.mp4"));
        let taken = ["/home/user/Videos/rec 1.gif", "/home/user/Videos/rec 1-2.gif"];
        let p = out_path(src, Kind::Gif, |p| taken.contains(&p.to_str().unwrap()));
        assert_eq!(p, PathBuf::from("/home/user/Videos/rec 1-3.gif"));
        let p = out_path(src, Kind::SmallMp4, |p| p.to_str() == Some("/home/user/Videos/rec 1-small.mp4"));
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
        assert!(g2.contains(&"-n".to_string()));
        let m = mp4_args(src, Path::new("/v/a-small.mp4"));
        for want in ["libx264", "28", "aac", "96k", "+faststart", "0:a:0?"] {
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
}
