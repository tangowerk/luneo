//! What happens with a capture: PNG file + clipboard + toast, OCR text, colour, ask AI.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use super::Mode;
use super::wl::Shot;
use crate::app::App;
use crate::notify::{ImageHint, Request};

/// Runs `work` on a thread and `then` with its result on the loop.
pub fn background<T: Send + 'static>(
    app: &mut App,
    name: &str,
    work: impl FnOnce() -> T + Send + 'static,
    then: impl FnOnce(&mut App, T) + 'static,
) {
    let (tx, rx) = calloop::channel::channel::<T>();
    let mut then = Some(then);
    let token = std::rc::Rc::new(std::cell::Cell::new(None));
    let tok = token.clone();
    let ok = app.handle().insert_source(rx, move |ev, _, app: &mut App| {
        // One message (or the thread died): the source is done either way.
        if let Some(t) = tok.take() {
            app.handle().remove(t);
        }
        if let calloop::channel::Event::Msg(v) = ev
            && let Some(f) = then.take()
        {
            f(app, v);
        }
    });
    let Ok(t) = ok else { return };
    token.set(Some(t));
    let spawned = std::thread::Builder::new().name(name.into()).spawn(move || {
        let _ = tx.send(work());
    });
    if spawned.is_err()
        && let Some(t) = token.take()
    {
        app.handle().remove(t);
    }
}

/// PNG bytes (RGB, fast compression) of a shot.
pub fn png(s: &Shot) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity((s.w * s.h) as usize);
    {
        let mut enc = png::Encoder::new(&mut out, s.w, s.h);
        enc.set_color(png::ColorType::Rgb);
        enc.set_depth(png::BitDepth::Eight);
        enc.set_compression(png::Compression::Fast);
        let mut w = enc.write_header().map_err(|e| e.to_string())?;
        let rgb: Vec<u8> = s.px.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]).collect();
        w.write_image_data(&rgb).map_err(|e| e.to_string())?;
    }
    Ok(out)
}

/// The screenshot folder: `[capture] dir`, else XDG_PICTURES_DIR/Screenshots.
pub fn shot_dir(app: &App) -> PathBuf {
    let d = app.core.config.capture.dir.trim();
    if !d.is_empty() {
        return crate::apptheme::expand(d);
    }
    user_dir("XDG_PICTURES_DIR", "Pictures").join("Screenshots")
}

/// A guest keeps its screenshots and recordings out of the user's folders: under its own state
/// dir (`$XDG_STATE_HOME/luneo-guest/Pictures` …). `[capture] *_dir` and explicit files still win.
fn guest_dir(fallback: &str) -> Option<PathBuf> {
    if !crate::guest() {
        return None;
    }
    let state = std::env::var_os("XDG_STATE_HOME").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    Some(state.join("luneo-guest").join(fallback))
}

/// An XDG user directory (`XDG_PICTURES_DIR` …): environment, user-dirs.dirs, ~/`fallback`.
pub fn user_dir(var: &str, fallback: &str) -> PathBuf {
    if let Some(d) = guest_dir(fallback) {
        return d;
    }
    let home = PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/".into()));
    if let Ok(p) = std::env::var(var) {
        return PathBuf::from(p);
    }
    let cfg = std::env::var("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(|_| home.join(".config"));
    if let Ok(s) = std::fs::read_to_string(cfg.join("user-dirs.dirs")) {
        for l in s.lines() {
            if let Some(v) = l.trim().strip_prefix(&format!("{var}=")) {
                let v = v.trim_matches('"').replace("$HOME", &home.to_string_lossy());
                return PathBuf::from(v);
            }
        }
    }
    home.join(fallback)
}

/// Local time as `YYYY-MM-DD_HH-MM-SS`.
pub fn stamp() -> String {
    // SAFETY: localtime_r writes into the tm we own.
    let tm = unsafe {
        let t = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&t, &mut tm);
        tm
    };
    format!(
        "{:04}-{:02}-{:02}_{:02}-{:02}-{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec
    )
}

