//! The conversation: bubbles in a centred column, grouped by who wrote them, with the input below.
//!
//! Bubbles are laid out once (`Conv::laid`) and only those in view are drawn, so long chats scroll
//! smoothly. The scroll position counts from the newest message: older pages on top don't move it.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};

use luneo_kit::images::Fit;
use luneo_kit::textedit::wrap_by;
use luneo_kit::{Cx, inside};
use luneo_render::theme::Theme;
use luneo_render::{Canvas, Rgba};

use crate::list::first;
use crate::media::File;
use crate::model::{self, Msg};
use crate::{Chats, Focus, Hit, avatar, centred, fit, icon, mix, tint, ui};

const HEAD_H: f32 = 60.0;
const COL: f32 = 820.0;
const PAD: f32 = 20.0;
const FS: f32 = 15.0;
const LH: f32 = 21.0;
const BUBBLE: f32 = 560.0;
const PIC_W: f32 = 340.0;
const PIC_H: f32 = 420.0;
const R: f32 = 14.0;
/// Messages of one side this close (seconds) form a group.
const GROUP: i64 = 300;

#[derive(Default)]
pub struct Conv {
    /// Pixels scrolled up from the newest message.
    up: f32,
    max: f32,
    laid: HashMap<String, (u64, Bub)>,
    /// Every message with its place (from the top of the content), for `laid_for`.
    rows: Vec<Row>,
    height: f32,
    laid_for: Option<(u32, usize)>,
    stale: bool,
    /// Scroll to this message once it is laid out; it is marked for a moment then.
    aim: Option<String>,
    pub mark: Option<String>,
    /// Text lines on screen: message, box, byte range.
    lines: Vec<(String, [f32; 4], usize, usize, f32)>,
    /// Selected text: from, to (message id, byte).
    sel: Option<((String, usize), (String, usize))>,
    /// Pointer places to turn into text places on the next frame (that needs the canvas).
    want: Option<Want>,
    /// Bubbles on screen, and the index of the last message that is.
    boxes: Vec<(String, [f32; 4])>,
    pub last_seen: Option<usize>,
    /// The centred column: x and width.
    pub column: (f32, f32),
    /// Bring the marked message into view.
    show: bool,
}

enum Want {
    Drag((f32, f32), (f32, f32)),
    Pick(String, f32, f32, u32),
}

#[derive(Clone, Default)]
struct Bub {
    w: f32,
    h: f32,
    /// Picture size (0: none).
    pic: (f32, f32),
    text: String,
    lines: Vec<(usize, usize)>,
    /// The quote's lines and the height it takes above the rest (0: none).
    quote: Vec<String>,
    qh: f32,
}

struct Row {
    y: f32,
    h: f32,
    day: Option<String>,
    who: bool,
    last: bool,
}

impl Conv {
    pub fn changed(&mut self) {
        self.stale = true;
    }

    pub fn scroll(&mut self, dy: f32) {
        self.up = (self.up + dy).clamp(0.0, self.max);
    }

    pub fn to_newest(&mut self) {
        self.up = 0.0;
    }

    /// The message aimed at isn't there.
    pub fn miss(&mut self) {
        self.aim = None;
        self.mark = None;
    }

    pub fn aim(&mut self, id: &str) {
        self.aim = Some(id.to_string());
        self.mark = Some(id.to_string());
    }

    /// The bubble at a point.
    pub fn at(&self, x: f32, y: f32) -> Option<String> {
        self.boxes.iter().find(|b| inside(b.1, x, y)).map(|b| b.0.clone())
    }

    pub fn place(&self, id: &str) -> Option<[f32; 4]> {
        self.boxes.iter().find(|b| b.0 == id).map(|b| b.1)
    }

    /// Marks a message and scrolls no more than needed to show it.
    pub fn reveal(&mut self, id: &str) {
        self.mark = Some(id.to_string());
        self.show = true;
    }

    pub fn unselect(&mut self) {
        self.sel = None;
        self.mark = None;
    }

    /// The text position nearest to a point.
    fn pos(&self, x: f32, y: f32) -> Option<(String, usize, f32)> {
        let l = self.lines.iter().min_by(|a, b| {
            let d = |r: [f32; 4]| (r[1] - y).max(y - r[1] - r[3]).max(0.0) * 1000.0 + (r[0] - x).max(x - r[0] - r[2]).max(0.0);
            d(a.1).total_cmp(&d(b.1))
        })?;
        Some((l.0.clone(), l.2, x - l.1[0]))
    }
}

fn small(t: &Theme) -> luneo_render::Font {
    ui(t, 13.0, false)
}

const QUOTE_LINES: usize = 3;
const QUOTE_LH: f32 = 17.0;

