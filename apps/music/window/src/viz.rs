//! The visualizer under what plays: an outrun scene drawn by the GPU (dusk sky, striped sun with the cover in it, a
//! neon grid floor running toward the viewer), spectrum mountains on the horizon, and the cover flickering like a worn
//! tape on the beat.
//!
//! Each frame draws only the scene over the kept window (`luneo_kit::App::over`). Costs nothing while hidden: the
//! PipeWire capture exists only while something plays and frames are shown, and pausing lets the scene come to rest. It
//! listens to the player's own stream, which luneod finds, or to the default sink's monitor. The stream is passive
//! (keeps no device awake) and never falls back to a microphone.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use luneo_kit::draw::icon;
use luneo_render::theme::Theme;
use luneo_render::{Canvas, Rgba};
use pipewire as pw;
use pw::properties::properties;
use pw::spa;

const RATE: u32 = 48000;
const FFT: usize = 1024;
/// Spectrum bands for the mountains (log-spaced, 40 Hz … 12 kHz).
const BANDS: usize = 24;
/// Without a frame for this long the window is hidden: nothing listens.
const HIDDEN: Duration = Duration::from_secs(2);
/// After a stream that failed or went away.
const AGAIN: Duration = Duration::from_secs(1);
/// Height of the scene.
pub const H: f32 = 112.0;
/// Sun and cover radius (logical px).
const SUN_R: f32 = 27.0;
const COVER_R: f32 = 17.0;
/// The scene's magenta (the shader mixes the theme accent toward it).
const NEON: Rgba = Rgba(214, 36, 110, 255);

/// Where the scene draws.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Geo {
    pub box_: [f32; 4],
    pub radius: f32,
    /// Sun centre (the cover sits in it) and horizon.
    pub sun: (f32, f32),
    pub horizon: f32,
    /// Cover image (None: a music glyph).
    pub cover: Option<u64>,
}

impl Geo {
    pub fn new(t: &Theme, x: f32, y: f32, w: f32, cover: Option<u64>) -> Geo {
        let horizon = y + H * 0.6;
        Geo { box_: [x, y, w, H], radius: t.radius, sun: (x + 46.0, horizon - 20.0), horizon, cover }
    }
}

pub struct View<'a> {
    spec: &'a [f32],
    level: f32,
    /// Grid position 0..1, kick envelope 0..1, tape flicker 0..1.
    phase: f32,
    kick: f32,
    vhs: f32,
}

/// Bass onsets, loudness and the newest samples, fed by the stream callback.
#[derive(Default)]
struct Ana {
    lp1: f32,
    lp2: f32,
    avg: f32,
    dev: f32,
    prev: f32,
    seen: u32,
    last_beat: Option<Instant>,
    beat: bool,
    sumsq: f64,
    n: u64,
    ring: VecDeque<f32>,
}

impl Ana {
    fn feed(&mut self, x: &[f32], now: Instant) {
        if x.is_empty() {
            return;
        }
        // Two one-pole low-passes at ~150 Hz: what is left is kick and bass.
        const A: f32 = 0.0194;
        let (mut e, mut all) = (0f32, 0f32);
        for &s in x {
            self.lp1 += A * (s - self.lp1);
            self.lp2 += A * (self.lp1 - self.lp2);
            e += self.lp2 * self.lp2;
            all += s * s;
        }
        self.sumsq += all as f64;
        self.n += x.len() as u64;
        let e = e / x.len() as f32;
        let all = all / x.len() as f32;
        let rising = e > self.prev * 1.1;
        let spaced = self.last_beat.is_none_or(|t| now.duration_since(t) >= Duration::from_millis(280));
        self.seen = self.seen.saturating_add(1);
        // An onset: well above the recent average and its usual spread, rising, a real part of
        // the sound (hiss has hardly any bass), not silence, not too soon after the last.
        if self.seen > 24 && e > self.avg * 2.0 && e > self.avg + 3.0 * self.dev && e > 0.1 * all && e > 1e-5 && rising && spaced {
            self.last_beat = Some(now);
            self.beat = true;
        }
        self.dev += 0.08 * ((e - self.avg).abs() - self.dev);
        self.avg += 0.08 * (e - self.avg);
        self.prev = e;
        self.ring.extend(x.iter().copied());
        let extra = self.ring.len().saturating_sub(FFT);
        self.ring.drain(..extra);
    }

