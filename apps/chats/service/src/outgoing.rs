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
/// Largest video sent as a video (WhatsApp's FAQ: 64 MB); larger ones go out as documents.
/// luneod shrinks bigger videos before they get here.
pub const VIDEO_MAX: u64 = 64_000_000;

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
    /// A video that plays as a looping GIF (an animated GIF converted to MP4).
    pub gif: bool,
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

#[cfg(test)]
thread_local! {
    /// Tests: behave as if ffmpeg were not installed (this thread only).
    static NO_FFMPEG: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The ffmpeg program (a missing one in tests that ask for it).
fn ffmpeg_bin() -> &'static str {
    #[cfg(test)]
    if NO_FFMPEG.with(|c| c.get()) {
        return "luneo-wa-test-no-ffmpeg";
    }
    "ffmpeg"
}

/// ffmpeg reading `input`, writing one encoded output to stdout.
fn ffmpeg(input: &Path, args: &[&str]) -> Option<Vec<u8>> {
    let mut cmd = Command::new(ffmpeg_bin());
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

/// The inline thumbnail: a small JPEG, longest side at most 100 px.
const THUMB: &[&str] = &[
    "-frames:v",
    "1",
    "-vf",
    "scale=w='min(100,iw)':h='min(100,ih)':force_original_aspect_ratio=decrease",
    "-q:v",
    "6",
    "-f",
    "mjpeg",
];

/// Longest side of a sent image (WhatsApp's HD limit); larger images are scaled down.
pub const MAX_SIDE: u32 = 4096;
/// Largest image sent as it is; larger JPEGs are encoded again.
const MAX_IMAGE_BYTES: u64 = 16 << 20;

/// Image type by content (a pasted or dropped file may carry another or no extension).
pub fn sniff(head: &[u8]) -> Option<&'static str> {
    if head.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if head.starts_with(&[0xff, 0xd8, 0xff]) {
        Some("image/jpeg")
    } else if head.starts_with(b"GIF87a") || head.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if head.len() >= 12 && &head[..4] == b"RIFF" && &head[8..12] == b"WEBP" {
        Some("image/webp")
    } else if is_bmp(head) {
        Some("image/bmp")
    } else {
        None
    }
}

/// A BMP file header: "BM", then (after the file size and two reserved words) a pixel offset
/// past the headers and a known DIB header size. Text starting with "BM" doesn't pass.
fn is_bmp(h: &[u8]) -> bool {
    if h.len() < 18 || !h.starts_with(b"BM") {
        return false;
    }
    let u32_at = |i: usize| u32::from_le_bytes([h[i], h[i + 1], h[i + 2], h[i + 3]]);
    let dib = u32_at(14);
    h[6..10] == [0, 0, 0, 0] && matches!(dib, 12 | 40 | 52 | 56 | 64 | 108 | 124) && u32_at(10) >= 14 + dib
}

fn head(path: &Path) -> Vec<u8> {
    let mut b = vec![0u8; 32];
    let n = std::fs::File::open(path).and_then(|mut f| f.read(&mut b)).unwrap_or(0);
    b.truncate(n);
    b
}

/// Frames of a GIF (1 for a still).
fn gif_frames(path: &Path) -> u32 {
    let mut cmd = Command::new("ffprobe");
    cmd.args(["-v", "error", "-count_frames", "-select_streams", "v:0", "-show_entries", "stream=nb_read_frames", "-of", "default=nw=1"])
        .arg(path);
    output(cmd, CHILD_LIMIT)
        .and_then(|(_, o)| String::from_utf8_lossy(&o).lines().find_map(|l| l.strip_prefix("nb_read_frames=")?.trim().parse().ok()))
        .unwrap_or(1)
}

/// A temporary file of this process, unique per call (files of several chats may be prepared at once).
fn tmp(ext: &str) -> std::path::PathBuf {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    std::env::temp_dir().join(format!("luneo-wa-out-{}-{n}.{ext}", std::process::id()))
}

fn thumb_of_jpeg(data: &[u8]) -> Option<Vec<u8>> {
    let t = tmp("jpg");
    let thumb = std::fs::write(&t, data).ok().and_then(|_| ffmpeg(&t, THUMB));
    let _ = std::fs::remove_file(&t);
    thumb
}

/// Why an image could not be prepared.
enum NoImage {
    /// ffmpeg is missing or didn't finish: the file goes as a document.
    Unavailable,
    /// ffmpeg ran and rejected the file: it is damaged.
    Rejected,
}