/// `screenshot-YYYY-MM-DD_HH-MM-SS[-app].png`
fn file_name(class: Option<&str>) -> String {
    let app: String = class
        .unwrap_or("")
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '_' { c } else { '-' })
        .collect();
    let app = app.trim_matches('-');
    let suffix = if app.is_empty() { String::new() } else { format!("-{app}") };
    format!("screenshot-{}{suffix}.png", stamp())
}

/// A free path for `name` in `dir` (adds -2, -3 … when taken).
fn free_path(dir: &Path, name: &str) -> PathBuf {
    let p = dir.join(name);
    if !p.exists() {
        return p;
    }
    let stem = name.trim_end_matches(".png");
    (2..).map(|i| dir.join(format!("{stem}-{i}.png"))).find(|p| !p.exists()).expect("some name is free")
}

/// Hands a finished capture to its mode.
pub fn deliver(app: &mut App, mode: Mode, shot: Shot, class: Option<String>) {
    match mode {
        Mode::Shot => save(app, shot, class, false),
        Mode::Edit => save(app, shot, class, true),
        Mode::Text => ocr(app, shot),
        Mode::Ask => ask(app, shot),
        Mode::Explain | Mode::Translate => ask_fixed(app, shot, mode),
        Mode::Color | Mode::Rec => {}
    }
}

pub fn failed(app: &mut App, e: &str) {
    eprintln!("luneod: capture: {e}");
    toast(app, "Capture failed", e, None, Vec::new());
}

fn toast(app: &mut App, summary: &str, body: &str, image: Option<ImageHint>, actions: Vec<(String, String)>) -> u32 {
    let req = Request {
        app: "luneo".into(),
        summary: summary.into(),
        body: crate::notify::markup::escape(body),
        image,
        actions,
        icon: "org.gnome.Screenshot".into(),
        timeout: -1,
        ..Default::default()
    };
    crate::notify::notify(app, req)
}

/// Writes the PNG; then the usual copy + toast, or (`edit`) the annotation editor.
fn save(app: &mut App, shot: Shot, class: Option<String>, edit: bool) {
    let dir = shot_dir(app);
    let name = file_name(class.as_deref());
    background(
        app,
        "luneo-capture",
        move || -> Result<PathBuf, String> {
            let data = png(&shot)?;
            std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
            let path = free_path(&dir, &name);
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
                .map_err(|e| format!("{}: {e}", path.display()))?;
            f.write_all(&data).map_err(|e| format!("{}: {e}", path.display()))?;
            Ok(path)
        },
        move |app: &mut App, r| match r {
            Ok(path) if edit => {
                if let Err(e) = super::edit::open(app, &path, None, None) {
                    failed(app, &e);
                }
            }
            Ok(path) => saved(app, path),
            Err(e) => failed(app, &e),
        },
    );
}

/// Toast buttons; "edit" only while the editor is on.
fn buttons(list: &[(&str, &str)]) -> Vec<(String, String)> {
    list.iter().filter(|(k, _)| *k != "edit" || super::edit::on()).map(|(k, l)| (k.to_string(), l.to_string())).collect()
}

fn saved(app: &mut App, path: PathBuf) {
    if let Err(e) = crate::clipboard::copy_file(app, "image/png", &path) {
        eprintln!("luneod: screenshot to clipboard: {e}");
    }
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let actions = buttons(&[("default", "Open"), ("edit", "Edit"), ("folder", "Folder"), ("text", "Text"), ("ask", "Ask AI"), ("delete", "Delete")]);
    let nid = toast(app, "Screenshot copied", &name, Some(ImageHint::Path(path.to_string_lossy().into_owned())), actions);
    if nid != 0 {
        app.cap.shots.insert(nid, path);
        // Forget files of toasts that are long gone.
        if app.cap.shots.len() > 50 {
            let min = *app.cap.shots.keys().min().expect("not empty");
            app.cap.shots.remove(&min);
        }
    }
    crate::ipc::broadcast(app, "capture", serde_json::json!({ "saved": name }));
}

