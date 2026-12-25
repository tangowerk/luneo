//! Pictures on their way into a note: pasted, dropped or picked, as PNG or JPEG into the notes folder.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::SystemTime;

use luneo_kit::images::read_limited;
use luneo_kit::{Cx, desk};
use luneo_notes_store::{Store, text};
use serde_json::json;

use crate::Notes;

pub enum From {
    File(PathBuf),
    /// From the clipboard.
    Data(Vec<u8>),
}

/// Whether a file is a picture by its name.
pub fn is_picture(p: &Path) -> bool {
    let e = p.extension().unwrap_or_default().to_string_lossy().to_lowercase();
    ["png", "jpg", "jpeg", "webp", "gif", "bmp", "tif", "tiff", "avif", "heic", "jxl"].contains(&e.as_str())
}

/// Whether a JPEG says that it lies on its side or head (EXIF): phones save them so.
fn turned(d: &[u8]) -> bool {
    let mut i = 2;
    while d.starts_with(&[0xff, 0xd8]) && i + 4 <= d.len() && d[i] == 0xff && d[i + 1] != 0xda {
        let len = u16::from_be_bytes([d[i + 2], d[i + 3]]) as usize;
        let Some(b) = d.get(i + 4..i + 2 + len.max(2)) else { return false };
        if d[i + 1] == 0xe1
            && let Some(x) = b.strip_prefix(b"Exif\0\0")
        {
            return orientation(x).is_some_and(|o| (2..=8).contains(&o));
        }
        i += 2 + len;
    }
    false
}

fn orientation(x: &[u8]) -> Option<u16> {
    let big = x.starts_with(b"MM");
    let u16_at = |i: usize| x.get(i..i + 2).map(|b| if big { u16::from_be_bytes([b[0], b[1]]) } else { u16::from_le_bytes([b[0], b[1]]) });
    let at = x.get(4..8).map(|b| if big { u32::from_be_bytes([b[0], b[1], b[2], b[3]]) } else { u32::from_le_bytes([b[0], b[1], b[2], b[3]]) })? as usize;
    let n = u16_at(at)? as usize;
    (0..n).map(|k| at + 2 + k * 12).find(|&e| u16_at(e) == Some(0x112)).and_then(|e| u16_at(e + 8))
}

/// The picture as PNG, or a turned JPEG upright.
fn converted(from: &From, codec: &str) -> Result<Vec<u8>, String> {
    let mut c = luneo_proto::spawn::command("ffmpeg");
    c.args(["-v", "error", "-nostdin", "-i"]);
    match from {
        From::File(p) => {
            let mut f = std::ffi::OsString::from("file:");
            f.push(p);
            c.arg(f).stdin(Stdio::null());
        }
        From::Data(_) => _ = c.arg("pipe:0").stdin(Stdio::piped()),
    }
    c.args(["-frames:v", "1", "-c:v", codec, "-q:v", "2", "-f", "image2pipe", "pipe:1"]).stdout(Stdio::piped()).stderr(Stdio::null());
    let mut p = c.spawn().map_err(|e| format!("ffmpeg: {e}"))?;
    let mut out = Vec::new();
    std::thread::scope(|s| {
        if let (Some(mut i), From::Data(d)) = (p.stdin.take(), from) {
            s.spawn(move || _ = i.write_all(d));
        }
        if let Some(mut o) = p.stdout.take() {
            let _ = o.read_to_end(&mut out);
        }
    });
    let ok = p.wait().is_ok_and(|s| s.success());
    if ok && !out.is_empty() { Ok(out) } else { Err("this picture can't be read".into()) }
}

fn keep(s: &Store, from: From) -> Result<String, String> {
    let (name, data) = match &from {
        From::File(p) => (p.file_stem().unwrap_or_default().to_string_lossy().into_owned(), read_limited(p)?),
        From::Data(d) => (format!("pasted-{}", text::day(SystemTime::now())), d.clone()),
    };
    let data = match &data {
        d if turned(d) => converted(&from, "mjpeg")?,
        d if d.starts_with(b"\x89PNG") || d.starts_with(&[0xff, 0xd8]) => data,
        _ => converted(&from, "png")?,
    };
    s.keep_picture(&name, &data)
}

impl Notes {
    /// Keeps pictures and shows them in the note at the cursor.
    pub fn put_pictures(&mut self, cx: &mut Cx<Self>, from: Vec<From>) {
        let (s, seat) = (self.store.clone(), self.seat);
        cx.spawn(
            move || from.into_iter().map(|f| keep(&s, f)).collect::<Vec<_>>(),
            move |a: &mut Notes, cx, r| {
                let mut said = None;
                for r in r {
                    match r {
                        Ok(f) if a.seat == seat => {
                            a.page.put_line(&Store::picture_line(&a.open.folder, &f), false);
                            a.changed(cx);
                        }
                        Ok(f) => {
                            let _ = std::fs::remove_file(a.store.root().join(f));
                            said = Some("Another note was opened meanwhile: the picture wasn't put in".to_string());
                        }
                        Err(e) => said = Some(format!("Picture not put in: {e}")),
                    }
                }
                if let Some(s) = said {
                    a.say(cx, s);
                }
                cx.redraw();
            },
        );
    }

    /// Asks for picture files.
    pub fn pick_pictures(&mut self, cx: &mut Cx<Self>) {
        let seat = self.seat;
        let ask = || desk::luneod("app.pick", json!({ "app": "notes", "title": "Put pictures into the note", "multiple": true }), None);
        cx.spawn(ask, move |a: &mut Notes, cx, r| match r {
            Ok(v) => {
                let f: Vec<From> = v["files"].as_array().into_iter().flatten().filter_map(|f| f.as_str()).map(|f| From::File(f.into())).collect();
                if !f.is_empty() && a.seat == seat {
                    a.put_pictures(cx, f);
                }
            }
            Err(e) => a.say(cx, format!("No file dialog ({e}); a picture can be pasted or dropped here")),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_turned_photo_is_seen() {
        let photo = |o: u8| {
            let mut d = vec![0xff, 0xd8, 0xff, 0xe1, 0, 34];
            d.extend(b"Exif\0\0II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0");
            d.extend([o, 0, 0, 0, 0, 0, 0, 0]);
            d
        };
        assert!(turned(&photo(6)) && !turned(&photo(1)));
        for n in 0..40 {
            turned(&photo(6)[..n.min(38)]);
        }
        assert!(!turned(b"\x89PNG"));
        assert!(is_picture(Path::new("/a/B.JPG")) && !is_picture(Path::new("/a/b.txt")));
    }
}