    fn take_rms_db(&mut self) -> Option<f32> {
        let n = std::mem::take(&mut self.n);
        let s = std::mem::take(&mut self.sumsq);
        (n > 0).then(|| 10.0 * ((s / n as f64).max(1e-10) as f32).log10())
    }
}

/// What the visualizer listens to: the stream's `object.serial`, and whether it is a sink's monitor.
pub type Target = (String, bool);

struct Ear {
    target: Target,
    ana: Arc<Mutex<Ana>>,
    gone: Arc<AtomicBool>,
    quit: pw::channel::Sender<()>,
}

impl Drop for Ear {
    fn drop(&mut self) {
        let _ = self.quit.send(());
    }
}

impl Ear {
    fn new(target: Target) -> Ear {
        let (quit, end) = pw::channel::channel();
        let e = Ear { target: target.clone(), ana: Arc::default(), gone: Arc::default(), quit };
        let (ana, gone) = (e.ana.clone(), e.gone.clone());
        std::thread::spawn(move || {
            if let Err(e) = listen(&target, ana, gone.clone(), end) {
                eprintln!("luneo-music: visualizer: {e}");
            }
            gone.store(true, Ordering::Relaxed);
        });
        e
    }
}

/// Feeds `ana` with the stream's sound until `end`, or until it goes away.
fn listen(target: &Target, ana: Arc<Mutex<Ana>>, gone: Arc<AtomicBool>, end: pw::channel::Receiver<()>) -> Result<(), String> {
    let e = |e: pw::Error| format!("pipewire: {e}");
    let mainloop = pw::main_loop::MainLoopRc::new(None).map_err(e)?;
    let context = pw::context::ContextRc::new(&mainloop, None).map_err(e)?;
    let core = context.connect_rc(None).map_err(e)?;
    let ml = mainloop.clone();
    let _end = end.attach(mainloop.loop_(), move |_| ml.quit());
    let mut props = properties! {
        *pw::keys::MEDIA_TYPE => "Audio",
        *pw::keys::MEDIA_CATEGORY => "Capture",
        *pw::keys::NODE_NAME => "luneo-visualizer",
        *pw::keys::APP_NAME => "luneo",
        "target.object" => target.0.as_str(),
        *pw::keys::NODE_LATENCY => "1024/48000",
        // Keeps no sink running and no device awake on its own.
        *pw::keys::NODE_PASSIVE => "true",
        // Never land on a microphone when the player's stream goes away.
        *pw::keys::NODE_DONT_RECONNECT => "true",
        "node.dont-fallback" => "true",
    };
    if target.1 {
        props.insert(*pw::keys::STREAM_CAPTURE_SINK, "true");
    }
    let stream = pw::stream::StreamRc::new(core, "luneo-visualizer", props).map_err(e)?;
    let ml = mainloop.clone();
    let mut mono: Vec<f32> = Vec::with_capacity(2048);
    let _listener = stream
        .add_local_listener_with_user_data(())
        .state_changed(move |_, _, old, new| {
            if matches!(new, pw::stream::StreamState::Error(_))
                || matches!(new, pw::stream::StreamState::Unconnected) && !matches!(old, pw::stream::StreamState::Unconnected)
            {
                gone.store(true, Ordering::Relaxed);
                ml.quit();
            }
        })
        .process(move |stream, _| {
            let Some(mut buffer) = stream.dequeue_buffer() else { return };
            let datas = buffer.datas_mut();
            let Some(d) = datas.first_mut() else { return };
            let size = d.chunk().size() as usize;
            let Some(bytes) = d.data() else { return };
            let bytes = &bytes[..size.min(bytes.len())];
            // Interleaved stereo F32 → mono.
            mono.clear();
            mono.extend(bytes.as_chunks::<8>().0.iter().map(|fr| {
                let l = f32::from_le_bytes([fr[0], fr[1], fr[2], fr[3]]);
                let r = f32::from_le_bytes([fr[4], fr[5], fr[6], fr[7]]);
                0.5 * (l + r)
            }));
            if let Ok(mut a) = ana.lock() {
                a.feed(&mono, Instant::now());
            }
        })
        .register()
        .map_err(e)?;
    let mut info = spa::param::audio::AudioInfoRaw::new();
    info.set_format(spa::param::audio::AudioFormat::F32LE);
    info.set_rate(RATE);
    info.set_channels(2);
    let mut pos = [0u32; spa::param::audio::MAX_CHANNELS];
    pos[0] = spa::sys::SPA_AUDIO_CHANNEL_FL;
    pos[1] = spa::sys::SPA_AUDIO_CHANNEL_FR;
    info.set_position(pos);
    let obj = spa::pod::Object {
        type_: spa::utils::SpaTypes::ObjectParamFormat.as_raw(),
        id: spa::param::ParamType::EnumFormat.as_raw(),
        properties: info.into(),
    };
    let values: Vec<u8> =
        spa::pod::serialize::PodSerializer::serialize(std::io::Cursor::new(Vec::new()), &spa::pod::Value::Object(obj))
            .map_err(|e| format!("{e:?}"))?
            .0
            .into_inner();
    let mut params = [spa::pod::Pod::from_bytes(&values).ok_or("format pod")?];
    stream
        .connect(spa::utils::Direction::Input, None, pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS, &mut params)
        .map_err(e)?;
    mainloop.run();
    let _ = stream.disconnect();
    Ok(())
}