/// Adds the quote on top of a bubble; only a text's bubble gets wider for it.
fn quote_size(c: &mut Canvas, t: &Theme, m: &Msg, b: &mut Bub, chat: &str, max: f32) {
    let Some(q) = m.quote.as_ref().filter(|_| !m.deleted) else { return };
    let f = small(t);
    let grows = !m.picture() && !m.sound() && m.kind != "document";
    // Inside: 6 beside the block, in it the bar and 10 on both sides.
    let pad = 12.0 + 3.0 + 20.0;
    let w = if grows { max } else { b.w } - pad;
    let cut = wrap_by(&q.text, w, |s| c.measure(s, f));
    b.quote = cut.iter().take(QUOTE_LINES).map(|&(s, e)| q.text[s..e].trim_end().to_string()).collect();
    if cut.len() > QUOTE_LINES
        && let Some(l) = b.quote.last_mut()
    {
        *l = fit(c, &format!("{l} …"), f, w);
    }
    if grows {
        let name = c.measure(q.who(chat), ui(t, 13.0, true));
        let need = b.quote.iter().map(|l| c.measure(l, f)).fold(name, f32::max) + pad;
        b.w = b.w.max(need.min(max)).ceil();
    }
    b.qh = 6.0 + 28.0 + b.quote.len() as f32 * QUOTE_LH;
    b.h += b.qh;
}

/// A quote: a bar, whose it is, what it said. `r`: the block.
fn quote_block(c: &mut Canvas, t: &Theme, q: &model::Quote, lines: &[String], chat: &str, r: [f32; 4]) {
    let [x, y, w, h] = r;
    let col = if q.mine || q.sender.is_empty() { t.accent } else { tint(&q.sender) };
    c.rrect(x, y, w, h, 8.0, mix(t.surface, t.surface_2, 0.35));
    c.rrect(x, y + 4.0, 3.0, h - 8.0, 1.5, col);
    let nf = ui(t, 13.0, true);
    let name = fit(c, q.who(chat), nf, w - 23.0);
    c.text(x + 13.0, y + 14.0, &name, nf, col);
    for (i, l) in lines.iter().enumerate() {
        c.text(x + 13.0, y + 31.0 + i as f32 * QUOTE_LH, l, small(t), t.muted);
    }
}

/// Size and line breaks of a message's bubble, at most `max` wide.
fn bubble(c: &mut Canvas, t: &Theme, m: &Msg, max: f32) -> Bub {
    let mut b = Bub { text: m.words(), ..Default::default() };
    let f = ui(t, FS, false);
    let inner = max - 26.0;
    let mut wrap = |b: &mut Bub, f, w| {
        if !b.text.is_empty() {
            b.lines = wrap_by(&b.text, w, |s| c.measure(s, f));
        }
        b.lines.iter().map(|&(s, e)| c.measure(b.text[s..e].trim_end(), f)).fold(0.0, f32::max)
    };
    if m.picture() {
        let (w, h) = m.size.filter(|s| s.0 > 0 && s.1 > 0).map_or((4.0, 3.0), |(w, h)| (w as f32, h as f32));
        let small = m.kind == "sticker";
        let (mw, mh) = if small { (160.0, 160.0) } else { (PIC_W.min(max - 8.0), PIC_H) };
        let k = (mw / w).min(mh / h);
        // Very narrow or flat pictures keep a size one can click.
        b.pic = ((w * k).max(120.0).min(mw).round(), (h * k).max(80.0).min(mh).round());
        let w = b.pic.0.max(200.0) - 18.0;
        wrap(&mut b, f, w);
        b.w = b.pic.0.max(if b.lines.is_empty() { 0.0 } else { 200.0 }) + 8.0;
        b.h = b.pic.1 + 8.0 + if b.lines.is_empty() { 0.0 } else { b.lines.len() as f32 * LH + 11.0 };
    } else if m.sound() {
        let w = PIC_W.min(inner);
        wrap(&mut b, small(t), w);
        b.w = w + 26.0;
        b.h = 50.0 + if b.lines.is_empty() { 0.0 } else { b.lines.len() as f32 * 19.0 + 6.0 };
    } else if m.kind == "document" && !m.deleted {
        b.w = 320.0f32.min(inner) + 26.0;
        b.h = 56.0;
    } else {
        let w = wrap(&mut b, f, inner);
        b.w = (w + 26.0).max(40.0);
        b.h = b.lines.len().max(1) as f32 * LH + 16.0;
    }
    b
}

