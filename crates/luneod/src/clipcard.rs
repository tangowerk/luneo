//! The clipboard in the frame (B-218, SPEC "B-218 clipboard in the frame", mockups/clipboard-frame
//! variant A): a card above the music row with what the clipboard holds now. Its head names the kind
//! (text, code, link, path, colour, image, files, password manager) and how much, with the age on the
//! right; below up to three lines, an image's thumbnail, the files' names. A click edits it (text: the
//! small editor crate::clipedit, an image: the screenshot editor); on hover one button by kind (open a
//! link, show a path's folder, read an image's text). A password manager's offer stays masked, and
//! while a recording or screen share runs the card shows only kind and length. Its foot holds Copy and
//! Paste, which press the copy or paste key in the window that has the keyboard (the frame never takes
//! it): Ctrl+C / Ctrl+V, in a terminal Ctrl+Shift+C / Ctrl+Shift+V. With an empty clipboard the card
//! keeps only its head and these two.

use std::path::{Path, PathBuf};

use luneo_render::{Canvas, Rgba};

use crate::app::App;
use crate::clipboard::{Current, Kind as EKind};
use crate::frame::FHit;
use crate::panel::{self, Hit, Hits};
use crate::theme::Theme;

/// Lines of text a card shows at most.
const LINES: usize = 3;
const PAD_Y: f32 = 7.0;
const HEAD_H: f32 = 14.0;
const LINE_H: f32 = 17.0;
const THUMB_H: f32 = 46.0;
/// The Copy / Paste row.
const FOOT_H: f32 = 22.0;
/// Characters of a text the card looks at (it shows three lines).
const LOOK: usize = 400;

#[derive(Default)]
pub struct State {
    /// The output whose card is under the pointer (its button shows).
    hover: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Text,
    Code,
    Link,
    Path,
    Colour,
    Image,
    Files,
    Secret,
    /// Nothing luneo reads (the card keeps Copy and Paste).
    Empty,
}

/// The hover button.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Btn {
    Edit,
    Open,
    Folder,
    Ocr,
}

impl Btn {
    fn label(self) -> (&'static str, &'static str) {
        match self {
            Btn::Edit => ("\u{f040}", "Edit"),
            Btn::Open => ("\u{f08e}", "Open"),
            Btn::Folder => ("\u{f07c}", "Folder"),
            Btn::Ocr => ("\u{f031}", "Text"),
        }
    }
}

/// What the card shows (hashed: the frame repaints when it changes).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct View {
    pub kind: Kind,
    head: String,
    age: String,
    /// The text shown (wrapped into at most three lines when painted).
    body: String,
    /// The image's key and its size line ("PNG · 284 kB").
    image: Option<(u64, String, String)>,
    swatch: Option<(u8, u8, u8)>,
    /// Hidden while a recording or screen share runs.
    hidden: bool,
    hover: bool,
    button: Option<Btn>,
}

/// The card for output `out`.
pub fn view(app: &mut App, out: &str) -> Option<View> {
    let cur = app.clip.current.clone();
    let hidden = private(app);
    let hover = app.ui.clipcard.hover.as_deref() == Some(out);
    let age = age(app.clip.current_at);
    let mut v = View { kind: Kind::Text, head: String::new(), age, body: String::new(), image: None, swatch: None, hidden, hover, button: None };
    match cur {
        Current::None => {
            v.kind = Kind::Empty;
            v.head = "Clipboard empty".into();
            v.age = String::new();
        }
        Current::Secret => {
            v.kind = Kind::Secret;
            v.head = "Password manager".into();
            v.body = "••••••••••••".into();
        }
        Current::Files(files) => {
            v.kind = Kind::Files;
            v.head = if files.len() == 1 { "1 file".into() } else { format!("{} files", files.len()) };
            v.body = files.iter().take(LINES).map(|f| short_path(f)).collect::<Vec<_>>().join("\n");
            v.button = Some(Btn::Folder);
        }
        Current::Entry { id, lines, chars } => {
            let e = app.clip.get(id)?;
            match e.kind {
                EKind::Image => {
                    v.kind = Kind::Image;
                    let (w, h) = e.size.unwrap_or((0, 0));
                    v.head = "Image".into();
                    let fmt = if e.mime == "image/jpeg" { "JPEG" } else { "PNG" };
                    let key = app.images.file_fit(&app.clip.path(&e), crate::images::Fit::Cover);
                    v.image = Some((key, format!("{w}×{h}"), format!("{fmt} · {}", crate::capture::convert::size_text(e.bytes))));
                    v.button = Some(Btn::Ocr);
                }
                EKind::Text => {
                    let text: String = e.preview.chars().take(LOOK).collect();
                    let (kind, head) = classify(&text, lines);
                    v.kind = kind;
                    v.head = head;
                    v.swatch = (kind == Kind::Colour).then(|| colour(text.trim())).flatten();
                    v.body = text.trim().to_string();
                    v.button = Some(match kind {
                        Kind::Link => Btn::Open,
                        Kind::Path => Btn::Folder,
                        _ => Btn::Edit,
                    });
                    if hidden {
                        v.body = format!("Hidden while recording · {chars} characters");
                    }
                }
            }
        }
    }
    if hidden {
        v.image = None;
        v.swatch = None;
        if v.kind != Kind::Text && v.kind != Kind::Code {
            v.body = "Hidden while recording".into();
        }
        // Nothing that would show the content.
        v.button = None;
    }
    Some(v)
}

