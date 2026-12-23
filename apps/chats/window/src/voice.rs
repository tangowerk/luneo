//! Voice messages: Ctrl+R or the microphone records (ffmpeg from PipeWire's pulse server, 16 kHz mono, in
//! memory); the input shows time and level. Enter sends, Esc drops; leaving the chat drops it too, so nothing
//! goes out that the user didn't confirm. luneo-wa encodes it.
//! Test hook: `LUNEO_DICTATE_FILE` (a sound file) stands in for the microphone.

use std::io::Read;
use std::process::{Child, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use luneo_kit::Cx;
use luneo_render::Canvas;
use luneo_render::theme::Theme;
use serde_json::json;

use crate::{Chats, Hit, centred, icon, mix, model, ui};

const RATE: usize = 16_000;
const MAX: Duration = Duration::from_secs(15 * 60);
/// Shorter ones are a slip of the key.
const MIN: Duration = Duration::from_millis(700);

#[derive(Default)]
struct Sound {
    pcm: Vec<i16>,
    /// Loudness over time, 0–1, one per chunk (50 ms).
    level: Vec<f32>,
}

pub struct Rec {
    child: Child,
    sound: Arc<Mutex<Sound>>,
    since: Instant,
    /// Ended by itself: its length.
    full: Option<Duration>,
}

impl Rec {
    fn len(&self) -> Duration {
        self.full.unwrap_or_else(|| self.since.elapsed())
    }
}

impl Drop for Rec {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Loudness of a chunk: its peak on a dB scale, −50 dBFS … 0 → 0 … 1.
fn peak(chunk: &[i16]) -> f32 {
    let p = chunk.iter().map(|v| v.unsigned_abs()).max().unwrap_or(0) as f32 / 32768.0;
    if p <= 0.0 { 0.0 } else { ((20.0 * p.log10() + 50.0) / 50.0).clamp(0.0, 1.0) }
}

/// Makes speech loud enough for a phone: drops the click a microphone stream starts with, raises the clip
/// until its peaks (99.5th percentile) reach about −3 dBFS, at most +20 dB, and rounds off what would clip.
fn level(pcm: &mut Vec<i16>) {
    pcm.drain(..(RATE * 120 / 1000).min(pcm.len()));
    if pcm.is_empty() {
        return;
    }
    let mut mags: Vec<u16> = pcm.iter().map(|x| x.unsigned_abs()).collect();
    let k = (mags.len() * 995 / 1000).min(mags.len() - 1);
    let top = *mags.select_nth_unstable(k).1 as f32;
    let gain = (0.7 * 32767.0 / top.max(1.0)).clamp(1.0, 10.0);
    if top < 1.0 || gain <= 1.01 {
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

fn wav(pcm: &[i16]) -> Vec<u8> {
    let n = pcm.len() as u32 * 2;
    let mut b = Vec::with_capacity(44 + n as usize);
    b.extend(b"RIFF");
    b.extend((36 + n).to_le_bytes());
    b.extend(b"WAVEfmt ");
    b.extend(16u32.to_le_bytes());
    b.extend([1u8, 0, 1, 0]);
    b.extend((RATE as u32).to_le_bytes());
    b.extend((RATE as u32 * 2).to_le_bytes());
    b.extend([2u8, 0, 16, 0]);
    b.extend(b"data");
    b.extend(n.to_le_bytes());
    b.extend(pcm.iter().flat_map(|s| s.to_le_bytes()));
    b
}

impl Chats {
    pub fn record(&mut self, cx: &mut Cx<Self>) {
        if self.rec.is_some() {
            return self.send_voice(cx);
        }
        if self.open.is_empty() {
            return;
        }
        self.media.stop(cx);
        let mut cmd = luneo_proto::spawn::command("ffmpeg");
        cmd.args(["-nostdin", "-hide_banner", "-loglevel", "error"]);
        match std::env::var_os("LUNEO_DICTATE_FILE") {
            Some(f) => cmd.args(["-re", "-i"]).arg(f),
            None => cmd.args(["-f", "pulse", "-fragment_size", "3200", "-name", "Chats", "-i", "default"]),
        };
        cmd.args(["-ac", "1", "-ar", &RATE.to_string(), "-f", "s16le", "-flush_packets", "1", "pipe:1"]);
        let mut child = match cmd.stdin(Stdio::null()).stdout(Stdio::piped()).spawn() {
            Ok(c) => c,
            Err(e) => {
                self.note = Some(format!("Can't record: ffmpeg: {e}"));
                return;
            }
        };
        let sound = Arc::new(Mutex::new(Sound::default()));
        if let Some(mut out) = child.stdout.take() {
            let s = sound.clone();
            let _ = std::thread::Builder::new().name("luneo-voice".into()).spawn(move || {
                let mut buf = vec![0u8; RATE / 10];
                while out.read_exact(&mut buf).is_ok() {
                    let chunk: Vec<i16> = buf.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
                    let mut s = s.lock().unwrap();
                    s.level.push(peak(&chunk));
                    s.pcm.extend(chunk);
                }
            });
        }
        self.note = None;
        self.rec = Some(Rec { child, sound, since: Instant::now(), full: None });
        tick(cx);
        cx.redraw();
    }

    pub fn send_voice(&mut self, cx: &mut Cx<Self>) {
        let Some(r) = &self.rec else { return };
        // Checked before the clip is taken: it stays, Enter tries again.
        if !self.wa.up() {
            self.note = Some("Not sent: WhatsApp isn't running. Enter tries again".into());
            return;
        }
        let len = r.len();
        let mut pcm = std::mem::take(&mut r.sound.lock().unwrap().pcm);
        self.rec = None;
        cx.redraw();
        level(&mut pcm);
        if len < MIN || pcm.is_empty() {
            self.note = Some("Too short, not sent".into());
            return;
        }
        let secs = pcm.len() as f64 / RATE as f64;
        let path = crate::attach::cache_file("voice", "voice", "wav").and_then(|p| std::fs::write(&p, wav(&pcm)).map(|_| p).map_err(|e| e.to_string()));
        let path = match path {
            Ok(p) => p,
            Err(e) => {
                self.note = Some(format!("Not sent: {e}"));
                return;
            }
        };
        let chat = self.open.clone();
        let q = self.replies.remove(&chat);
        let v = json!({ "cmd": "send_file", "chat": chat, "path": path, "voice": true, "quote": q.as_ref().map(|q| &q.id) });
        let id = self.pending(&chat, format!("🎤 {}", model::dur(secs)), q.clone());
        self.wa.ask(v, move |a, _, v| {
            a.sent(&id);
            if v["ok"] != true {
                a.not_answered(&chat, q);
                a.note = Some(format!("Voice message not sent: {}", v["error"].as_str().unwrap_or("unknown error")));
            }
        });
        self.conv.to_newest();
    }
}

/// Time and level while it records; ends it at its longest.
fn tick(cx: &Cx<Chats>) {
    cx.after(Duration::from_millis(100), |a: &mut Chats, cx| {
        let Some(r) = a.rec.as_mut().filter(|r| r.full.is_none()) else { return };
        cx.redraw();
        let over = r.since.elapsed() >= MAX;
        if over || r.child.try_wait().is_ok_and(|s| s.is_some()) {
            let got = !r.sound.lock().unwrap().pcm.is_empty();
            let _ = r.child.kill();
            r.full = Some(r.since.elapsed());
            if !got {
                a.rec = None;
                a.note = Some("Can't record: no microphone".into());
            }
            return;
        }
        tick(cx);
    });
}

/// The input box while recording.
pub fn paint(a: &mut Chats, c: &mut Canvas, t: &Theme, r: [f32; 4]) {
    let Some(rec) = &a.rec else { return };
    let [x, y, w, h] = r;
    let cy = y + h / 2.0;
    let f = ui(t, 15.0, false);
    centred(c, x + 24.0, cy, "\u{f0156}", icon(18.0), t.muted);
    a.hits.push([x, y, 46.0, h], Hit::DropVoice);
    let blink = rec.full.is_some() || rec.since.elapsed().as_millis() % 1000 < 600;
    c.rrect(x + 50.0, cy - 5.0, 10.0, 10.0, 5.0, if blink { t.warn } else { mix(t.surface, t.warn, 0.3) });
    let tw = c.text(x + 70.0, cy, &model::dur(rec.len().as_secs_f64().floor()), f, t.text);
    let (bx, bw) = (x + 86.0 + tw, w - tw - 86.0 - 56.0);
    let n = (bw / 5.0).max(0.0) as usize;
    let s = rec.sound.lock().unwrap();
    let from = s.level.len().saturating_sub(n);
    for (i, v) in s.level[from..].iter().enumerate() {
        let bh = (v * 26.0).max(3.0);
        c.rrect(bx + i as f32 * 5.0, cy - bh / 2.0, 3.0, bh, 1.5, t.accent);
    }
    drop(s);
    c.rrect(x + w - 42.0, cy - 16.0, 34.0, 32.0, 10.0, t.accent);
    centred(c, x + w - 25.0, cy, "\u{f048a}", icon(17.0), t.on_accent);
    a.hits.push([x + w - 42.0, cy - 16.0, 34.0, 32.0], Hit::Send);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quiet_speech_is_raised_and_the_start_click_dropped() {
        let n = RATE * 2;
        let mut pcm: Vec<i16> = (0..n).map(|i| ((i as f32 * 0.05).sin() * 3000.0) as i16).collect();
        pcm[10] = 30000;
        level(&mut pcm);
        assert_eq!(pcm.len(), n - RATE * 120 / 1000);
        let p = pcm.iter().map(|x| x.unsigned_abs()).max().unwrap();
        assert!(p > 20000 && p < 32767, "{p}");
        let mut loud: Vec<i16> = (0..n).map(|i| ((i as f32 * 0.05).sin() * 28000.0) as i16).collect();
        let before = loud[5000];
        level(&mut loud);
        assert_eq!(loud[5000 - RATE * 120 / 1000], before);
    }

    #[test]
    fn levels_and_header() {
        assert_eq!(peak(&[0, 0]), 0.0);
        assert!((peak(&[3277]) - 0.6).abs() < 0.01);
        let w = wav(&[1, -1]);
        assert_eq!((w.len(), &w[..4], &w[36..40], w[40]), (48, &b"RIFF"[..], &b"data"[..], 4));
    }
}