fn lay(a: &mut Chats, c: &mut Canvas, t: &Theme, col: f32) {
    let key = (col as u32, a.msgs.len());
    if a.conv.laid_for == Some(key) && !a.conv.stale {
        return;
    }
    let max = BUBBLE.min(col * 0.82);
    let now = model::now();
    let group = a.chat().is_some_and(|c| c.group);
    let title = a.chat().map(|c| c.title().to_string()).unwrap_or_default();
    let mut rows = Vec::with_capacity(a.msgs.len());
    let mut laid = std::mem::take(&mut a.conv.laid);
    let mut y = 0.0;
    for (i, m) in a.msgs.iter().enumerate() {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (&m.text, &m.transcript, &m.kind, m.deleted, m.size, max as u32).hash(&mut h);
        if let Some(q) = &m.quote {
            (&q.text, q.who(&title)).hash(&mut h);
        }
        let h = h.finish();
        if laid.get(&m.id).is_none_or(|l| l.0 != h) {
            let mut b = bubble(c, t, m, max);
            quote_size(c, t, m, &mut b, &title, max);
            laid.insert(m.id.clone(), (h, b));
        }
        let b = &laid[&m.id].1;
        let same = |x: &Msg| x.mine == m.mine && x.sender == m.sender && (x.ts - m.ts).abs() < GROUP && model::day(x.ts) == model::day(m.ts);
        let prev = i.checked_sub(1).map(|j| &a.msgs[j]);
        let first = !prev.is_some_and(same);
        let day = prev.is_none_or(|p| model::day(p.ts) != model::day(m.ts)).then(|| model::day_label(m.ts, now));
        let who = group && first && !m.mine && !m.sender.is_empty();
        let last = !a.msgs.get(i + 1).is_some_and(same);
        y += if day.is_some() { 48.0 } else if first { 14.0 } else { 3.0 };
        y += if who { 20.0 } else { 0.0 };
        let h = b.h + if m.reaction.is_empty() { 0.0 } else { 20.0 } + if last { 18.0 } else { 0.0 };
        rows.push(Row { y, h, day, who, last });
        y += h;
    }
    laid.retain(|id, _| a.msgs.iter().any(|m| m.id == *id));
    a.conv.laid = laid;
    a.conv.rows = rows;
    a.conv.height = y;
    a.conv.laid_for = Some(key);
    a.conv.stale = false;
}

/// Returns the input box's top.
pub fn paint(a: &mut Chats, cx: &mut Cx<Chats>, c: &mut Canvas, t: &Theme, r: [f32; 4], back: bool) -> f32 {
    let [x, _, w, h] = r;
    c.rect(x, 0.0, w, h, mix(t.surface, t.surface_2, 0.25));
    let Some(chat) = a.chat().cloned() else {
        let (s, setup) = match a.state.as_str() {
            "unlinked" => ("WhatsApp isn't linked with your phone yet", true),
            "" if !a.wa.up() => ("WhatsApp isn't running", true),
            _ => ("Pick a chat", false),
        };
        let f = ui(t, t.fs_body, false);
        centred(c, x + w / 2.0, h / 2.0, s, f, t.muted);
        if setup && a.desk.up() {
            let s = "Open Setup → WhatsApp";
            let bw = c.measure(s, f) + 32.0;
            let (bx, by) = (x + (w - bw) / 2.0, h / 2.0 + 22.0);
            c.rrect(bx, by, bw, 36.0, 10.0, t.accent);
            c.text(bx + 16.0, by + 18.0, s, f, t.on_accent);
            a.hits.push([bx, by, bw, 36.0], Hit::Setup);
        }
        return h;
    };
    let col = COL.min(w - 2.0 * PAD);
    let cx0 = x + (w - col) / 2.0;

    a.conv.column = (cx0, col);

    // The input first: its height decides where the messages end.
    let (input, box_top) = input_box(a, cx, c, t, [cx0, col, h]);
    let top = HEAD_H;
    let bot = input;
    lay(a, c, t, col);
    let view = bot - top;
    // Content shorter than the view sits at the bottom.
    let total = a.conv.height + 14.0;
    a.conv.max = (total - view).max(0.0);
    if let Some(id) = a.conv.aim.clone()
        && let Some(i) = a.msgs.iter().position(|m| m.id == id)
    {
        let row = &a.conv.rows[i];
        a.conv.up = total - (row.y + row.h / 2.0) - view / 2.0;
        a.conv.aim = None;
    }
    if std::mem::take(&mut a.conv.show)
        && let Some(i) = a.conv.mark.as_ref().and_then(|id| a.msgs.iter().position(|m| m.id == *id))
    {
        // `up` that puts its bottom at the view's end, and the one that puts its top at the view's start.
        let row = &a.conv.rows[i];
        let (end, start) = (total - row.y - row.h - 14.0, total - row.y - view + 30.0);
        a.conv.up = if a.conv.up > end { end } else { a.conv.up.max(start.min(end)) };
    }
    a.conv.up = a.conv.up.clamp(0.0, a.conv.max);
    let y0 = bot - total + a.conv.up;
    // Near the top: the next older page.
    if y0 > top - 600.0 && !a.msgs.is_empty() {
        a.page(cx);
    }

    a.conv.lines.clear();
    a.conv.boxes.clear();
    a.conv.last_seen = None;
    c.clip(x, top, w, view);
    let n0 = a.hits.len();
    let msgs = std::mem::take(&mut a.msgs);
    let rows = std::mem::take(&mut a.conv.rows);
    if y0 > top && a.older {
        centred(c, x + w / 2.0, y0 - 4.0, "loading older messages …", ui(t, t.fs_small, false), t.faint);
    }
    let from = rows.partition_point(|r| y0 + r.y + r.h < top - 60.0);
    for (i, (m, row)) in msgs.iter().zip(&rows).enumerate().skip(from) {
        let y = y0 + row.y;
        if y > bot + 60.0 {
            break;
        }
        if y + row.h * 0.5 < bot {
            a.conv.last_seen = Some(i);
        }
        message(a, cx, c, t, m, row, [cx0, y, col, 0.0], &msgs);
    }
    a.msgs = msgs;
    a.conv.rows = rows;
    a.hits.clip_since(n0, [x, top, w, view]);
    c.unclip();
    if select(a, c, t) {
        cx.redraw();
    }
    if a.conv.up > 240.0 {
        let (bx, by) = (cx0 + col - 40.0, bot - 50.0);
        c.rrect(bx, by, 36.0, 36.0, 18.0, t.surface_hi);
        c.border(bx, by, 36.0, 36.0, 18.0, 1.0, t.line_strong);
        centred(c, bx + 18.0, by + 18.0, "\u{f0140}", icon(18.0), t.text);
        a.hits.push([bx, by, 36.0, 36.0], Hit::Newest);
    }

    // Header.
    c.rect(x, HEAD_H - 1.0, w, 1.0, t.line);
    let mut hx = x + PAD;
    if back {
        c.text(hx, HEAD_H / 2.0, "\u{f004d}", icon(20.0), t.text);
        a.hits.push([x, 0.0, 52.0, HEAD_H], Hit::Back);
        hx += 34.0;
    }
    avatar(c, t, hx, 13.0, 34.0, &chat);
    let nf = ui(t, t.fs_body, true);
    let name = fit(c, chat.title(), nf, x + w - hx - 106.0);
    if a.msgs.iter().any(|m| crate::view::showable(m) && m.kind != "document") {
        centred(c, x + w - 34.0, HEAD_H / 2.0, "\u{f02e9}", icon(20.0), t.muted);
        a.hits.push([x + w - 54.0, 10.0, 40.0, 40.0], Hit::Newest1);
    }
    c.text(hx + 46.0, 21.0, &name, nf, t.text);
    let sub = match a.state.as_str() {
        _ if !a.wa.up() => "WhatsApp isn't running",
        "disconnected" | "connecting" => "connecting …",
        _ if chat.own => "notes to yourself",
        _ => "you appear offline",
    };
    c.text(hx + 46.0, 39.0, sub, ui(t, t.fs_small, false), t.faint);
    if a.dropping {
        c.rect(x, 0.0, w, h, Rgba(0, 0, 0, 150));
        c.border(x + 14.0, 14.0, w - 28.0, h - 28.0, 16.0, 2.0, t.accent);
        centred(c, x + w / 2.0, h / 2.0, &format!("Drop to send to {}", chat.title()), ui(t, 18.0, true), t.text);
    }
    box_top
}