/// A recording or a screen share runs: the card and the frame's notifications show no content.
pub(crate) fn private(app: &App) -> bool {
    crate::capture::video::running(app) || crate::capture::portalcast::count(app) > 0
}

fn age(at: u64) -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    match now.saturating_sub(at) {
        0..60 => "now".into(),
        s @ 60..3600 => format!("{} min", s / 60),
        s @ 3600..86400 => format!("{} h", s / 3600),
        s => format!("{} d", s / 86400),
    }
}

fn short_path(p: &Path) -> String {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    match home.and_then(|h| p.strip_prefix(&h).ok().map(|r| format!("~/{}", r.display()))) {
        Some(s) => s,
        None => p.display().to_string(),
    }
}

/// Kind and head of a copied text (`lines`: its whole line count).
fn classify(text: &str, lines: usize) -> (Kind, String) {
    let s = text.trim();
    let one = !s.contains('\n');
    let n = |k: &str| if lines == 1 { format!("{k} · 1 line") } else { format!("{k} · {lines} lines") };
    if one && !s.contains(' ') && (s.starts_with("https://") || s.starts_with("http://")) {
        let host = crate::browser::host(s).to_string();
        return (Kind::Link, format!("Link · {}", host.strip_prefix("www.").unwrap_or(&host)));
    }
    if one && colour(s).is_some() {
        return (Kind::Colour, "Colour".into());
    }
    if one && (s.starts_with('/') || s.starts_with("~/")) && !s.contains("  ") && Path::new(&crate::capture::expand_home(s)).exists() {
        return (Kind::Path, "Path".into());
    }
    if looks_like_code(s) {
        return (Kind::Code, n("Code"));
    }
    (Kind::Text, n("Text"))
}

/// Indented lines or many code characters.
fn looks_like_code(s: &str) -> bool {
    let indented = s.lines().skip(1).any(|l| l.starts_with("    ") || l.starts_with('\t'));
    let n = s.chars().count().max(1) as f32;
    let sym = s.chars().filter(|c| "{}[]();=<>$|&\\_/:-".contains(*c)).count() as f32;
    let words = s.split_whitespace().count() as f32;
    // A sentence, whatever it quotes.
    if !s.contains('\n') && words >= 4.0 && s.ends_with(['.', '!', '?']) && !s.contains(['{', ';']) {
        return false;
    }
    indented || sym / n > 0.12 || (s.lines().count() == 1 && words <= 12.0 && sym / n > 0.06)
}

/// A colour code: #rgb, #rrggbb (or without #, six hex digits).
fn colour(s: &str) -> Option<(u8, u8, u8)> {
    let h = s.strip_prefix('#')?;
    let v = |i: usize, n: usize| u8::from_str_radix(&h[i..i + n], 16).ok();
    match h.len() {
        3 => Some((v(0, 1)? * 17, v(1, 1)? * 17, v(2, 1)? * 17)),
        6 | 8 if h.chars().all(|c| c.is_ascii_hexdigit()) => Some((v(0, 2)?, v(2, 2)?, v(4, 2)?)),
        _ => None,
    }
}

