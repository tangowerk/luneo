//! The clipboard card's editor (B-218, mockups/clipboard-frame): a click on a text in the frame's
//! clipboard card opens a small editor over the card. The text is a field (crate::textedit) with
//! the usual keys; below it a row of one-click changes (trim, one line, lower, UPPER, sort lines).
//! Ctrl+S or Copy puts the text back on the clipboard (a new history entry), Ctrl+Enter also pastes
//! it into the window that had the keyboard, Esc or Cancel drops the change.

use luneo_render::{Canvas, Rgba};
use smithay_client_toolkit::seat::keyboard::Keysym;
use smithay_client_toolkit::shell::wlr_layer::{Anchor, KeyboardInteractivity, Layer};

use crate::app::{App, Input, KeyIn, Role, Spec};
use crate::panel::{self, Hit, Hits};
use crate::textedit::{Field, Layout};
use crate::theme::Theme;

/// The longest text the editor takes (characters); longer ones stay in the history only.
const MAX: usize = 100_000;
const W: f32 = 430.0;
const LINES: usize = 8;
const STEP: f32 = 18.0;
const HEAD_H: f32 = 34.0;
const PAD: f32 = 12.0;
const AREA_PAD: f32 = 9.0;
const TOOL_H: f32 = 24.0;
const FOOT_H: f32 = 42.0;

fn area_h() -> f32 {
    LINES as f32 * STEP + 2.0 * AREA_PAD
}

fn height() -> f32 {
    HEAD_H + 10.0 + area_h() + 8.0 + TOOL_H + FOOT_H
}

/// One-click changes under the text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    Trim,
    OneLine,
    Lower,
    Upper,
    Sort,
}

const TOOLS: [(Tool, &str); 5] = [(Tool::Trim, "Trim"), (Tool::OneLine, "One line"), (Tool::Lower, "lower"), (Tool::Upper, "UPPER"), (Tool::Sort, "Sort lines")];

pub struct Edit {
    out: String,
    f: Field,
    /// Monospace (the card saw code).
    mono: bool,
    top: usize,
    lay: Layout,
    /// Top-left on the output.
    at: (f32, f32),
    /// The window that had the keyboard before (it gets it back on close).
    prev: u32,
}

fn role(e: &Edit) -> Role {
    Role::ClipEdit(e.out.clone())
}

pub fn is_open(app: &App) -> bool {
    app.ui.clipedit.is_some()
}

/// Opens the editor for history entry `id` over the card at `rect` (logical, on output `out`).
pub fn open(app: &mut App, out: &str, id: u64, rect: [f32; 4]) {
    let Some(text) = crate::clipboard::text_of(app, id) else { return };
    if text.chars().count() > MAX {
        eprintln!("luneod: clipboard editor: {} characters is too long to edit here", text.chars().count());
        return;
    }
    close(app);
    let mono = crate::clipcard::view(app, out).is_some_and(|v| v.kind == crate::clipcard::Kind::Code);
    let h = height();
    let oh = app.output_size(Some(out)).map_or(1000.0, |s| s.1);
    let y = (rect[1] + rect[3] - h).clamp(8.0, (oh - h - 8.0).max(8.0));
    let mut f = Field::new(&text);
    f.text_end(false);
    let prev = app.core.wm.focus.0;
    let e = Edit { out: out.to_string(), f, mono, top: 0, lay: Layout::default(), at: (rect[0], y), prev };
    app.place(
        role(&e),
        Spec {
            layer: Layer::Overlay,
            anchor: Anchor::TOP | Anchor::LEFT,
            size: (W as u32, h as u32),
            margin: [e.at.1.round() as i32, 0, 0, e.at.0.round() as i32],
            keyboard: KeyboardInteractivity::Exclusive,
            input: true,
            namespace: "luneo-clipedit",
            output: Some(out.to_string()),
            tiny: false,
        },
    );
    app.ui.clipedit = Some(e);
}

/// Closes the editor (destroyed: the key that closed it must not repeat into the next window).
pub fn close(app: &mut App) {
    if let Some(e) = app.ui.clipedit.take() {
        app.destroy(&role(&e));
        // The keyboard back to the window it came from, while that one still shows (os-tester C1:
        // after the editor the list showed no focus and a paste went astray).
        let back = crate::wmc::window(&app.core.wm, e.prev).is_some_and(|w| !w.hidden && !w.minimized);
        if back {
            crate::wmc::focus_window(app, e.prev);
        }
    }
}