#[allow(clippy::too_many_arguments)]
fn message(a: &mut Chats, cx: &mut Cx<Chats>, c: &mut Canvas, t: &Theme, m: &Msg, row: &Row, at: [f32; 4], msgs: &[Msg]) {
    let [x, y, col, _] = at;
    let Some(b) = a.conv.laid.get(&m.id).map(|l| l.1.clone()) else { return };
    let sf = ui(t, t.fs_small, false);
    if let Some(d) = &row.day {
        centred(c, x + col / 2.0, y - if row.who { 20.0 } else { 0.0 } - 20.0, d, sf, t.faint);
    }
    if row.who {
        c.text(x + 6.0, y - 10.0, &m.sender, sf, tint(&m.sender));
    }
    let bx = if m.mine { x + col - b.w } else { x };
    let mark = a.conv.mark.as_ref() == Some(&m.id);
    let fill = if m.mine { mix(t.surface_2, t.accent, 0.13) } else { mix(t.surface_2, t.surface_hi, 0.4) };
    let bare = m.kind == "sticker" && !m.deleted;
    if !bare {
        c.rrect(bx, y, b.w, b.h, R, fill);
    }
    if mark {
        c.border(bx - 1.0, y - 1.0, b.w + 2.0, b.h + 2.0, R + 1.0, 1.5, t.accent);
    }
    a.hits.push([bx, y, b.w, b.h], Hit::Bubble(m.id.clone()));
    a.conv.boxes.push((m.id.clone(), [bx, y, b.w, b.h]));
    let ink = if m.deleted { t.muted } else { t.text };
    let top = y;
    let y = y + b.qh;
    if let Some(q) = m.quote.as_ref().filter(|_| b.qh > 0.0) {
        let r = [bx + 6.0, top + 6.0, b.w - 12.0, b.qh - 6.0];
        let title = a.chat().map(|c| c.title().to_string()).unwrap_or_default();
        quote_block(c, t, q, &b.quote, &title, r);
        a.hits.push(r, Hit::Quote(q.id.clone()));
    }
    if m.picture() {
        picture(a, cx, c, t, m, [bx + 4.0, y + 4.0, b.w - 8.0, b.pic.1]);
        a.hits.push([bx, y, b.w, b.pic.1 + 8.0], Hit::Media(m.id.clone()));
        text(a, c, t, m, &b, [bx + 13.0, y + b.pic.1 + 11.0], FS, LH, ink, msgs);
    } else if m.sound() {
        a.want_text(m);
        voice(a, c, t, m, [bx + 13.0, y + 8.0, b.w - 26.0, 34.0]);
        text(a, c, t, m, &b, [bx + 13.0, y + 48.0], 13.0, 19.0, t.muted, msgs);
    } else if m.kind == "document" && !m.deleted {
        a.hits.push([bx, y, b.w, b.h - b.qh], Hit::Media(m.id.clone()));
        c.text(bx + 13.0, y + 28.0, doc_icon(&m.text), icon(26.0), t.accent);
        let w = b.w - 26.0 - 38.0;
        let f = ui(t, t.fs_body, false);
        let name = fit(c, if m.text.is_empty() { "File" } else { &m.text }, f, w);
        c.text(bx + 51.0, y + 19.0, &name, f, t.text);
        let facts = match a.media.file(&m.id) {
            Some(File::Loading) => "loading …".into(),
            Some(File::Failed(e)) => e.clone(),
            _ => doc_facts(m),
        };
        let facts = fit(c, &facts, sf, w);
        c.text(bx + 51.0, y + 38.0, &facts, sf, t.muted);
    } else {
        text(a, c, t, m, &b, [bx + 13.0, y + 8.0], FS, LH, ink, msgs);
    }
    let mut below = top + b.h;
    if !m.reaction.is_empty() {
        let f = small(t);
        let w = c.measure(&m.reaction, f) + 16.0;
        let rx = if m.mine { bx + b.w - w - 10.0 } else { bx + 10.0 };
        c.rrect(rx, below - 6.0, w, 22.0, 11.0, t.surface);
        c.border(rx, below - 6.0, w, 22.0, 11.0, 1.0, if m.my_reaction.is_empty() { t.line } else { t.accent });
        c.text(rx + 8.0, below + 5.0, &m.reaction, f, t.text);
        below += 20.0;
    }
    if row.last {
        let mut s = model::hm(m.ts);
        if m.edited {
            s = format!("edited · {s}");
        }
        let w = c.measure(&s, sf);
        let ticks = if !m.mine { "" } else { ["\u{f0954}", "\u{f012c}", "\u{f012d}", "\u{f012d}", "\u{f012d}"][m.status.min(4) as usize] };
        let tw = if ticks.is_empty() { 0.0 } else { 18.0 };
        let tx = if m.mine { bx + b.w - 6.0 - w - tw } else { bx + 6.0 };
        c.text(tx, below + 10.0, &s, sf, t.faint);
        if !ticks.is_empty() {
            c.text(tx + w + 4.0, below + 10.0, ticks, icon(13.0), if m.status >= 3 { t.accent } else { t.faint });
        }
    }
}

