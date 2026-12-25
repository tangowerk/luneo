//! The file chooser's preview of the selected entry (B-173 step 4): PNG/JPEG/SVG as they are,
//! a PDF's first page (pdftoppm) and a frame of a video or another image type (ffmpeg) rendered
//! into the runtime dir off the loop, the start of a text file, a folder's content. Anything else
//! shows only its details.
//!
//! Renders wait for the selection to rest ([`SETTLE`]) and are cached per file version in
//! `$XDG_RUNTIME_DIR/luneo-fcprev-<pid>`, which goes away when the dialog closes.

use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use calloop::timer::{TimeoutAction, Timer};

use crate::app::App;

/// The selection rests this long before a PDF or video is rendered.
const SETTLE: Duration = Duration::from_millis(140);
/// A render taking longer is killed (a file on a slow drive, a broken video).
const RENDER_MAX: Duration = Duration::from_secs(6);
/// Rendered previews are this wide (2× the details column).
const PX: u32 = 480;
/// Text read for a preview, and the lines kept.
const TEXT_BYTES: usize = 8 << 10;
const TEXT_LINES: usize = 40;
/// Names listed for a folder; the count goes on up to [`COUNT_MAX`].
const FOLDER_NAMES: usize = 40;
const COUNT_MAX: usize = 100_000;

const IMAGE: [&str; 4] = ["png", "jpg", "jpeg", "svg"];
const FRAME: [&str; 20] = [
    "mp4", "mkv", "webm", "mov", "avi", "m4v", "mpg", "mpeg", "wmv", "flv", "ogv", "webp", "gif", "bmp", "tif", "tiff", "heic",
    "heif", "avif", "jxl",
];

#[derive(Clone, Debug, PartialEq)]
pub enum Look {
    /// Nothing beyond the details.
    None,
    /// Being rendered.
    Pending,
    /// An image file to draw (the file itself or a rendered frame/page).
    Image(PathBuf),
    Text(Vec<String>),
    /// Names (folder first flag) and how many entries the folder has.
    Folder(Vec<(String, bool)>, usize),
}

#[derive(Clone, Debug)]
pub struct Preview {
    pub of: PathBuf,
    pub look: Look,
}

fn ext(p: &Path) -> String {
    p.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default()
}

fn cache_dir() -> PathBuf {
    let base = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    base.join(format!("luneo-fcprev-{}", std::process::id()))
}

/// The rendered preview of `p` as it is now (path, size and time in the name).
fn cached(p: &Path) -> Option<PathBuf> {
    let m = std::fs::metadata(p).ok()?;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (p, m.len(), m.modified().ok()).hash(&mut h);
    Some(cache_dir().join(format!("{:016x}.png", h.finish())))
}

/// The dialog closed: its renders go.
pub fn clear() {
    let _ = std::fs::remove_dir_all(cache_dir());
}

/// Makes the preview follow the selected entry (called before each paint).
pub fn follow(app: &mut App) {
    let Some(d) = app.ui.fc.open.as_mut() else { return };
    let Some(path) = super::current(d).map(|e| super::full(d, e)) else {
        d.pv = None;
        return;
    };
    if d.pv.as_ref().is_some_and(|p| p.of == path) {
        return;
    }
    let is_dir = super::current(d).is_some_and(|e| e.dir);
    let look = if is_dir { folder(&path) } else { quick(&path) };
    let wait = look == Look::Pending;
    d.pv = Some(Preview { of: path.clone(), look });
    if wait {
        later(app, path);
    }
}

/// What can be shown at once; Pending when it needs a render.
fn quick(p: &Path) -> Look {
    let e = ext(p);
    if IMAGE.contains(&e.as_str()) {
        return Look::Image(p.to_path_buf());
    }
    if e == "pdf" || FRAME.contains(&e.as_str()) {
        return match cached(p) {
            Some(c) if c.is_file() => Look::Image(c),
            Some(_) => Look::Pending,
            None => Look::None,
        };
    }
    text(p).map_or(Look::None, Look::Text)
}