pub struct Viz {
    ear: Option<Ear>,
    /// When it last began to listen.
    tried: Option<Instant>,
    /// Shown spectrum (0..1), loudness and grid position.
    spec: Vec<f32>,
    level: f32,
    phase: f32,
    /// Spectrum scale top (dB), loudness scale top (dB).
    ref_db: f32,
    ref_rms: f32,
    beat: Option<Instant>,
    last: Option<Instant>,
}

impl Default for Viz {
    fn default() -> Viz {
        Viz { ear: None, tried: None, spec: vec![0.0; BANDS], level: 0.0, phase: 0.0, ref_db: -30.0, ref_rms: -20.0, beat: None, last: None }
    }
}

impl Viz {
    pub fn view(&self) -> View<'_> {
        let since = self.beat.map_or(f32::MAX, |t| t.elapsed().as_secs_f32());
        View { spec: &self.spec, level: self.level, phase: self.phase, kick: (-since / 0.1).exp(), vhs: (1.0 - since / 0.25).max(0.0) }
    }

    /// Now and then, frames or not: a hidden window stops listening.
    pub fn check(&mut self, playing: bool) {
        if !playing || self.last.is_none_or(|t| t.elapsed() > HIDDEN) {
            self.ear = None;
        }
    }

    /// Listens to `to` (None: nothing plays) and moves the scene on to now. False: it has come to rest.
    pub fn advance(&mut self, to: Option<&Target>) -> bool {
        let now = Instant::now();
        if self.ear.as_ref().is_some_and(|e| Some(&e.target) != to || e.gone.load(Ordering::Relaxed)) {
            self.ear = None;
        }
        if self.ear.is_none()
            && let Some(t) = to.filter(|_| self.tried.is_none_or(|t| t.elapsed() > AGAIN))
        {
            self.tried = Some(now);
            self.ear = Some(Ear::new(t.clone()));
        }
        let dt = self.last.map_or(1.0 / 60.0, |t| now.duration_since(t).as_secs_f32()).min(0.1);
        self.last = Some(now);
        let (goal, rms, beat) = match self.ear.as_ref().and_then(|e| e.ana.lock().ok()) {
            Some(mut a) => {
                let goal = (a.ring.len() == FFT).then(|| spectrum(a.ring.iter().copied().collect(), &mut self.ref_db));
                (goal, a.take_rms_db(), std::mem::take(&mut a.beat))
            }
            None => (None, None, false),
        };
        if beat {
            self.beat = Some(now);
        }
        for (i, b) in self.spec.iter_mut().enumerate() {
            let g = goal.as_ref().map_or(0.0, |g| g[i]);
            let rate = if g > *b { 25.0 } else { 7.0 };
            *b += (g - *b) * (dt * rate).min(1.0);
        }
        let lvl = match rms {
            Some(db) => {
                self.ref_rms = db.max(self.ref_rms - dt * 0.5).max(-40.0);
                ((db - (self.ref_rms - 18.0)) / 18.0).clamp(0.0, 1.0)
            }
            None => 0.0,
        };
        self.level += (lvl - self.level) * (dt * 10.0).min(1.0);
        let kick = self.beat.map_or(0.0, |t| (-now.duration_since(t).as_secs_f32() / 0.1).exp());
        // The floor runs at a steady pace with a push on every kick; paused it slows to a crawl.
        let speed = if self.ear.is_some() { 0.55 + kick * 1.4 } else { 0.15 * self.level.max(self.spec.iter().copied().fold(0.0, f32::max)) };
        self.phase = (self.phase + dt * speed).fract();
        // A stream that didn't come up yet is tried again.
        to.is_some() || kick >= 0.01 || self.level >= 0.01 || self.spec.iter().any(|b| *b >= 0.01)
    }
}

