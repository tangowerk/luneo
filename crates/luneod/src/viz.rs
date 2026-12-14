//! Music visualizer in the panel's player line (KC 2026-12-12, mockups/visualizer3 "1 + 4"): an
//! outrun scene drawn by the GPU (dusk sky, striped sun with the cover in it, a neon grid floor
//! running toward the viewer), spectrum mountains on the horizon, and the cover flickering like a
//! worn tape on the beat.
//!
//! Smooth and still cheap: frames follow the compositor's frame callbacks (at most ~60 a second,
//! a whole fraction of the monitor's rate: 50 on 100 Hz), and each frame draws only the scene over
//! the card's kept frame (no layout, no text shaping; the shader does the pixels).
//!
//! Costs nothing while hidden: the PipeWire capture stream exists only while the panel is open
//! and the active player plays; closing the panel stops everything, pausing lets the scene come
//! to rest and stop. It listens to the player's own stream (found through the player's process
//! id), falling back to the default sink's monitor. The stream is passive (keeps no device awake)
//! and never falls back to a microphone.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::time::{Duration, Instant};

use calloop::RegistrationToken;
use calloop::timer::{TimeoutAction, Timer};
use pipewire as pw;
use pw::properties::properties;
use pw::spa;

use crate::app::{App, Role};

const RATE: u32 = 48000;
const FFT: usize = 1024;
/// Spectrum bands for the mountains (log-spaced, 40 Hz … 12 kHz).
pub const BANDS: usize = 24;
/// How often to check whether the player moved to another stream.
const RETARGET: Duration = Duration::from_secs(1);
/// A frame callback that never comes (surface hidden, image pool busy): try again after this.
const WATCHDOG: Duration = Duration::from_millis(250);

#[derive(Default)]
pub struct State {
    cap: Option<Cap>,
    /// Shown spectrum (0..1), loudness and grid position.
    spec: Vec<f32>,
    level: f32,
    phase: f32,
    /// Spectrum scale top (dB), loudness scale top (dB).
    ref_db: f32,
    ref_rms: f32,
    beat: Option<Instant>,
    /// The animation runs (frames follow frame callbacks); a frame was sent and its callback is due.
    running: bool,
    waiting: bool,
    last: Option<Instant>,
    next: Option<RegistrationToken>,
    watchdog: Option<RegistrationToken>,
    checked: Option<Instant>,
    beats: u64,
    frames: u64,
}

/// What the player line draws.
pub struct View<'a> {
    pub spec: &'a [f32],
    pub level: f32,
    /// Grid position 0..1, kick envelope 0..1, tape flicker 0..1.
    pub phase: f32,
    pub kick: f32,
    pub vhs: f32,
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
    calls: u64,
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

struct Cap {
    target: (String, bool),
    ana: Rc<RefCell<Ana>>,
    gone: Rc<std::cell::Cell<bool>>,
    stream: pw::stream::StreamRc,
    listener: Option<pw::stream::StreamListener<()>>,
}

impl Drop for Cap {
    fn drop(&mut self) {
        // As dictation does: callbacks off first, then leave the graph.
        drop(self.listener.take());
        let _ = self.stream.disconnect();
    }
}

/// Whether the player line shows the visualizer.
pub fn enabled(app: &App) -> bool {
    app.core.config.panel.visualizer && app.core.audio.is_some()
}

pub fn view(app: &App) -> View<'_> {
    let v = &app.core.viz;
    let since = v.beat.map_or(f32::MAX, |t| t.elapsed().as_secs_f32());
    View { spec: &v.spec, level: v.level, phase: v.phase, kick: (-since / 0.1).exp(), vhs: (1.0 - since / 0.25).max(0.0) }
}

/// Panel opened or closed, playback or config changed: start or drop capture and animation.
pub fn sync(app: &mut App) {
    let open = crate::card::is_open(app);
    let want = open && enabled(app) && crate::media::playing_pid(app).is_some();
    if want && app.core.viz.cap.is_none() {
        connect(app);
    }
    if !want {
        app.core.viz.cap = None;
    }
    if open && enabled(app) {
        // Playing: run; paused: run until the scene has come to rest.
        start(app);
    } else {
        stop(app);
    }
}