/// The start of a text file: valid UTF-8 (a cut last character allowed) without NUL bytes.
pub fn text(p: &Path) -> Option<Vec<String>> {
    use std::io::Read;
    // Before opening: opening a FIFO nobody writes to would block the event loop.
    if !std::fs::metadata(p).ok()?.is_file() {
        return None;
    }
    let mut f = std::fs::File::open(p).ok()?;
    let mut buf = vec![0u8; TEXT_BYTES];
    let mut n = 0;
    while n < buf.len() {
        match f.read(&mut buf[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(_) => return None,
        }
    }
    buf.truncate(n);
    text_of(&buf, n == TEXT_BYTES)
}

pub fn text_of(buf: &[u8], cut: bool) -> Option<Vec<String>> {
    if buf.is_empty() || buf.contains(&0) {
        return None;
    }
    let s = match std::str::from_utf8(buf) {
        Ok(s) => s,
        // Only a character cut at the end of what was read is fine.
        Err(e) if cut && e.error_len().is_none() => std::str::from_utf8(&buf[..e.valid_up_to()]).ok()?,
        Err(_) => return None,
    };
    Some(s.lines().take(TEXT_LINES).map(|l| l.replace('\t', "    ")).collect())
}

/// A folder's entries: folders first, names in natural order; hidden ones left out.
fn folder(p: &Path) -> Look {
    let Ok(rd) = std::fs::read_dir(p) else { return Look::None };
    let mut v: Vec<super::model::Entry> = Vec::new();
    let mut n = 0;
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        n += 1;
        if n > COUNT_MAX {
            break;
        }
        if v.len() < 4 * FOLDER_NAMES {
            let dir = e.file_type().is_ok_and(|t| t.is_dir());
            v.push(super::model::Entry { name, dir, size: 0, mtime: 0, at: None });
        }
    }
    super::model::sort(&mut v);
    Look::Folder(v.into_iter().take(FOLDER_NAMES).map(|e| (e.name, e.dir)).collect(), n)
}

/// Renders `path` once the selection rested on it.
fn later(app: &mut App, path: PathBuf) {
    let _ = app.handle().insert_source(Timer::from_duration(SETTLE), move |_, _, app: &mut App| {
        let still = app.ui.fc.open.as_ref().and_then(|d| d.pv.as_ref()).is_some_and(|p| p.of == path && p.look == Look::Pending);
        if still {
            let path = path.clone();
            let p2 = path.clone();
            crate::files::background(app, move || render(&p2), move |app, r: Option<PathBuf>| {
                let Some(d) = app.ui.fc.open.as_mut() else { return };
                let Some(pv) = d.pv.as_mut().filter(|p| p.of == path) else { return };
                pv.look = r.map_or(Look::None, Look::Image);
                super::view::draw(app);
            });
        }
        TimeoutAction::Drop
    });
}

/// Off the loop: the first PDF page or a video frame as a PNG in the cache.
fn render(p: &Path) -> Option<PathBuf> {
    let out = cached(p)?;
    std::fs::create_dir_all(out.parent()?).ok()?;
    let tmp = out.with_extension("part.png");
    let ok = if ext(p) == "pdf" {
        let mut c = crate::spawn::command("pdftoppm");
        c.args(["-png", "-singlefile", "-f", "1", "-l", "1", "-scale-to", &PX.to_string()]).arg(p).arg(tmp.with_extension(""));
        run(c)
    } else {
        // A second in (past black intros), or the very first frame of short clips and images.
        frame(p, &tmp, Some("1")) || frame(p, &tmp, None)
    };
    if !ok || !tmp.is_file() {
        let _ = std::fs::remove_file(&tmp);
        return None;
    }
    std::fs::rename(&tmp, &out).ok()?;
    Some(out)
}

fn frame(p: &Path, out: &Path, at: Option<&str>) -> bool {
    let mut c = crate::spawn::command("ffmpeg");
    c.args(["-v", "error", "-nostdin", "-y"]);
    if let Some(t) = at {
        c.args(["-ss", t]);
    }
    c.arg("-i").arg(p).args(["-frames:v", "1", "-vf", &format!("scale='min({PX},iw)':-2"), "-f", "image2", "-c:v", "png"]).arg(out);
    run(c) && std::fs::metadata(out).is_ok_and(|m| m.len() > 0)
}

/// Runs `c` quietly, killed after [`RENDER_MAX`].
fn run(mut c: std::process::Command) -> bool {
    let Ok(mut child) = c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn() else { return false };
    let t0 = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(s)) => return s.success(),
            Ok(None) if t0.elapsed() < RENDER_MAX => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_is_utf8_without_nul() {
        assert_eq!(text_of(b"a\tb\nc\n", false), Some(vec!["a    b".into(), "c".into()]));
        assert_eq!(text_of(b"\x89PNG\r\n\x1a\n\0\0", false), None);
        // A character cut by the read limit is fine, a broken one inside is not.
        assert_eq!(text_of("aü".as_bytes().split_at(2).0, true), Some(vec!["a".into()]));
        assert_eq!(text_of(b"a\xffb", true), None);
        assert_eq!(text_of(b"", false), None);
    }
}