/// The editor saved and closed: toast for the annotated file (same actions as a screenshot).
pub fn edited(app: &mut App, path: PathBuf, copied: bool) {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let actions = buttons(&[("default", "Open"), ("edit", "Edit"), ("folder", "Folder"), ("delete", "Delete")]);
    let summary = if copied { "Annotated image copied" } else { "Annotated image saved" };
    let nid = toast(app, summary, &name, Some(ImageHint::Path(path.to_string_lossy().into_owned())), actions);
    if nid != 0 {
        app.cap.shots.insert(nid, path);
    }
    crate::ipc::broadcast(app, "capture", serde_json::json!({ "annotated": name }));
}

/// A screenshot toast's action. Returns false when `nid` is not one of ours.
pub fn action(app: &mut App, nid: u32, key: &str) -> bool {
    if super::video::action(app, nid, key) || super::convert::action(app, nid, key) {
        return true;
    }
    let Some(path) = app.cap.shots.get(&nid).cloned() else { return false };
    let r = match key {
        "default" => open(app, &path),
        "folder" => open(app, path.parent().unwrap_or(Path::new("/"))),
        "edit" => super::edit::open(app, &path, None, None).map(|_| ()),
        "text" | "ask" => {
            let to_ai = key == "ask";
            match load_png(&path) {
                Ok(s) if to_ai => {
                    ask(app, s);
                    Ok(())
                }
                Ok(s) => {
                    ocr(app, s);
                    Ok(())
                }
                Err(e) => Err(e),
            }
        }
        "delete" => {
            app.cap.shots.remove(&nid);
            std::fs::remove_file(&path).map_err(|e| format!("{}: {e}", path.display()))
        }
        _ => Ok(()),
    };
    if let Err(e) = r {
        failed(app, &e);
    }
    true
}

fn open(app: &mut App, path: &Path) -> Result<(), String> {
    crate::spawn::spawn(app, &["xdg-open".to_string(), path.to_string_lossy().into_owned()], None).map(|_| ())
}

/// Decodes a PNG file back into a shot (for toast actions).
pub fn load_png(path: &Path) -> Result<Shot, String> {
    let f = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut dec = png::Decoder::new(std::io::BufReader::new(f));
    dec.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut r = dec.read_info().map_err(|e| e.to_string())?;
    let mut buf = vec![0; r.output_buffer_size().ok_or("png too large")?];
    let info = r.next_frame(&mut buf).map_err(|e| e.to_string())?;
    let (w, h) = (info.width, info.height);
    let px: Vec<u8> = match info.color_type {
        png::ColorType::Rgb => buf[..(w * h * 3) as usize].chunks_exact(3).flat_map(|p| [p[0], p[1], p[2], 255]).collect(),
        png::ColorType::Rgba => buf[..(w * h * 4) as usize].to_vec(),
        png::ColorType::Grayscale => buf[..(w * h) as usize].iter().flat_map(|&g| [g, g, g, 255]).collect(),
        png::ColorType::GrayscaleAlpha => buf[..(w * h * 2) as usize].chunks_exact(2).flat_map(|p| [p[0], p[0], p[0], p[1]]).collect(),
        _ => return Err("unsupported png".into()),
    };
    Ok(Shot { w, h, px })
}

// ---------------------------------------------------------------------------------------------
// OCR

/// Shots up to this many pixels (regions, small windows) are read at twice their size.
const OCR_UPSCALE_MAX: u64 = 1_000_000;