pub fn configured(app: &mut App) {
    draw(app);
}

/// Text area's rectangle in the surface.
fn area() -> [f32; 4] {
    [PAD, HEAD_H + 10.0, W - 2.0 * PAD, area_h()]
}

pub fn draw(app: &mut App) {
    let Some(e) = app.ui.clipedit.as_ref() else { return };
    let t = app.theme;
    let r = role(e);
    let mut done = None;
    app.present(&r, |app, c, w, h| {
        let mut hits = Hits::default();
        let Some(e) = app.ui.clipedit.as_ref() else { return hits };
        done = Some(paint(c, &t, e, w, h, &mut hits));
        hits
    });
    if let Some((top, lay)) = done
        && let Some(e) = app.ui.clipedit.as_mut()
    {
        (e.top, e.lay) = (top, lay);
    }
}

fn text_font(t: &Theme, e: &Edit) -> luneo_render::Font {
    if e.mono { panel::num(t, 12.0, false) } else { panel::ui(t, 12.5, false) }
}

fn paint(c: &mut Canvas, t: &Theme, e: &Edit, w: f32, h: f32, hits: &mut Hits) -> (usize, Layout) {
    c.rrect(0.0, 0.0, w, h, 11.0, t.surface_2);
    c.border(0.5, 0.5, w - 1.0, h - 1.0, 11.0, 1.0, t.line_strong);
    // Head.
    let hy = HEAD_H / 2.0;
    let bf = panel::ui(t, 12.0, true);
    let tw = c.text(PAD, hy, "Edit clipboard", bf, t.text);
    let lines = e.f.text.lines().count().max(1);
    let chars = e.f.text.chars().count();
    let n = format!("{chars} characters · {lines} line{}", if lines == 1 { "" } else { "s" });
    let nf = panel::num(t, 10.5, false);
    let nw = c.measure(&n, nf);
    c.text(w - PAD - nw, hy, &n, nf, t.faint);
    let _ = tw;
    c.rect(0.0, HEAD_H, w, 1.0, t.line);
    // The text.
    let [ax, ay, aw, ah] = area();
    c.rrect(ax, ay, aw, ah, 7.0, t.surface);
    c.border(ax, ay, aw, ah, 7.0, 1.0, t.line);
    let f = text_font(t, e);
    let tx = ax + AREA_PAD;
    let text = &e.f.text;
    let lay = Layout::build(text, aw - 2.0 * AREA_PAD, |s| c.measure(s, f));
    let line = lay.line_of(e.f.cur);
    let mut top = e.top.min(lay.lines.len().saturating_sub(LINES));
    if line < top {
        top = line;
    } else if line >= top + LINES {
        top = line + 1 - LINES;
    }
    let sel = e.f.sel();
    let base = ay + AREA_PAD + STEP / 2.0;
    for (k, &(s, en)) in lay.lines.iter().enumerate().skip(top).take(LINES) {
        let y = base + (k - top) as f32 * STEP;
        if let Some((a, b)) = sel.filter(|&(a, b)| a < en.max(s + 1) && b > s) {
            let x = |at: usize| tx + lay.xs[k].iter().find(|p| p.0 >= at.clamp(s, en)).map_or(0.0, |p| p.1);
            let (x0, x1) = (x(a), x(b.min(en)));
            c.rect(x0, y - STEP / 2.0, (x1 - x0).max(0.0), STEP, Rgba(t.accent.0, t.accent.1, t.accent.2, 120));
        }
        c.text(tx, y, text[s..en].trim_end_matches(['\n', ' ']), f, t.text);
    }
    let cy = base + (line.saturating_sub(top)) as f32 * STEP;
    c.rect(tx + lay.x_of(e.f.cur) - 0.5, cy - 8.0, 1.5, 16.0, t.accent);
    if lay.lines.len() > LINES {
        // Where the view is in a longer text.
        let frac = LINES as f32 / lay.lines.len() as f32;
        let sh = (ah - 8.0) * frac;
        let sy = ay + 4.0 + (ah - 8.0 - sh) * top as f32 / (lay.lines.len() - LINES) as f32;
        c.rrect(ax + aw - 5.0, sy, 3.0, sh, 1.5, t.line_strong);
    }
    hits.push(ax, ay, aw, ah, Hit::ClipText);
    // The changes.
    let ty = ay + ah + 8.0;
    let tf = panel::ui(t, t.fs_label, false);
    let mut x = PAD;
    for (i, (_, label)) in TOOLS.iter().enumerate() {
        let bw = c.measure(label, tf) + 16.0;
        c.border(x, ty, bw, TOOL_H - 2.0, 6.0, 1.0, t.line_strong);
        c.text(x + 8.0, ty + (TOOL_H - 2.0) / 2.0, label, tf, t.muted);
        hits.push(x, ty, bw, TOOL_H - 2.0, Hit::ClipTool(i));
        x += bw + 6.0;
    }
    // Footer: keys, Cancel, Copy.
    let fy = ty + TOOL_H + (FOOT_H - 26.0) / 2.0;
    let fc = fy + 13.0;
    let kf = panel::num(t, 11.0, false);
    let lf = panel::ui(t, t.fs_label, false);
    let mut x = PAD;
    for (k, l) in [("Esc", "discard"), ("Ctrl ↵", "copy + paste")] {
        let kw = c.measure(k, kf) + 10.0;
        c.border(x, fc - 8.0, kw, 16.0, 4.0, 1.0, t.line_strong);
        c.text(x + 5.0, fc, k, kf, t.muted);
        x += kw + 5.0;
        x += c.text(x, fc, l, lf, t.faint) + 12.0;
    }
    let cf = panel::ui(t, 12.0, true);
    let copy = "Copy";
    let cw = c.measure(copy, cf) + 26.0;
    let cx = w - PAD - cw;
    c.rrect(cx, fy, cw, 26.0, 7.0, t.accent);
    c.text(cx + 13.0, fc, copy, cf, t.on_accent);
    hits.push(cx, fy, cw, 26.0, Hit::ClipCopy);
    let cancel = "Cancel";
    let nf = panel::ui(t, 12.0, false);
    let nw = c.measure(cancel, nf) + 26.0;
    let nx = cx - 8.0 - nw;
    c.border(nx, fy, nw, 26.0, 7.0, 1.0, t.line_strong);
    c.text(nx + 13.0, fc, cancel, nf, t.text);
    hits.push(nx, fy, nw, 26.0, Hit::ClipCancel);
    (top, lay)
}

