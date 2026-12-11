//! Voice messages in the Chats mode: Ctrl+R or the 🎤 chip in an open chat records from the microphone
//! (luneod's PipeWire connection, 16 kHz mono, in memory), the input shows the time and the level;
//! Enter (or Ctrl+R / the chip again) sends it as a voice note, Esc drops it. Leaving the chat or
//! closing the panel drops it too: nothing is ever sent that the user did not confirm.
//! luneo-wa encodes it (Opus in Ogg) and sends it with its waveform (`send_file` with `voice`).
//! Test hook: `LUNEO_DICTATE_FILE` (16 kHz mono WAV) stands in for the microphone, as for dictation.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use calloop::RegistrationToken;
use calloop::timer::{TimeoutAction, Timer};

use crate::app::App;
use crate::dictate::RATE;

/// Recording stops here (the clip is kept until the user sends or drops it).
pub const MAX: Duration = Duration::from_secs(15 * 60);
/// Clips shorter than this are dropped instead of sent (a slip of the key).
const MIN: Duration = Duration::from_millis(700);
/// Time and level repaint.
const TICK: Duration = Duration::from_millis(200);

pub struct Rec {
    _stream: Option<(pipewire::stream::StreamRc, pipewire::stream::StreamListener<()>)>,
    pcm: Rc<RefCell<Vec<i16>>>,
    /// Loudness of the newest chunk, 0–1 (for the level bar).
    level: Rc<Cell<f32>>,
    started: Instant,
    /// Recording ended at `MAX`: its length.
    full: Option<Duration>,
    /// The chat it is for.
    pub chat: String,
    tick: Option<RegistrationToken>,
}

#[derive(Default)]
pub struct State {
    pub rec: Option<Rec>,
    pub error: Option<String>,
}

/// A recording for `chat` is running (or waits at its maximum length).
pub fn recording_for(app: &App, chat: &str) -> bool {
    app.core.voicenote.rec.as_ref().is_some_and(|r| r.chat == chat)
}

/// Length so far and level (0–1).
pub fn progress(app: &App) -> Option<(Duration, f32, bool)> {
    let r = app.core.voicenote.rec.as_ref()?;
    Some((r.full.unwrap_or_else(|| r.started.elapsed()), r.level.get(), r.full.is_some()))
}

pub fn state_json(app: &App) -> serde_json::Value {
    match progress(app) {
        Some((d, level, full)) => serde_json::json!({ "recording": true, "ms": d.as_millis() as u64, "level": level, "full": full }),
        None => serde_json::json!({ "recording": false, "error": app.core.voicenote.error }),
    }
}

/// Starts recording a voice message for `chat`.
pub fn start(app: &mut App, chat: &str) -> Result<(), String> {
    if app.core.voicenote.rec.is_some() {
        return Ok(());
    }
    if crate::dictate::is_recording(app) {
        return Err("dictation is recording".into());
    }
    let pcm = Rc::new(RefCell::new(Vec::new()));
    let level = Rc::new(Cell::new(0.0f32));
    let stream = if std::env::var_os("LUNEO_DICTATE_FILE").is_some() {
        None
    } else {
        let (p, l) = (pcm.clone(), level.clone());
        let s = crate::dictate::capture(app, "luneo-voice-message", "luneo voice message", move |chunk| {
            let mut p = p.borrow_mut();
            if p.len() < (MAX.as_secs() * RATE as u64) as usize {
                p.extend_from_slice(chunk);
            }
            l.set(peak(chunk));
        })?;
        Some(s)
    };
    app.core.voicenote.error = None;
    app.core.voicenote.rec = Some(Rec { _stream: stream, pcm, level, started: Instant::now(), full: None, chat: chat.to_string(), tick: None });
    schedule_tick(app);
    Ok(())
}

/// Loudness of a chunk for the level bar: its peak on a dB scale, -50 dBFS … 0 → 0 … 1.
fn peak(chunk: &[i16]) -> f32 {
    let p = chunk.iter().map(|v| v.unsigned_abs()).max().unwrap_or(0) as f32 / 32768.0;
    if p <= 0.0 { 0.0 } else { ((20.0 * p.log10() + 50.0) / 50.0).clamp(0.0, 1.0) }
}

/// Drops the recording.
pub fn cancel(app: &mut App) {
    if let Some(mut r) = app.core.voicenote.rec.take()
        && let Some(t) = r.tick.take()
    {
        app.handle().remove(t);
    }
}

/// Ends the recording and sends it to its chat.
pub fn send(app: &mut App) -> Result<(), String> {
    if app.core.voicenote.rec.is_none() {
        return Err("not recording".into());
    }
    // Checked before the clip is taken: it stays, and Enter can send it once WhatsApp is back.
    if !crate::whatsapp::running(app) {
        return Err("WhatsApp is off; enter tries again, esc drops the recording".into());
    }
    let Some(mut r) = app.core.voicenote.rec.take() else { return Err("not recording".into()) };
    if let Some(t) = r.tick.take() {
        app.handle().remove(t);
    }
    let len = r.full.unwrap_or_else(|| r.started.elapsed());
    drop(r._stream.take());
    let mut pcm = std::mem::take(&mut *r.pcm.borrow_mut());
    if let Ok(path) = std::env::var("LUNEO_DICTATE_FILE") {
        // The test file, played up to the recording's length (silence after its end).
        let mut f = std::fs::read(&path).map_err(|e| e.to_string()).and_then(|b| crate::dictate::wav_samples(&b))?;
        f.resize((len.as_millis() as usize * RATE as usize / 1000).max(1), 0);
        pcm = f;
    }
    if len < MIN || pcm.is_empty() {
        return Err("too short, not sent".into());
    }
    level(&mut pcm);
    let path = cache_dir().map_err(|e| format!("voice message: {e}"))?.join(format!(
        "voice-{}.wav",
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis())
    ));
    std::fs::write(&path, crate::dictate::wav(&pcm)).map_err(|e| format!("voice message: {e}"))?;
    eprintln!("luneod: voice message recorded ({} ms)", len.as_millis());
    crate::whatsapp::send_voice(app, &r.chat, &path, len)
}

