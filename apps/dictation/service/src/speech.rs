//! The recognizer: an OpenAI-compatible transcription server (default FastFlowLM's Whisper on the NPU,
//! `luneo-stt.service`), and what is done with its text. Whisper invents text on silence: known phrases and
//! repetition loops are dropped, then the user's replacements fix words.

use std::collections::BTreeMap;
use std::io::Read;
use std::time::Duration;

use serde_json::Value as Json;

use crate::{RATE, Server};

pub fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(60)))
        .user_agent(concat!("luneo/", env!("CARGO_PKG_VERSION")))
        // ureq never picks the provider by itself: without this an https URL panics.
        .tls_config(ureq::tls::TlsConfig::builder().provider(ureq::tls::TlsProvider::NativeTls).root_certs(ureq::tls::RootCerts::PlatformVerifier).build())
        .build()
        .into()
}

/// The text in `wav`; an empty `language` lets the server detect it.
pub fn transcribe(agent: &ureq::Agent, to: &Server, language: &str, wav: &[u8]) -> Result<String, String> {
    let boundary = format!("luneo{:016x}", wav.len() as u64 ^ 0x5eed_1e55_0000_0000);
    let body = multipart(&boundary, wav, &to.model, language);
    let mut resp = agent
        .post(&to.endpoint)
        .header("Content-Type", &format!("multipart/form-data; boundary={boundary}"))
        .send(&body[..])
        .map_err(|e| e.to_string())?;
    let mut text = String::new();
    resp.body_mut().as_reader().take(1 << 20).read_to_string(&mut text).map_err(|e| e.to_string())?;
    let v: Json = serde_json::from_str(&text).map_err(|e| format!("bad answer: {e}"))?;
    v["text"].as_str().map(str::to_string).ok_or_else(|| format!("answer without text: {}", text.chars().take(200).collect::<String>()))
}

/// Converts an audio file (a voice message: Ogg/Opus) to 16 kHz mono WAV with ffmpeg.
pub fn to_wav(src: &std::path::Path) -> Result<Vec<u8>, String> {
    use std::os::unix::process::CommandExt;
    let mut cmd = luneo_proto::spawn::command("ffmpeg");
    cmd.args(["-nostdin", "-v", "error", "-i"]).arg(src).args(["-ac", "1", "-ar", "16000", "-f", "wav", "-"]);
    cmd.stdin(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    // SAFETY: only async-signal-safe calls between fork and exec (the thread inherited the service's mask).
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

/// For a local endpoint: is anything listening? (Remote ones are not checked.)
pub fn reachable(endpoint: &str) -> Result<(), String> {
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

pub fn wav(pcm: &[i16]) -> Vec<u8> {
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
pub fn wav_samples(b: &[u8]) -> Result<Vec<i16>, String> {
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
pub fn clean(text: &str, replace: &BTreeMap<String, String>) -> Option<String> {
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

/// The replacements as the setting writes them: `Bild = Build, cloud code = Claude Code`.
pub fn replacements(s: &str) -> BTreeMap<String, String> {
    let pair = |p: &str| {
        let (a, b) = p.split_once('=')?;
        let (a, b) = (a.trim(), b.trim());
        (!a.is_empty() && !b.is_empty()).then(|| (a.to_string(), b.to_string()))
    };
    s.split([',', '\n']).filter_map(pair).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn written_replacements() {
        let r = replacements("Bild = Build, cloud code=Claude Code,, x = , = y, nothing");
        assert_eq!(r.into_iter().collect::<Vec<_>>(), [("Bild".into(), "Build".into()), ("cloud code".into(), "Claude Code".into())]);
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
    fn wav_round_trip() {
        let pcm: Vec<i16> = (0..1600).map(|i| if i % 2 == 0 { 8000 } else { -8000 }).collect();
        assert_eq!(wav_samples(&wav(&pcm)).unwrap(), pcm);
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