/// PNG for tesseract and the factor it was enlarged by: small text (14 px) reads umlauts right
/// at 2× (B-038); full screens stay as they are (OCR time grows with the area).
fn ocr_input(shot: &Shot) -> Result<(Vec<u8>, u32), String> {
    if shot.w as u64 * shot.h as u64 <= OCR_UPSCALE_MAX {
        return Ok((png(&super::agent::resample(shot, shot.w * 2, shot.h * 2))?, 2));
    }
    Ok((png(shot)?, 1))
}

/// The languages tesseract reads: `[capture] ocr_languages`, or for `auto` (default) the user's
/// language (keyboard layout unless English, else the locale, like the AI's) first, then English,
/// as far as their data is installed. The main language first matters: `eng+deu` read "Prife"
/// for "Prüfe" where `deu+eng` reads it right (B-038).
pub fn ocr_languages(app: &App) -> String {
    let cfg = app.core.config.capture.ocr_languages.trim();
    if cfg != "auto" && !cfg.is_empty() {
        return cfg.to_string();
    }
    use std::sync::OnceLock;
    static INSTALLED: OnceLock<Vec<String>> = OnceLock::new();
    let installed = INSTALLED.get_or_init(|| {
        crate::spawn::command("tesseract")
            .arg("--list-langs")
            .stderr(Stdio::null())
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).lines().skip(1).map(|l| l.trim().to_string()).collect())
            .unwrap_or_default()
    });
    auto_langs(&user_lang_code(app), installed)
}

/// `de_DE.UTF-8` → `deu+eng` (installed ones only; `eng` when nothing fits).
fn auto_langs(locale: &str, installed: &[String]) -> String {
    const MAP: [(&str, &str); 16] = [
        ("de", "deu"), ("en", "eng"), ("fr", "fra"), ("es", "spa"), ("it", "ita"), ("pt", "por"), ("nl", "nld"), ("pl", "pol"),
        ("sv", "swe"), ("da", "dan"), ("nb", "nor"), ("fi", "fin"), ("cs", "ces"), ("tr", "tur"), ("ru", "rus"), ("uk", "ukr"),
    ];
    let lang = locale.split(['_', '.', '@']).next().unwrap_or("").to_lowercase();
    // `ai.language` may name the language ("German").
    let names = [("german", "de"), ("english", "en"), ("french", "fr"), ("spanish", "es"), ("italian", "it"), ("portuguese", "pt"), ("dutch", "nl"), ("polish", "pl"), ("turkish", "tr")];
    let lang = names.iter().find(|(n, _)| *n == lang).map_or(lang.as_str(), |(_, c)| c);
    let mut v: Vec<&str> = Vec::new();
    if let Some((_, t)) = MAP.iter().find(|(l, _)| *l == lang) {
        v.push(t);
    }
    v.push("eng");
    v.dedup();
    let have: Vec<&str> = v.into_iter().filter(|l| installed.is_empty() || installed.iter().any(|i| i == l)).collect();
    if have.is_empty() { "eng".into() } else { have.join("+") }
}

/// Runs tesseract on a shot (blocking; call from a thread).
pub fn tesseract(shot: &Shot, langs: &str) -> Result<String, String> {
    let (data, _) = ocr_input(shot)?;
    let text = tesseract_run(&data, langs, None)?;
    // The default page segmentation finds nothing when a little text sits on a large empty
    // area (a prompt in a fresh terminal); sparse-text mode reads it.
    if text.trim().is_empty() {
        return tesseract_run(&data, langs, Some("11"));
    }
    Ok(text)
}

/// One line of OCR text with its box in shot pixels (x, y, w, h).
pub struct OcrLine {
    pub text: String,
    pub rect: (u32, u32, u32, u32),
}

