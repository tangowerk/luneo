//! Videos through ffmpeg. [`probe`] says what a file is; a [`Clip`] plays one without sound, over and over, as part of
//! a window: raw frames over a pipe into a short queue, each shown when its time comes. Nobody takes frames while the
//! window isn't drawn: the queue is full, ffmpeg waits, no timer runs. Seen again it goes on where it was.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, sync_channel};
use std::time::{Duration, Instant};

use calloop::RegistrationToken;
use luneo_render::Canvas;

use crate::{App, Cx};

/// Files [`Clip`] is asked to play.
pub const KINDS: [&str; 5] = ["mp4", "webm", "mov", "mkv", "gif"];
/// Renderer keys of the frames (top bits clear: not a raw or glyph key).
const FRAMES: u64 = 0x3c4c_4950_0000_0000;
/// Frames waiting for their time: this many bytes, but 2 to 8 frames.
const QUEUE: usize = 16 << 20;
/// A frame this close to its time is shown with the picture being drawn now.
const EARLY: f64 = 0.004;
/// Later than this the clock is set back instead: the window wasn't seen.
const LAG: f64 = 0.25;
/// Longest side of a frame in pixels.
const SIDE: f32 = 1920.0;

static NEXT: AtomicU64 = AtomicU64::new(1);

pub fn is_video(p: &Path) -> bool {
    p.extension().and_then(|e| e.to_str()).is_some_and(|e| KINDS.contains(&e.to_lowercase().as_str()))
}

pub struct Probe {
    /// Seconds.
    pub dur: f64,
    pub src: Option<(u32, u32)>,
    pub sound: bool,
    pub fps: f64,
}

/// ffprobe's frame rate ("30000/1001"), at most 60.
fn rate(s: &str) -> Option<f64> {
    let (a, b) = s.split_once('/')?;
    let f = a.parse::<f64>().ok()? / b.parse::<f64>().ok()?;
    (f.is_finite() && f > 0.0).then_some(f.clamp(1.0, 60.0))
}

pub fn probe(p: &Path) -> Probe {
    let out = luneo_proto::spawn::command("ffprobe")
        .args(["-v", "error", "-protocol_whitelist", "file,pipe", "-show_entries"])
        .args(["stream=codec_type,width,height,avg_frame_rate:stream_side_data=rotation:format=duration", "-of", "json"])
        .arg(p)
        .stdin(Stdio::null())
        .output();
    let j: serde_json::Value = out.ok().and_then(|o| serde_json::from_slice(&o.stdout).ok()).unwrap_or_default();
    let mut r = Probe { dur: j["format"]["duration"].as_str().and_then(|s| s.parse().ok()).unwrap_or(0.0), src: None, sound: false, fps: 30.0 };
    for s in j["streams"].as_array().into_iter().flatten() {
        match s["codec_type"].as_str() {
            Some("video") => {
                if let Some(f) = s["avg_frame_rate"].as_str().and_then(rate) {
                    r.fps = f;
                }
                let turned = s["side_data_list"].as_array().into_iter().flatten().any(|d| d["rotation"].as_i64().is_some_and(|r| r % 180 != 0));
                r.src = s["width"].as_u64().zip(s["height"].as_u64()).filter(|(w, h)| *w > 0 && *h > 0)
                    .map(|(w, h)| if turned { (h as u32, w as u32) } else { (w as u32, h as u32) });
            }
            Some("audio") => r.sound = true,
            _ => {}
        }
    }
    r
}

struct Play {
    child: Child,
    size: (u32, u32),
    frames: Receiver<Vec<u8>>,
    next: Option<Vec<u8>>,
    /// When frame 0 was due (none: it isn't there yet), and the number of the frame that comes next.
    since: Option<Instant>,
    n: u64,
    over: bool,
}

impl Play {
    /// The frame to show at `now`; of several late ones the newest.
    fn take(&mut self, now: Instant, fps: f64) -> Option<Vec<u8>> {
        let mut show = None;
        loop {
            if self.next.is_none() {
                match self.frames.try_recv() {
                    Ok(f) => self.next = Some(f),
                    Err(e) => {
                        self.over |= e == TryRecvError::Disconnected;
                        return show;
                    }
                }
            }
            let since = *self.since.get_or_insert(now);
            let late = -self.wait(now, fps);
            if late < -EARLY {
                return show;
            }
            if late > LAG {
                self.since = Some(since + Duration::from_secs_f64(late));
            }
            show = self.next.take();
            self.n += 1;
        }
    }

