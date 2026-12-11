//! Files to send: what kind of message a file becomes, converted where WhatsApp wants it
//! (images as JPEG), with the small inline thumbnail and the size/length recipients see first.
//! Uses ffmpeg/ffprobe (luneo's media viewer needs them anyway); without them images still go
//! out as JPEG when they are JPEG already, everything else as a document.
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Largest file sent (read into memory for encryption).
pub const MAX_BYTES: u64 = 100 << 20;

pub struct Prepared {
    /// image, video, audio, voice (a voice note: Opus in Ogg, played with a waveform), document
    pub kind: &'static str,
    pub mime: String,
    pub data: Vec<u8>,
    pub thumb: Option<Vec<u8>>,
    pub size: Option<(u32, u32)>,
    pub secs: u32,
    /// The file name (documents show it).
    pub name: String,
    /// Voice notes: 64 loudness values 0–100 for the waveform the recipient sees.
    pub waveform: Option<Vec<u8>>,
}

fn ext(path: &Path) -> String {
    path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase()
}

pub fn mime_of(ext: &str) -> &'static str {
    match ext {
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "bmp" => "image/bmp",
        "heic" => "image/heic",
        "mp4" | "m4v" => "video/mp4",
        "mov" => "video/quicktime",
        "mkv" => "video/x-matroska",
        "webm" => "video/webm",
        "mp3" => "audio/mpeg",
        "m4a" | "aac" => "audio/mp4",
        "ogg" | "oga" | "opus" => "audio/ogg; codecs=opus",
        "wav" => "audio/wav",
        "flac" => "audio/flac",
        "pdf" => "application/pdf",
        "txt" | "md" => "text/plain",
        "zip" => "application/zip",
        "doc" => "application/msword",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xls" => "application/vnd.ms-excel",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "ppt" => "application/vnd.ms-powerpoint",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        "odt" => "application/vnd.oasis.opendocument.text",
        "ods" => "application/vnd.oasis.opendocument.spreadsheet",
        _ => "application/octet-stream",
    }
}

/// Longest a single ffmpeg/ffprobe run may take (a broken or huge file must not hold the send).
const CHILD_LIMIT: Duration = Duration::from_secs(120);

/// Runs a child to its end: (succeeded, stdout). Killed after `limit` (then None).
fn output(mut cmd: Command, limit: Duration) -> Option<(bool, Vec<u8>)> {
    let mut child = cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
    let mut out = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut v = Vec::new();
        let _ = out.read_to_end(&mut v);
        v
    });
    let end = Instant::now() + limit;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) if Instant::now() < end => std::thread::sleep(Duration::from_millis(50)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                eprintln!("luneo-wa: {:?} took longer than {} s, stopped", cmd.get_program(), limit.as_secs());
                break None;
            }
        }
    };
    let data = reader.join().ok()?;
    Some((status?.success(), data))
}

/// ffmpeg reading `input`, writing one encoded output to stdout.
fn ffmpeg(input: &Path, args: &[&str]) -> Option<Vec<u8>> {
    let mut cmd = Command::new("ffmpeg");
    cmd.args(["-v", "error", "-nostdin", "-i"]).arg(input).args(args).arg("-");
    output(cmd, CHILD_LIMIT).filter(|(ok, d)| *ok && !d.is_empty()).map(|(_, d)| d)
}

/// Width, height and seconds of the first video stream (or of the file, for audio).
fn probe(path: &Path) -> (Option<(u32, u32)>, f64) {
    let mut cmd = Command::new("ffprobe");
    cmd.args(["-v", "error", "-select_streams", "v:0", "-show_entries", "stream=width,height:format=duration", "-of", "default=nw=1"])
        .arg(path);
    // ffprobe's exit status is ignored: the fields it printed still count.
    let Some((_, out)) = output(cmd, CHILD_LIMIT) else {
        return (None, 0.0);
    };
    let s = String::from_utf8_lossy(&out);
    let get = |k: &str| s.lines().find_map(|l| l.strip_prefix(k)).map(str::trim);
    let size = get("width=").zip(get("height=")).and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)));
    (size, get("duration=").and_then(|d| d.parse().ok()).unwrap_or(0.0))
}