/// An image as WhatsApp shows it inline: JPEG (others converted, transparency onto white),
/// longest side at most MAX_SIDE, with its size and thumbnail.
fn image(path: &Path, mime: &str, name: String) -> Result<Prepared, NoImage> {
    let len = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    let as_is = (mime == "image/jpeg" && len <= MAX_IMAGE_BYTES)
        .then(|| std::fs::read(path).ok())
        .flatten()
        .filter(|d| jpeg_size(d).is_some_and(|(w, h)| w.max(h) <= MAX_SIDE));
    let data = match as_is {
        Some(d) => d,
        None => {
            let vf = format!(
                "scale=w='min(iw,{MAX_SIDE})':h='min(ih,{MAX_SIDE})':force_original_aspect_ratio=decrease,\
                 format=rgba,split[b][f];[b]drawbox=c=white@1:replace=1:t=fill[w];[w][f]overlay,format=yuvj420p"
            );
            let mut cmd = Command::new(ffmpeg_bin());
            cmd.args(["-v", "error", "-nostdin", "-i"]).arg(path).args(["-frames:v", "1", "-vf", &vf, "-q:v", "3", "-f", "mjpeg", "-"]);
            match output(cmd, CHILD_LIMIT) {
                Some((true, d)) if !d.is_empty() => d,
                Some(_) => return Err(NoImage::Rejected),
                None => return Err(NoImage::Unavailable),
            }
        }
    };
    let size = jpeg_size(&data);
    let thumb = thumb_of_jpeg(&data);
    Ok(Prepared { kind: "image", mime: "image/jpeg".into(), data, thumb, size, secs: 0, name, waveform: None, gif: false })
}

/// An animated GIF as WhatsApp sends one: a silent H.264 MP4 played as a looping GIF.
fn animated_gif(path: &Path, name: String) -> Option<Prepared> {
    let t = tmp("mp4");
    let mut cmd = Command::new("ffmpeg");
    cmd.args(["-v", "error", "-nostdin", "-y", "-i"]).arg(path).args([
        "-vf",
        "scale=trunc(iw/2)*2:trunc(ih/2)*2",
        "-pix_fmt",
        "yuv420p",
        "-c:v",
        "libx264",
        "-an",
        "-movflags",
        "+faststart",
    ]);
    cmd.arg(&t);
    let ok = output(cmd, CHILD_LIMIT).is_some_and(|(ok, _)| ok);
    let data = ok.then(|| std::fs::read(&t).ok()).flatten().filter(|d| !d.is_empty());
    let (size, secs) = if data.is_some() { probe(&t) } else { (None, 0.0) };
    let thumb = data.as_ref().and_then(|_| ffmpeg(&t, THUMB));
    let _ = std::fs::remove_file(&t);
    let secs = (secs.round() as u32).max(1);
    Some(Prepared { kind: "video", mime: "video/mp4".into(), data: data?, thumb, size, secs, name, waveform: None, gif: true })
}