/// The bubble's text with links and the selection.
#[allow(clippy::too_many_arguments)]
fn text(a: &mut Chats, c: &mut Canvas, t: &Theme, m: &Msg, b: &Bub, at: [f32; 2], fs: f32, lh: f32, ink: Rgba, msgs: &[Msg]) {
    let f = ui(t, fs, false);
    let links = if m.deleted { Vec::new() } else { model::links(&b.text) };
    let sel = range(a, msgs, m, b.text.len());
    for (k, &(s, e)) in b.lines.iter().enumerate() {
        let y = at[1] + k as f32 * lh;
        let line = &b.text[s..e];
        if let Some((lo, hi)) = sel
            && lo < e
            && hi > s
        {
            let x0 = c.measure(&b.text[s..lo.max(s)], f);
            let x1 = c.measure(&b.text[s..hi.min(e)], f);
            let mut col = t.accent;
            col.3 = 80;
            c.rrect(at[0] + x0, y, x1 - x0, lh, 3.0, col);
        }
        let mut x = at[0];
        let mut from = s;
        for &(ls, le) in links.iter().filter(|l| l.0 < e && l.1 > s) {
            let (ls2, le2) = (ls.max(s), le.min(e));
            x += c.text(x, y + lh / 2.0, &b.text[from..ls2], f, ink);
            let w = c.text(x, y + lh / 2.0, &b.text[ls2..le2], f, t.accent);
            c.rect(x, y + lh - 3.0, w, 1.0, t.accent);
            a.hits.push([x, y, w, lh], Hit::Link(b.text[ls..le].to_string()));
            x += w;
            from = le2;
        }
        c.text(x, y + lh / 2.0, &b.text[from..e], f, ink);
        let w = c.measure(line, f);
        a.conv.lines.push((m.id.clone(), [at[0], y, w, lh], s, e, fs));
    }
}