fn target(app: &App) -> Option<(String, bool)> {
    let (pid, name) = crate::media::playing_pid(app)?;
    app.core.audio.as_ref()?.viz_target(pid, &name)
}

fn connect(app: &mut App) {
    let Some(t) = target(app) else { return };
    match open_stream(app, &t) {
        Ok(cap) => {
            app.core.viz.cap = Some(cap);
            app.core.viz.checked = Some(Instant::now());
        }
        Err(e) => eprintln!("luneod: visualizer: {e}"),
    }
}

fn open_stream(app: &mut App, target: &(String, bool)) -> Result<Cap, String> {
    let audio = app.core.audio.as_ref().ok_or("no PipeWire connection")?;
    let e = |e: pw::Error| format!("pipewire: {e}");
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
    let stream = pw::stream::StreamRc::new(audio.core().clone(), "luneo-visualizer", props).map_err(e)?;
    let ana = Rc::new(RefCell::new(Ana::default()));
    let sink = ana.clone();
    let gone = Rc::new(std::cell::Cell::new(false));
    let g = gone.clone();
    let mut mono: Vec<f32> = Vec::with_capacity(2048);
    let listener = stream
        .add_local_listener_with_user_data(())
        .state_changed(move |_, _, old, new| {
            if matches!(new, pw::stream::StreamState::Error(_))
                || matches!(new, pw::stream::StreamState::Unconnected) && !matches!(old, pw::stream::StreamState::Unconnected)
            {
                g.set(true);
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
            let mut a = sink.borrow_mut();
            a.calls += 1;
            a.feed(&mono, Instant::now());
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
        .connect(
            spa::utils::Direction::Input,
            None,
            pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS,
            &mut params,
        )
        .map_err(e)?;
    Ok(Cap { target: target.clone(), ana, gone, stream, listener: Some(listener) })
}

/// After PipeWire dispatched: follow the player to another stream when it moved or went away.
pub fn after_audio(app: &mut App) {
    let Some(cap) = &app.core.viz.cap else { return };
    let now = Instant::now();
    let gone = cap.gone.get() || !enabled(app);
    if !gone && app.core.viz.checked.is_some_and(|t| now.duration_since(t) < RETARGET) {
        return;
    }
    app.core.viz.checked = Some(now);
    let cur = cap.target.clone();
    let want = enabled(app).then(|| target(app)).flatten();
    if gone || want.as_ref().is_some_and(|w| *w != cur) {
        app.core.viz.cap = None;
        if want.is_some() {
            connect(app);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Animation

fn start(app: &mut App) {
    if app.core.viz.running {
        return;
    }
    let v = &mut app.core.viz;
    v.running = true;
    v.last = None;
    if v.spec.len() != BANDS {
        v.spec = vec![0.0; BANDS];
        v.ref_db = -30.0;
        v.ref_rms = -20.0;
    }
    frame(app);
}

fn stop(app: &mut App) {
    let v = &mut app.core.viz;
    v.running = false;
    v.waiting = false;
    for t in [v.next.take(), v.watchdog.take()].into_iter().flatten() {
        app.handle().remove(t);
    }
}

/// Advances the scene to now and draws it; the frame callback of this commit paces the next.
fn frame(app: &mut App) {
    if let Some(t) = app.core.viz.next.take() {
        app.handle().remove(t);
    }
    if !app.core.viz.running {
        return;
    }
    if !crate::card::is_open(app) {
        stop(app);
        return;
    }
    let settled = advance(app);
    app.request_frame(&Role::Card);
    app.core.viz.waiting = true;
    app.core.viz.frames += 1;
    crate::card::refresh_viz(app);
    if settled {
        // Paused and at rest: this frame shows the still scene; nothing moves any more.
        stop(app);
        return;
    }
    if let Some(t) = app.core.viz.watchdog.take() {
        app.handle().remove(t);
    }
    app.core.viz.watchdog = app
        .handle()
        .insert_source(Timer::from_duration(WATCHDOG), |_, _, app: &mut App| {
            app.core.viz.watchdog = None;
            if app.core.viz.running && app.core.viz.waiting {
                frame(app);
            }
            TimeoutAction::Drop
        })
        .ok();
}

/// Monitor refresh: Hyprland's value first, else the wl_output mode; 60 when neither is usable.
fn pick_hz(hypr: Option<f64>, wl: Option<f64>) -> f64 {
    hypr.filter(|r| *r > 1.0).or(wl.filter(|r| *r > 1.0)).unwrap_or(60.0)
}

/// The compositor showed the card's last frame: draw the next one so that frames land on a
/// whole fraction of the monitor's refresh, at most ~60 a second.
pub fn frame_done(app: &mut App) {
    let v = &mut app.core.viz;
    if !v.running || !v.waiting {
        return;
    }
    v.waiting = false;
    // The card's output, else the focused one, else the first user output (a bind opens the card
    // without naming one).
    let named = app.ui.card.output.as_deref().or(app.output.as_deref());
    let first = if named.is_none() { app.user_output_names().into_iter().next() } else { None };
    let out = named.or(first.as_deref());
    let hypr = out.and_then(|o| app.core.hypr.as_ref()?.model.monitors.iter().find(|m| m.name == o).map(|m| m.refresh));
    // luneo-wm: no Hyprland model; the output's current wl_output mode.
    let wl = out.and_then(|o| app.output_refresh_hz(o));
    let hz = pick_hz(hypr, wl);
    let skip = (hz / 61.0).ceil().max(1.0);
    let period = 1.0 / hz;
    // Committed now, a frame shows at the next refresh: wait out the refreshes to skip, with a
    // little margin before the target one.
    let wait = (period * (skip - 1.0) - 0.002).max(0.0);
    if wait <= 0.0 {
        frame(app);
        return;
    }
    app.core.viz.next = app
        .handle()
        .insert_source(Timer::from_duration(Duration::from_secs_f64(wait)), |_, _, app: &mut App| {
            app.core.viz.next = None;
            frame(app);
            TimeoutAction::Drop
        })
        .ok();
}

/// Moves spectrum, loudness and grid on to now. Returns true when nothing plays and the scene
/// has come to rest.
fn advance(app: &mut App) -> bool {
    let now = Instant::now();
    let v = &mut app.core.viz;
    let dt = v.last.map_or(1.0 / 60.0, |t| now.duration_since(t).as_secs_f32()).min(0.1);
    v.last = Some(now);
    let (goal, rms, beat) = match &v.cap {
        Some(c) => {
            let mut a = c.ana.borrow_mut();
            let goal = (a.ring.len() == FFT).then(|| spectrum(a.ring.iter().copied().collect(), &mut v.ref_db));
            (goal, a.take_rms_db(), std::mem::take(&mut a.beat))
        }
        None => (None, None, false),
    };
    if beat {
        v.beat = Some(now);
        v.beats += 1;
    }
    for (i, b) in v.spec.iter_mut().enumerate() {
        let g = goal.as_ref().map_or(0.0, |g| g[i]);
        let rate = if g > *b { 25.0 } else { 7.0 };
        *b += (g - *b) * (dt * rate).min(1.0);
    }
    let lvl = match rms {
        Some(db) => {
            v.ref_rms = db.max(v.ref_rms - dt * 0.5).max(-40.0);
            ((db - (v.ref_rms - 18.0)) / 18.0).clamp(0.0, 1.0)
        }
        None => 0.0,
    };
    v.level += (lvl - v.level) * (dt * 10.0).min(1.0);
    let kick = v.beat.map_or(0.0, |t| (-now.duration_since(t).as_secs_f32() / 0.1).exp());
    // The floor runs at a steady pace with a push on every kick; paused it slows to a crawl.
    let speed = if v.cap.is_some() { 0.55 + kick * 1.4 } else { 0.15 * v.level.max(v.spec.iter().copied().fold(0.0, f32::max)) };
    v.phase = (v.phase + dt * speed).fract();
    v.cap.is_none() && kick < 0.01 && v.level < 0.01 && v.spec.iter().all(|b| *b < 0.01)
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

pub fn state(app: &App) -> serde_json::Value {
    let v = &app.core.viz;
    serde_json::json!({
        "enabled": enabled(app),
        "listening": v.cap.as_ref().map(|c| serde_json::json!({ "target": c.target.0, "sink_monitor": c.target.1, "buffers": c.ana.borrow().calls })),
        "running": v.running,
        "frames": v.frames,
        "beats": v.beats,
        "level": v.level,
    })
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