fn jpeg_size(d: &[u8]) -> Option<(u32, u32)> {
    let mut i = 2;
    while i + 9 < d.len() {
        if d[i] != 0xff {
            return None;
        }
        let m = d[i + 1];
        let len = u16::from_be_bytes([d[i + 2], d[i + 3]]) as usize;
        if (0xc0..=0xcf).contains(&m) && m != 0xc4 && m != 0xc8 && m != 0xcc {
            return Some((u16::from_be_bytes([d[i + 7], d[i + 8]]) as u32, u16::from_be_bytes([d[i + 5], d[i + 6]]) as u32));
        }
        i += 2 + len;
    }
    None
}

const THUMB: &[&str] = &["-frames:v", "1", "-vf", "scale='min(100,iw)':-2", "-q:v", "6", "-f", "mjpeg"];

pub fn prepare(path: &Path) -> Result<Prepared, String> {
    let meta = std::fs::metadata(path).map_err(|_| "file not readable".to_string())?;
    if !meta.is_file() {
        return Err("not a file".into());
    }
    if meta.len() > MAX_BYTES {
        return Err(format!("larger than {} MB", MAX_BYTES >> 20));
    }
    let e = ext(path);
    let mime = mime_of(&e);
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let read = || std::fs::read(path).map_err(|_| "file not readable".to_string());
    let doc = |data: Vec<u8>| Prepared { kind: "document", mime: mime.into(), data, thumb: None, size: None, secs: 0, name: name.clone(), waveform: None };
    if mime.starts_with("image/") && e != "gif" {
        // WhatsApp shows images as JPEG; others are converted (alpha onto white).
        let data = if mime == "image/jpeg" {
            read()?
        } else {
            match ffmpeg(path, &["-frames:v", "1", "-vf", "format=rgba,split[b][f];[b]drawbox=c=white@1:replace=1:t=fill[w];[w][f]overlay,format=yuvj420p", "-q:v", "3", "-f", "mjpeg"]) {
                Some(d) => d,
                None => return Ok(doc(read()?)),
            }
        };
        let size = jpeg_size(&data);
        // Unique per send: files of several chats may be prepared at once.
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let tmp = std::env::temp_dir().join(format!("luneo-wa-out-{}-{n}.jpg", std::process::id()));
        let thumb = std::fs::write(&tmp, &data).ok().and_then(|_| ffmpeg(&tmp, THUMB));
        let _ = std::fs::remove_file(&tmp);
        return Ok(Prepared { kind: "image", mime: "image/jpeg".into(), data, thumb, size, secs: 0, name, waveform: None });
    }
    if mime.starts_with("video/") || e == "gif" {
        let (size, secs) = probe(path);
        // WhatsApp plays MP4 (H.264/AAC); other containers go out as documents.
        if mime == "video/mp4" && size.is_some() {
            return Ok(Prepared { kind: "video", mime: mime.into(), data: read()?, thumb: ffmpeg(path, THUMB), size, secs: secs.round() as u32, name, waveform: None });
        }
        return Ok(doc(read()?));
    }
    if mime.starts_with("audio/") {
        let (_, secs) = probe(path);
        let m = if e == "opus" || e == "ogg" || e == "oga" { "audio/ogg; codecs=opus" } else { mime };
        return Ok(Prepared { kind: "audio", mime: m.into(), data: read()?, thumb: None, size: None, secs: secs.round() as u32, name, waveform: None });
    }
    Ok(doc(read()?))
}

/// A recording as a voice note: Opus in Ogg (mono 48 kHz, voice tuned, as WhatsApp's own), its
/// length and waveform. Needs ffmpeg.
pub fn prepare_voice(path: &Path) -> Result<Prepared, String> {
    let meta = std::fs::metadata(path).map_err(|_| "file not readable".to_string())?;
    if meta.len() > MAX_BYTES {
        return Err(format!("larger than {} MB", MAX_BYTES >> 20));
    }
    let data = ffmpeg(path, &["-vn", "-ac", "1", "-ar", "48000", "-c:a", "libopus", "-b:a", "32k", "-application", "voip", "-f", "ogg"])
        .ok_or("ffmpeg could not encode the recording")?;
    // Samples at 8 kHz for the length and the waveform.
    let pcm: Vec<i16> = ffmpeg(path, &["-vn", "-ac", "1", "-ar", "8000", "-f", "s16le"])
        .unwrap_or_default()
        .chunks_exact(2)
        .map(|c| i16::from_le_bytes([c[0], c[1]]))
        .collect();
    let secs = (pcm.len() as f64 / 8000.0).round().max(1.0) as u32;
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    Ok(Prepared { kind: "voice", mime: "audio/ogg; codecs=opus".into(), data, thumb: None, size: None, secs, name, waveform: Some(waveform(&pcm)) })
}