fn picture(a: &mut Chats, cx: &mut Cx<Chats>, c: &mut Canvas, t: &Theme, m: &Msg, r: [f32; 4]) {
    let [x, y, w, h] = r;
    let video = m.kind == "video";
    if !video {
        a.fetch(m, false);
    }
    a.fetch_thumb(m);
    let contain = m.kind == "sticker";
    let key = match a.media.file(&m.id) {
        Some(File::Ready(p)) if !video => Some(cx.images.file_fit(p, if contain { Fit::Contain } else { Fit::Cover })),
        _ => None,
    };
    let radius = if contain { 0.0 } else { 11.0 };
    if key.is_none_or(|k| !c.image(x, y, w, h, radius, k)) && !contain {
        c.rrect(x, y, w, h, radius, t.surface_hi);
        let small = a.media.thumb(&m.id).map(|p| cx.images.file(p));
        if small.is_none_or(|k| !c.image(x, y, w, h, radius, k)) {
            let g = if video { "\u{f0567}" } else { "\u{f02e9}" };
            if !video {
                centred(c, x + w / 2.0, y + h / 2.0, g, icon(30.0), t.faint);
            }
        }
        if let Some(File::Failed(e)) = a.media.file(&m.id) {
            let f = ui(t, t.fs_small, false);
            let e = fit(c, e, f, w - 20.0);
            centred(c, x + w / 2.0, y + h - 16.0, &e, f, t.muted);
        }
    }
    if video {
        let dark = Rgba(0, 0, 0, 170);
        c.rrect(x + w / 2.0 - 26.0, y + h / 2.0 - 26.0, 52.0, 52.0, 26.0, dark);
        centred(c, x + w / 2.0 + 1.0, y + h / 2.0, "\u{f040a}", icon(26.0), Rgba(255, 255, 255, 255));
        if m.secs > 0 {
            let f = ui(t, t.fs_small, false);
            let s = model::dur(m.secs as f64);
            let tw = c.measure(&s, f) + 14.0;
            c.rrect(x + w - tw - 8.0, y + h - 28.0, tw, 20.0, 6.0, dark);
            c.text(x + w - tw - 1.0, y + h - 18.0, &s, f, Rgba(255, 255, 255, 255));
        }
    }
}

const BARS: usize = 44;

/// A message's loudness as `BARS` heights (0–1); without data an even pattern.
fn bars(m: &Msg) -> Vec<f32> {
    if m.wave.is_empty() {
        return (0..BARS).map(|i| 0.25 + 0.2 * (i as f32 * 1.7).sin().abs()).collect();
    }
    let top = *m.wave.iter().max().unwrap_or(&1) as f32;
    (0..BARS).map(|i| m.wave[i * m.wave.len() / BARS] as f32 / top.max(1.0)).collect()
}

fn voice(a: &mut Chats, c: &mut Canvas, t: &Theme, m: &Msg, r: [f32; 4]) {
    let [x, y, w, h] = r;
    let (at, on) = a.media.at(&m.id);
    c.rrect(x, y, h, h, h / 2.0, t.accent);
    let g = match a.media.file(&m.id) {
        Some(File::Loading) => "\u{f01d8}",
        _ if on => "\u{f03e4}",
        _ => "\u{f040a}",
    };
    centred(c, x + h / 2.0, y + h / 2.0, g, icon(19.0), t.on_accent);
    a.hits.push([x, y, h, h], Hit::Play(m.id.clone()));
    let f = small(t);
    let s = model::dur(if at > 0.0 { at } else { m.secs as f64 });
    let tw = c.measure("00:00", f);
    c.text(x + w - tw, y + h / 2.0, &s, f, t.muted);
    let (wx, ww) = (x + h + 12.0, w - h - tw - 24.0);
    let step = ww / BARS as f32;
    let done = if m.secs > 0 { (at / m.secs as f64) as f32 } else { 0.0 };
    for (i, v) in bars(m).into_iter().enumerate() {
        let bh = (v * 26.0).max(3.0);
        let col = if (i as f32 + 0.5) / BARS as f32 <= done { t.accent } else { mix(t.faint, t.surface, 0.35) };
        c.rrect(wx + i as f32 * step, y + (h - bh) / 2.0, (step - 2.0).max(1.0), bh, 1.0, col);
    }
    a.hits.push([wx, y, ww, h], Hit::Wave(m.id.clone()));
    a.media.waves.insert(m.id.clone(), [wx, y, ww, h]);
}

fn doc_icon(name: &str) -> &'static str {
    match name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).as_deref() {
        Some("pdf") => "\u{f0226}",
        Some("doc" | "docx" | "odt") => "\u{f022c}",
        Some("xls" | "xlsx" | "ods" | "csv") => "\u{f021b}",
        Some("zip" | "gz" | "7z" | "rar") => "\u{f05c4}",
        Some("txt" | "md") => "\u{f0219}",
        _ => "\u{f0214}",
    }
}

