//! Audio capture: desktop (default sink monitor) and/or microphone (default source) through
//! PipeWire on their own thread, placed on the recording clock and mixed into 20 ms Opus frames.
//!
//! Every chunk is positioned by the monotonic time it arrived (minus its length), so gaps
//! (a suspended sink delivers nothing) become silence and clock drift is corrected in small
//! steps once it exceeds 10 ms. The mixer only takes what is at least `LATENCY` old.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

use pipewire as pw;
use pw::{properties::properties, spa};

use crate::opus;

pub const RATE: u64 = 48_000;
const CH: usize = 2;
/// How old samples must be before they are mixed (both streams had their chance).
const LATENCY: u64 = RATE / 10;
/// Correct the position once the smoothed error exceeds this (10 ms).
const DRIFT: f64 = (RATE / 100) as f64;
/// Larger jumps (suspend, xrun) are taken at once.
const GAP: i64 = (RATE / 10) as i64;

pub fn now_ns() -> u64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: plain syscall into a local.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64
}

/// The recording clock: monotonic time minus the start and all pauses.
#[derive(Default)]
pub struct Clock {
    t0: AtomicU64,
    paused: AtomicU64,
    pause_start: AtomicU64,
}

impl Clock {
    pub fn start(&self, t0: u64) {
        self.t0.store(t0, Relaxed);
    }
    pub fn started(&self) -> bool {
        self.t0.load(Relaxed) != 0
    }
    pub fn is_paused(&self) -> bool {
        self.pause_start.load(Relaxed) != 0
    }
    pub fn pause(&self, at: u64) {
        if !self.is_paused() {
            self.pause_start.store(at.max(1), Relaxed);
        }
    }
    pub fn resume(&self, at: u64) {
        let p = self.pause_start.swap(0, Relaxed);
        if p != 0 {
            self.paused.fetch_add(at.saturating_sub(p), Relaxed);
        }
    }
    /// Recording time of monotonic `t` in ns (None before the start).
    pub fn rec_ns(&self, t: u64) -> Option<u64> {
        let t0 = self.t0.load(Relaxed);
        if t0 == 0 {
            return None;
        }
        let p = self.pause_start.load(Relaxed);
        let t = if p != 0 { t.min(p) } else { t };
        Some(t.saturating_sub(t0).saturating_sub(self.paused.load(Relaxed)))
    }
}

/// One stream's samples on the recording timeline.
#[derive(Default)]
struct Track {
    /// Interleaved stereo; `buf[0]` is sample index `base`.
    buf: VecDeque<f32>,
    base: u64,
    /// Next sample index to write (None until the first chunk).
    write: Option<u64>,
    err: f64,
}

impl Track {
    /// Places a chunk that ended at sample index `at`.
    fn push(&mut self, at: u64, pcm: &[f32]) {
        let frames = (pcm.len() / CH) as u64;
        let est = at.saturating_sub(frames);
        let pos = match self.write {
            None => est,
            Some(w) => {
                let e = est as i64 - w as i64;
                self.err = self.err * 0.9 + e as f64 * 0.1;
                if e.abs() > GAP || self.err.abs() > DRIFT {
                    self.err = 0.0;
                    est
                } else {
                    w
                }
            }
        };
        self.write = Some(pos + frames);
        let (pos, pcm) = if pos < self.base {
            // Partly or wholly older than what was mixed already.
            let skip = (self.base - pos) as usize;
            if skip >= frames as usize {
                return;
            }
            (self.base, &pcm[skip * CH..])
        } else {
            (pos, pcm)
        };
        let end = self.base + (self.buf.len() / CH) as u64;
        if pos > end {
            self.buf.extend(std::iter::repeat_n(0.0, ((pos - end) as usize) * CH));
        } else {
            self.buf.truncate(((pos - self.base) as usize) * CH);
        }
        self.buf.extend(pcm.iter().copied());
    }

    /// Adds `n` frames starting at `from` into `out` and forgets everything before `from + n`.
    fn mix_into(&mut self, from: u64, out: &mut [f32]) {
        let n = (out.len() / CH) as u64;
        for i in 0..n {
            let idx = from + i;
            if idx >= self.base {
                let k = ((idx - self.base) as usize) * CH;
                if k + 1 < self.buf.len() {
                    out[(i as usize) * CH] += self.buf[k];
                    out[(i as usize) * CH + 1] += self.buf[k + 1];
                }
            }
        }
        let until = from + n;
        if until > self.base {
            let drop = (((until - self.base) as usize) * CH).min(self.buf.len());
            self.buf.drain(..drop);
            self.base = until;
        }
    }
}

struct Shared {
    clock: Arc<Clock>,
    tracks: Mutex<[Track; 2]>,
}

pub struct Audio {
    shared: Arc<Shared>,
    quit: pw::channel::Sender<()>,
    thread: Option<std::thread::JoinHandle<()>>,
    enc: opus::Encoder,
    /// Next sample index to mix.
    mixed: u64,
    errors: Arc<Mutex<Vec<String>>>,
}