/// 64 loudness values 0–100 (RMS per slice, scaled to the loudest slice).
pub fn waveform(pcm: &[i16]) -> Vec<u8> {
    const N: usize = 64;
    if pcm.is_empty() {
        return vec![0; N];
    }
    let rms: Vec<f64> = (0..N)
        .map(|k| {
            let (a, b) = (k * pcm.len() / N, ((k + 1) * pcm.len() / N).max(k * pcm.len() / N + 1).min(pcm.len()));
            let s = &pcm[a.min(b - 1)..b];
            (s.iter().map(|&v| (v as f64).powi(2)).sum::<f64>() / s.len() as f64).sqrt()
        })
        .collect();
    let max = rms.iter().cloned().fold(0.0, f64::max);
    rms.iter().map(|r| if max > 0.0 { (r / max * 100.0).round() as u8 } else { 0 }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mimes() {
        assert_eq!(mime_of("pdf"), "application/pdf");
        assert_eq!(mime_of("JPG".to_ascii_lowercase().as_str()), "image/jpeg");
        assert_eq!(mime_of("xyz"), "application/octet-stream");
    }

    #[test]
    fn waveform_scales_to_the_loudest_slice() {
        let mut pcm = vec![0i16; 6400];
        for v in &mut pcm[3200..3300] {
            *v = 8000;
        }
        let w = waveform(&pcm);
        assert_eq!(w.len(), 64);
        assert_eq!(w[32], 100);
        assert_eq!(w[0], 0);
        assert_eq!(waveform(&[]), vec![0; 64]);
        assert_eq!(waveform(&[5, 5, 5]).len(), 64);
    }

    #[test]
    fn voice_note_is_opus_in_ogg() {
        if Command::new("ffmpeg").arg("-version").stdout(Stdio::null()).status().is_err() {
            return;
        }
        // 2 s of a 440 Hz tone, 16 kHz mono WAV (as luneod records).
        let pcm: Vec<i16> = (0..32_000).map(|i| ((i as f32 * 440.0 * std::f32::consts::TAU / 16_000.0).sin() * 8000.0) as i16).collect();
        let mut w = Vec::new();
        let data = (pcm.len() * 2) as u32;
        w.extend_from_slice(b"RIFF");
        w.extend_from_slice(&(36 + data).to_le_bytes());
        w.extend_from_slice(b"WAVEfmt ");
        for v in [16u32.to_le_bytes(), [1, 0, 1, 0], 16_000u32.to_le_bytes(), 32_000u32.to_le_bytes(), [2, 0, 16, 0]] {
            w.extend_from_slice(&v);
        }
        w.extend_from_slice(b"data");
        w.extend_from_slice(&data.to_le_bytes());
        for s in &pcm {
            w.extend_from_slice(&s.to_le_bytes());
        }
        let p = std::env::temp_dir().join(format!("luneo-wa-voice-{}.wav", std::process::id()));
        std::fs::write(&p, &w).unwrap();
        let r = prepare_voice(&p).unwrap();
        let _ = std::fs::remove_file(&p);
        assert_eq!(r.kind, "voice");
        assert_eq!(r.mime, "audio/ogg; codecs=opus");
        assert_eq!(&r.data[..4], b"OggS");
        assert!(r.data.windows(8).any(|x| x == b"OpusHead"));
        assert_eq!(r.secs, 2);
        let wf = r.waveform.unwrap();
        assert_eq!(wf.len(), 64);
        assert!(wf.iter().all(|&v| v > 80));
    }

    #[test]
    fn slow_children_are_stopped() {
        let mut cmd = Command::new("sleep");
        cmd.arg("30");
        let t = Instant::now();
        assert!(output(cmd, Duration::from_millis(200)).is_none());
        assert!(t.elapsed() < Duration::from_secs(5));
        let mut cmd = Command::new("echo");
        cmd.arg("hi");
        assert_eq!(output(cmd, CHILD_LIMIT), Some((true, b"hi\n".to_vec())));
    }

    #[test]
    fn text_file_is_a_document() {
        let p = std::env::temp_dir().join(format!("luneo-wa-test-{}.txt", std::process::id()));
        std::fs::write(&p, b"hello").unwrap();
        let r = prepare(&p).unwrap();
        let _ = std::fs::remove_file(&p);
        assert_eq!(r.kind, "document");
        assert_eq!(r.mime, "text/plain");
        assert_eq!(r.data, b"hello");
    }
}
