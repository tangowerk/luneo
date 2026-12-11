//! Files to send: what kind of message a file becomes, converted where WhatsApp wants it
//! (images as JPEG), with the small inline thumbnail and the size/length recipients see first.
//! Uses ffmpeg/ffprobe (luneo's media viewer needs them anyway); without them images still go
//! out as JPEG when they are JPEG already, everything else as a document.
use std::path::Path;
use std::process::{Command, Stdio};

/// Largest file sent (read into memory for encryption).
pub const MAX_BYTES: u64 = 100 << 20;

pub struct Prepared {
    /// image, video, audio, document
    pub kind: &'static str,
    pub mime: String,
    pub data: Vec<u8>,
    pub thumb: Option<Vec<u8>>,
    pub size: Option<(u32, u32)>,
    pub secs: u32,
    /// The file name (documents show it).
    pub name: String,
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

/// ffmpeg reading `input`, writing one encoded output to stdout.
fn ffmpeg(input: &Path, args: &[&str]) -> Option<Vec<u8>> {
    let out = Command::new("ffmpeg")
        .args(["-v", "error", "-nostdin", "-i"])
        .arg(input)
        .args(args)
        .arg("-")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    (out.status.success() && !out.stdout.is_empty()).then_some(out.stdout)
}

/// Width, height and seconds of the first video stream (or of the file, for audio).
fn probe(path: &Path) -> (Option<(u32, u32)>, f64) {
    let Ok(out) = Command::new("ffprobe")
        .args(["-v", "error", "-select_streams", "v:0", "-show_entries", "stream=width,height:format=duration", "-of", "default=nw=1"])
        .arg(path)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
    else {
        return (None, 0.0);
    };
    let s = String::from_utf8_lossy(&out.stdout);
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
    let doc = |data: Vec<u8>| Prepared { kind: "document", mime: mime.into(), data, thumb: None, size: None, secs: 0, name: name.clone() };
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
        let tmp = std::env::temp_dir().join(format!("luneo-wa-out-{}.jpg", std::process::id()));
        let thumb = std::fs::write(&tmp, &data).ok().and_then(|_| ffmpeg(&tmp, THUMB));
        let _ = std::fs::remove_file(&tmp);
        return Ok(Prepared { kind: "image", mime: "image/jpeg".into(), data, thumb, size, secs: 0, name });
    }
    if mime.starts_with("video/") || e == "gif" {
        let (size, secs) = probe(path);
        // WhatsApp plays MP4 (H.264/AAC); other containers go out as documents.
        if mime == "video/mp4" && size.is_some() {
            return Ok(Prepared { kind: "video", mime: mime.into(), data: read()?, thumb: ffmpeg(path, THUMB), size, secs: secs.round() as u32, name });
        }
        return Ok(doc(read()?));
    }
    if mime.starts_with("audio/") {
        let (_, secs) = probe(path);
        let m = if e == "opus" || e == "ogg" || e == "oga" { "audio/ogg; codecs=opus" } else { mime };
        return Ok(Prepared { kind: "audio", mime: m.into(), data: read()?, thumb: None, size: None, secs: secs.round() as u32, name });
    }
    Ok(doc(read()?))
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
