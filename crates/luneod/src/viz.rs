//! Music visualizer in the panel's player line (KC 2026-12-12, mockups/visualizer2 "A+C"): the
//! ring around the cover pulses on the beat, the strip under the line is the song's landscape
//! (loudness per half second, newest on the right).
//!
//! Built to need few frames: a frame only when something changes (a beat and its fade at 80 and
//! 160 ms, a new half-second bar), about 4–8 a second. No timer: the analysis runs in the capture
//! stream's callback and frames are triggered from the audio source's dispatch, which wakes
//! luneod anyway. No FFT: a low-pass filter finds the bass onsets, the RMS gives the loudness.
//!
//! Costs nothing while hidden: the PipeWire capture stream exists only while the panel is open
//! and the active player plays; closing the panel or pausing drops it. It listens to the player's
//! own stream (found through the player's process id), falling back to the default sink's monitor.
//! The stream is passive (keeps no device awake) and never falls back to a microphone. The
//! landscape only knows the time the panel was open (gaps show as thin marks); a new track
//! starts it afresh.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::time::{Duration, Instant};

use pipewire as pw;
use pw::properties::properties;
use pw::spa;

use crate::app::App;

const RATE: u32 = 48000;
/// Bars of the landscape and the time each stands for.
pub const SLOTS: usize = 90;
const SLOT_MS: u64 = 500;
/// Flash of a beat: full, half (from 80 ms), off (from 160 ms).
pub const FLASH: [f32; 3] = [1.0, 0.45, 0.0];
const FLASH_STEP: Duration = Duration::from_millis(80);
/// How often to check whether the player moved to another stream.
const RETARGET: Duration = Duration::from_secs(1);
/// Loudness shown: this many dB below the recent loudest half second up to it.
const RANGE_DB: f32 = 15.0;
/// How fast the scale's top sinks after loud parts (dB per half second): slow, so a quiet
/// break stays low next to the drop before it.
const REF_FALL_DB: f32 = 0.1;

#[derive(Default)]
pub struct State {
    cap: Option<Cap>,
    /// Track the landscape belongs to.
    track: String,
    /// (slot, level 0..1), oldest first, at most the last SLOTS slots.
    hist: VecDeque<(u64, f32)>,
    /// Slot being measured (0: none yet).
    slot: u64,
    /// Loudest half second of the last moments (dB): the scale follows the music's level.
    ref_db: f32,
    /// Level of the last half second (the ring's rest length).
    energy: f32,
    /// Last beat.
    beat: Option<Instant>,
    /// Flash step of the last frame (FLASH index).
    shown: usize,
    checked: Option<Instant>,
    beats: u64,
}

/// What the player line draws.
pub struct View<'a> {
    pub hist: &'a VecDeque<(u64, f32)>,
    /// The slot being measured: the landscape ends with the one before it.
    pub slot: u64,
    pub energy: f32,
    pub flash: f32,
}

/// Bass onset detection and loudness, fed by the stream callback.
#[derive(Default)]
struct Ana {
    lp1: f32,
    lp2: f32,
    /// Slow average of the bass energy per buffer, its mean deviation, and the previous buffer's.
    avg: f32,
    dev: f32,
    prev: f32,
    /// Buffers seen (no beats until the averages settled, ~0.5 s).
    seen: u32,
    last_beat: Option<Instant>,
    /// A beat since the app last looked.
    beat: bool,
    sumsq: f64,
    n: u64,
    calls: u64,
}

impl Ana {
    /// One buffer of mono samples at `now`.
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
        // An onset: well above the recent average and its usual spread (steady bass or noise
        // wobbles too), rising, a real part of the sound (hiss has hardly any bass), not silence
        // (~-50 dBFS), not too soon after the last.
        self.seen = self.seen.saturating_add(1);
        if self.seen > 24 && e > self.avg * 2.0 && e > self.avg + 3.0 * self.dev && e > 0.1 * all && e > 1e-5 && rising && spaced {
            self.last_beat = Some(now);
            self.beat = true;
        }
        self.dev += 0.08 * ((e - self.avg).abs() - self.dev);
        self.avg += 0.08 * (e - self.avg);
        self.prev = e;
    }

    /// RMS since the last call, in dBFS (None: no samples).
    fn take_rms_db(&mut self) -> Option<f32> {
        let n = std::mem::take(&mut self.n);
        let s = std::mem::take(&mut self.sumsq);
        (n > 0).then(|| 10.0 * ((s / n as f64).max(1e-10) as f32).log10())
    }
}