    /// Seconds until the next frame's time.
    fn wait(&self, now: Instant, fps: f64) -> f64 {
        let Some(since) = self.since else { return 0.0 };
        let due = self.n as f64 / fps;
        if now >= since { due - (now - since).as_secs_f64() } else { due + (since - now).as_secs_f64() }
    }
}

impl Drop for Play {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A video in a window: [`Clip::step`] from `App::prepare`, [`Clip::draw`] from `App::paint`.
pub struct Clip {
    path: PathBuf,
    key: u64,
    pub src: Option<(u32, u32)>,
    fps: f64,
    play: Option<Play>,
    /// The size of the frame the renderer holds.
    shown: Option<(u32, u32)>,
    /// Drawn since the last step: how large, in logical pixels.
    drawn: Option<(f32, f32)>,
    timer: Option<RegistrationToken>,
    /// ffmpeg can't play it.
    pub failed: bool,
}

impl Clip {
    /// Reads what the file is: takes a moment (ffprobe).
    pub fn new(path: &Path) -> Clip {
        let p = probe(path);
        let key = FRAMES + NEXT.fetch_add(1, Ordering::Relaxed);
        Clip { path: path.to_path_buf(), key, src: p.src, fps: p.fps, play: None, shown: None, drawn: None, timer: None, failed: p.src.is_none() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Before a frame: the picture whose time it is; asks for the frame after it.
    pub fn step<A: App>(&mut self, cx: &mut Cx<A>) {
        if let Some(t) = self.timer.take() {
            cx.cancel(t);
        }
        let Some(box_) = self.drawn.take().filter(|_| !self.failed) else { return };
        let Some(size) = self.src.map(|s| pixels(s, box_, cx.scale())) else { return };
        if self.play.as_ref().is_none_or(|p| p.size != size) {
            match start(&self.path, size, self.fps, cx) {
                Ok(p) => self.play = Some(p),
                Err(e) => {
                    eprintln!("video: {e}");
                    self.failed = true;
                    return;
                }
            }
        }
        let Some(p) = self.play.as_mut() else { return };
        let now = Instant::now();
        if let Some(px) = p.take(now, self.fps)
            && cx.put_image((self.key, size.0, size.1), px)
        {
            if let Some((w, h)) = self.shown.replace(size).filter(|s| *s != size) {
                cx.drop_image((self.key, w, h));
            }
        }
        if p.over && p.next.is_none() {
            // It loops for ever: at its end something went wrong. What it has shown stays.
            self.failed = self.shown.is_none();
            return;
        }
        // Before the first frame its thread asks (`start`).
        let wait = if p.since.is_some() { p.wait(now, self.fps).clamp(0.003, 1.0) } else { 1.0 };
        self.timer = cx.after(Duration::from_secs_f64(wait), |_, cx| cx.redraw());
    }

    /// Draws it whole into the box; false: nothing to show yet.
    #[allow(clippy::too_many_arguments)]
    pub fn draw<A: App>(&mut self, cx: &mut Cx<A>, c: &mut Canvas, x: f32, y: f32, w: f32, h: f32, r: f32) -> bool {
        if self.failed && self.shown.is_none() {
            return false;
        }
        self.drawn = Some((w, h));
        if self.timer.is_none() && !self.failed && self.play.as_ref().is_none_or(|p| !p.over) {
            // It starts, or comes back into sight.
            cx.redraw();
        }
        let (Some((sw, sh)), Some(px)) = (self.src, self.shown) else { return false };
        let k = (w / sw as f32).min(h / sh as f32);
        let (iw, ih) = (sw as f32 * k, sh as f32 * k);
        c.image_scaled(x + (w - iw) / 2.0, y + (h - ih) / 2.0, iw, ih, r, self.key, px)
    }
}

/// The frame's size: as drawn, never larger than the video (the GPU scales those up).
fn pixels(src: (u32, u32), to: (f32, f32), scale: f32) -> (u32, u32) {
    let (sw, sh) = (src.0 as f32, src.1 as f32);
    let k = ((to.0 / sw).min(to.1 / sh) * scale).min(1.0).min(SIDE / sw.max(sh));
    let even = |v: f32| (v.round() as u32 & !1).max(2);
    (even(sw * k), even(sh * k))
}

fn start<A: App>(path: &Path, size: (u32, u32), fps: f64, cx: &Cx<A>) -> Result<Play, String> {
    let mut cmd = luneo_proto::spawn::command("ffmpeg");
    cmd.args(["-nostdin", "-hide_banner", "-loglevel", "error", "-protocol_whitelist", "file,pipe", "-threads", "2", "-stream_loop", "-1", "-i"]).arg(path);
    cmd.args(["-map", "0:v:0", "-an", "-vf", &format!("fps={fps},scale={}:{},format=rgba", size.0, size.1), "-f", "rawvideo", "pipe:1"]);
    let mut child = cmd.stdin(Stdio::null()).stdout(Stdio::piped()).spawn().map_err(|e| format!("ffmpeg: {e}"))?;
    let n = size.0 as usize * size.1 as usize * 4;
    let (put, frames) = sync_channel((QUEUE / n).clamp(2, 8));
    let mut out = child.stdout.take().ok_or("ffmpeg: no pipe")?;
    let tx = cx.sender();
    std::thread::Builder::new()
        .name("luneo-video".into())
        .spawn(move || {
            let mut first = true;
            loop {
                let mut buf = vec![0u8; n];
                if out.read_exact(&mut buf).is_err() || put.send(buf).is_err() {
                    break;
                }
                if std::mem::take(&mut first) && tx.send(Box::new(|_: &mut A, cx: &mut Cx<A>| cx.redraw())).is_err() {
                    return;
                }
            }
            drop(put);
            let _ = tx.send(Box::new(|_: &mut A, cx: &mut Cx<A>| cx.redraw()));
        })
        .map_err(|e| e.to_string())?;
    Ok(Play { child, size, frames, next: None, since: None, n: 0, over: false })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_come_in_time_and_wait_while_unseen() {
        let (put, frames) = sync_channel(8);
        let child = std::process::Command::new("true").spawn().unwrap();
        let mut p = Play { child, size: (1, 1), frames, next: None, since: None, n: 0, over: false };
        let (t, ms) = (Instant::now(), Duration::from_millis);
        assert!(p.take(t, 10.0).is_none() && !p.over);
        for i in 0..6 {
            put.send(vec![i]).unwrap();
        }
        let t = t + ms(500);
        assert_eq!(p.take(t, 10.0), Some(vec![0]), "the clock starts with the first frame");
        assert_eq!(p.take(t + ms(50), 10.0), None);
        assert!((p.wait(t + ms(50), 10.0) - 0.05).abs() < 1e-6);
        assert_eq!(p.take(t + ms(210), 10.0), Some(vec![2]), "1 was late");
        // Unseen for a minute: it goes on with the next frame, not with the newest.
        let t = t + ms(60_000);
        assert_eq!(p.take(t, 10.0), Some(vec![3]));
        assert_eq!(p.take(t + ms(20), 10.0), None);
        assert_eq!(p.take(t + ms(101), 10.0), Some(vec![4]));
        drop(put);
        assert_eq!(p.take(t + ms(201), 10.0), Some(vec![5]));
        assert!(p.take(t + ms(301), 10.0).is_none() && p.over);
    }

    #[test]
    fn frame_rates_and_sizes() {
        assert_eq!(rate("30/1"), Some(30.0));
        assert!((rate("30000/1001").unwrap() - 29.97).abs() < 0.01);
        assert_eq!((rate("240/1"), rate("0/0"), rate("x")), (Some(60.0), None, None));
        assert_eq!(pixels((1920, 1080), (400.0, 400.0), 2.0), (800, 450));
        assert_eq!(pixels((320, 200), (800.0, 800.0), 2.0), (320, 200), "not scaled up");
        assert_eq!(pixels((7680, 4320), (4000.0, 4000.0), 2.0), (1920, 1080));
        assert!(is_video(Path::new("/a/b.MP4")) && !is_video(Path::new("/a/b.png")));
    }
}