/// Keys and clicks. False: not the editor's.
pub fn input(app: &mut App, ev: &Input) -> bool {
    if app.ui.clipedit.is_none() {
        return false;
    }
    match ev {
        Input::Key(k) => key(app, k),
        Input::Click(r @ Role::ClipEdit(_), x, y) => {
            let hit = app.hits(r).and_then(|h| h.at(*x, *y)).cloned();
            match hit {
                Some(Hit::ClipCopy) => finish(app, false),
                Some(Hit::ClipCancel) => close(app),
                Some(Hit::ClipTool(i)) => tool(app, TOOLS[i].0),
                Some(Hit::ClipText) => click_text(app, *x, *y),
                _ => {}
            }
        }
        Input::RightClick(Role::ClipEdit(_), ..)
        | Input::Enter(Role::ClipEdit(_))
        | Input::Leave(Role::ClipEdit(_))
        | Input::Motion(Role::ClipEdit(_), ..)
        | Input::Release(Role::ClipEdit(_), ..)
        | Input::Scroll(Role::ClipEdit(_), _) => {}
        _ => return false,
    }
    true
}

fn click_text(app: &mut App, x: f32, y: f32) {
    let Some(e) = app.ui.clipedit.as_mut() else { return };
    if e.lay.lines.is_empty() {
        return;
    }
    let [ax, ay, ..] = area();
    let k = (e.top + ((y - ay - AREA_PAD) / STEP).floor().max(0.0) as usize).min(e.lay.lines.len() - 1);
    let at = e.lay.at_x(k, x - ax - AREA_PAD);
    e.f.set_cursor(at, false);
    draw(app);
}