/// Runs tesseract with TSV output: text lines with their boxes (blocking; call from a thread).
pub fn tesseract_lines(shot: &Shot, langs: &str) -> Result<Vec<OcrLine>, String> {
    let (data, k) = ocr_input(shot)?;
    let mut lines = parse_tsv(&tesseract_raw(&data, langs, None, true)?);
    if lines.is_empty() {
        lines = parse_tsv(&tesseract_raw(&data, langs, Some("11"), true)?);
    }
    // Boxes back in shot pixels.
    for l in &mut lines {
        let (x, y, w, h) = l.rect;
        l.rect = (x / k, y / k, w.div_ceil(k), h.div_ceil(k));
    }
    Ok(lines)
}

/// Groups TSV words (level 5) by block, paragraph and line.
fn parse_tsv(tsv: &str) -> Vec<OcrLine> {
    let mut out: Vec<((u32, u32, u32), OcrLine)> = Vec::new();
    for l in tsv.lines().skip(1) {
        let f: Vec<&str> = l.split('\t').collect();
        if f.len() < 12 || f[0] != "5" {
            continue;
        }
        let word = f[11].trim();
        let conf: f64 = f[10].parse().unwrap_or(-1.0);
        if word.is_empty() || conf < 0.0 {
            continue;
        }
        let n = |i: usize| f[i].parse::<u32>().unwrap_or(0);
        let key = (n(2), n(3), n(4));
        let (x, y, w, h) = (n(6), n(7), n(8), n(9));
        match out.last_mut() {
            Some((k, line)) if *k == key => {
                let (lx, ly, lw, lh) = line.rect;
                let (x0, y0) = (lx.min(x), ly.min(y));
                let (x1, y1) = ((lx + lw).max(x + w), (ly + lh).max(y + h));
                line.rect = (x0, y0, x1 - x0, y1 - y0);
                line.text.push(' ');
                line.text.push_str(word);
            }
            _ => out.push((key, OcrLine { text: word.to_string(), rect: (x, y, w, h) })),
        }
    }
    out.into_iter().map(|(_, l)| l).collect()
}

fn tesseract_run(data: &[u8], langs: &str, psm: Option<&str>) -> Result<String, String> {
    Ok(clean_ocr(&tesseract_raw(data, langs, psm, false)?))
}