fn doc_facts(m: &Msg) -> String {
    let mut v = Vec::new();
    if m.pages > 0 {
        v.push(format!("{} page{}", m.pages, if m.pages == 1 { "" } else { "s" }));
    }
    if m.bytes > 0 {
        v.push(model::bytes(m.bytes));
    }
    if v.is_empty() { "File".into() } else { v.join(" · ") }
}

/// The message being answered, above the input's text.
const STRIP: f32 = 44.0;

/// Draws the input at the bottom; returns where the messages end and the box's top.
fn input_box(a: &mut Chats, cx: &mut Cx<Chats>, c: &mut Canvas, t: &Theme, at: [f32; 3]) -> (f32, f32) {
    let [x, w, h] = at;
    let f = ui(t, FS, false);
    let sf = small(t);
    let empty = a.write.text().trim().is_empty() && !a.has_files();
    // From the right: microphone or send, emoji, suggestion.
    let asking = a.desk.asking.is_some();
    let pill = a.desk.ai.is_some().then_some(if asking { "✦ writing …" } else if w < 520.0 { "✦" } else { "✦ suggest" });
    let pw = pill.map_or(0.0, |s| c.measure(s, sf) + 20.0);
    let left = 44.0;
    let right = 84.0 + if pw > 0.0 { pw + 8.0 } else { 0.0 };
    let tw = w - left - right;
    let th = a.write.height(c, f, tw);
    let chips = if a.has_files() { crate::attach::CHIP + 10.0 } else { 0.0 };
    let reply = a.replies.get(&a.open).cloned();
    let strip = if reply.is_some() { STRIP + 6.0 } else { 0.0 };
    let bh = (th + 24.0).max(46.0) + chips + strip;
    let y = h - 16.0 - bh;
    c.rrect(x, y, w, bh, R, mix(t.surface, t.surface_2, 0.6));
    let on = a.focus == Focus::Write && cx.focused && a.pop.is_none();
    c.border(x, y, w, bh, R, 1.0, if on { t.accent } else { t.line_strong });
    if a.rec.is_some() {
        crate::voice::paint(a, c, t, [x, y + strip, w, bh - strip]);
    } else {
        a.hits.push([x, y, w, bh], Hit::Input);
        crate::attach::paint(a, cx, c, t, x + 10.0, y + strip + 10.0, w - 20.0);
        let above = chips + strip;
        let ty = y + above + (bh - above - th) / 2.0;
        a.write.paint(c, t, f, x + left, ty, tw, on, "Message", t.text);
        let cy = y + bh - 23.0;
        let mut button = |a: &mut Chats, bx: f32, g: &str, hit: Hit| {
            let col = if a.hover.as_ref() == Some(&hit) { t.text } else { t.muted };
            centred(c, bx, cy, g, icon(20.0), col);
            a.hits.push([bx - 18.0, cy - 18.0, 36.0, 36.0], hit);
        };
        button(a, x + 23.0, "\u{f03e2}", Hit::Clip);
        button(a, x + w - 60.0, "\u{f01f5}", Hit::Emoji);
        if empty {
            button(a, x + w - 24.0, "\u{f036c}", Hit::Mic);
        } else {
            c.rrect(x + w - 40.0, cy - 15.0, 32.0, 30.0, 10.0, t.accent);
            centred(c, x + w - 24.0, cy, "\u{f048a}", icon(17.0), t.on_accent);
            a.hits.push([x + w - 40.0, cy - 15.0, 32.0, 30.0], Hit::Send);
        }
        if let Some(s) = pill {
            let px = x + w - 84.0 - pw;
            c.rrect(px, cy - 13.0, pw, 26.0, 13.0, mix(t.surface_2, t.accent, 0.16));
            c.text(px + 10.0, cy, s, sf, t.accent);
            a.hits.push([px, cy - 15.0, pw, 30.0], Hit::Suggest);
        }
    }
    if let Some(q) = reply {
        let title = a.chat().map(|c| c.title().to_string()).unwrap_or_default();
        let r = [x + 6.0, y + 6.0, w - 12.0, STRIP];
        let words = fit(c, &q.text.replace('\n', " "), sf, w - 80.0);
        quote_block(c, t, &q, &[words], &title, r);
        a.hits.push(r, Hit::Quote(q.id.clone()));
        let hit = Hit::Unreply;
        let col = if a.hover.as_ref() == Some(&hit) { t.text } else { t.muted };
        centred(c, x + w - 24.0, y + 6.0 + STRIP / 2.0, "\u{f0156}", icon(18.0), col);
        a.hits.push([x + w - 42.0, y + 6.0, 36.0, STRIP], hit);
    }
    let mut top = y - 6.0;
    let line = match &a.note {
        Some(n) => Some((n.clone(), t.warn)),
        None if a.is_ai(a.write.text()) => {
            let who = a.desk.ai.clone().unwrap_or_else(|| "the AI".into());
            let mark = if a.desk.mark_ai { ", unchanged with 🤖" } else { "" };
            Some((format!("✦ Suggestion by {who} · only Enter sends it{mark}"), t.muted))
        }
        None => None,
    };
    if let Some((s, col)) = line {
        let s = fit(c, &s, sf, w - 12.0);
        c.text(x + 6.0, top - 9.0, &s, sf, col);
        top -= 22.0;
    }
    (top, y)
}