/// The card's height in the column (the body's lines decide).
pub fn height(c: &mut Canvas, t: &Theme, v: &View, w: f32) -> f32 {
    let body = match v.kind {
        Kind::Empty => 0.0,
        _ if v.image.is_some() => THUMB_H,
        _ => body_lines(c, t, v, w - 18.0).len() as f32 * LINE_H,
    };
    PAD_Y + HEAD_H + 4.0 + body + 6.0 + FOOT_H + PAD_Y
}

fn body_font(t: &Theme, v: &View) -> luneo_render::Font {
    if v.kind == Kind::Code && !v.hidden { panel::num(t, 11.5, false) } else { panel::ui(t, 12.0, false) }
}

/// The body wrapped into at most three lines, the last cut with an ellipsis.
fn body_lines(c: &mut Canvas, t: &Theme, v: &View, w: f32) -> Vec<String> {
    let f = body_font(t, v);
    let text: String = v.body.replace('\t', "    ");
    let lay = crate::textedit::Layout::build(&text, w, |s| c.measure(s, f));
    let mut out: Vec<String> = lay.lines.iter().take(LINES).map(|&(s, e)| text[s..e].trim_end().to_string()).collect();
    if lay.lines.len() > LINES
        && let Some(last) = out.last_mut()
    {
        *last = panel::fit(c, &format!("{last} …"), f, w);
        if !last.ends_with('…') {
            last.push('…');
        }
    }
    if out.is_empty() {
        out.push(String::new());
    }
    out
}

/// Paints the card at (x, y), `w` wide.
#[allow(clippy::too_many_arguments)]
pub fn paint(c: &mut Canvas, t: &Theme, v: &View, x: f32, y: f32, w: f32, hits: &mut Hits) {
    let h = height(c, t, v, w);
    let (bg, edge) = if v.hover { (t.surface_hi, t.line_strong) } else { (t.surface_2, t.line) };
    c.rrect(x, y, w, h, 9.0, bg);
    c.border(x, y, w, h, 9.0, t.border.max(1.0), edge);
    hits.push(x, y, w, h, Hit::Frame(FHit::Clip));
    // Head: kind glyph, kind and extent, age (the button takes its place on hover).
    let hy = y + PAD_Y + HEAD_H / 2.0;
    let gf = panel::icon(10.0);
    let hf = panel::ui(t, 10.5, false);
    let glyph = match v.kind {
        Kind::Text => "\u{f0f6}",
        Kind::Code => "\u{f121}",
        Kind::Link => "\u{f0c1}",
        Kind::Path | Kind::Files => "\u{f07c}",
        Kind::Colour => "\u{f1fc}",
        Kind::Image => "\u{f03e}",
        Kind::Secret => "\u{f023}",
        Kind::Empty => "\u{f0ea}",
    };
    let glyph = if v.hidden { "\u{f03d}" } else { glyph };
    let gx = x + 9.0;
    c.text(gx, hy, glyph, gf, t.muted);
    let tx = gx + 15.0;
    let mut right = x + w - 9.0;
    match v.button.filter(|_| v.hover) {
        Some(b) => {
            let (g, label) = b.label();
            let bf = panel::ui(t, 10.5, false);
            let bw = c.measure(g, gf) + 4.0 + c.measure(label, bf) + 12.0;
            let (bx, by) = (x + w - 6.0 - bw, y + 4.0);
            c.rrect(bx, by, bw, 20.0, 6.0, t.surface_2);
            c.border(bx, by, bw, 20.0, 6.0, 1.0, t.line_strong);
            let gw = c.text(bx + 6.0, by + 10.0, g, gf, t.accent);
            c.text(bx + 6.0 + gw + 4.0, by + 10.0, label, bf, t.text);
            hits.push(bx, by, bw, 20.0, Hit::Frame(FHit::ClipAct));
            right = bx - 6.0;
        }
        None if !v.hover => {
            let aw = c.measure(&v.age, hf);
            c.text(right - aw, hy, &v.age, hf, t.faint);
            right -= aw + 8.0;
        }
        None => {}
    }
    let head = panel::fit(c, &v.head, hf, (right - tx).max(0.0));
    c.text(tx, hy, &head, hf, t.faint);
    let by = y + PAD_Y + HEAD_H + 4.0;
    paint_foot(c, t, x, y + h - PAD_Y - FOOT_H, w, hits);
    if v.kind == Kind::Empty {
        return;
    }
    if let Some((key, size, meta)) = &v.image {
        // A narrow frame: the picture gives way to its size, and the format is left out.
        let need = c.measure(size, panel::ui(t, 12.0, false));
        let tw = (w - 27.0 - need).clamp(44.0, 74.0);
        if !c.image(x + 9.0, by, tw, THUMB_H, 5.0, *key) {
            c.rrect(x + 9.0, by, tw, THUMB_H, 5.0, t.surface_hi);
        }
        let mx = x + 9.0 + tw + 9.0;
        let cy = by + THUMB_H / 2.0;
        let mw = x + w - 9.0 - mx;
        let s = panel::fit(c, size, panel::ui(t, 12.0, false), mw);
        c.text(mx, cy - 8.0, &s, panel::ui(t, 12.0, false), t.text);
        let lf = panel::ui(t, t.fs_label, false);
        let meta = if c.measure(meta, lf) > mw { meta.rsplit(" · ").next().unwrap_or(meta) } else { meta };
        let s = panel::fit(c, meta, lf, mw);
        c.text(mx, cy + 8.0, &s, panel::ui(t, t.fs_label, false), t.muted);
        return;
    }
    let f = body_font(t, v);
    let col = match v.kind {
        _ if v.hidden => t.muted,
        Kind::Link => t.accent,
        Kind::Secret => t.muted,
        _ => t.text,
    };
    let mut lx = x + 9.0;
    let mut bw = w - 18.0;
    if let Some((r, g, b)) = v.swatch {
        c.rrect(lx, by + LINE_H / 2.0 - 7.0, 14.0, 14.0, 4.0, Rgba(r, g, b, 255));
        lx += 20.0;
        bw -= 20.0;
    }
    for (i, l) in body_lines(c, t, v, bw).iter().enumerate() {
        c.text(lx, by + i as f32 * LINE_H + LINE_H / 2.0, l, f, col);
    }
}