impl Audio {
    /// Starts the PipeWire thread with the enabled streams.
    pub fn start(clock: Arc<Clock>, desktop: bool, mic: bool, sink: Option<String>) -> Result<Audio, String> {
        let shared = Arc::new(Shared { clock, tracks: Mutex::new([Track::default(), Track::default()]) });
        let (tx, rx) = pw::channel::channel::<()>();
        let errors = Arc::new(Mutex::new(Vec::new()));
        let (sh, er) = (shared.clone(), errors.clone());
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("luneo-rec-audio".into())
            .spawn(move || {
                if let Err(e) = run(sh, rx, desktop, mic, sink, &ready_tx) {
                    er.lock().unwrap().push(e.clone());
                    let _ = ready_tx.send(Err(e));
                }
            })
            .map_err(|e| e.to_string())?;
        match ready_rx.recv_timeout(std::time::Duration::from_secs(3)) {
            Ok(Ok(())) => {}
            Ok(Err(e)) => return Err(e),
            Err(_) => return Err("PipeWire did not answer".into()),
        }
        Ok(Audio { shared, quit: tx, thread: Some(thread), enc: opus::Encoder::new(CH, 160_000)?, mixed: 0, errors })
    }

    pub fn pre_skip(&self) -> u16 {
        self.enc.pre_skip
    }

    /// Mixes and encodes every complete 20 ms block older than the latency (all of them
    /// with `flush`). Returns Opus packets.
    pub fn pump(&mut self, flush: bool) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        let Some(rec) = self.shared.clock.rec_ns(now_ns()) else { return out };
        let now_idx = rec * RATE / 1_000_000_000;
        let limit = if flush { now_idx } else { now_idx.saturating_sub(LATENCY) };
        while self.mixed + opus::FRAME as u64 <= limit {
            let mut block = vec![0f32; opus::FRAME * CH];
            {
                let mut t = self.shared.tracks.lock().unwrap();
                for tr in t.iter_mut() {
                    tr.mix_into(self.mixed, &mut block);
                }
            }
            for s in block.iter_mut() {
                *s = s.clamp(-1.0, 1.0);
            }
            match self.enc.encode(&block) {
                Ok(p) => out.push(p),
                Err(e) => self.errors.lock().unwrap().push(e),
            }
            self.mixed += opus::FRAME as u64;
        }
        out
    }

    pub fn take_errors(&self) -> Vec<String> {
        std::mem::take(&mut self.errors.lock().unwrap())
    }

    pub fn stop(mut self) {
        let _ = self.quit.send(());
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn run(
    shared: Arc<Shared>,
    quit: pw::channel::Receiver<()>,
    desktop: bool,
    mic: bool,
    desktop_sink: Option<String>,
    ready: &std::sync::mpsc::Sender<Result<(), String>>,
) -> Result<(), String> {
    let e = |e: pw::Error| e.to_string();
    pw::init();
    let mainloop = pw::main_loop::MainLoopRc::new(None).map_err(e)?;
    let context = pw::context::ContextRc::new(&mainloop, None).map_err(e)?;
    let core = context.connect_rc(None).map_err(e)?;
    let ml = mainloop.clone();
    let _quit = quit.attach(mainloop.loop_(), move |_| ml.quit());

    let mut keep = Vec::new();
    for (slot, enabled, sink) in [(0usize, desktop, true), (1, mic, false)] {
        if !enabled {
            continue;
        }
        let mut props = properties! {
            *pw::keys::MEDIA_TYPE => "Audio",
            *pw::keys::MEDIA_CATEGORY => "Capture",
            *pw::keys::MEDIA_ROLE => "Screen",
            *pw::keys::NODE_NAME => if sink { "luneo-rec-desktop" } else { "luneo-rec-mic" },
            *pw::keys::APP_NAME => "luneo",
        };
        if sink {
            props.insert(*pw::keys::STREAM_CAPTURE_SINK, "true");
            // A given sink (a test monitor's own, B-211) instead of the default one.
            if let Some(t) = &desktop_sink {
                props.insert("target.object", t.as_str());
            }
        }
        let stream = pw::stream::StreamRc::new(core.clone(), if sink { "luneo desktop audio" } else { "luneo microphone" }, props)
            .map_err(e)?;
        let sh = shared.clone();
        let listener = stream
            .add_local_listener_with_user_data(())
            .process(move |stream, _| {
                let Some(mut buffer) = stream.dequeue_buffer() else { return };
                let at = now_ns();
                let datas = buffer.datas_mut();
                let Some(d) = datas.first_mut() else { return };
                let size = d.chunk().size() as usize;
                let Some(bytes) = d.data() else { return };
                if sh.clock.is_paused() {
                    return;
                }
                let Some(rec) = sh.clock.rec_ns(at) else { return };
                let bytes = &bytes[..size.min(bytes.len())];
                let pcm: Vec<f32> =
                    bytes.chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect();
                let idx = rec * RATE / 1_000_000_000;
                sh.tracks.lock().unwrap()[slot].push(idx, &pcm);
            })
            .register()
            .map_err(e)?;
        let mut info = spa::param::audio::AudioInfoRaw::new();
        info.set_format(spa::param::audio::AudioFormat::F32LE);
        info.set_rate(RATE as u32);
        info.set_channels(CH as u32);
        let mut pos = [0u32; spa::param::audio::MAX_CHANNELS];
        pos[0] = libspa_sys_fl();
        pos[1] = libspa_sys_fr();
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
                pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS | pw::stream::StreamFlags::RT_PROCESS,
                &mut params,
            )
            .map_err(e)?;
        keep.push((stream, listener));
    }
    let _ = ready.send(Ok(()));
    mainloop.run();
    for (s, _) in &keep {
        let _ = s.disconnect();
    }
    Ok(())
}

fn libspa_sys_fl() -> u32 {
    pw::spa::sys::SPA_AUDIO_CHANNEL_FL
}

fn libspa_sys_fr() -> u32 {
    pw::spa::sys::SPA_AUDIO_CHANNEL_FR
}