pub fn prepare(path: &Path) -> Result<Prepared, String> {
    let meta = std::fs::metadata(path).map_err(|_| "file not readable".to_string())?;
    if !meta.is_file() {
        return Err("not a file".into());
    }
    if meta.len() > MAX_BYTES {
        return Err(format!("larger than {} MB", MAX_BYTES >> 20));
    }
    let e = ext(path);
    let sniffed = sniff(&head(path));
    let mime = sniffed.unwrap_or(mime_of(&e));
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let read = || std::fs::read(path).map_err(|_| "file not readable".to_string());
    let doc = |data: Vec<u8>| Prepared {
        kind: "document",
        mime: mime.into(),
        data,
        thumb: None,
        size: None,
        secs: 0,
        name: name.clone(),
        waveform: None,
        gif: false,
    };
    if mime == "image/gif" && gif_frames(path) > 1 {
        return match animated_gif(path, name.clone()) {
            Some(p) => Ok(p),
            None => Ok(doc(read()?)),
        };
    }
    if mime.starts_with("image/") {
        return match image(path, mime, name.clone()) {
            Ok(p) => Ok(p),
            // A file whose content is a known image type and that ffmpeg rejects is damaged: sending
            // it as a file would only pass the damage on. Other types (HEIC …) and a missing ffmpeg:
            // a document.
            Err(NoImage::Rejected) if sniffed.is_some() => Err("the image could not be read (damaged?)".into()),
            Err(_) => Ok(doc(read()?)),
        };
    }
    if mime.starts_with("video/") {
        let (size, secs) = probe(path);
        // WhatsApp plays MP4 (H.264/AAC); other containers go out as documents.
        if mime == "video/mp4" && size.is_some() && meta.len() <= VIDEO_MAX {
            return Ok(Prepared {
                kind: "video",
                mime: mime.into(),
                data: read()?,
                thumb: ffmpeg(path, THUMB),
                size,
                secs: secs.round() as u32,
                name,
                waveform: None,
                gif: false,
            });
        }
        return Ok(doc(read()?));
    }
    if mime.starts_with("audio/") {
        let (_, secs) = probe(path);
        let m = if e == "opus" || e == "ogg" || e == "oga" { "audio/ogg; codecs=opus" } else { mime };
        return Ok(Prepared {
            kind: "audio",
            mime: m.into(),
            data: read()?,
            thumb: None,
            size: None,
            secs: secs.round() as u32,
            name,
            waveform: None,
            gif: false,
        });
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
    Ok(Prepared { kind: "voice", mime: "audio/ogg; codecs=opus".into(), data, thumb: None, size: None, secs, name, waveform: Some(waveform(&pcm)), gif: false })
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

    fn have_ffmpeg() -> bool {
        Command::new("ffmpeg").arg("-version").stdout(Stdio::null()).status().is_ok()
    }

    /// An image made by ffmpeg's test source, written as `name` (its extension picks the format).
    fn test_image(name: &str, size: &str, extra: &[&str]) -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!("luneo-wa-img-{}-{name}", std::process::id()));
        let mut cmd = Command::new("ffmpeg");
        cmd.args(["-v", "error", "-nostdin", "-y", "-f", "lavfi", "-i", &format!("testsrc=size={size}:rate=5")]).args(extra).arg(&p);
        assert!(cmd.status().unwrap().success());
        p
    }

    #[test]
    fn sniffs_images_by_content() {
        assert_eq!(sniff(b"\x89PNG\r\n\x1a\n...."), Some("image/png"));
        assert_eq!(sniff(&[0xff, 0xd8, 0xff, 0xe0]), Some("image/jpeg"));
        assert_eq!(sniff(b"GIF89a.."), Some("image/gif"));
        assert_eq!(sniff(b"RIFF\0\0\0\0WEBPVP8 "), Some("image/webp"));
        assert_eq!(sniff(b"%PDF-1.7"), None);
        // Text that starts with "BM" is no bitmap; a real BMP header (40-byte DIB) is.
        assert_eq!(sniff(b"BMI values per person, measured weekly\n"), None);
        let mut bmp = b"BM".to_vec();
        for v in [70u32, 0, 54, 40, 2, 2] {
            bmp.extend_from_slice(&v.to_le_bytes());
        }
        assert_eq!(sniff(&bmp), Some("image/bmp"));
    }

    #[test]
    fn png_goes_as_photo() {
        if !have_ffmpeg() {
            return;
        }
        // An odd size, as a cut-out screenshot; the name has no image extension (sniffed).
        let png = test_image("shot.png", "1091x633", &["-frames:v", "1"]);
        let p = png.with_extension("bin");
        std::fs::rename(&png, &p).unwrap();
        let r = prepare(&p).unwrap();
        assert_eq!(r.kind, "image");
        assert_eq!(r.mime, "image/jpeg");
        assert_eq!(r.size, Some((1091, 633)));
        let t = r.thumb.expect("thumbnail");
        assert_eq!(jpeg_size(&t), Some((100, 58)));
        // Without ffmpeg a valid PNG still goes, as a document.
        NO_FFMPEG.with(|c| c.set(true));
        let r = prepare(&p);
        NO_FFMPEG.with(|c| c.set(false));
        assert_eq!(r.unwrap().kind, "document");
        // Cut off (the 64 KiB clipboard bug): refused, not sent as a broken file.
        let d = std::fs::read(&p).unwrap();
        std::fs::write(&p, &d[..d.len() / 2]).unwrap();
        assert!(prepare(&p).is_err());
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn large_and_odd_images() {
        if !have_ffmpeg() {
            return;
        }
        let big = test_image("big.jpg", "5000x1000", &["-frames:v", "1"]);
        let r = prepare(&big).unwrap();
        assert_eq!((r.kind, r.size), ("image", Some((4096, 819))));
        let _ = std::fs::remove_file(&big);
        let still = test_image("still.gif", "320x240", &["-frames:v", "1"]);
        let r = prepare(&still).unwrap();
        assert_eq!((r.kind, r.size), ("image", Some((320, 240))));
        let _ = std::fs::remove_file(&still);
        let webp = test_image("pic.webp", "320x240", &["-frames:v", "1"]);
        assert_eq!(prepare(&webp).unwrap().kind, "image");
        let _ = std::fs::remove_file(&webp);
        let anim = test_image("anim.gif", "64x48", &["-frames:v", "6"]);
        let r = prepare(&anim).unwrap();
        assert_eq!((r.kind, r.mime.as_str(), r.gif, r.size), ("video", "video/mp4", true, Some((64, 48))));
        assert!(r.thumb.is_some());
        let _ = std::fs::remove_file(&anim);
    }

    #[test]
    fn text_starting_with_bm_is_a_document() {
        let p = std::env::temp_dir().join(format!("luneo-wa-test-{}-bmi.csv", std::process::id()));
        std::fs::write(&p, b"BMI values per person, measured weekly\n22.1,23.4\n").unwrap();
        let r = prepare(&p).unwrap();
        let _ = std::fs::remove_file(&p);
        assert_eq!(r.kind, "document");
    }

    #[test]
    fn pdf_is_a_document() {
        let p = std::env::temp_dir().join(format!("luneo-wa-test-{}.pdf", std::process::id()));
        std::fs::write(&p, b"%PDF-1.4\n%%EOF\n").unwrap();
        let r = prepare(&p).unwrap();
        let _ = std::fs::remove_file(&p);
        assert_eq!((r.kind, r.mime.as_str()), ("document", "application/pdf"));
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