/// Copy and Paste, side by side at the card's foot.
fn paint_foot(c: &mut Canvas, t: &Theme, x: f32, y: f32, w: f32, hits: &mut Hits) {
    let gf = panel::icon(10.0);
    let lf = panel::ui(t, t.fs_label, false);
    let bw = (w - 18.0 - 6.0) / 2.0;
    for (i, (g, label, hit)) in [("\u{f0c5}", "Copy", FHit::ClipCopy), ("\u{f0ea}", "Paste", FHit::ClipPaste)].into_iter().enumerate() {
        let bx = x + 9.0 + i as f32 * (bw + 6.0);
        c.rrect(bx, y, bw, FOOT_H, 6.0, t.surface);
        c.border(bx, y, bw, FOOT_H, 6.0, 1.0, t.line);
        let tw = c.measure(g, gf).max(10.0) + 6.0 + c.measure(label, lf);
        let tx = bx + (bw - tw) / 2.0;
        let gw = c.text(tx, y + FOOT_H / 2.0, g, gf, t.muted).max(10.0);
        c.text(tx + gw + 6.0, y + FOOT_H / 2.0, label, lf, t.text);
        hits.push(bx, y, bw, FOOT_H, Hit::Frame(hit));
    }
}

/// Copy or Paste in the window that has the keyboard.
pub fn key(app: &mut App, paste: bool) {
    if let Err(e) = crate::clipboard::key_in_focused(app, paste) {
        eprintln!("luneod: clipboard card: {e}");
        let req = crate::notify::Request {
            app: "Clipboard".into(),
            summary: if paste { "Nothing to paste into".into() } else { "Nothing to copy from".into() },
            body: crate::notify::markup::escape(&format!("{e}: click the window first.")),
            icon: "edit-paste".into(),
            tag: Some("luneo-clipcard-key".into()),
            timeout: 3000,
            ..Default::default()
        };
        crate::notify::notify(app, req);
    }
}

/// The clipboard changed: the frame repaints.
pub fn changed(app: &mut App) {
    crate::frame::touch(app);
}

/// The pointer is over output `out`'s card (or left it: None).
pub fn set_hover(app: &mut App, out: &str, on: bool) {
    let now = app.ui.clipcard.hover.as_deref() == Some(out);
    if now == on {
        return;
    }
    app.ui.clipcard.hover = on.then(|| out.to_string());
    crate::frame::touch(app);
}