/// The moving part, under the line's text: outrun scene, spectrum mountains on the horizon and
/// the cover with its tape flicker on the beat.
pub fn paint(c: &mut Canvas, t: &Theme, g: &Geo, v: &View) {
    let [x, y, w, h] = g.box_;
    let sr = SUN_R + v.level * 2.0;
    c.outrun(x, y, w, h, g.radius, t.accent, v.phase, v.kick, v.level, (g.sun.0, g.sun.1, sr), g.horizon);
    // Mountains: the spectrum mirrored around the vanishing point, low in the middle.
    const M: usize = 48;
    let vx = x + w * 0.56;
    let hy = g.horizon;
    let n = v.spec.len().max(1);
    let pts: Vec<(f32, f32)> = (0..=M)
        .map(|i| {
            let px = x + i as f32 / M as f32 * w;
            let d = ((px - vx).abs() / (w * 0.5)).min(1.0);
            let band = ((d * n as f32 * 0.9) as usize).min(n - 1);
            let shape = 0.55 + 0.45 * (i as f32 * 1.7).sin().powi(2);
            // Low in front of the sun, so it stays a sun.
            let near = ((px - g.sun.0).abs() / (SUN_R + 14.0)).clamp(0.0, 1.0);
            let sun = 0.3 + 0.7 * near * near;
            (px, hy - (3.0 + v.spec.get(band).copied().unwrap_or(0.0) * 30.0 * shape * sun))
        })
        .collect();
    // Opaque and a little overlapping: anti-aliased edges of neighbours would leave seams.
    let rock = Rgba(24, 8, 32, 255);
    for p in pts.windows(2) {
        let ((x0, y0), (x1, y1)) = (p[0], p[1]);
        let (a, b) = (x0 - 0.5, x1 + 0.5);
        c.triangle([(a, hy + 1.0), (a, y0), (b, y1)], rock);
        c.triangle([(a, hy + 1.0), (b, y1), (b, hy + 1.0)], rock);
    }
    let glow = Rgba(NEON.0, NEON.1, NEON.2, 60);
    for p in pts.windows(2) {
        c.line(p[0].0, p[0].1, p[1].0, p[1].1, 4.0, glow);
    }
    for p in pts.windows(2) {
        c.line(p[0].0, p[0].1, p[1].0, p[1].1, 1.4, NEON);
    }
    // The cover in the sun.
    let (cx, cy, r) = (g.sun.0, g.sun.1, COVER_R);
    c.rrect(cx - r - 1.5, cy - r - 1.5, 2.0 * r + 3.0, 2.0 * r + 3.0, r + 1.5, Rgba(0, 0, 0, 110));
    let vhs = if v.vhs > 0.01 { v.vhs } else { 0.0 };
    if !g.cover.is_some_and(|k| c.image_fx(cx - r, cy - r, 2.0 * r, 2.0 * r, r, k, vhs)) {
        c.rrect(cx - r, cy - r, 2.0 * r, 2.0 * r, r, t.surface_2);
        let gl = "\u{f075a}";
        let gw = c.measure(gl, icon(16.0));
        c.text(cx - gw / 2.0, cy, gl, icon(16.0), t.muted);
    }
}

/// Band levels 0..1 of the last FFT samples: Hann window, magnitudes in dB tilted +3 dB per
/// octave (music has less energy up high), scaled against the recent loudest band.
fn spectrum(mut x: Vec<f32>, ref_db: &mut f32) -> Vec<f32> {
    let n = x.len();
    for (i, s) in x.iter_mut().enumerate() {
        *s *= 0.5 - 0.5 * (2.0 * std::f32::consts::PI * i as f32 / (n - 1) as f32).cos();
    }
    let mags = fft_mag(&x);
    let bin_hz = RATE as f32 / n as f32;
    let full = n as f32 / 4.0;
    let (lo, hi) = (40f32, 12000f32);
    let mut dbs = [0f32; BANDS];
    let mut loudest = f32::MIN;
    for (k, d) in dbs.iter_mut().enumerate() {
        let f0 = lo * (hi / lo).powf(k as f32 / BANDS as f32);
        let f1 = lo * (hi / lo).powf((k + 1) as f32 / BANDS as f32);
        let b0 = (f0 / bin_hz).floor() as usize;
        let b1 = ((f1 / bin_hz).ceil() as usize).max(b0 + 1);
        let m = mags[b0.min(mags.len() - 1)..b1.min(mags.len())].iter().copied().fold(0.0, f32::max);
        let fc = (f0 * f1).sqrt();
        *d = 20.0 * (m / full).max(1e-7).log10() + 3.0 * (fc / 1000.0).log2();
        loudest = loudest.max(*d);
    }
    *ref_db = loudest.max(*ref_db - 0.05).max(-40.0);
    const RANGE: f32 = 45.0;
    dbs.iter().map(|d| ((d - (*ref_db - RANGE)) / RANGE).clamp(0.0, 1.0)).collect()
}

