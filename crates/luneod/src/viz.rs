//! Music visualizer in the panel's player line: a spectrum strip under the line and a ring of
//! spokes around the cover (KC 2026-12-12, mockups/visualizer variant "AE").
//!
//! Costs nothing while hidden: the PipeWire capture stream exists only while the panel is open
//! and the active player plays; closing the panel or pausing drops it. It listens to the player's
//! own stream (found through the player's process id), falling back to the default sink's monitor.
//! Paints at 20 fps. The stream is passive (keeps no device awake) and never falls back to a microphone.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::time::Duration;

use calloop::RegistrationToken;
use calloop::timer::{TimeoutAction, Timer};
use pipewire as pw;
use pw::properties::properties;
use pw::spa;

use crate::app::App;

/// Bands of the strip (log-spaced, 40 Hz … 16 kHz); the ring uses them too.
pub const BANDS: usize = 64;
const FFT: usize = 1024;
const RATE: u32 = 48000;
/// Paint interval: 20 fps (KC 2026-12-12: was 30; faster frames only wait in the image pool).
const TICK: Duration = Duration::from_millis(50);
/// Per tick: share of the way a rising bar goes up, and what a falling bar keeps (the mockup's
/// 0.6 / 0.88 at 30 fps, converted to 20 fps so the motion keeps its speed).
const RISE: f32 = 0.747;
const FALL: f32 = 0.825;
/// Ticks between checks whether the player's stream changed (about 1 s).
const RETARGET: u32 = 20;

#[derive(Default)]
pub struct State {
    cap: Option<Cap>,
    /// Shown values 0..1 (empty: nothing shown yet).
    pub bands: Vec<f32>,
    timer: Option<RegistrationToken>,
    /// Loudest band of the last moments (dB): the scale follows the music's level.
    ref_db: f32,
    ticks: u32,
}

