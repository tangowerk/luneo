//! The microphone: a capture stream that exists only while something is recorded (16 kHz mono, in memory), and what
//! of it is speech.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::mpsc::Sender;

use pipewire as pw;
use pw::properties::properties;
use pw::spa;

use crate::{Ev, RATE};

/// Noise floor: 100 ms blocks, the quietest of the last 2.5 s.
const FLOOR_BLOCK: usize = RATE as usize / 10;
const FLOOR_WINDOW: usize = 25;

/// Records until dropped, on a thread of its own.
pub struct Mic {
    quit: pw::channel::Sender<()>,
}

impl Drop for Mic {
    fn drop(&mut self) {
        let _ = self.quit.send(());
    }
}

/// Opens the microphone for recording `rec`; its sound and a failure arrive as events.
pub fn open(rec: u64, tx: Sender<Ev>) -> Result<Mic, String> {
    let (quit, heard) = pw::channel::channel::<()>();
    let run = move || {
        if let Err(e) = record(rec, &tx, heard) {
            let _ = tx.send(Ev::MicGone(rec, e));
        }
    };
    std::thread::Builder::new().name("ear-mic".into()).spawn(run).map_err(|e| e.to_string())?;
    Ok(Mic { quit })
}

fn record(rec: u64, tx: &Sender<Ev>, quit: pw::channel::Receiver<()>) -> Result<(), String> {
    let e = |e: pw::Error| format!("pipewire: {e}");
    pw::init();
    let mainloop = pw::main_loop::MainLoopRc::new(None).map_err(e)?;
    let context = pw::context::ContextRc::new(&mainloop, None).map_err(e)?;
    let core = context.connect_rc(None).map_err(e)?;
    let failed = Rc::new(RefCell::new(None));
    let (f, l) = (failed.clone(), mainloop.clone());
    let _core = core
        .add_listener_local()
        .error(move |id, _, _, msg| {
            // 0: the connection itself.
            if id == 0 {
                *f.borrow_mut() = Some(format!("pipewire: {msg}"));
                l.quit();
            }
        })
        .register();
    let l = mainloop.clone();
    let _quit = quit.attach(mainloop.loop_(), move |()| l.quit());
    let props = properties! {
        *pw::keys::MEDIA_TYPE => "Audio",
        *pw::keys::MEDIA_CATEGORY => "Capture",
        *pw::keys::NODE_NAME => "luneo-dictation",
        *pw::keys::APP_NAME => "luneo dictation",
    };
    let stream = pw::stream::StreamRc::new(core.clone(), "luneo dictation", props).map_err(e)?;
    let tx = tx.clone();
    let _listener = stream
        .add_local_listener_with_user_data(())
        .process(move |stream, _| {
            let Some(mut buffer) = stream.dequeue_buffer() else { return };
            let datas = buffer.datas_mut();
            let Some(d) = datas.first_mut() else { return };
            let size = d.chunk().size() as usize;
            let Some(bytes) = d.data() else { return };
            let bytes = &bytes[..size.min(bytes.len())];
            let _ = tx.send(Ev::Pcm(rec, bytes.chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect()));
        })
        .register()
        .map_err(e)?;
    let mut info = spa::param::audio::AudioInfoRaw::new();
    info.set_format(spa::param::audio::AudioFormat::S16LE);
    info.set_rate(RATE);
    info.set_channels(1);
    let mut pos = [0u32; spa::param::audio::MAX_CHANNELS];
    pos[0] = spa::sys::SPA_AUDIO_CHANNEL_MONO;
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
    mainloop.run();
    let _ = stream.disconnect();
    let r = failed.borrow_mut().take();
    r.map_or(Ok(()), Err)
}

#[derive(Default)]
pub struct Buf {
    pub pcm: Vec<i16>,
    /// RMS of the newest chunk, dBFS.
    pub level_db: f32,
    /// Samples counted as speech so far.
    pub voiced: usize,
    /// Sample index where speech was last heard.
    pub last_voice: usize,
    /// Absolute minimum for speech (`speech_dbfs`) and the margin above the noise floor.
    threshold_db: f32,
    margin_db: f32,
    /// Noise floor: the quietest 100 ms block of the last `FLOOR_WINDOW` blocks (speech has gaps
    /// between words, so the window always holds some room noise).
    pub floor_db: Option<f32>,
    /// Quietest level per finished block, newest last; the block being filled.
    blocks: VecDeque<f32>,
    block: (f32, usize),
    /// High-pass for the level only (the audio sent stays as recorded).
    hp: HighPass,
}

/// 4th-order high-pass at `HP_HZ` (two RBJ Butterworth biquads). Laptop microphones hum and carry a
/// DC offset: on the author's X13 the room noise was -20 dBFS below 150 Hz but -40 to -45 dBFS in the
/// speech band, so an unfiltered level hid quiet speech in the hum.
#[derive(Default)]
struct HighPass {
    /// Per stage: last two inputs and outputs.
    st: [([f32; 2], [f32; 2]); 2],
}

const HP_HZ: f32 = 200.0;

impl HighPass {
    fn coeffs() -> ([f32; 3], [f32; 2]) {
        let w = 2.0 * std::f32::consts::PI * HP_HZ / RATE as f32;
        let alpha = w.sin() / (2.0 * std::f32::consts::FRAC_1_SQRT_2);
        let c = w.cos();
        let a0 = 1.0 + alpha;
        let b = [(1.0 + c) / 2.0 / a0, -(1.0 + c) / a0, (1.0 + c) / 2.0 / a0];
        (b, [-2.0 * c / a0, (1.0 - alpha) / a0])
    }