/// Makes speech loud enough to hear on a phone: drops the click the microphone stream starts with,
/// raises the clip until its speech peaks (99.5th percentile, so single clicks don't count) reach
/// about -3 dBFS, at most +20 dB, and rounds off what would clip. Laptop microphones left speech
/// around -29 dB RMS (2026-12-11).
fn level(pcm: &mut Vec<i16>) {
    let skip = (RATE as usize * 120 / 1000).min(pcm.len());
    pcm.drain(..skip);
    if pcm.is_empty() {
        return;
    }
    let mut mags: Vec<u16> = pcm.iter().map(|&x| x.unsigned_abs()).collect();
    let k = (mags.len() * 995 / 1000).min(mags.len() - 1);
    let peak = *mags.select_nth_unstable(k).1 as f32;
    if peak < 1.0 {
        return;
    }
    let gain = (0.7 * 32767.0 / peak).clamp(1.0, 10.0);
    if gain <= 1.01 {
        return;
    }
    let knee = 0.8f32;
    for x in pcm.iter_mut() {
        let y = *x as f32 / 32768.0 * gain;
        let a = y.abs();
        let a = if a <= knee { a } else { knee + (1.0 - knee) * ((a - knee) / (1.0 - knee)).tanh() };
        *x = (a.copysign(y) * 32767.0).round() as i16;
    }
}

/// `~/.cache/luneo/voice`, emptied of clips older than a day (luneo-wa reads a clip right after it is written).
fn cache_dir() -> std::io::Result<std::path::PathBuf> {
    let dir = std::env::var_os("XDG_CACHE_HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".cache"))
        .join("luneo/voice");
    std::fs::create_dir_all(&dir)?;
    for e in std::fs::read_dir(&dir)?.flatten() {
        if e.metadata().and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|a| a > Duration::from_secs(86_400))) {
            let _ = std::fs::remove_file(e.path());
        }
    }
    Ok(dir)
}

fn schedule_tick(app: &mut App) {
    let t = app
        .handle()
        .insert_source(Timer::from_duration(TICK), |_, _, app: &mut App| {
            if let Some(r) = app.core.voicenote.rec.as_mut() {
                r.tick = None;
            }
            tick(app);
            TimeoutAction::Drop
        })
        .ok();
    if let Some(r) = app.core.voicenote.rec.as_mut() {
        r.tick = t;
    }
}

fn tick(app: &mut App) {
    let Some(r) = app.core.voicenote.rec.as_ref() else { return };
    // Only while its chat is on screen with the keys in it: otherwise dropped, never sent.
    if !crate::whatsapp::viewing_chats(app) || !crate::chats::writing_in(app, &r.chat) {
        cancel(app);
        crate::card::refresh(app);
        return;
    }
    // Time and level repaint while recording; a clip waiting at its maximum length stays as it is.
    let mut repaint = true;
    if let Some(r) = app.core.voicenote.rec.as_mut() {
        if r.full.is_some() {
            repaint = false;
        } else if r.started.elapsed() >= MAX {
            r.full = Some(MAX);
            r._stream = None;
            r.level.set(0.0);
        }
    }
    if repaint {
        crate::card::refresh(app);
    }
    schedule_tick(app);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quiet_speech_is_raised_and_the_start_click_dropped() {
        let n = super::RATE as usize * 2;
        let mut pcm: Vec<i16> = (0..n).map(|i| ((i as f32 * 0.05).sin() * 3000.0) as i16).collect();
        pcm[10] = 30000; // the stream's start click
        super::level(&mut pcm);
        assert_eq!(pcm.len(), n - super::RATE as usize * 120 / 1000);
        let peak = pcm.iter().map(|x| x.unsigned_abs()).max().unwrap();
        assert!(peak > 20000 && peak < 32767, "{peak}");
        // Already loud: unchanged.
        let mut loud: Vec<i16> = (0..n).map(|i| ((i as f32 * 0.05).sin() * 28000.0) as i16).collect();
        let before = loud[5000];
        super::level(&mut loud);
        assert_eq!(loud[5000 - super::RATE as usize * 120 / 1000], before);
    }

    #[test]
    fn level_scale() {
        assert_eq!(peak(&[]), 0.0);
        assert_eq!(peak(&[0, 0]), 0.0);
        assert!((peak(&[i16::MAX]) - 1.0).abs() < 0.01);
        // -20 dBFS → 0.6
        assert!((peak(&[3277]) - 0.6).abs() < 0.01);
    }
}
