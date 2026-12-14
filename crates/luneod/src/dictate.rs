//! Dictation (B-061, SPEC 2026-12-09): speech to text through an OpenAI-compatible transcription
//! server (default FastFlowLM's whisper on the NPU, `luneo-stt.service`).
//!
//! A capture stream on luneod's PipeWire connection exists only while recording (16 kHz mono,
//! in memory). Held key (push-to-talk): `dictate.start hold=<keysym>`; luneod asks Hyprland
//! whether the key is still down (works when the modifier is released first), a short press
//! turns into "until a pause". On luneo-wm (v5) the dictation bind is flagged release and the
//! key going up arrives as `bind_released` (`key_released`) instead of being polled. Clips without speech never go to the server (Whisper invents
//! text on silence); known silence phrases and repetition loops are dropped afterwards, then
//! `[dictation.replace]` fixes words. The text goes to the panel's input when the panel was
//! open, to a Claude Code session when its terminal had the focus (without Enter), else into
//! the focused window through the virtual keyboard, once no modifier is held any more.
//! With Ctrl (`dictate.start ai`) the text is a spoken command for luneo's AI instead: it is
//! collected until the recording is complete and sent as a new conversation, the panel stays
//! closed and the OSD shows the steps and the answer.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::io::Read;
use std::rc::Rc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use calloop::RegistrationToken;
use calloop::timer::{TimeoutAction, Timer};
use pipewire as pw;
use pw::properties::properties;
use pw::spa;
use serde_json::{Value as Json, json};

use crate::app::App;
use crate::osd::{OsdKind, OsdState};

pub(crate) const RATE: u32 = 16_000;
/// OSD level and key/silence checks while recording.
const TICK: Duration = Duration::from_millis(66);
/// Waiting for the user to let go of the modifiers before typing.
const MODS_WAIT_MAX: Duration = Duration::from_secs(3);
/// A second dictation into the same place within this time gets a space in front.
const JOIN_WITHIN: Duration = Duration::from_secs(120);
/// How long the warm-up waits for a local server to come up (it starts with the session).
const WARM_WAIT: Duration = Duration::from_secs(120);
/// Live preview: the current part is recognised again this often while recording.
const PREVIEW_EVERY: Duration = Duration::from_millis(900);
/// Silence kept in front of the next part after a cut (ms).
const PART_LEAD_MS: usize = 200;
/// A preview sent this long into a pause covers the part's speech: it can stand in for the part.
const CLOSE_MS: usize = 150;
/// Noise floor: 100 ms blocks, the quietest of the last 2.5 s.
const FLOOR_BLOCK: usize = RATE as usize / 10;
const FLOOR_WINDOW: usize = 25;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Mode {
    /// Push-to-talk: stops when the key is released.
    Hold,
    /// Stops after a pause once speech was heard (tap, panel button, CLI).
    UntilSilence,
}

#[derive(Clone, PartialEq, Debug)]
enum Dest {
    Panel,
    /// A Claude Code session (pid) whose terminal had the focus.
    Session(i64, String),
    Window(String),
    /// No window had the focus.
    Focused,
    /// A spoken AI command (Ctrl + the dictation key): the text goes to luneo's AI, not typed.
    Ai,
}

impl Dest {
    fn label(&self) -> String {
        match self {
            Dest::Panel => "panel".into(),
            Dest::Session(pid, _) => format!("session {pid}"),
            Dest::Window(a) => format!("window {a}"),
            Dest::Focused => "focused window".into(),
            Dest::Ai => "AI command".into(),
        }
    }
}

#[derive(Default)]
struct Buf {
    pcm: Vec<i16>,
    /// RMS of the newest chunk, dBFS.
    level_db: f32,
    /// Samples counted as speech so far.
    voiced: usize,
    /// Sample index where speech was last heard.
    last_voice: usize,
    /// Absolute minimum for speech (`speech_dbfs`) and the margin above the noise floor.
    threshold_db: f32,
    margin_db: f32,
    /// Noise floor: the quietest 100 ms block of the last `FLOOR_WINDOW` blocks (speech has gaps
    /// between words, so the window always holds some room noise).
    floor_db: Option<f32>,
    /// Quietest level per finished block, newest last; the block being filled.
    blocks: VecDeque<f32>,
    block: (f32, usize),
    /// High-pass for the level only (the audio sent stays as recorded).
    hp: HighPass,
}