/// A click on the card: edit what it holds (`rect`: the card on the output, for the editor).
pub fn click(app: &mut App, out: &str, rect: [f32; 4]) {
    if private(app) {
        return;
    }
    match app.clip.current.clone() {
        Current::Entry { id, .. } => match app.clip.get(id).map(|e| e.kind) {
            Some(EKind::Image) if !crate::capture::edit::on() => {}
            Some(EKind::Image) => {
                let call = luneo_proto::Call { name: "capture.edit".into(), params: serde_json::json!({ "clipboard_id": id }) };
                if let Err(e) = crate::actions::run(app, call, false, false, false) {
                    eprintln!("luneod: clipboard card: {}", e.message);
                }
            }
            Some(EKind::Text) => crate::clipedit::open(app, out, id, rect),
            None => {}
        },
        Current::Files(_) => act(app),
        Current::Secret | Current::None => {}
    }
}

/// The hover button.
pub fn act(app: &mut App) {
    if private(app) {
        return;
    }
    let out = app.ui.clipcard.hover.clone().unwrap_or_default();
    let Some(v) = view(app, &out) else { return };
    let text = match app.clip.current.clone() {
        Current::Entry { id, .. } => crate::clipboard::text_of(app, id).unwrap_or_default(),
        _ => String::new(),
    };
    let run = |app: &mut App, name: &str, params: serde_json::Value| {
        let call = luneo_proto::Call { name: name.into(), params };
        if let Err(e) = crate::actions::run(app, call, false, false, false) {
            eprintln!("luneod: clipboard card: {}", e.message);
        }
    };
    match v.button {
        Some(Btn::Open) => {
            if let Err(e) = crate::browser::open(app, text.trim()) {
                eprintln!("luneod: clipboard card: {e}");
            }
        }
        Some(Btn::Folder) => {
            let path = match app.clip.current.clone() {
                Current::Files(f) => f.first().map(|p| p.to_string_lossy().into_owned()),
                _ => Some(text.trim().to_string()),
            };
            if let Some(p) = path {
                run(app, "file.open", serde_json::json!({ "path": p, "folder": true }));
            }
        }
        Some(Btn::Ocr) => {
            if let Current::Entry { id, .. } = app.clip.current
                && let Some(e) = app.clip.get(id)
            {
                let p = app.clip.path(&e);
                crate::capture::out::ocr_file(app, p);
            }
        }
        Some(Btn::Edit) => {
            let rect = card_rect(app, &out).unwrap_or([10.0, 600.0, 224.0, 80.0]);
            click(app, &out, rect);
        }
        None => {}
    }
}

/// The card's rectangle on output `out` (from the frame's last paint).
pub fn card_rect(app: &App, out: &str) -> Option<[f32; 4]> {
    let role = crate::app::Role::FrameList(out.to_string());
    app.hits(&role)?.regions().iter().find(|(_, h)| *h == Hit::Frame(FHit::Clip)).map(|(r, _)| *r)
}

/// Introspection.
pub fn state(app: &App) -> serde_json::Value {
    let kind = match &app.clip.current {
        Current::None => "none",
        Current::Entry { .. } => "entry",
        Current::Secret => "secret",
        Current::Files(_) => "files",
    };
    serde_json::json!({ "current": kind, "hover": app.ui.clipcard.hover, "private": private(app) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_of_copied_text() {
        assert_eq!(classify("https://github.com/x/y", 1).0, Kind::Link);
        assert_eq!(classify("#e68e0d", 1).0, Kind::Colour);
        assert_eq!(colour("#fff"), Some((255, 255, 255)));
        assert_eq!(classify("cargo test --release -p luneod tabdrag", 1).0, Kind::Code);
        assert_eq!(classify("fn main() {\n    println!(\"hi\");\n}", 3).0, Kind::Code);
        assert_eq!(classify("The gap between windows is 12 px now (it was 8).", 1).1, "Text · 1 line");
        assert_eq!(classify("Hi Sam, thanks for the notes from Tuesday.", 1).0, Kind::Text);
        assert_eq!(classify("Hi Sam, thanks for the notes from Tuesday.", 1).1, "Text · 1 line");
        assert_eq!(classify("/", 1).0, Kind::Path);
    }
}