/// Magnitudes of the first n/2 bins (iterative radix-2, n a power of two).
fn fft_mag(x: &[f32]) -> Vec<f32> {
    let n = x.len();
    let bits = n.trailing_zeros();
    let mut re: Vec<f32> = (0..n).map(|i| x[i.reverse_bits() >> (usize::BITS - bits)]).collect();
    let mut im = vec![0f32; n];
    let mut len = 2;
    while len <= n {
        let ang = -2.0 * std::f32::consts::PI / len as f32;
        let (wr, wi) = (ang.cos(), ang.sin());
        for start in (0..n).step_by(len) {
            let (mut cr, mut ci) = (1f32, 0f32);
            for k in 0..len / 2 {
                let (a, b) = (start + k, start + k + len / 2);
                let (tr, ti) = (re[b] * cr - im[b] * ci, re[b] * ci + im[b] * cr);
                re[b] = re[a] - tr;
                im[b] = im[a] - ti;
                re[a] += tr;
                im[a] += ti;
                (cr, ci) = (cr * wr - ci * wi, cr * wi + ci * wr);
            }
        }
        len *= 2;
    }
    (0..n / 2).map(|i| (re[i] * re[i] + im[i] * im[i]).sqrt()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A kick (60 Hz burst, fading over 150 ms) twice a second over quiet noise.
    fn kicks(secs: f32) -> Vec<f32> {
        let n = (secs * RATE as f32) as usize;
        let mut seed = 1u32;
        (0..n)
            .map(|i| {
                let t = i as f32 / RATE as f32;
                let ph = t % 0.5;
                let kick = (-ph / 0.05).exp() * (2.0 * std::f32::consts::PI * 60.0 * t).sin() * 0.6;
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                let noise = (seed >> 9) as f32 / (1u32 << 23) as f32 - 0.5;
                kick + noise * 0.05
            })
            .collect()
    }

    #[test]
    fn finds_the_kicks() {
        let x = kicks(4.0);
        let mut a = Ana::default();
        let t0 = Instant::now();
        let mut beats = 0;
        for (k, chunk) in x.chunks(1024).enumerate() {
            a.feed(chunk, t0 + Duration::from_secs_f32(k as f32 * 1024.0 / RATE as f32));
            beats += std::mem::take(&mut a.beat) as u32;
        }
        assert!((7..=9).contains(&beats), "{beats} beats in 4 s at 120 bpm");
    }

    #[test]
    fn noise_alone_has_no_beat() {
        let mut a = Ana::default();
        let t0 = Instant::now();
        let mut seed = 7u32;
        let mut beats = 0;
        for k in 0..200 {
            let chunk: Vec<f32> = (0..1024)
                .map(|_| {
                    seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                    ((seed >> 9) as f32 / (1u32 << 23) as f32 - 0.5) * 0.3
                })
                .collect();
            a.feed(&chunk, t0 + Duration::from_millis(k * 21));
            beats += std::mem::take(&mut a.beat) as u32;
        }
        assert!(beats <= 2, "{beats} beats in steady noise");
    }

    #[test]
    fn sine_lands_in_its_band() {
        let x: Vec<f32> = (0..FFT).map(|i| 0.5 * (2.0 * std::f32::consts::PI * 1000.0 * i as f32 / RATE as f32).sin()).collect();
        let mut r = -30.0;
        let b = spectrum(x, &mut r);
        let k = b.iter().enumerate().max_by(|a, b| a.1.total_cmp(b.1)).map(|(k, _)| k).unwrap();
        let f0 = 40.0 * (12000f32 / 40.0).powf(k as f32 / BANDS as f32);
        let f1 = 40.0 * (12000f32 / 40.0).powf((k + 1) as f32 / BANDS as f32);
        assert!(f0 <= 1050.0 && f1 >= 950.0, "band {k}: {f0}..{f1}");
    }
}