struct Cap {
    target: (String, bool),
    ana: Rc<RefCell<Ana>>,
    /// The stream ended (its target went away: WirePlumber destroys a stream that must not
    /// reconnect): drop it and look for the player's stream again.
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

/// Whether the player line shows the visualizer (layout: round cover with ring, strip below).
pub fn enabled(app: &App) -> bool {
    app.core.config.panel.visualizer && app.core.audio.is_some()
}

fn slot_now() -> u64 {
    let ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
    ms / SLOT_MS
}

pub fn view(app: &App) -> View<'_> {
    let v = &app.core.viz;
    let flash = if v.cap.is_some() { FLASH[v.shown] } else { 0.0 };
    View { hist: &v.hist, slot: if v.slot == 0 { slot_now() } else { v.slot }, energy: if v.cap.is_some() { v.energy } else { 0.0 }, flash }
}

/// Panel opened or closed, playback, track or config changed: start or drop the capture.
pub fn sync(app: &mut App) {
    let open = crate::card::is_open(app);
    let track = crate::media::track_key(app).unwrap_or_default();
    if track != app.core.viz.track {
        let v = &mut app.core.viz;
        v.track = track;
        v.hist.clear();
        v.ref_db = -30.0;
    }
    let want = open && enabled(app) && crate::media::playing_pid(app).is_some();
    if want {
        if app.core.viz.cap.is_none() {
            connect(app);
        }
    } else if app.core.viz.cap.take().is_some() && open {
        // Paused: the ring rests (the landscape stays).
        app.core.viz.slot = 0;
        crate::card::refresh_viz(app);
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
            let v = &mut app.core.viz;
            v.cap = Some(cap);
            v.slot = 0;
            v.shown = 2;
            v.beat = None;
            v.checked = Some(Instant::now());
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

/// After PipeWire dispatched (stream buffers, registry changes): new bar, beat, flash step or
/// another stream to follow. Paints only when the picture changed.
pub fn after_audio(app: &mut App) {
    let Some(cap) = &app.core.viz.cap else { return };
    let now = Instant::now();
    // PipeWire reconnected (the old stream belonged to the old connection) or switched off; a
    // stream whose target went away, or a player that moved to another stream (about once a
    // second), gets a new one.
    let gone = cap.gone.get() || !enabled(app);
    if gone || app.core.viz.checked.is_none_or(|t| now.duration_since(t) >= RETARGET) {
        app.core.viz.checked = Some(now);
        let cur = cap.target.clone();
        let want = enabled(app).then(|| target(app)).flatten();
        if gone || want.as_ref().is_some_and(|w| *w != cur) {
            app.core.viz.cap = None;
            if want.is_some() {
                connect(app);
            }
            crate::card::refresh_viz(app);
            return;
        }
    }
    let v = &mut app.core.viz;
    let Some(cap) = &v.cap else { return };
    let mut dirty = false;
    let (beat, rms) = {
        let mut a = cap.ana.borrow_mut();
        let slot = slot_now();
        let rms = if slot != v.slot {
            let db = a.take_rms_db();
            let first = v.slot == 0;
            let done = std::mem::replace(&mut v.slot, slot);
            (!first).then_some(db.map(|d| (done, d))).flatten()
        } else {
            None
        };
        (std::mem::take(&mut a.beat), rms)
    };
    if let Some((slot, db)) = rms {
        v.ref_db = db.max(v.ref_db - REF_FALL_DB).max(-40.0);
        let level = ((db - (v.ref_db - RANGE_DB)) / RANGE_DB).clamp(0.04, 1.0);
        v.hist.push_back((slot, level));
        while v.hist.front().is_some_and(|(s, _)| *s + SLOTS as u64 <= slot) {
            v.hist.pop_front();
        }
        v.energy = level;
        dirty = true;
    }
    if beat {
        v.beat = Some(now);
        v.beats += 1;
    }
    let step = v.beat.map_or(2, |t| ((now.duration_since(t).as_millis() / FLASH_STEP.as_millis()) as usize).min(2));
    if step != v.shown || beat {
        v.shown = step;
        dirty = true;
    }
    if dirty {
        crate::card::refresh_viz(app);
    }
}

pub fn state(app: &App) -> serde_json::Value {
    let v = &app.core.viz;
    serde_json::json!({
        "enabled": enabled(app),
        "listening": v.cap.as_ref().map(|c| serde_json::json!({ "target": c.target.0, "sink_monitor": c.target.1, "buffers": c.ana.borrow().calls })),
        "beats": v.beats,
        "slots": v.hist.len(),
        "energy": v.energy,
        "flash": v.shown,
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
        assert!(a.take_rms_db().is_some_and(|d| (-22.0..-18.0).contains(&d)));
    }
}