fn tesseract_raw(data: &[u8], langs: &str, psm: Option<&str>, tsv: bool) -> Result<String, String> {
    let data = data.to_vec();
    let mut cmd = crate::spawn::command("tesseract");
    let langs = if langs == "auto" || langs.is_empty() { "eng" } else { langs };
    cmd.args(["stdin", "stdout", "-l", langs]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    if let Some(p) = psm {
        cmd.args(["--psm", p]);
    }
    // The config name goes after the options.
    if tsv {
        cmd.arg("tsv");
    }
    // SAFETY: only async-signal-safe calls between fork and exec.
    unsafe {
        use std::os::unix::process::CommandExt;
        cmd.pre_exec(|| {
            let mut set: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut set);
            libc::pthread_sigmask(libc::SIG_SETMASK, &set, std::ptr::null_mut());
            Ok(())
        });
    }
    let mut child = cmd.spawn().map_err(|e| format!("tesseract: {e} (is it installed?)"))?;
    let mut stdin = child.stdin.take().ok_or("tesseract: no stdin")?;
    let writer = std::thread::spawn(move || {
        let _ = stdin.write_all(&data);
    });
    let out = child.wait_with_output().map_err(|e| format!("tesseract: {e}"))?;
    let _ = writer.join();
    if !out.status.success() {
        return Err(format!("tesseract failed ({}); languages {langs} installed?", out.status));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Trims tesseract output: no trailing spaces, at most one empty line in a row, no form feed.
pub fn clean_ocr(s: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    for l in s.lines() {
        let l = l.trim_end().trim_matches('\u{c}');
        if l.is_empty() && out.last().is_none_or(|p| p.is_empty()) {
            continue;
        }
        out.push(l);
    }
    while out.last().is_some_and(|l| l.is_empty()) {
        out.pop();
    }
    out.join("\n")
}

fn ocr(app: &mut App, shot: Shot) {
    let langs = crate::capture::out::ocr_languages(app);
    background(app, "luneo-ocr", move || tesseract(&shot, &langs), ocr_done);
}

/// Reads the text of an image file (the clipboard card's "Text", B-218) onto the clipboard.
pub fn ocr_file(app: &mut App, path: PathBuf) {
    let langs = crate::capture::out::ocr_languages(app);
    background(
        app,
        "luneo-ocr",
        move || {
            let data = std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            let text = tesseract_run(&data, &langs, None)?;
            if text.trim().is_empty() { tesseract_run(&data, &langs, Some("11")) } else { Ok(text) }
        },
        ocr_done,
    );
}

fn ocr_done(app: &mut App, r: Result<String, String>) {
    match r {
        Ok(t) if t.trim().is_empty() => {
            toast(app, "No text found", "The selection holds no recognisable text.", None, Vec::new());
        }
        Ok(t) => {
            if let Err(e) = crate::clipboard::copy_text(app, &t) {
                return failed(app, &e);
            }
            let lines = t.lines().count();
            let preview: String = t.chars().take(300).collect();
            let summary = format!("Text copied ({lines} line{})", if lines == 1 { "" } else { "s" });
            toast(app, &summary, &preview, None, Vec::new());
        }
        Err(e) => failed(app, &e),
    }
}

// ---------------------------------------------------------------------------------------------
// Colour, ask AI

pub fn color_picked(app: &mut App, c: [u8; 3], fmt: u8) {
    let text = super::color_text(c, fmt);
    if let Err(e) = crate::clipboard::copy_text(app, &text) {
        return failed(app, &e);
    }
    let px: Vec<u8> = std::iter::repeat_n([c[0], c[1], c[2], 255], 64 * 64).flatten().collect();
    let img = ImageHint::Raw(crate::images::Raw { w: 64, h: 64, px });
    let others: Vec<String> = (0..3).filter(|f| *f != fmt).map(|f| super::color_text(c, f)).collect();
    toast(app, &format!("Colour {text} copied"), &others.join("  ·  "), Some(img), Vec::new());
}

/// Attaches the shot to the palette AI and opens it for the question.
pub fn ask(app: &mut App, shot: Shot) {
    ask_then(app, shot, None);
}

/// The user's language: `ai.language`, else (auto) the keyboard layout's language unless it is
/// English (an English locale is common with a local keyboard), else the locale.
fn user_language(app: &App) -> String {
    language_name(&user_lang_code(app))
}

/// [`user_language`] as the code or value it comes from (`de`, `en_US.UTF-8`, a set name).
pub(crate) fn user_lang_code(app: &App) -> String {
    let set = app.core.config.ai.language.trim();
    if !set.is_empty() && set != "auto" {
        return set.to_string();
    }
    // luneo-wm's keymap is `[input]` (2026-12-14: dictation fell back to LANG=en_US and Whisper
    // translated German speech, slowly).
    let layout = Some(app.core.config.input.kb_layout.split(',').next().unwrap_or("").trim().to_lowercase()).filter(|l| !l.is_empty());
    let from_layout = layout.as_deref().and_then(|l| {
        Some(match l {
            "de" | "at" | "ch" => "de",
            "fr" | "be" => "fr",
            "es" | "latam" => "es",
            "it" => "it",
            "nl" => "nl",
            "pl" => "pl",
            "pt" | "br" => "pt",
            "tr" => "tr",
            "ara" => "ar",
            "jp" => "ja",
            "cn" => "zh",
            _ => return None,
        })
    });
    if let Some(code) = from_layout {
        return code.to_string();
    }
    let lang = ["LC_ALL", "LC_MESSAGES", "LANG"].iter().find_map(|k| std::env::var(k).ok().filter(|v| !v.is_empty() && v != "C"));
    lang.unwrap_or_else(|| "en".into())
}

/// "de_DE.UTF-8" / "de" → "German"; other values are taken as they are.
fn language_name(v: &str) -> String {
    let code = v.split(['_', '.', '@']).next().unwrap_or("en").to_lowercase();
    match code.as_str() {
        "de" => "German",
        "en" => "English",
        "fr" => "French",
        "es" => "Spanish",
        "it" => "Italian",
        "nl" => "Dutch",
        "pl" => "Polish",
        "pt" => "Portuguese",
        "ar" => "Arabic",
        "tr" => "Turkish",
        "ja" => "Japanese",
        "zh" => "Chinese",
        _ => return v.to_string(),
    }
    .to_string()
}

/// The fixed question of explain / translate.
pub fn fixed_prompt(app: &App, mode: Mode) -> String {
    let lang = user_language(app);
    match mode {
        Mode::Translate => {
            format!("Translate the text in this picture into {lang} (if it is {lang} already: into English). Only the translation, any length.")
        }
        _ => format!("Explain in {lang} what this picture shows (up to five short sentences)."),
    }
}

/// Explain / translate: attaches the shot and asks the fixed question at once.
fn ask_fixed(app: &mut App, shot: Shot, mode: Mode) {
    if !crate::palette::is_open(app) {
        crate::palette::open(app, None);
    }
    ask_then(
        app,
        shot,
        Some(Box::new(move |app: &mut App, r: Result<(), String>| {
            if let Err(e) = r {
                return failed(app, &e);
            }
            let q = format!("< {}", fixed_prompt(app, mode));
            crate::palette::set_query(app, &q);
            if let Err(e) = crate::palette::submit_ai(app) {
                failed(app, &e);
            }
        })),
    );
}

/// Called once the shot is attached (or preparing it failed).
pub type Attached = Box<dyn FnOnce(&mut App, Result<(), String>)>;

/// Like [`ask`]; `then` runs after the palette shows the attachment (MCP `capture_ask`).
pub fn ask_then(app: &mut App, shot: Shot, then: Option<Attached>) {
    prepare_for_ai(app, shot, move |app: &mut App, r| match r {
        Ok((png, text, size)) => {
            crate::ai::attach_image(app, png, text, size);
            if let Some(t) = then {
                t(app, Ok(()));
            }
        }
        Err(e) => match then {
            Some(t) => t(app, Err(e)),
            None => failed(app, &e),
        },
    });
}

/// A picture made ready for the AI: JPEG, the recognised text for providers without vision, size.
pub type Prepared = (Vec<u8>, Option<String>, (u32, u32));

/// Shrinks `shot` and encodes it (text-only providers get its OCR text instead), off the loop.
pub fn prepare_for_ai(app: &mut App, shot: Shot, done: impl FnOnce(&mut App, Result<Prepared, String>) + 'static) {
    let langs = crate::capture::out::ocr_languages(app);
    let vision = crate::ai::vision(app);
    background(
        app,
        "luneo-capture",
        move || -> Result<Prepared, String> {
            let small = super::agent::fit(&shot, super::agent::LONG_EDGE);
            let data = super::agent::jpeg(&small)?;
            let text = if vision { None } else { Some(tesseract(&shot, &langs).unwrap_or_default()) };
            Ok((data, text, (small.w, small.h)))
        },
        done,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_ocr_languages() {
        let all = ["deu".to_string(), "eng".to_string(), "osd".to_string()];
        assert_eq!(auto_langs("de_DE.UTF-8", &all), "deu+eng");
        assert_eq!(auto_langs("en_US.UTF-8", &all), "eng");
        assert_eq!(auto_langs("fr_FR.UTF-8", &all), "eng");
        assert_eq!(auto_langs("C", &[]), "eng");
        assert_eq!(auto_langs("German", &all), "deu+eng");
        assert_eq!(auto_langs("de", &all), "deu+eng");
    }
}