/// 4th-order high-pass at `HP_HZ` (two RBJ Butterworth biquads). Laptop microphones hum and carry a
/// DC offset: on KC's X13 the room noise was -20 dBFS below 150 Hz but -40 to -45 dBFS in the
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
    fn push(&mut self, chunk: &[i16]) {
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

/// The luneo-wm bind whose key holds a recording.
#[derive(Clone, Debug, PartialEq)]
pub struct HoldKey {
    /// The id at the press: luneo-wm sends the release with this id, even after a re-sync
    /// unbound or renumbered the bind (crates/wm input.rs held_binds).
    pub id: u32,
    /// Keys and command of the bind (wmc): a re-sync that keeps them keeps the recording.
    pub sig: String,
}

struct Rec {
    _stream: Option<pw::stream::StreamRc>,
    _listener: Option<pw::stream::StreamListener<()>>,
    buf: Rc<RefCell<Buf>>,
    started: Instant,
    mode: Mode,
    /// Keysym watched in `Mode::Hold`.
    hold: Option<String>,
    /// luneo-wm: the id of the bind whose key is held; its `bind_released` ends the recording
    /// (no polling). Matched against this id, not the live bind map (a re-sync may change it).
    key_bind: Option<HoldKey>,
    dest: Dest,
    tick: Option<RegistrationToken>,
    /// Level last drawn (OSD redraws only on visible changes).
    shown: u8,
    /// Number of this recording (parts and previews carry it).
    id: u64,
    /// Sample where the current part starts, and `Buf::voiced` at that point.
    part_start: usize,
    part_voiced: usize,
    /// Parts already sent.
    parts: u32,
    /// Samples fed from the test file so far.
    fed: usize,
    /// Text drawn last (OSD redraws when it changes).
    shown_text: String,
}

/// The last text delivered (paste again / undo).
#[derive(Clone)]
struct Last {
    /// Recording the text came from (its parts add up here).
    rec: u64,
    text: String,
    /// What was typed, with a joining space.
    typed: String,
    dest: Dest,
    at: Instant,
}

#[derive(Default)]
pub struct State {
    rec: Option<Rec>,
    /// Requests sent to the server and not answered yet.
    busy: u32,
    last: Option<Last>,
    /// Last problem (shown in introspect).
    error: Option<String>,
    /// Timings of the last transcription: audio ms, server ms.
    timing: Option<(u64, u64)>,
    worker: Option<mpsc::Sender<Job>>,
    /// Recordings started so far (the newest one's id).
    seq: u64,
    /// Texts recognised for the newest recording (OSD).
    text: Vec<String>,
    /// Preview of the part being spoken: (recording, part start, samples covered, text).
    preview: Option<(u64, usize, usize, String)>,
    /// The preview in flight becomes this part when it returns: (recording, part start, last).
    promote: Option<(u64, usize, bool)>,
    preview_busy: bool,
    preview_at: Option<Instant>,
    /// Audio the last preview covered: (recording, part start, samples).
    preview_len: Option<(u64, usize, usize)>,
    /// Texts waiting to be typed: (place, text, recording; None: typed again).
    out: VecDeque<(Dest, String, Option<u64>)>,
    flushing: bool,
    /// luneo-wm: a part waits for its window's focus (`type_when_focused`); later parts wait too.
    focus_pending: bool,
    /// Recording whose text went into the open panel (sent at its end, [dictation] send).
    panel_rec: Option<u64>,
    /// Held recordings that lost their key's release (`hold_lost`): their parts are thrown away
    /// when they come back (emptied once no answer is outstanding).
    discarded: std::collections::HashSet<u64>,
    /// Since when typing waits for the modifiers (logged once per wait).
    mods_wait: Option<Instant>,
    /// When typing goes ahead even with a modifier held (set once recording ended).
    flush_deadline: Option<Instant>,
    /// Whether the newest recording produced any text.
    got_text: bool,
    /// An AI command being collected: (recording, text so far).
    ai: Option<(u64, String)>,
    /// Audio files to transcribe (voice messages, B-116): callback per job number.
    files: std::collections::HashMap<u64, FileDone>,
    file_seq: u64,
}

type FileDone = Box<dyn FnOnce(&mut App, Result<String, String>)>;

struct Job {
    wav: Vec<u8>,
    endpoint: String,
    model: String,
    language: String,
    dest: Dest,
    audio_ms: u64,
    kind: Kind,
    rec: u64,
    /// Start sample of the part (previews are matched against the current part).
    part_start: usize,
    /// An audio file the worker converts first (Kind::File).
    src: Option<std::path::PathBuf>,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind {
    /// A part to type; `last`: the recording has ended with it.
    Part { last: bool },
    Preview,
    /// A whole audio file (a voice message); `rec` is the key of its callback.
    File,
}

struct Done {
    job: Job,
    server_ms: u64,
    res: Result<String, String>,
}

/// How long the running recording has gone (None: not recording), and recognitions in flight.
pub fn recording(app: &App) -> (Option<std::time::Duration>, u32) {
    let s = &app.core.dictate;
    (s.rec.as_ref().map(|r| r.started.elapsed()), s.busy)
}

pub fn state_json(app: &App) -> Json {
    let s = &app.core.dictate;
    json!({
        "enabled": app.core.config.dictation.enabled,
        "recording": s.rec.as_ref().map(|r| json!({
            "mode": format!("{:?}", r.mode).to_lowercase(),
            "ms": r.started.elapsed().as_millis() as u64,
            "dest": r.dest.label(),
            "level_db": r.buf.borrow().level_db,
            "speech_ms": r.buf.borrow().voiced as u64 * 1000 / RATE as u64,
            "parts": r.parts,
        })),
        "live": live_text(app),
        "waiting": s.out.len(),
        "busy": s.busy,
        "last": s.last.as_ref().map(|l| json!({ "text": l.text, "dest": l.dest.label() })),
        "timing": s.timing.map(|(a, t)| json!({ "audio_ms": a, "server_ms": t })),
        "error": s.error,
    })
}

impl State {
    /// Timings of the last part: audio ms, server ms.
    pub fn timing(&self) -> Option<(u64, u64)> {
        self.timing
    }
}

/// Action state: nothing (the text never goes back to the caller; `luneo introspect` shows it).
pub fn state_json_empty() -> Json {
    Json::Null
}

pub fn is_recording(app: &App) -> bool {
    app.core.dictate.rec.is_some()
}

/// The panel's microphone: None with dictation off, else whether it records into the panel.
pub fn mic(app: &App) -> Option<bool> {
    if crate::palette::secret_open(app) {
        return None;
    }
    app.core.config.dictation.enabled.then(|| app.core.dictate.rec.as_ref().is_some_and(|r| r.dest == Dest::Panel))
}

/// The panel's microphone was clicked: stop a running dictation, else dictate into the panel
/// until a pause.
pub fn mic_toggle(app: &mut App) {
    if is_recording(app) {
        stop(app);
    } else if let Err(e) = start(app, None, false) {
        crate::setup::note(app, &e, true);
    }
}

/// The microphone in an open panel follows the recording.
fn refresh_card(app: &mut App) {
    if crate::card::is_open(app) {
        crate::card::refresh(app);
    }
}

/// Starts recording. `hold`: keysym of the held key (push-to-talk). `ai`: the text becomes an AI
/// request (the panel stays closed; progress and answer in the OSD). Pressing again while a
/// tapped dictation runs stops it.
pub fn start(app: &mut App, hold: Option<String>, ai: bool) -> Result<String, String> {
    let cfg = app.core.config.dictation.clone();
    if !cfg.enabled {
        return Err("dictation is off ([dictation] enabled)".into());
    }
    if app.core.voicenote.rec.is_some() {
        return Err("a voice message is being recorded".into());
    }
    if let Some(r) = &app.core.dictate.rec {
        if r.mode == Mode::UntilSilence {
            stop(app);
            return Ok("dictation stopped".into());
        }
        return Ok("already recording".into());
    }
    if let Err(e) = reachable(&cfg.endpoint) {
        let msg = format!("Speech recognition is not running ({e}); see luneo doctor");
        fail(app, &msg);
        return Err(msg);
    }
    let dest = if ai { Dest::Ai } else { dest_now(app) };
    if dest == Dest::Panel && crate::palette::secret_open(app) {
        return Err("no dictation into a password field".into());
    }
    let buf = Rc::new(RefCell::new(Buf {
        threshold_db: cfg.speech_dbfs,
        margin_db: cfg.speech_margin_db,
        level_db: -120.0,
        ..Buf::default()
    }));
    let (stream, listener) = match std::env::var("LUNEO_DICTATE_FILE") {
        // Test hook: the WAV file stands in for the microphone (fed at stop).
        Ok(_) => (None, None),
        Err(_) => {
            let b = buf.clone();
            let (s, l) = capture(app, "luneo-dictation", "luneo dictation", move |pcm| b.borrow_mut().push(pcm))?;
            (Some(s), Some(l))
        }
    };
    let mode = if hold.is_some() { Mode::Hold } else { Mode::UntilSilence };
    let s = &mut app.core.dictate;
    s.error = None;
    s.seq += 1;
    s.text.clear();
    s.preview = None;
    s.got_text = false;
    s.ai = None;
    let id = s.seq;
    s.rec = Some(Rec {
        _stream: stream,
        _listener: listener,
        buf,
        started: Instant::now(),
        mode,
        hold,
        key_bind: None,
        dest,
        tick: None,
        shown: 0,
        id,
        part_start: 0,
        part_voiced: 0,
        parts: 0,
        fed: 0,
        shown_text: String::new(),
    });
    show(app, if ai { "Speak your command" } else { "Recording" }, Some(0));
    schedule_tick(app);
    refresh_card(app);
    crate::state::touch(app);
    Ok(format!("recording ({})", if mode == Mode::Hold { "hold" } else { "until a pause" }))
}

/// Stops recording and sends the clip for recognition (if it holds speech).
pub fn stop(app: &mut App) -> String {
    let Some(mut rec) = app.core.dictate.rec.take() else { return "not recording".into() };
    crate::state::touch(app);
    refresh_card(app);
    if let Some(t) = rec.tick.take() {
        app.handle().remove(t);
    }
    drop(rec._listener.take());
    if let Some(s) = rec._stream.take() {
        let _ = s.disconnect();
    }
    if std::env::var_os("LUNEO_DICTATE_FILE").is_some()
        && let Err(e) = feed_test_file(&mut rec, None)
    {
        fail(app, &e);
        return "test file unreadable".into();
    }
    let cfg = app.core.config.dictation.clone();
    let b = rec.buf.borrow();
    eprintln!(
        "luneod: dictation: {} ms recorded, {} ms speech, noise floor {:.0} dBFS, {} parts before the end",
        b.pcm.len() as u64 * 1000 / RATE as u64,
        b.voiced as u64 * 1000 / RATE as u64,
        b.floor_db.unwrap_or(-120.0),
        rec.parts
    );
    let audio_ms = b.pcm.len() as u64 * 1000 / RATE as u64;
    let part_ms = (b.pcm.len() - rec.part_start) as u64 * 1000 / RATE as u64;
    let speech_ms = (b.voiced - rec.part_voiced) as u64 * 1000 / RATE as u64;
    if speech_ms < cfg.min_speech_ms as u64 {
        drop(b);
        if rec.parts == 0 {
            show(app, if audio_ms < 400 { "Too short" } else { "No speech heard" }, None);
            return format!("dropped: {speech_ms} ms of speech in {audio_ms} ms");
        }
        // The rest after the last part was silence: the parts carry the text.
        let s = &mut app.core.dictate;
        if s.busy == 0 && s.out.is_empty() {
            app.hide_osd();
        } else {
            show_text(app);
        }
        send_when_done(app);
        return format!("{} parts, the rest held no speech", rec.parts);
    }
    let part = Part {
        rec: rec.id,
        start: rec.part_start,
        last_voice: b.last_voice,
        wav: wav(&b.pcm[rec.part_start..]),
        audio_ms: part_ms,
        dest: rec.dest.clone(),
        last: true,
    };
    drop(b);
    if let Err(e) = submit_part(app, part) {
        fail(app, &e);
        return e;
    }
    show_text(app);
    format!("transcribing {part_ms} ms ({speech_ms} ms speech), {} parts before", rec.parts)
}

fn job(app: &App, wav: Vec<u8>, rec: &Rec, audio_ms: u64, kind: Kind) -> Job {
    let cfg = &app.core.config.dictation;
    Job {
        wav,
        endpoint: cfg.endpoint.clone(),
        model: cfg.model.clone(),
        language: language(app),
        dest: rec.dest.clone(),
        audio_ms,
        kind,
        rec: rec.id,
        part_start: rec.part_start,
        src: None,
    }
}

/// Test hook: feeds the WAV file as if spoken, up to `upto` (time since the start; None: all).
fn feed_test_file(rec: &mut Rec, upto: Option<Duration>) -> Result<(), String> {
    let path = std::env::var("LUNEO_DICTATE_FILE").map_err(|e| e.to_string())?;
    let pcm = std::fs::read(&path).map_err(|e| e.to_string()).and_then(|b| wav_samples(&b)).map_err(|e| format!("test file {path}: {e}"))?;
    // Past its end the file is followed by silence (so a pause can end the dictation).
    let end = upto.map_or(pcm.len(), |d| d.as_millis() as usize * RATE as usize / 1000);
    if end > rec.fed {
        let mut chunk: Vec<i16> = pcm.get(rec.fed.min(pcm.len())..end.min(pcm.len())).unwrap_or_default().to_vec();
        chunk.resize(end - rec.fed, 0);
        rec.buf.borrow_mut().push_all(&chunk);
        rec.fed = end;
    }
    Ok(())
}

/// Drops the recording without recognition.
pub fn cancel(app: &mut App) -> String {
    let Some(mut rec) = app.core.dictate.rec.take() else { return "not recording".into() };
    crate::state::touch(app);
    refresh_card(app);
    if let Some(t) = rec.tick.take() {
        app.handle().remove(t);
    }
    app.core.dictate.preview = None;
    app.hide_osd();
    "dictation cancelled".into()
}

/// Types the last dictated text again where the focus is now.
pub fn paste_last(app: &mut App) -> Result<String, String> {
    let l = app.core.dictate.last.clone().ok_or("nothing dictated yet")?;
    let dest = dest_now(app);
    app.core.dictate.out.push_back((dest, l.text.clone(), None));
    flush(app);
    Ok(format!("typed again: {}", l.text))
}

/// Removes the last dictated text with Backspace, if its place still has the focus.
pub fn undo_last(app: &mut App) -> Result<String, String> {
    let l = app.core.dictate.last.clone().ok_or("nothing dictated yet")?;
    let now = dest_now(app);
    if now != l.dest {
        return Err("the last dictation went elsewhere; focus that place first".into());
    }
    let n = l.typed.chars().count();
    match &l.dest {
        Dest::Panel => crate::palette::delete_before_cursor(app, n),
        _ => {
            when_mods_released(app, move |app| {
                if let Err(e) = crate::capture::control::press_focused(app, "BackSpace", n) {
                    fail(app, &e);
                }
            });
        }
    }
    app.core.dictate.last = None;
    Ok(format!("removed {n} characters"))
}

// ---------------------------------------------------------------------------------------------
// Recording

/// A microphone stream on luneod's PipeWire connection (16 kHz mono S16), each chunk handed to `on_pcm`;
/// it records until dropped. Dictation and voice notes use it.
pub(crate) fn capture(
    app: &mut App,
    node: &str,
    name: &str,
    mut on_pcm: impl FnMut(&[i16]) + 'static,
) -> Result<(pw::stream::StreamRc, pw::stream::StreamListener<()>), String> {
    let audio = app.core.audio.as_ref().ok_or("no PipeWire connection")?;
    let e = |e: pw::Error| format!("pipewire: {e}");
    let props = properties! {
        *pw::keys::MEDIA_TYPE => "Audio",
        *pw::keys::MEDIA_CATEGORY => "Capture",
        *pw::keys::NODE_NAME => node,
        *pw::keys::APP_NAME => name,
    };
    let stream = pw::stream::StreamRc::new(audio.core().clone(), name, props).map_err(e)?;
    let listener = stream
        .add_local_listener_with_user_data(())
        .process(move |stream, _| {
            let Some(mut buffer) = stream.dequeue_buffer() else { return };
            let datas = buffer.datas_mut();
            let Some(d) = datas.first_mut() else { return };
            let size = d.chunk().size() as usize;
            let Some(bytes) = d.data() else { return };
            let bytes = &bytes[..size.min(bytes.len())];
            let pcm: Vec<i16> = bytes.chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect();
            on_pcm(&pcm);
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
    Ok((stream, listener))
}

impl Buf {
    fn push_all(&mut self, pcm: &[i16]) {
        for c in pcm.chunks(RATE as usize / 50) {
            self.push(c);
        }
    }
}

fn schedule_tick(app: &mut App) {
    let t = app
        .handle()
        .insert_source(Timer::from_duration(TICK), |_, _, app: &mut App| {
            if let Some(r) = app.core.dictate.rec.as_mut() {
                r.tick = None;
            }
            tick(app);
            TimeoutAction::Drop
        })
        .ok();
    if let Some(r) = app.core.dictate.rec.as_mut() {
        r.tick = t;
    }
}

fn tick(app: &mut App) {
    let cfg = app.core.config.dictation.clone();
    if std::env::var_os("LUNEO_DICTATE_FILE").is_some()
        && let Some(r) = app.core.dictate.rec.as_mut()
    {
        let el = r.started.elapsed();
        if let Err(e) = feed_test_file(r, Some(el)) {
            cancel(app);
            fail(app, &e);
            return;
        }
    }
    let Some(r) = app.core.dictate.rec.as_ref() else { return };
    let elapsed = r.started.elapsed();
    let (mode, hold) = (r.mode, r.hold.clone());
    let (level, len, last_voice, voiced) = {
        let b = r.buf.borrow();
        (b.level_db, b.pcm.len(), b.last_voice, b.voiced)
    };
    let key_bind = app.core.dictate.rec.as_ref().and_then(|r| r.key_bind.clone()).filter(|_| mode == Mode::Hold);
    let over_max = elapsed >= Duration::from_secs(cfg.max_s.max(1) as u64);
    if let Some(k) = &key_bind
        && let Some(why) = hold_lost(over_max, crate::lock::is_locked(app), crate::wmc::on(app), crate::wmc::has_dictation_bind(app, &k.sig))
    {
        discard(app, why);
        return;
    }
    if over_max {
        stop(app);
        return;
    }
    if mode == Mode::Hold
        && key_bind.is_none()
        && let Some(key) = hold
        && !key_down(app, &key)
        && key_up(app, elapsed, &cfg)
    {
        return;
    }
    let mode = app.core.dictate.rec.as_ref().map_or(mode, |r| r.mode);
    if mode == Mode::UntilSilence && voiced > 0 && (len - last_voice) as u64 * 1000 / RATE as u64 >= cfg.silence_ms as u64 {
        stop(app);
        return;
    }
    cut_part(app, &cfg);
    preview(app, &cfg);
    // Level bar: -60 dBFS … -10 dBFS.
    let v = (((level + 60.0) / 50.0).clamp(0.0, 1.0) * 100.0) as u8;
    let ai = app.core.dictate.rec.as_ref().is_some_and(|r| r.dest == Dest::Ai);
    let label = live_text(app).unwrap_or_else(|| {
        if ai {
            "Speak your command"
        } else if mode == Mode::Hold {
            "Recording"
        } else {
            "Recording (auto)"
        }
        .into()
    });
    let redraw = app.core.dictate.rec.as_ref().is_some_and(|r| r.shown.abs_diff(v) >= 4 || r.shown_text != label);
    if redraw && let Some(r) = app.core.dictate.rec.as_mut() {
        r.shown = v;
        r.shown_text = label.clone();
    }
    // The OSD lingers 1.5 s: a show every second keeps it while nothing moves.
    if redraw || elapsed.as_millis() % 1000 < TICK.as_millis() {
        let v = app.core.dictate.rec.as_ref().map_or(0, |r| r.shown);
        show(app, &label, Some(v));
    }
    schedule_tick(app);
}

/// What the held key going up after `held` does.
#[derive(Clone, Copy, PartialEq, Debug)]
enum KeyUp {
    /// A tap (`[dictation] tap`): dictates until a pause.
    UntilSilence,
    /// A tap without `tap`: push-to-talk records nothing.
    Cancel,
    /// Held: the recording ends and goes to recognition.
    Stop,
}

fn key_up_kind(held: Duration, cfg: &crate::config::DictationCfg) -> KeyUp {
    match (held < Duration::from_millis(cfg.tap_ms as u64), cfg.tap) {
        (false, _) => KeyUp::Stop,
        (true, true) => KeyUp::UntilSilence,
        (true, false) => KeyUp::Cancel,
    }
}

/// The held key went up after `held`. True when the recording ended.
fn key_up(app: &mut App, held: Duration, cfg: &crate::config::DictationCfg) -> bool {
    match key_up_kind(held, cfg) {
        KeyUp::UntilSilence => {
            if let Some(r) = app.core.dictate.rec.as_mut() {
                r.mode = Mode::UntilSilence;
            }
            false
        }
        KeyUp::Cancel => {
            cancel(app);
            show(app, "Hold the key while you speak", None);
            true
        }
        KeyUp::Stop => {
            stop(app);
            true
        }
    }
}

/// The newest recording's number (taken before a bind's press runs dictate.start).
pub fn seq(app: &App) -> u64 {
    app.core.dictate.seq
}

/// luneo-wm (v5): the recording that bind `key` just started hears its key going up as an event
/// (`key_released` with its id); the tick no longer asks for it. Only when this press started it
/// (`seq_before`: `seq()` before the press) and it has no key yet. False otherwise.
pub fn hold_by_event(app: &mut App, seq_before: u64, key: HoldKey) -> bool {
    match app.core.dictate.rec.as_mut() {
        Some(r) if takes_hold(seq_before, r.id, r.mode, r.key_bind.as_ref()) => {
            r.key_bind = Some(key);
            true
        }
        _ => false,
    }
}

/// A press takes the recording's key: it started this recording (a newer number than before the
/// press), the recording is held and no key holds it yet (never overwritten).
fn takes_hold(seq_before: u64, rec: u64, mode: Mode, key: Option<&HoldKey>) -> bool {
    rec > seq_before && mode == Mode::Hold && key.is_none()
}

/// Whether bind `id`'s release ends the recording: a held one started by that very bind.
fn release_matches(mode: Mode, key_bind: Option<&HoldKey>, id: u32) -> bool {
    mode == Mode::Hold && key_bind.is_some_and(|k| k.id == id)
}

/// After luneo-wm's binds were synced again: a held recording whose bind (keys and command) is
/// gone is discarded at once. Its release still comes with the press's id.
pub fn binds_synced(app: &mut App) {
    let Some(sig) = app.core.dictate.rec.as_ref().filter(|r| r.mode == Mode::Hold).and_then(|r| r.key_bind.as_ref()).map(|k| k.sig.clone()) else {
        return;
    };
    if !crate::wmc::has_dictation_bind(app, &sig) {
        discard(app, "its key binding changed");
    }
}

/// Why a recording held by event must end without its release: it reached `max_s`, the session
/// locked, luneo-wm went away, or its bind is no longer a dictation bind (a re-sync dropped or
/// changed it). The release would never come or can't be trusted, so nothing is transcribed.
fn hold_lost(over_max: bool, locked: bool, wm: bool, bind_ok: bool) -> Option<&'static str> {
    if over_max {
        Some("the key was held longer than [dictation] max_s")
    } else if locked {
        Some("the session locked")
    } else if !wm {
        Some("luneo-wm went away")
    } else if !bind_ok {
        Some("its key binding changed")
    } else {
        None
    }
}

/// Ends a held recording that lost its release: cancelled, and parts already sent are thrown
/// away when they come back (nothing is typed).
fn discard(app: &mut App, why: &str) {
    let Some(id) = app.core.dictate.rec.as_ref().map(|r| r.id) else { return };
    eprintln!("luneod: dictation discarded: {why}");
    cancel(app);
    forget(&mut app.core.dictate, id);
    show(app, "Dictation discarded", None);
}

/// Drops everything recording `id` produced or would still produce: queued texts, the AI
/// command collected from it, its panel send, and parts the server answers later.
fn forget(s: &mut State, id: u64) {
    s.discarded.insert(id);
    s.out.retain(|(_, _, r)| *r != Some(id));
    if s.ai.as_ref().is_some_and(|(r, _)| *r == id) {
        s.ai = None;
    }
    if s.panel_rec == Some(id) {
        s.panel_rec = None;
    }
}

/// luneo-wm's `bind_released` of bind `id`: ends the recording that bind started, tap or hold by
/// how long it was held.
pub fn key_released(app: &mut App, id: u32) {
    let Some(r) = app.core.dictate.rec.as_ref().filter(|r| release_matches(r.mode, r.key_bind.as_ref(), id)) else { return };
    let held = r.started.elapsed();
    let cfg = app.core.config.dictation.clone();
    if !key_up(app, held, &cfg) {
        // A tap that now runs until a pause (stop and cancel refresh on their own).
        refresh_card(app);
        crate::state::touch(app);
    }
}

/// `[dictation] segment_ms`: after a pause inside the speech, send the part so far.
fn cut_part(app: &mut App, cfg: &crate::config::DictationCfg) {
    if cfg.segment_ms == 0 {
        return;
    }
    let Some(r) = app.core.dictate.rec.as_ref() else { return };
    let (len, last_voice, voiced) = {
        let b = r.buf.borrow();
        (b.pcm.len(), b.last_voice, b.voiced)
    };
    let ms = |n: usize| n as u64 * 1000 / RATE as u64;
    if last_voice <= r.part_start
        || ms(voiced - r.part_voiced) < cfg.min_speech_ms as u64
        || ms(len - last_voice) < cfg.segment_ms as u64
    {
        return;
    }
    let part = Part {
        rec: r.id,
        start: r.part_start,
        last_voice,
        wav: wav(&r.buf.borrow().pcm[r.part_start..len]),
        audio_ms: ms(len - r.part_start),
        dest: r.dest.clone(),
        last: false,
    };
    if let Err(e) = submit_part(app, part) {
        fail(app, &e);
        return;
    }
    if let Some(r) = app.core.dictate.rec.as_mut() {
        r.part_start = len - (PART_LEAD_MS * RATE as usize / 1000).min(len - last_voice);
        r.part_voiced = voiced;
        r.parts += 1;
    }
}

struct Part {
    rec: u64,
    start: usize,
    /// Sample where speech was last heard (a preview must reach past it).
    last_voice: usize,
    wav: Vec<u8>,
    audio_ms: u64,
    dest: Dest,
    last: bool,
}

/// Recognises a finished part. A preview that already covers its speech (sent once the pause
/// began) stands in for it: its text is used at once, or when it returns; otherwise the part
/// goes to the server.
fn submit_part(app: &mut App, p: Part) -> Result<(), String> {
    let covers = |l: usize| l >= p.last_voice + CLOSE_MS * RATE as usize / 1000;
    let s = &mut app.core.dictate;
    s.busy += 1;
    let done_preview = s.preview.as_ref().filter(|(rec, st, l, _)| *rec == p.rec && *st == p.start && covers(*l));
    if let Some((_, _, _, text)) = done_preview {
        let text = text.clone();
        s.preview = None;
        part_done(app, p.dest, p.rec, p.last, p.audio_ms, 0, Ok(text));
        return Ok(());
    }
    s.preview = None;
    if s.preview_busy && s.preview_len.is_some_and(|(rec, st, l)| rec == p.rec && st == p.start && covers(l)) {
        s.promote = Some((p.rec, p.start, p.last));
        return Ok(());
    }
    let cfg = &app.core.config.dictation;
    let job = Job {
        wav: p.wav,
        endpoint: cfg.endpoint.clone(),
        model: cfg.model.clone(),
        language: language(app),
        dest: p.dest,
        audio_ms: p.audio_ms,
        kind: Kind::Part { last: p.last },
        rec: p.rec,
        part_start: p.start,
        src: None,
    };
    send(app, job).inspect_err(|_| app.core.dictate.busy -= 1)
}

/// `[dictation] preview`: recognise the current part again (one request at a time, never
/// while a part waits for its text).
fn preview(app: &mut App, cfg: &crate::config::DictationCfg) {
    let s = &app.core.dictate;
    if !cfg.preview || s.busy > 0 || s.preview_busy {
        return;
    }
    let Some(r) = s.rec.as_ref() else { return };
    let (len, last_voice, voiced) = {
        let b = r.buf.borrow();
        (b.pcm.len(), b.last_voice, b.voiced)
    };
    let ms = |n: usize| n as u64 * 1000 / RATE as u64;
    let close = CLOSE_MS * RATE as usize / 1000;
    // Nothing new since the last preview of this part (it already reaches into the pause): no request.
    let fresh = s.preview_len.is_none_or(|(rec, start, l)| rec != r.id || start != r.part_start || l < last_voice + close);
    // Every PREVIEW_EVERY while speaking, and at once when a pause begins (that one can stand in
    // for the part: `submit_part`).
    let due = s.preview_at.is_none_or(|t| t.elapsed() >= PREVIEW_EVERY) || len - last_voice >= close;
    if !due || !fresh || last_voice <= r.part_start || ms(voiced - r.part_voiced) < cfg.min_speech_ms as u64 {
        return;
    }
    let wav = wav(&r.buf.borrow().pcm[r.part_start..len]);
    let job = job(app, wav, r, ms(len - r.part_start), Kind::Preview);
    let (id, start) = (r.id, r.part_start);
    if let Err(e) = send(app, job) {
        eprintln!("luneod: dictation preview: {e}");
        return;
    }
    let s = &mut app.core.dictate;
    s.preview_busy = true;
    s.preview_at = Some(Instant::now());
    s.preview_len = Some((id, start, len));
}

/// The newest recording's words so far (parts recognised, then the preview), if any.
fn live_text(app: &App) -> Option<String> {
    let s = &app.core.dictate;
    let mut words: Vec<&str> = s.text.iter().map(String::as_str).collect();
    if let Some((rec, start, _, t)) = &s.preview
        && s.rec.as_ref().is_some_and(|r| r.id == *rec && r.part_start == *start)
    {
        words.push(t);
    }
    if words.is_empty() { None } else { Some(words.join(" ")) }
}

/// After recording: the text so far with an ellipsis, or "Transcribing…".
fn show_text(app: &mut App) {
    let t = live_text(app).map_or_else(|| "Transcribing…".to_string(), |t| format!("{t} …"));
    show(app, &t, None);
}

/// Whether Hyprland reports `keysym` as held (an eval that fails on purpose while it is).
fn key_down(app: &App, keysym: &str) -> bool {
    let Some(h) = app.core.hypr.as_ref() else { return false };
    let lua = format!("if hl.is_key_down({}) then error(\"luneo-key-down\") end", crate::hypr::lua_str(keysym));
    h.request(&format!("eval {lua}")).is_ok_and(|r| r.contains("luneo-key-down"))
}

const MODIFIERS: [&str; 8] = ["Super_L", "Super_R", "Control_L", "Control_R", "Alt_L", "Alt_R", "Shift_L", "Shift_R"];

fn mods_held(app: &App) -> bool {
    let Some(h) = app.core.hypr.as_ref() else { return false };
    let cond: Vec<String> = MODIFIERS.iter().map(|m| format!("hl.is_key_down(\"{m}\")")).collect();
    let lua = format!("if {} then error(\"luneo-key-down\") end", cond.join(" or "));
    h.request(&format!("eval {lua}")).is_ok_and(|r| r.contains("luneo-key-down"))
}

/// Runs `f` once no modifier is held (typed keys would otherwise trigger the user's binds).
fn when_mods_released(app: &mut App, f: impl FnOnce(&mut App) + 'static) {
    fn poll(app: &mut App, until: Instant, f: Box<dyn FnOnce(&mut App)>) {
        if !mods_held(app) || Instant::now() >= until {
            return f(app);
        }
        crate::capture::control::later(app, Duration::from_millis(40), move |app| poll(app, until, f));
    }
    poll(app, Instant::now() + MODS_WAIT_MAX, Box::new(f));
}

// ---------------------------------------------------------------------------------------------
// Recognition

/// `[dictation] warm`: once the server answers, send it half a second of silence in the
/// background (its first recognition is ~1 s slower). The answer is thrown away.
pub fn warm(app: &mut App) {
    let cfg = &app.core.config.dictation;
    if !cfg.enabled || !cfg.warm {
        return;
    }
    let job = Job {
        wav: wav(&vec![0i16; RATE as usize / 2]),
        endpoint: cfg.endpoint.clone(),
        model: cfg.model.clone(),
        language: language(app),
        dest: Dest::Panel,
        audio_ms: 500,
        kind: Kind::Preview,
        rec: 0,
        part_start: 0,
        src: None,
    };
    let spawned = std::thread::Builder::new().name("luneo-dictate-warm".into()).spawn(move || {
        let until = Instant::now() + WARM_WAIT;
        while let Err(e) = reachable(&job.endpoint) {
            if Instant::now() >= until {
                eprintln!("luneod: dictation: no warm-up, server not reachable ({e})");
                return;
            }
            std::thread::sleep(Duration::from_secs(1));
        }
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(60)))
            .user_agent(concat!("luneo/", env!("CARGO_PKG_VERSION")))
            .build()
            .into();
        let t = Instant::now();
        match transcribe(&agent, &job) {
            Ok(_) => eprintln!("luneod: dictation: server warmed up in {} ms", t.elapsed().as_millis()),
            Err(e) => eprintln!("luneod: dictation: warm-up failed: {e}"),
        }
    });
    if let Err(e) = spawned {
        eprintln!("luneod: dictation warm-up thread: {e}");
    }
}

/// One worker thread sends parts and previews in order, one request at a time: FastFlowLM
/// handles overlapping requests badly (two at once took 9–10 s instead of ~1 s each).
fn send(app: &mut App, job: Job) -> Result<(), String> {
    if app.core.dictate.worker.is_none() {
        let (done_tx, done_rx) = calloop::channel::channel::<Done>();
        let (tx, rx) = mpsc::channel::<Job>();
        app.handle()
            .insert_source(done_rx, |ev, _, app: &mut App| {
                if let calloop::channel::Event::Msg(d) = ev {
                    done(app, d);
                }
            })
            .map_err(|e| format!("dictation source: {e}"))?;
        std::thread::Builder::new()
            .name("luneo-dictate".into())
            .spawn(move || {
                let agent: ureq::Agent = ureq::Agent::config_builder()
                    .timeout_global(Some(Duration::from_secs(60)))
                    .user_agent(concat!("luneo/", env!("CARGO_PKG_VERSION")))
                    .build()
                    .into();
                while let Ok(job) = rx.recv() {
                    let t = Instant::now();
                    let res = match job.src.as_deref().map(to_wav) {
                        Some(Err(e)) => Err(e),
                        Some(Ok(wav)) => transcribe(&agent, &Job { wav, ..job.clone_meta() }),
                        None => transcribe(&agent, &job),
                    };
                    if done_tx.send(Done { job, server_ms: t.elapsed().as_millis() as u64, res }).is_err() {
                        break;
                    }
                }
            })
            .map_err(|e| format!("dictation thread: {e}"))?;
        app.core.dictate.worker = Some(tx);
    }
    app.core.dictate.worker.as_ref().ok_or("no worker")?.send(job).map_err(|_| "dictation worker gone".to_string())
}

impl Job {
    /// The job without its audio (a converted file gets new samples).
    fn clone_meta(&self) -> Job {
        Job {
            wav: Vec::new(),
            endpoint: self.endpoint.clone(),
            model: self.model.clone(),
            language: self.language.clone(),
            dest: self.dest.clone(),
            audio_ms: self.audio_ms,
            kind: self.kind,
            rec: self.rec,
            part_start: self.part_start,
            src: None,
        }
    }
}

/// Converts an audio file (a voice message: Ogg/Opus) to 16 kHz mono WAV with ffmpeg.
fn to_wav(src: &std::path::Path) -> Result<Vec<u8>, String> {
    use std::os::unix::process::CommandExt;
    let mut cmd = crate::spawn::command("ffmpeg");
    cmd.args(["-nostdin", "-v", "error", "-i"]).arg(src).args(["-ac", "1", "-ar", "16000", "-f", "wav", "-"]);
    cmd.stdin(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    // SAFETY: only async-signal-safe calls between fork and exec (the thread inherited luneod's mask).
    unsafe {
        cmd.pre_exec(|| {
            let mut set: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut set);
            libc::pthread_sigmask(libc::SIG_SETMASK, &set, std::ptr::null_mut());
            Ok(())
        });
    }
    let out = cmd.output().map_err(|e| format!("ffmpeg: {e}"))?;
    if !out.status.success() || out.stdout.len() < 64 {
        return Err("ffmpeg could not read the audio".into());
    }
    Ok(out.stdout)
}

/// Transcribes an audio file through the dictation service, in the same queue as dictation (one request
/// at a time). The language is detected by the server.
pub fn transcribe_file(app: &mut App, path: std::path::PathBuf, done: impl FnOnce(&mut App, Result<String, String>) + 'static) -> Result<(), String> {
    let c = &app.core.config.dictation;
    let s = &mut app.core.dictate;
    s.file_seq += 1;
    let key = s.file_seq;
    let job = Job {
        wav: Vec::new(),
        endpoint: c.endpoint.clone(),
        model: c.model.clone(),
        language: String::new(),
        dest: Dest::Focused,
        audio_ms: 0,
        kind: Kind::File,
        rec: key,
        part_start: 0,
        src: Some(path),
    };
    s.files.insert(key, Box::new(done));
    send(app, job).inspect_err(|_| {
        app.core.dictate.files.remove(&key);
    })
}

fn transcribe(agent: &ureq::Agent, j: &Job) -> Result<String, String> {
    let boundary = format!("luneo{:016x}", j.wav.len() as u64 ^ 0x5eed_1e55_0000_0000);
    let body = multipart(&boundary, &j.wav, &j.model, &j.language);
    let mut resp = agent
        .post(&j.endpoint)
        .header("Content-Type", &format!("multipart/form-data; boundary={boundary}"))
        .send(&body[..])
        .map_err(|e| e.to_string())?;
    let mut text = String::new();
    resp.body_mut().as_reader().take(1 << 20).read_to_string(&mut text).map_err(|e| e.to_string())?;
    let v: Json = serde_json::from_str(&text).map_err(|e| format!("bad answer: {e}"))?;
    v["text"].as_str().map(str::to_string).ok_or_else(|| format!("answer without text: {}", text.chars().take(200).collect::<String>()))
}

fn done(app: &mut App, d: Done) {
    let Done { job, server_ms, res } = d;
    if job.kind == Kind::File {
        if let Some(f) = app.core.dictate.files.remove(&job.rec) {
            let res = res.map(|t| clean(&t, &app.core.config.dictation.replace).unwrap_or_default());
            f(app, res);
        }
        return;
    }
    if job.kind == Kind::Preview {
        let s = &mut app.core.dictate;
        s.preview_busy = false;
        if let Some((rec, st, last)) = s.promote
            && rec == job.rec
            && st == job.part_start
        {
            s.promote = None;
            part_done(app, job.dest, job.rec, last, job.audio_ms, server_ms, res);
            return;
        }
        let current = s.rec.as_ref().is_some_and(|r| r.id == job.rec && r.part_start == job.part_start);
        let covered = s.preview_len.map_or(0, |p| p.2);
        if current
            && let Ok(t) = res
            && let Some(t) = clean(&t, &app.core.config.dictation.replace)
        {
            app.core.dictate.preview = Some((job.rec, job.part_start, covered, t));
        }
        return;
    }
    let Kind::Part { last } = job.kind else { return };
    part_done(app, job.dest, job.rec, last, job.audio_ms, server_ms, res);
}

fn part_done(app: &mut App, dest: Dest, rec: u64, last: bool, audio_ms: u64, server_ms: u64, res: Result<String, String>) {
    let s = &mut app.core.dictate;
    s.busy = s.busy.saturating_sub(1);
    s.timing = Some((audio_ms, server_ms));
    eprintln!("luneod: dictation: {audio_ms} ms audio recognised in {server_ms} ms");
    let dropped = s.discarded.contains(&rec);
    if s.busy == 0 && s.promote.is_none() {
        // No answer outstanding: nothing more can come for a discarded recording.
        s.discarded.clear();
    }
    if dropped {
        return;
    }
    let newest = rec == s.seq;
    let text = match res {
        Ok(t) => clean(&t, &app.core.config.dictation.replace),
        Err(e) => {
            fail(app, &format!("Speech recognition failed: {e}"));
            return;
        }
    };
    match text {
        Some(text) => {
            if newest {
                let s = &mut app.core.dictate;
                s.got_text = true;
                s.text.push(text.clone());
            }
            app.core.dictate.out.push_back((dest, text, Some(rec)));
            if !is_recording(app) && app.core.dictate.busy == 0 {
                app.hide_osd();
            }
            flush(app);
        }
        None if last && newest && !app.core.dictate.got_text => show(app, "No speech recognised", None),
        None => {
            if !is_recording(app) && app.core.dictate.busy == 0 {
                app.hide_osd();
            }
            send_when_done(app);
        }
    }
}

/// Types the waiting texts in order. Keys wait while a modifier is held (they would trigger the
/// user's binds): as long as a recording runs (push-to-talk holds Super), afterwards at most
/// `MODS_WAIT_MAX`.
fn flush(app: &mut App) {
    if app.core.dictate.flushing {
        return;
    }
    app.core.dictate.flushing = true;
    flush_step(app);
}

fn flush_step(app: &mut App) {
    while let Some((dest, _, _)) = app.core.dictate.out.front() {
        // A part waiting for luneo-wm's focus goes first; type_when_focused resumes here.
        if app.core.dictate.focus_pending {
            return;
        }
        let keys = !(*dest == Dest::Panel && crate::card::is_open(app)) && *dest != Dest::Ai;
        if keys && mods_held(app) {
            let wait = if is_recording(app) {
                true
            } else {
                let until = *app.core.dictate.flush_deadline.get_or_insert_with(|| Instant::now() + MODS_WAIT_MAX);
                Instant::now() < until
            };
            if wait {
                if app.core.dictate.mods_wait.is_none() {
                    app.core.dictate.mods_wait = Some(Instant::now());
                    eprintln!("luneod: dictation: text waits until the modifier keys are released");
                }
                crate::capture::control::later(app, Duration::from_millis(40), flush_step);
                return;
            }
        }
        app.core.dictate.flush_deadline = None;
        if let Some(t) = app.core.dictate.mods_wait.take() {
            eprintln!("luneod: dictation: modifiers released after {} ms", t.elapsed().as_millis());
        }
        let Some((dest, text, rec)) = app.core.dictate.out.pop_front() else { break };
        deliver(app, dest, text, rec);
    }
    app.core.dictate.flushing = false;
    send_when_done(app);
}

/// Once a dictation into the panel is complete (recording ended, every part recognised and
/// delivered), sends what it wrote ([dictation] send).
fn send_when_done(app: &mut App) {
    let s = &app.core.dictate;
    if s.rec.is_some() || s.busy > 0 || !s.out.is_empty() || s.promote.is_some() {
        return;
    }
    if let Some((rec, text)) = app.core.dictate.ai.take()
        && rec == app.core.dictate.seq
    {
        run_ai(app, text);
    }
    let Some(rec) = app.core.dictate.panel_rec.take() else { return };
    if rec != app.core.dictate.seq || !app.core.config.dictation.send || !crate::card::is_open(app) {
        return;
    }
    let what = if crate::ui::reply_send_soon(app) { Some("notification reply in 2 s") } else { crate::palette::dictation_send(app) };
    if let Some(w) = what {
        eprintln!("luneod: dictation: sending the {w}");
    }
}

/// Puts `text` where the dictation started (now: no modifier is held, or it was waited for).
/// `rec`: the recording it came from (remembered for paste again / undo); None: typed again.
fn deliver(app: &mut App, dest: Dest, text: String, rec: Option<u64>) {
    if dest == Dest::Ai {
        // Collected until the recording is complete (`send_when_done` runs it).
        let rec = rec.unwrap_or(0);
        match &mut app.core.dictate.ai {
            Some((r, t)) if *r == rec => {
                t.push(' ');
                t.push_str(&text);
            }
            a => *a = Some((rec, text)),
        }
        return;
    }
    let typed = joined(app.core.dictate.last.as_ref(), &dest, &text);
    let session = matches!(&dest, Dest::Session(pid, _) if app.core.agents.list.iter().any(|s| s.pid == *pid));
    let panel = dest == Dest::Panel && crate::card::is_open(app);
    // luneo-wm: keys are remembered (paste again / undo) only once really typed; Hyprland as before.
    let wm_keys = crate::wmc::on(app) && !session && !panel;
    let done = Typed { rec, text, typed, dest };
    if !wm_keys {
        remember(app, &done);
    }
    eprintln!(
        "luneod: dictation: {} characters to {}{}",
        done.typed.chars().count(),
        done.dest.label(),
        if is_recording(app) { " while recording" } else { "" }
    );
    if panel {
        crate::palette::dictate_into(app, &done.typed);
        app.core.dictate.panel_rec = rec;
        return;
    }
    // luneo-wm: the map or the panel holds the keyboard; keys would land there.
    if wm_keys && (app.core.wm.map || crate::card::is_open(app)) {
        return refused(app, "Not typed: the map or the panel is open");
    }
    let r = match &done.dest {
        Dest::Session(pid, _) if session => crate::agents::send_input(app, *pid, &done.typed, &[], false).map(|_| ()),
        Dest::Window(addr) if !focused_is(app, addr) && window_exists(app, addr) && crate::wmc::on(app) => {
            // luneo-wm: the window gets the focus back; the keys go once luneo-wm says it has it.
            let Some(id) = addr.strip_prefix("0x").and_then(|h| u32::from_str_radix(h, 16).ok()) else { return };
            if let Some(wm) = &app.core.wm.wm {
                wm.focus_window(id);
                app.flush_wayland();
            }
            app.core.dictate.focus_pending = true;
            type_when_focused(app, id, done, Instant::now() + FOCUS_WAIT);
            return;
        }
        Dest::Window(addr) if !focused_is(app, addr) && window_exists(app, addr) => {
            crate::capture::control::window_input(app, addr, &done.typed, &[])
        }
        _ => crate::capture::control::type_focused(app, &done.typed),
    };
    match r {
        Ok(()) if wm_keys => remember(app, &done),
        Ok(()) => {}
        Err(e) if wm_keys => refused(app, &format!("Could not type the dictation: {e}")),
        Err(e) => fail(app, &format!("Could not type the dictation: {e}")),
    }
}

/// A dictation part on its way: what to remember once it is typed.
struct Typed {
    rec: Option<u64>,
    text: String,
    /// What is typed, with a joining space.
    typed: String,
    dest: Dest,
}

/// `text` as typed after the last part: with a joining space when it went to the same place
/// moments ago and didn't end in one.
fn joined(last: Option<&Last>, dest: &Dest, text: &str) -> String {
    let join = last.is_some_and(|l| l.dest == *dest && l.at.elapsed() < JOIN_WITHIN && !l.typed.ends_with(char::is_whitespace));
    if join { format!(" {text}") } else { text.to_string() }
}

/// Remembers a delivered part for paste again / undo (parts of one recording add up).
fn remember(app: &mut App, d: &Typed) {
    remember_in(&mut app.core.dictate.last, d);
}

fn remember_in(l: &mut Option<Last>, d: &Typed) {
    let Some(rec) = d.rec else { return };
    match l {
        // Parts of one recording add up (undo removes the whole dictation).
        Some(l) if l.rec == rec && l.dest == d.dest => {
            l.text = format!("{} {}", l.text, d.text);
            l.typed.push_str(&d.typed);
            l.at = Instant::now();
        }
        _ => *l = Some(Last { rec, text: d.text.clone(), typed: d.typed.clone(), dest: d.dest.clone(), at: Instant::now() }),
    }
}

/// luneo-wm: a part was not typed. `dictate.last` stays: it holds only what really was typed
/// (remember runs after typing), so paste again, undo and the joining space keep working.
fn refused(app: &mut App, msg: &str) {
    fail(app, msg);
}

/// How long dictation waits for luneo-wm to focus the target window.
const FOCUS_WAIT: Duration = Duration::from_millis(500);

/// luneo-wm: types a part once window `id` has the focus (its Focus event), else gives up at
/// `until` without typing (the keys would go elsewhere). Then the parts after it go on.
fn type_when_focused(app: &mut App, id: u32, d: Typed, until: Instant) {
    let done = |app: &mut App| {
        app.core.dictate.focus_pending = false;
        if app.core.dictate.flushing {
            flush_step(app);
        }
    };
    if app.core.wm.map || crate::card::is_open(app) {
        refused(app, "Not typed: the map or the panel is open");
        return done(app);
    }
    if app.core.wm.focus.0 == id {
        match crate::capture::control::type_focused(app, &d.typed) {
            Ok(()) => remember(app, &d),
            Err(e) => refused(app, &format!("Could not type the dictation: {e}")),
        }
        return done(app);
    }
    if Instant::now() >= until || !app.core.wm.windows.iter().any(|w| w.id == id) {
        refused(app, "Not typed: the dictation's window did not get the focus");
        return done(app);
    }
    crate::capture::control::later(app, Duration::from_millis(20), move |app| type_when_focused(app, id, d, until));
}

// ---------------------------------------------------------------------------------------------
// Spoken AI commands

/// Answers up to this many characters (one line) stay in the OSD; longer ones open the panel.
const AI_OSD_MAX: usize = 90;
/// How long an answer stays in the OSD.
const AI_ANSWER_FOR: Duration = Duration::from_secs(4);
/// Progress refresh while the AI works (the OSD lingers 1.5 s).
const AI_POLL: Duration = Duration::from_millis(400);

/// Sends a spoken command to luneo's AI as a new conversation. The panel stays closed unless it
/// was open already, or the AI needs a confirmation or answers at length.
fn run_ai(app: &mut App, text: String) {
    eprintln!("luneod: dictation: AI command ({} characters)", text.chars().count());
    let id = match crate::ai::ask(app, &text, false, false, true) {
        Ok(id) => id,
        Err(e) => {
            fail(app, &format!("AI: {e}"));
            return;
        }
    };
    if crate::palette::is_open(app) {
        crate::palette::open_ai(app);
        app.hide_osd();
        return;
    }
    show(app, &format!("{text} …"), None);
    let turn = app.core.ai.session.as_ref().map_or(0, |s| s.turns.len());
    ai_watch(app, id, turn, text);
}

fn ai_watch(app: &mut App, id: u64, turn: usize, ask: String) {
    // Another dictation or the panel took over: stop showing this one.
    if is_recording(app) || crate::palette::is_open(app) {
        return;
    }
    let Some(s) = app.core.ai.session.as_ref().filter(|s| s.id == id && s.turns.len() == turn) else {
        app.hide_osd();
        return;
    };
    let Some(t) = s.turns.last() else { return };
    if s.pending.is_some() {
        // A confirmation (log out, restart, shut down) is asked in the panel.
        crate::palette::open_ai(app);
        app.hide_osd();
        return;
    }
    if !t.done {
        let label = t.steps.last().map_or_else(|| format!("{ask} …"), |st| format!("{} …", st.effect));
        show(app, &label, None);
        crate::capture::control::later(app, AI_POLL, move |app| ai_watch(app, id, turn, ask));
        return;
    }
    if let Some(e) = t.error.clone() {
        fail(app, &format!("AI: {e}"));
        return;
    }
    let answer = t.answer.trim();
    let answer = if !answer.is_empty() {
        answer.to_string()
    } else {
        t.steps.last().map_or_else(|| "Done".to_string(), |st| st.effect.clone())
    };
    let failed = t.steps.iter().any(|st| !st.ok);
    eprintln!("luneod: dictation: AI command done ({} steps{})", t.steps.len(), if failed { ", some failed" } else { "" });
    if answer.chars().count() > AI_OSD_MAX || answer.contains('\n') {
        crate::palette::open_ai(app);
        app.hide_osd();
        return;
    }
    show_for(app, answer, Instant::now() + AI_ANSWER_FOR);
}

/// Keeps `text` in the OSD until `until`, unless something else takes the OSD.
fn show_for(app: &mut App, text: String, until: Instant) {
    if is_recording(app) || crate::palette::is_open(app) {
        return;
    }
    if app.osd_state.is_some_and(|o| o.kind != OsdKind::Dictate) {
        return;
    }
    show(app, &text, None);
    if let Some(left) = until.checked_duration_since(Instant::now()).filter(|d| *d > crate::osd::LINGER) {
        let next = (left - crate::osd::LINGER).min(Duration::from_secs(1));
        crate::capture::control::later(app, next, move |app| show_for(app, text, until));
    }
}

// ---------------------------------------------------------------------------------------------
// Helpers

fn dest_now(app: &App) -> Dest {
    if crate::card::is_open(app) {
        return Dest::Panel;
    }
    let Some(addr) = crate::wmc::focused_address(app) else {
        return Dest::Focused;
    };
    match app.core.agents.list.iter().find(|s| s.window.as_deref() == Some(addr.as_str())) {
        Some(s) => Dest::Session(s.pid, addr),
        None => Dest::Window(addr),
    }
}

fn focused_is(app: &App, addr: &str) -> bool {
    crate::wmc::focused_address(app).is_some_and(|a| a == addr)
}

fn window_exists(app: &App, addr: &str) -> bool {
    crate::wmc::any_clients(app).iter().any(|c| c.address == addr)
}

fn show(app: &mut App, text: &str, level: Option<u8>) {
    app.osd_text = text.to_string();
    app.show_osd(OsdState { kind: OsdKind::Dictate, value: level.unwrap_or(0), muted: level.is_none() });
}

fn fail(app: &mut App, msg: &str) {
    eprintln!("luneod: dictation: {msg}");
    app.core.dictate.error = Some(msg.to_string());
    show(app, msg, None);
}

/// The language sent to the server: `[dictation] language`, else luneo's language as a code.
pub(crate) fn language(app: &App) -> String {
    let set = app.core.config.dictation.language.trim();
    if !set.is_empty() {
        return set.to_lowercase();
    }
    lang_code(&crate::capture::out::user_lang_code(app))
}

/// Two-letter code from `de`, `de_DE.UTF-8`, `German`/`Deutsch` (empty when unknown).
fn lang_code(v: &str) -> String {
    let l = v.trim().to_lowercase();
    let named = [
        ("deutsch", "de"),
        ("german", "de"),
        ("english", "en"),
        ("englisch", "en"),
        ("français", "fr"),
        ("french", "fr"),
        ("español", "es"),
        ("spanish", "es"),
        ("italiano", "it"),
        ("italian", "it"),
    ];
    if let Some((_, c)) = named.iter().find(|(n, _)| l == *n) {
        return c.to_string();
    }
    let code: String = l.chars().take_while(|c| c.is_ascii_alphabetic()).collect();
    if code.len() == 2 { code } else { String::new() }
}

/// For a local endpoint: is anything listening? (Remote ones are not checked.)
pub(crate) fn reachable(endpoint: &str) -> Result<(), String> {
    let rest = if let Some(r) = endpoint.strip_prefix("http://") {
        r
    } else if endpoint.starts_with("https://") {
        return Ok(());
    } else {
        return Err(format!("endpoint {endpoint:?} is not an http(s) URL"));
    };
    let host_port = rest.split('/').next().unwrap_or("");
    let (host, port) = match host_port.rsplit_once(':') {
        Some((h, p)) => (h, p.parse::<u16>().unwrap_or(80)),
        None => (host_port, 80),
    };
    let ip = match host {
        "127.0.0.1" | "localhost" => std::net::Ipv4Addr::LOCALHOST,
        _ => return Ok(()),
    };
    std::net::TcpStream::connect_timeout(&(ip, port).into(), Duration::from_millis(300))
        .map(|_| ())
        .map_err(|e| format!("{host}:{port}: {e}"))
}

#[cfg(test)]
fn dbfs(pcm: &[i16]) -> f32 {
    let sum: f64 = pcm.iter().map(|&s| (s as f64) * (s as f64)).sum();
    let rms = (sum / pcm.len().max(1) as f64).sqrt() / 32768.0;
    if rms <= 0.0 { -120.0 } else { (20.0 * rms.log10()) as f32 }
}

pub(crate) fn wav(pcm: &[i16]) -> Vec<u8> {
    let data = (pcm.len() * 2) as u32;
    let mut w = Vec::with_capacity(44 + data as usize);
    w.extend_from_slice(b"RIFF");
    w.extend_from_slice(&(36 + data).to_le_bytes());
    w.extend_from_slice(b"WAVEfmt ");
    w.extend_from_slice(&16u32.to_le_bytes());
    w.extend_from_slice(&1u16.to_le_bytes()); // PCM
    w.extend_from_slice(&1u16.to_le_bytes()); // mono
    w.extend_from_slice(&RATE.to_le_bytes());
    w.extend_from_slice(&(RATE * 2).to_le_bytes());
    w.extend_from_slice(&2u16.to_le_bytes());
    w.extend_from_slice(&16u16.to_le_bytes());
    w.extend_from_slice(b"data");
    w.extend_from_slice(&data.to_le_bytes());
    for s in pcm {
        w.extend_from_slice(&s.to_le_bytes());
    }
    w
}

/// Samples of a 16 kHz mono 16-bit WAV (the test hook's file).
pub(crate) fn wav_samples(b: &[u8]) -> Result<Vec<i16>, String> {
    if b.len() < 12 || &b[..4] != b"RIFF" || &b[8..12] != b"WAVE" {
        return Err("not a WAV file".into());
    }
    let mut i = 12;
    let mut fmt_ok = false;
    while i + 8 <= b.len() {
        let id = &b[i..i + 4];
        let len = u32::from_le_bytes([b[i + 4], b[i + 5], b[i + 6], b[i + 7]]) as usize;
        let body = &b[i + 8..(i + 8 + len).min(b.len())];
        if id == b"fmt " && body.len() >= 16 {
            let ch = u16::from_le_bytes([body[2], body[3]]);
            let rate = u32::from_le_bytes([body[4], body[5], body[6], body[7]]);
            let bits = u16::from_le_bytes([body[14], body[15]]);
            if ch != 1 || rate != RATE || bits != 16 {
                return Err(format!("need 16 kHz mono 16-bit, got {rate} Hz, {ch} channels, {bits} bit"));
            }
            fmt_ok = true;
        }
        if id == b"data" {
            if !fmt_ok {
                return Err("data before fmt".into());
            }
            return Ok(body.chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect());
        }
        i += 8 + len + (len & 1);
    }
    Err("no data chunk".into())
}

fn multipart(boundary: &str, wav: &[u8], model: &str, language: &str) -> Vec<u8> {
    let mut b = Vec::with_capacity(wav.len() + 512);
    let field = |b: &mut Vec<u8>, name: &str, value: &str| {
        b.extend_from_slice(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n").as_bytes());
    };
    field(&mut b, "model", model);
    if !language.is_empty() {
        field(&mut b, "language", language);
    }
    field(&mut b, "response_format", "json");
    b.extend_from_slice(
        format!("--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"dictation.wav\"\r\nContent-Type: audio/wav\r\n\r\n")
            .as_bytes(),
    );
    b.extend_from_slice(wav);
    b.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    b
}

/// Phrases Whisper produces on silence or noise (subtitle credits of its training data).
const SILENCE_PHRASES: [&str; 12] = [
    "untertitel im auftrag des zdf",
    "untertitel der amara.org-community",
    "untertitelung des zdf",
    "vielen dank fürs zuschauen",
    "danke fürs zuschauen",
    "bis zum nächsten mal",
    "thank you for watching",
    "thanks for watching",
    "subtitles by the amara.org community",
    "sous-titres réalisés par la communauté d'amara.org",
    "you",
    "untertitel",
];

/// Trims, drops hallucinations and applies the replacements; None: nothing worth typing.
pub fn clean(text: &str, replace: &std::collections::BTreeMap<String, String>) -> Option<String> {
    let t = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if t.is_empty() {
        return None;
    }
    let bare: String = t.to_lowercase().chars().filter(|c| !matches!(c, '.' | '!' | '?' | ',' | '…')).collect();
    let bare = bare.trim();
    if bare.is_empty() || SILENCE_PHRASES.iter().any(|p| bare == *p || (bare.starts_with(p) && p.len() > 12)) {
        return None;
    }
    if looping(&t) {
        return None;
    }
    let mut out = t;
    for (from, to) in replace {
        out = replace_word(&out, from, to);
    }
    Some(out)
}

/// A repetition loop: one word or hyphenated piece makes up most of a long text.
fn looping(t: &str) -> bool {
    let words: Vec<String> = t
        .split(|c: char| c.is_whitespace() || c == '-')
        .map(|w| w.trim_matches(|c: char| !c.is_alphanumeric()).to_lowercase())
        .filter(|w| !w.is_empty())
        .collect();
    if words.len() < 6 {
        return false;
    }
    let mut counts = std::collections::HashMap::new();
    for w in &words {
        *counts.entry(w.as_str()).or_insert(0usize) += 1;
    }
    counts.values().any(|&n| n * 2 > words.len())
}

/// Replaces whole-word occurrences of `from` (any case) by `to`.
fn replace_word(text: &str, from: &str, to: &str) -> String {
    let lower = |c: char| c.to_lowercase().next().unwrap_or(c);
    let t: Vec<char> = text.chars().collect();
    let f: Vec<char> = from.chars().map(lower).collect();
    if f.is_empty() {
        return text.to_string();
    }
    let word = |c: Option<&char>| c.is_some_and(|c| c.is_alphanumeric());
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < t.len() {
        if i + f.len() <= t.len()
            && t[i..i + f.len()].iter().map(|&c| lower(c)).eq(f.iter().copied())
            && !word(if i == 0 { None } else { t.get(i - 1) })
            && !word(t.get(i + f.len()))
        {
            out.push_str(to);
            i += f.len();
        } else {
            out.push(t[i]);
            i += 1;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    /// A press and its release as luneo-wm sends them (bind_pressed, bind_released after `ms`).
    fn press_release(ms: u64, tap: bool) -> KeyUp {
        let cfg = crate::config::DictationCfg { tap, ..Default::default() };
        let pressed = Instant::now();
        let released = pressed + Duration::from_millis(ms);
        key_up_kind(released - pressed, &cfg)
    }

    fn key(id: u32) -> HoldKey {
        HoldKey { id, sig: "0/0/135/Menu/false".into() }
    }

    #[test]
    fn release_only_from_the_bind_that_started_it() {
        assert!(release_matches(Mode::Hold, Some(&key(4)), 4));
        assert!(!release_matches(Mode::Hold, Some(&key(4)), 5), "another bind's release (e.g. after a re-sync)");
        assert!(!release_matches(Mode::Hold, None, 4), "polled hold");
        assert!(!release_matches(Mode::UntilSilence, Some(&key(4)), 4), "already a tap");
    }

    #[test]
    fn only_the_press_that_started_a_recording_holds_it() {
        assert!(takes_hold(6, 7, Mode::Hold, None), "this press started recording 7");
        assert!(!takes_hold(7, 7, Mode::Hold, None), "the recording ran before the press (\"already recording\")");
        assert!(!takes_hold(6, 7, Mode::Hold, Some(&key(3))), "a key already holds it: never overwritten");
        assert!(!takes_hold(6, 7, Mode::UntilSilence, None), "not a held recording");
    }

    #[test]
    fn a_discarded_recording_leaves_nothing_behind() {
        let mut s = State::default();
        s.out.push_back((Dest::Focused, "a".into(), Some(3)));
        s.out.push_back((Dest::Focused, "b".into(), Some(4)));
        s.out.push_back((Dest::Focused, "again".into(), None));
        s.ai = Some((3, "move this".into()));
        s.panel_rec = Some(3);
        forget(&mut s, 3);
        assert_eq!(s.out.iter().map(|o| o.1.as_str()).collect::<Vec<_>>(), ["b", "again"]);
        assert!(s.ai.is_none() && s.panel_rec.is_none());
        s.ai = Some((4, "x".into()));
        s.panel_rec = Some(4);
        forget(&mut s, 5);
        assert!(s.ai.is_some() && s.panel_rec == Some(4), "another recording's collection stays");
        // Two discards in a row: both stay dropped.
        assert!(s.discarded.contains(&3) && s.discarded.contains(&5));
    }

    #[test]
    fn a_hold_that_loses_its_release_is_discarded() {
        assert_eq!(hold_lost(false, false, true, true), None);
        assert!(hold_lost(true, false, true, true).is_some_and(|w| w.contains("max_s")));
        assert!(hold_lost(false, true, true, true).is_some_and(|w| w.contains("locked")));
        assert!(hold_lost(false, false, false, true).is_some_and(|w| w.contains("luneo-wm")));
        assert!(hold_lost(false, false, true, false).is_some_and(|w| w.contains("binding")));
    }

    #[test]
    fn released_key_tap_or_hold() {
        assert_eq!(crate::config::DictationCfg::default().tap_ms, 300);
        assert_eq!(press_release(100, true), KeyUp::UntilSilence, "a tap dictates until a pause");
        assert_eq!(press_release(100, false), KeyUp::Cancel, "push-to-talk: a tap records nothing");
        assert_eq!(press_release(600, true), KeyUp::Stop, "held: the recording ends with the key");
        assert_eq!(press_release(600, false), KeyUp::Stop);
        assert_eq!(press_release(300, true), KeyUp::Stop, "tap_ms itself counts as held");
    }

    #[test]
    fn refused_part_keeps_what_was_typed() {
        let dest = Dest::Window("0x2".into());
        let mut last = None;
        let part = |last: &Option<Last>, text: &str| Typed { rec: Some(1), text: text.into(), typed: joined(last.as_ref(), &dest, text), dest: dest.clone() };
        let hello = part(&last, "Hello");
        remember_in(&mut last, &hello);
        // A refused part ("big") is neither typed nor remembered: last stays as it was.
        let _refused = part(&last, "big");
        let world = part(&last, "world");
        assert_eq!(world.typed, " world", "the joining space still follows what was typed");
        remember_in(&mut last, &world);
        let l = last.unwrap();
        assert_eq!(l.typed, "Hello world");
        assert_eq!(l.text, "Hello world");
    }

    #[test]
    fn clean_drops_silence_and_loops() {
        let r = BTreeMap::new();
        assert_eq!(clean(" Untertitel im Auftrag des ZDF, 2021 ", &r), None);
        assert_eq!(clean("Vielen Dank fürs Zuschauen!", &r), None);
        assert_eq!(clean("Police-Police-Police-Police-Police-Police-Police", &r), None);
        assert_eq!(clean("  ", &r), None);
        assert_eq!(clean(" Starte den Build bitte neu. ", &r).as_deref(), Some("Starte den Build bitte neu."));
    }

    #[test]
    fn replacements_are_whole_words() {
        let mut r = BTreeMap::new();
        r.insert("Bild".to_string(), "Build".to_string());
        r.insert("cloud code".to_string(), "Claude Code".to_string());
        assert_eq!(clean("Das Bild läuft, Bilder nicht, bild.", &r).as_deref(), Some("Das Build läuft, Bilder nicht, Build."));
        assert_eq!(clean("Frag Cloud Code danach.", &r).as_deref(), Some("Frag Claude Code danach."));
    }

    #[test]
    fn wav_round_trip_and_level() {
        let pcm: Vec<i16> = (0..1600).map(|i| if i % 2 == 0 { 8000 } else { -8000 }).collect();
        assert_eq!(wav_samples(&wav(&pcm)).unwrap(), pcm);
        assert!((dbfs(&pcm) - (-12.26)).abs() < 0.1, "{}", dbfs(&pcm));
        assert_eq!(dbfs(&[0; 10]), -120.0);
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

    #[test]
    fn language_codes() {
        assert_eq!(lang_code("de_DE.UTF-8"), "de");
        assert_eq!(lang_code("Deutsch"), "de");
        assert_eq!(lang_code("en"), "en");
        assert_eq!(lang_code("auto"), "");
    }

    #[test]
    fn multipart_fields() {
        let b = multipart("XX", b"RIFF", "whisper-v3:turbo", "de");
        let s = String::from_utf8_lossy(&b);
        assert!(s.contains("name=\"model\"\r\n\r\nwhisper-v3:turbo\r\n"));
        assert!(s.contains("name=\"language\"\r\n\r\nde\r\n"));
        assert!(s.contains("filename=\"dictation.wav\""));
        assert!(s.ends_with("\r\n--XX--\r\n"));
    }

    #[test]
    fn reachable_only_checks_local() {
        assert!(reachable("https://api.example.com/v1/audio/transcriptions").is_ok());
        assert!(reachable("ftp://x").is_err());
    }
}