    /// Level (dBFS) of the filtered chunk.
    fn level(&mut self, chunk: &[i16]) -> f32 {
        let (b, a) = Self::coeffs();
        let mut sum = 0.0f64;
        for &s in chunk {
            let mut v = s as f32 / 32768.0;
            for (x, y) in self.st.iter_mut() {
                let o = b[0] * v + b[1] * x[0] + b[2] * x[1] - a[0] * y[0] - a[1] * y[1];
                *x = [v, x[0]];
                *y = [o, y[0]];
                v = o;
            }
            sum += (v as f64) * (v as f64);
        }
        let rms = (sum / chunk.len().max(1) as f64).sqrt();
        if rms <= 1e-6 { -120.0 } else { (20.0 * rms.log10()) as f32 }
    }
}

impl Buf {
    /// Speech is louder than `threshold_db`, and by `margin_db` than the room.
    pub fn new(threshold_db: f32, margin_db: f32) -> Buf {
        Buf { threshold_db, margin_db, level_db: -120.0, ..Buf::default() }
    }

    pub fn push(&mut self, chunk: &[i16]) {
        if chunk.is_empty() {
            return;
        }
        let db = self.hp.level(chunk);
        self.level_db = db;
        self.pcm.extend_from_slice(chunk);
        if self.block.1 == 0 || db < self.block.0 {
            self.block.0 = db;
        }
        self.block.1 += chunk.len();
        if self.block.1 >= FLOOR_BLOCK {
            self.blocks.push_back(self.block.0);
            if self.blocks.len() > FLOOR_WINDOW {
                self.blocks.pop_front();
            }
            self.block = (0.0, 0);
        }
        let floor = self.blocks.iter().copied().chain((self.block.1 > 0).then_some(self.block.0)).fold(f32::MAX, f32::min);
        self.floor_db = Some(floor);
        if db >= self.threshold_db.max(floor + self.margin_db) {
            self.voiced += chunk.len();
            self.last_voice = self.pcm.len();
        }
    }
}

impl Buf {
    pub fn push_all(&mut self, pcm: &[i16]) {
        for c in pcm.chunks(RATE as usize / 50) {
            self.push(c);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dbfs(pcm: &[i16]) -> f32 {
        let sum: f64 = pcm.iter().map(|&s| (s as f64) * (s as f64)).sum();
        let rms = (sum / pcm.len().max(1) as f64).sqrt() / 32768.0;
        if rms <= 0.0 { -120.0 } else { (20.0 * rms.log10()) as f32 }
    }

    #[test]
    fn speech_counting() {
        let mut b = Buf { threshold_db: -45.0, margin_db: 10.0, ..Buf::default() };
        b.push_all(&vec![0i16; 16000]);
        assert_eq!(b.voiced, 0);
        let loud: Vec<i16> = (0..8000).map(|i| if i % 2 == 0 { 3000 } else { -3000 }).collect();
        b.push_all(&loud);
        assert_eq!(b.voiced, 8000);
        assert_eq!(b.last_voice, 24000);
    }

    #[test]
    fn high_pass_drops_hum() {
        let tone = |hz: f32| -> Vec<i16> {
            (0..16000).map(|i| (8000.0 * (2.0 * std::f32::consts::PI * hz * i as f32 / 16000.0).sin()) as i16).collect()
        };
        let mut hp = HighPass::default();
        let hum = hp.level(&tone(100.0));
        let mut hp = HighPass::default();
        let voice = hp.level(&tone(1000.0));
        let mut hp = HighPass::default();
        let dc = hp.level(&[1000i16; 16000][8000..]);
        assert!(hum < voice - 20.0, "hum {hum} voice {voice}");
        assert!((voice - dbfs(&tone(1000.0))).abs() < 0.5);
        assert!(dc < -60.0, "dc {dc}");
    }

    /// A hot microphone: room noise at -28 dBFS is no speech, talking 17 dB above it is, and a
    /// pause in between is found again.
    #[test]
    fn speech_above_noise_floor() {
        let sq = |amp: i16, n: usize| -> Vec<i16> { (0..n).map(|i| if i % 2 == 0 { amp } else { -amp }).collect() };
        let noise = sq(1300, 16000); // ≈ -28 dBFS
        let talk = sq(9000, 16000); // ≈ -11 dBFS
        let mut b = Buf { threshold_db: -45.0, margin_db: 10.0, ..Buf::default() };
        b.push_all(&noise);
        assert_eq!(b.voiced, 0);
        b.push_all(&talk);
        assert_eq!(b.voiced, 16000);
        b.push_all(&noise);
        assert_eq!(b.last_voice, 32000, "noise after speech is a pause");
        // 20 s of talking with a short gap between words: the floor stays at the room's level.
        let voiced = b.voiced;
        for _ in 0..40 {
            b.push_all(&talk[..7000]);
            b.push_all(&noise[..1000]);
        }
        assert_eq!(b.voiced - voiced, 40 * 7000);
        // After digital silence the floor is back at the room's level within 2.5 s.
        b.push_all(&vec![0i16; 16000]);
        b.push_all(&noise.repeat(3));
        let (v, l) = (b.voiced, b.last_voice);
        b.push_all(&noise);
        assert_eq!((b.voiced, b.last_voice), (v, l), "room noise is no speech again");
        b.push_all(&talk);
        assert_eq!(b.voiced - v, 16000);
    }
}