// ---- selecting text

fn order(a: &Chats, msgs: &[Msg]) -> Option<((usize, usize), (usize, usize))> {
    let (p, q) = a.conv.sel.as_ref()?;
    let i = |p: &(String, usize)| msgs.iter().position(|m| m.id == p.0).map(|i| (i, p.1));
    let (p, q) = (i(p)?, i(q)?);
    (p != q).then(|| (p.min(q), p.max(q)))
}

/// The selected part of message `m`'s text.
fn range(a: &Chats, msgs: &[Msg], m: &Msg, len: usize) -> Option<(usize, usize)> {
    let ((i0, b0), (i1, b1)) = order(a, msgs)?;
    let i = msgs.iter().position(|x| x.id == m.id)?;
    if i < i0 || i > i1 {
        return None;
    }
    let r = (if i == i0 { b0.min(len) } else { 0 }, if i == i1 { b1.min(len) } else { len });
    (r.0 < r.1).then_some(r)
}

/// The text place nearest to a point.
fn byte_at(a: &Chats, c: &mut Canvas, t: &Theme, x: f32, y: f32) -> Option<(String, usize)> {
    let (id, start, dx) = a.conv.pos(x, y)?;
    let l = a.conv.lines.iter().find(|l| l.0 == id && l.2 == start)?;
    let line = &a.conv.laid.get(&id)?.1.text[l.2..l.3];
    let f = ui(t, l.4, false);
    let at: Vec<usize> = line.char_indices().map(|(i, _)| i).chain([line.len()]).collect();
    let mut w = |k: usize| c.measure(&line[..at[k]], f);
    // The last place left of the point, then the nearer one of it and the next.
    let (mut lo, mut hi) = (0, at.len() - 1);
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        if w(mid) <= dx { lo = mid } else { hi = mid - 1 }
    }
    if lo + 1 < at.len() && w(lo + 1) - dx < dx - w(lo) {
        lo += 1;
    }
    Some((id, l.2 + at[lo]))
}

/// Turns the pointer's places into a selection; true when it changed.
fn select(a: &mut Chats, c: &mut Canvas, t: &Theme) -> bool {
    let new = match a.conv.want.take() {
        None => return false,
        Some(Want::Drag(from, to)) => {
            let start = match &a.conv.sel {
                Some((p, _)) => Some(p.clone()),
                None => byte_at(a, c, t, from.0, from.1),
            };
            start.zip(byte_at(a, c, t, to.0, to.1))
        }
        Some(Want::Pick(id, x, y, clicks)) => {
            let Some(b) = a.conv.laid.get(&id).map(|l| l.1.text.clone()) else { return false };
            let i = byte_at(a, c, t, x, y).filter(|p| p.0 == id).map_or(0, |p| p.1);
            let lo = b[..i].char_indices().rev().take_while(|(_, c)| !c.is_whitespace()).last().map_or(i, |(j, _)| j);
            let hi = i + b[i..].find(char::is_whitespace).unwrap_or(b.len() - i);
            let (lo, hi) = if clicks > 2 { (0, b.len()) } else { (lo, hi) };
            Some(((id.clone(), lo), (id, hi)))
        }
    };
    let changed = new.is_some() && new != a.conv.sel;
    if changed {
        a.conv.sel = new;
    }
    changed
}

/// Dragging over the messages selects text. False: too short to be a drag yet.
pub fn drag(a: &mut Chats, from: (f32, f32), to: (f32, f32)) -> bool {
    if a.conv.sel.is_none() && (from.0 - to.0).abs().max((from.1 - to.1).abs()) < 4.0 {
        return false;
    }
    a.conv.want = Some(Want::Drag(from, to));
    true
}

/// Double click: the word; triple click: the whole message.
pub fn pick(a: &mut Chats, id: String, x: f32, y: f32, clicks: u32) {
    a.conv.want = Some(Want::Pick(id, x, y, clicks));
}

/// The selected text; several messages as `Name: text` lines.
pub fn selected(a: &Chats) -> Option<String> {
    let ((i0, _), (i1, _)) = order(a, &a.msgs)?;
    let chat = a.chat().map(|c| c.title().to_string()).unwrap_or_default();
    let mut out = Vec::new();
    for m in &a.msgs[i0..=i1] {
        let words = m.words();
        let Some((lo, hi)) = range(a, &a.msgs, m, words.len()) else { continue };
        if i0 == i1 {
            return Some(words[lo..hi].to_string());
        }
        let who = if m.mine { "You" } else if m.sender.is_empty() { &chat } else { first(&m.sender) };
        out.push(format!("{who}: {}", &words[lo..hi]));
    }
    (!out.is_empty()).then(|| out.join("\n"))
}