/// Applies a one-click change to the whole text.
fn tool(app: &mut App, tl: Tool) {
    let Some(e) = app.ui.clipedit.as_mut() else { return };
    let new = apply(tl, &e.f.text);
    e.f = Field::new(&new);
    e.f.text_end(false);
    draw(app);
}

pub fn apply(tl: Tool, s: &str) -> String {
    match tl {
        Tool::Trim => s.lines().map(str::trim_end).collect::<Vec<_>>().join("\n").trim().to_string(),
        Tool::OneLine => s.split_whitespace().collect::<Vec<_>>().join(" "),
        Tool::Lower => s.to_lowercase(),
        Tool::Upper => s.to_uppercase(),
        Tool::Sort => {
            let mut v: Vec<&str> = s.lines().collect();
            v.sort_by_key(|l| l.to_lowercase());
            v.join("\n")
        }
    }
}

fn key(app: &mut App, k: &KeyIn) {
    let Some(e) = app.ui.clipedit.as_mut() else { return };
    let (sh, word) = (k.shift, k.ctrl);
    let lay = e.lay.clone();
    match k.sym {
        Keysym::Escape => return close(app),
        Keysym::Return | Keysym::KP_Enter if word => return finish(app, true),
        Keysym::s | Keysym::S if word => return finish(app, false),
        Keysym::Return | Keysym::KP_Enter => e.f.insert("\n", MAX),
        Keysym::Tab => e.f.insert("\t", MAX),
        Keysym::Left if word => e.f.word_left(sh),
        Keysym::Left => e.f.left(sh),
        Keysym::Right if word => e.f.word_right(sh),
        Keysym::Right => e.f.right(sh),
        Keysym::Up => e.f.vertical(&lay, false, sh),
        Keysym::Down => e.f.vertical(&lay, true, sh),
        Keysym::Home if word => e.f.text_start(sh),
        Keysym::Home => e.f.home(&lay, sh),
        Keysym::End if word => e.f.text_end(sh),
        Keysym::End => e.f.end(&lay, sh),
        Keysym::BackSpace => e.f.backspace(word),
        Keysym::Delete => e.f.delete(word),
        Keysym::a | Keysym::A if word => e.f.select_all(),
        Keysym::c | Keysym::C | Keysym::x | Keysym::X if word => {
            let s = e.f.selected().to_string();
            let cut = matches!(k.sym, Keysym::x | Keysym::X);
            if s.is_empty() {
                return;
            }
            if cut {
                e.f.insert("", MAX);
            }
            if let Err(err) = crate::clipboard::copy_text(app, &s) {
                eprintln!("luneod: clipboard editor: copy: {err}");
            }
        }
        Keysym::v | Keysym::V if word => {
            crate::clipboard::read_text(app, |app, t| {
                if let Some(e) = app.ui.clipedit.as_mut() {
                    e.f.insert(&t, MAX);
                    draw(app);
                }
            });
            return;
        }
        _ => match &k.text {
            Some(s) if !k.ctrl && !k.alt && !s.chars().any(char::is_control) => e.f.insert(s, MAX),
            _ => return,
        },
    }
    draw(app);
}

/// Copy (and with `paste`, paste into the window that had the keyboard), then close.
fn finish(app: &mut App, paste: bool) {
    let Some(text) = app.ui.clipedit.as_ref().map(|e| e.f.text.clone()) else { return };
    close(app);
    let r = if paste { crate::clipboard::copy_and_paste(app, &text) } else { crate::clipboard::copy_text(app, &text) };
    if let Err(e) = r {
        eprintln!("luneod: clipboard editor: {e}");
    }
}

/// Introspection.
pub fn state(app: &App) -> serde_json::Value {
    match &app.ui.clipedit {
        Some(e) => serde_json::json!({ "output": e.out, "chars": e.f.text.chars().count(), "mono": e.mono }),
        None => serde_json::Value::Null,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_click_changes() {
        assert_eq!(apply(Tool::Trim, "  a  \n b \n\n"), "a\n b");
        assert_eq!(apply(Tool::OneLine, "a\n  b\tc"), "a b c");
        assert_eq!(apply(Tool::Upper, "äb"), "ÄB");
        assert_eq!(apply(Tool::Sort, "b\nA\nc"), "A\nb\nc");
    }
}