struct Cap {
    target: (String, bool),
    samples: Rc<RefCell<VecDeque<f32>>>,
    /// PipeWire buffers received (introspect: how often the stream wakes luneod).
    calls: Rc<std::cell::Cell<u64>>,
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

/// Panel opened or closed, playback or config changed: start or drop the capture.
pub fn sync(app: &mut App) {
    let open = crate::card::is_open(app);
    let want = open && enabled(app) && crate::media::playing_pid(app).is_some();
    if want {
        if app.core.viz.cap.is_none() {
            connect(app);
        }
        ensure_timer(app);
    } else {
        app.core.viz.cap = None;
        if !open {
            // Closed: nothing to let fade.
            stop(app);
        } else if app.core.viz.bands.iter().any(|v| *v > 0.0) {
            // Paused with the panel open: the bars fall back on their own.
            ensure_timer(app);
        }
    }
}

fn stop(app: &mut App) {
    if let Some(t) = app.core.viz.timer.take() {
        app.handle().remove(t);
    }
    app.core.viz.bands.clear();
    app.core.viz.ticks = 0;
}

fn ensure_timer(app: &mut App) {
    if app.core.viz.timer.is_some() {
        return;
    }
    app.core.viz.timer = app.handle().insert_source(Timer::from_duration(TICK), |_, _, app: &mut App| tick(app)).ok();
}

fn target(app: &App) -> Option<(String, bool)> {
    let (pid, name) = crate::media::playing_pid(app)?;
    app.core.audio.as_ref()?.viz_target(pid, &name)
}

fn connect(app: &mut App) {
    let Some(t) = target(app) else { return };
    match open_stream(app, &t) {
        Ok(cap) => app.core.viz.cap = Some(cap),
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
    let samples: Rc<RefCell<VecDeque<f32>>> = Rc::new(RefCell::new(VecDeque::with_capacity(2 * FFT)));
    let sink = samples.clone();
    let calls = Rc::new(std::cell::Cell::new(0u64));
    let cnt = calls.clone();
    let gone = Rc::new(std::cell::Cell::new(false));
    let g = gone.clone();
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
            cnt.set(cnt.get() + 1);
            let datas = buffer.datas_mut();
            let Some(d) = datas.first_mut() else { return };
            let size = d.chunk().size() as usize;
            let Some(bytes) = d.data() else { return };
            let bytes = &bytes[..size.min(bytes.len())];
            let mut q = sink.borrow_mut();
            // Interleaved stereo F32 → mono.
            for fr in bytes.as_chunks::<8>().0 {
                let l = f32::from_le_bytes([fr[0], fr[1], fr[2], fr[3]]);
                let r = f32::from_le_bytes([fr[4], fr[5], fr[6], fr[7]]);
                q.push_back(0.5 * (l + r));
            }
            let extra = q.len().saturating_sub(FFT);
            q.drain(..extra);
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
    Ok(Cap { target: target.clone(), samples, calls, gone, stream, listener: Some(listener) })
}

fn tick(app: &mut App) -> TimeoutAction {
    if !crate::card::is_open(app) {
        app.core.viz.timer = None;
        stop(app);
        return TimeoutAction::Drop;
    }
    // PipeWire reconnected (the old stream belonged to the old connection) or switched off.
    if !enabled(app) {
        app.core.viz.cap = None;
    }
    // Follow the player to another stream (next track in a new stream, a fallback that can now
    // become the player's own stream); a stream whose target went away is replaced at once.
    app.core.viz.ticks = app.core.viz.ticks.wrapping_add(1);
    let gone = app.core.viz.cap.as_ref().is_some_and(|c| c.gone.get());
    if gone || app.core.viz.ticks.is_multiple_of(RETARGET) {
        let cur = app.core.viz.cap.as_ref().map(|c| c.target.clone());
        let want = enabled(app).then(|| target(app)).flatten();
        if gone || (cur.is_some() && want != cur) {
            app.core.viz.cap = None;
            if want.is_some() {
                connect(app);
            }
        }
    }
    let v = &mut app.core.viz;
    if v.bands.len() != BANDS {
        v.bands = vec![0.0; BANDS];
        v.ref_db = -30.0;
    }
    let goal = match &v.cap {
        Some(c) => {
            let q = c.samples.borrow();
            (q.len() == FFT).then(|| spectrum(q.iter().copied().collect(), &mut v.ref_db))
        }
        None => None,
    };
    let mut any = false;
    let mut moved = 0f32;
    for (i, b) in v.bands.iter_mut().enumerate() {
        let was = *b;
        let g = goal.as_ref().map_or(0.0, |g| g[i]);
        // Fast rise, slow fall (as in the mockup).
        *b = if g > *b { *b + (g - *b) * RISE } else { *b * FALL };
        if *b < 0.004 {
            *b = 0.0;
        }
        any |= *b > 0.0;
        moved = moved.max((*b - was).abs());
    }
    let idle = v.cap.is_none() && !any;
    // Below a pixel of change (quiet passages) the frame stays as it is.
    if moved >= 0.02 || idle {
        crate::card::refresh_viz(app);
    }
    if idle {
        app.core.viz.timer = None;
        return TimeoutAction::Drop;
    }
    TimeoutAction::ToDuration(TICK)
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
    // A full-scale sine under a Hann window peaks at n/4.
    let full = n as f32 / 4.0;
    let (lo, hi) = (40f32, 16000f32);
    let mut out = vec![0.0; BANDS];
    let mut loudest = f32::MIN;
    let mut dbs = [0f32; BANDS];
    for (k, d) in dbs.iter_mut().enumerate() {
        let f0 = lo * (hi / lo).powf(k as f32 / BANDS as f32);
        let f1 = lo * (hi / lo).powf((k + 1) as f32 / BANDS as f32);
        let (b0, b1) = ((f0 / bin_hz).floor() as usize, ((f1 / bin_hz).ceil() as usize).max((f0 / bin_hz).floor() as usize + 1));
        let m = mags[b0.min(mags.len() - 1)..b1.min(mags.len())].iter().copied().fold(0.0, f32::max);
        let fc = (f0 * f1).sqrt();
        *d = 20.0 * (m / full).max(1e-7).log10() + 3.0 * (fc / 1000.0).log2();
        loudest = loudest.max(*d);
    }
    // The scale's top follows the loudest band up at once and down by 1.5 dB/s.
    *ref_db = loudest.max(*ref_db - 0.05).max(-40.0);
    const RANGE: f32 = 45.0;
    for (o, d) in out.iter_mut().zip(dbs) {
        *o = ((d - (*ref_db - RANGE)) / RANGE).clamp(0.0, 1.0);
    }
    out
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
        "listening": v.cap.as_ref().map(|c| serde_json::json!({ "target": c.target.0, "sink_monitor": c.target.1, "samples": c.samples.borrow().len(), "buffers": c.calls.get() })),
        "ticking": v.timer.is_some(),
        "level": v.bands.iter().copied().fold(0.0, f32::max),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sine_lands_in_its_band() {
        // 1 kHz at -6 dBFS: the loudest band holds 1 kHz.
        let x: Vec<f32> = (0..FFT).map(|i| 0.5 * (2.0 * std::f32::consts::PI * 1000.0 * i as f32 / RATE as f32).sin()).collect();
        let mut r = -30.0;
        let b = spectrum(x, &mut r);
        let k = b.iter().enumerate().max_by(|a, b| a.1.total_cmp(b.1)).map(|(k, _)| k).unwrap();
        let f0 = 40.0 * (16000f32 / 40.0).powf(k as f32 / BANDS as f32);
        let f1 = 40.0 * (16000f32 / 40.0).powf((k + 1) as f32 / BANDS as f32);
        assert!(f0 <= 1050.0 && f1 >= 950.0, "band {k}: {f0}..{f1}");
        assert!((r - (-6.0)).abs() < 2.0, "ref {r}");
    }
}
