//! C1 message actions (KC 2026-12-17, mockups/c1-chat-actions B/D/F/L): a menu on the picked message (right
//! click, or Enter while one message is picked) with six quick reactions over React… / Forward… / Copy text /
//! Delete for me / Delete for everyone; Delete on a picked message asks first (own ones: for everyone
//! preselected). Forward opens a chat list over the messages: typing filters, Space marks, Enter sends.
//! Links in messages (http, https, www.) are drawn in the accent colour and open in the browser on a click.

use smithay_client_toolkit::seat::keyboard::Keysym;

use crate::app::{App, KeyIn};
use crate::panel::{Hit, Hits, fit, ui};
use crate::theme::Theme;
use crate::whatsapp::Msg;
use luneo_render::{Canvas, Rgba};

/// The quick reactions (WhatsApp's default row).
pub const QUICK: [&str; 6] = ["👍", "❤️", "😂", "😮", "😢", "🙏"];

/// What a click on the menu or the forward list hit.
#[derive(Clone, Debug, PartialEq)]
pub enum PopHit {
    Quick(usize),
    /// The "+" after the quick reactions: the emoji picker reacts.
    More,
    Entry(usize),
    Row(usize),
    Send,
    /// Inside a popup but on nothing: swallowed.
    Panel,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Entry {
    React,
    Forward,
    Copy,
    DeleteMe,
    DeleteAll,
    Cancel,
}

impl Entry {
    fn label(self) -> &'static str {
        match self {
            Entry::React => "React…",
            Entry::Forward => "Forward…",
            Entry::Copy => "Copy text",
            Entry::DeleteMe => "Delete for me",
            Entry::DeleteAll => "Delete for everyone",
            Entry::Cancel => "Cancel",
        }
    }

    fn key(self) -> &'static str {
        match self {
            Entry::React => "E",
            Entry::Forward => "F",
            Entry::Copy => "C",
            Entry::DeleteMe => "Del",
            Entry::DeleteAll => "Shift+Del",
            Entry::Cancel => "Esc",
        }
    }
}

#[derive(Debug)]
pub struct Menu {
    chat: String,
    id: String,
    entries: Vec<Entry>,
    sel: usize,
    /// The delete question (mockup D) instead of the full menu.
    confirm: bool,
    /// Quick reactions on top (not for deleted messages nor in the question).
    quick: bool,
}

#[derive(Debug)]
pub struct Forward {
    chat: String,
    id: String,
    q: String,
    marked: Vec<String>,
    sel: usize,
    preview: String,
}

/// The message of the open chat with this id.
fn message<'a>(app: &'a App, id: &str) -> Option<&'a Msg> {
    let o = app.core.whatsapp.open.as_ref().filter(|o| o.chat == app.ui.chats.sel)?;
    o.msgs.iter().find(|m| m.id == id)
}

pub fn is_open(app: &App) -> bool {
    app.ui.chats.menu.is_some() || app.ui.chats.fwd.is_some()
}

pub fn close(app: &mut App) {
    app.ui.chats.menu = None;
    app.ui.chats.fwd = None;
}

/// Opens the menu (or with `confirm` the delete question) on message `id` of the open chat.
pub fn open(app: &mut App, id: &str, confirm: bool) {
    let Some(m) = message(app, id) else { return };
    let chat = app.ui.chats.sel.clone();
    let live = !m.deleted && m.ts != 0;
    let entries = if confirm {
        let mut e = Vec::new();
        if m.mine && live {
            e.push(Entry::DeleteAll);
        }
        e.extend([Entry::DeleteMe, Entry::Cancel]);
        e
    } else {
        let mut e = Vec::new();
        if live {
            e.push(Entry::React);
        }
        if live && forwardable(m) {
            e.push(Entry::Forward);
        }
        e.push(Entry::Copy);
        e.push(Entry::DeleteMe);
        if m.mine && live {
            e.push(Entry::DeleteAll);
        }
        e
    };
    let quick = live && !confirm;
    app.ui.chats.fwd = None;
    app.ui.chats.emoji = None;
    app.ui.chats.menu = Some(Menu { chat, id: id.to_string(), entries, sel: 0, confirm, quick });
}

fn forwardable(m: &Msg) -> bool {
    (m.kind == "text" && !m.text.is_empty()) || m.media
}

/// The user's reaction: the same emoji again takes it back (KC: like WhatsApp).
pub fn react(app: &mut App, chat: &str, id: &str, emoji: &str) {
    let mine = message(app, id).map(|m| m.my_reaction.clone()).unwrap_or_default();
    let e = if mine == emoji { "" } else { emoji };
    if let Err(e) = crate::whatsapp::react(app, chat, id, e) {
        app.ui.chats.suggest_error = Some(format!("no reaction: {e}"));
    }
}

fn run(app: &mut App, e: Entry) {
    let Some(m) = app.ui.chats.menu.take() else { return };
    match e {
        Entry::React => crate::chatemoji::open_react(app, &m.chat, &m.id),
        Entry::Forward => {
            let preview = message(app, &m.id).map(|x| {
                let who = crate::chats::sender_name(app, x);
                format!("{who}: {}", crate::chats::bubble_text(app, x).replace('\n', " "))
            });
            app.ui.chats.fwd = Some(Forward { chat: m.chat, id: m.id, q: String::new(), marked: Vec::new(), sel: 0, preview: preview.unwrap_or_default() });
        }
        Entry::Copy => crate::chats::copy_picked(app),
        Entry::DeleteMe | Entry::DeleteAll => {
            if let Err(err) = crate::whatsapp::delete(app, &m.chat, &m.id, e == Entry::DeleteMe) {
                app.ui.chats.suggest_error = Some(format!("not deleted: {err}"));
            }
            crate::chats::pick_none(app);
        }
        Entry::Cancel => {}
    }
}

fn quick(app: &mut App, i: usize) {
    let Some(m) = app.ui.chats.menu.take() else { return };
    if let Some(e) = QUICK.get(i) {
        react(app, &m.chat, &m.id, e);
    }
}

/// The chats a message can go to, for the forward query: (id, name).
fn targets(app: &App, q: &str) -> Vec<(String, String)> {
    let q = q.trim().to_lowercase();
    app.core
        .whatsapp
        .chats
        .iter()
        .filter(|c| !c.archived || !q.is_empty())
        .map(|c| (c.id.clone(), if c.own { "You · notes to yourself".to_string() } else { c.name.clone() }))
        .filter(|(_, n)| q.is_empty() || n.to_lowercase().split_whitespace().any(|w| w.starts_with(&q)) || n.to_lowercase().contains(&q))
        .collect()
}

fn send_forward(app: &mut App) {
    let Some(f) = app.ui.chats.fwd.take() else { return };
    let mut to = f.marked.clone();
    if to.is_empty()
        && let Some((id, _)) = targets(app, &f.q).get(f.sel)
    {
        to.push(id.clone());
    }
    match crate::whatsapp::forward(app, &f.chat, &f.id, &to) {
        Ok(()) => crate::chats::pick_none(app),
        Err(e) => app.ui.chats.suggest_error = Some(format!("not forwarded: {e}")),
    }
}

fn mark(app: &mut App, i: usize) {
    let list = app.ui.chats.fwd.as_ref().map(|f| targets(app, &f.q)).unwrap_or_default();
    let Some(f) = app.ui.chats.fwd.as_mut() else { return };
    let Some((id, _)) = list.get(i) else { return };
    f.sel = i;
    if let Some(k) = f.marked.iter().position(|m| m == id) {
        f.marked.remove(k);
    } else {
        f.marked.push(id.clone());
    }
}

/// Keys while the menu or the forward list is open (all of them are theirs).
pub fn key(app: &mut App, k: &KeyIn) -> bool {
    if app.ui.chats.fwd.is_some() {
        return fwd_key(app, k);
    }
    let Some(m) = app.ui.chats.menu.as_mut() else { return false };
    let n = m.entries.len().max(1);
    let typed = k.text.as_deref().unwrap_or("").to_lowercase();
    let pick = |m: &Menu, e: Entry| m.entries.contains(&e).then_some(e);
    let act = match k.sym {
        Keysym::Escape | Keysym::Left => {
            app.ui.chats.menu = None;
            return true;
        }
        Keysym::Down | Keysym::Tab => {
            m.sel = (m.sel + 1) % n;
            None
        }
        Keysym::Up | Keysym::ISO_Left_Tab => {
            m.sel = (m.sel + n - 1) % n;
            None
        }
        Keysym::Return | Keysym::KP_Enter => m.entries.get(m.sel).copied(),
        Keysym::Delete if k.shift => pick(m, Entry::DeleteAll),
        Keysym::Delete => pick(m, Entry::DeleteMe),
        _ if m.confirm && typed == "m" => pick(m, Entry::DeleteMe),
        _ if m.confirm => None,
        _ if m.quick && typed.len() == 1 && ("1"..="6").contains(&typed.as_str()) => {
            let i = typed.parse::<usize>().unwrap_or(1) - 1;
            quick(app, i);
            return true;
        }
        _ if typed == "e" => pick(m, Entry::React),
        _ if typed == "f" => pick(m, Entry::Forward),
        _ if typed == "c" => pick(m, Entry::Copy),
        _ => None,
    };
    if let Some(e) = act {
        run(app, e);
    }
    true
}

fn fwd_key(app: &mut App, k: &KeyIn) -> bool {
    let n = app.ui.chats.fwd.as_ref().map_or(0, |f| targets(app, &f.q).len());
    let Some(f) = app.ui.chats.fwd.as_mut() else { return false };
    match k.sym {
        Keysym::Escape => app.ui.chats.fwd = None,
        Keysym::Down | Keysym::Tab if n > 0 => f.sel = (f.sel + 1).min(n - 1),
        Keysym::Up | Keysym::ISO_Left_Tab => f.sel = f.sel.saturating_sub(1),
        Keysym::Return | Keysym::KP_Enter => send_forward(app),
        Keysym::space => {
            let i = f.sel;
            mark(app, i);
        }
        Keysym::BackSpace => {
            f.q.pop();
            f.sel = 0;
        }
        _ => {
            let typed: String = k.text.as_deref().unwrap_or("").chars().filter(|c| !c.is_control()).collect();
            if !typed.is_empty() && !k.ctrl && !k.alt {
                f.q.push_str(&typed);
                f.sel = 0;
            }
        }
    }
    true
}

pub fn click(app: &mut App, h: &PopHit) {
    match h {
        PopHit::Quick(i) => quick(app, *i),
        PopHit::More => run(app, Entry::React),
        PopHit::Entry(i) => {
            if let Some(e) = app.ui.chats.menu.as_ref().and_then(|m| m.entries.get(*i).copied()) {
                run(app, e);
            }
        }
        PopHit::Row(i) => mark(app, *i),
        PopHit::Send => send_forward(app),
        PopHit::Panel => {}
    }
}

const ROW: f32 = 30.0;
const QUICK_H: f32 = 40.0;
const MENU_W: f32 = 250.0;

/// Paints the menu next to the picked message's bubble `at` (x, y, w, h), inside the pane (x, top, w, bottom).
pub fn paint_menu(c: &mut Canvas, t: &Theme, app: &App, at: [f32; 4], pane: [f32; 4], hits: &mut Hits) {
    let Some(m) = app.ui.chats.menu.as_ref() else { return };
    let [bx, by, bw, bh] = at;
    let [px, ptop, pw, pbot] = pane;
    let head = if m.confirm { ROW } else if m.quick { QUICK_H + 6.0 } else { 0.0 };
    let (w, h) = (MENU_W, head + m.entries.len() as f32 * ROW + 10.0);
    // Beside the bubble towards the middle of the pane, at its top; kept inside the pane.
    let mine = message(app, &m.id).is_some_and(|x| x.mine);
    let x = if mine { bx - w - 10.0 } else { bx + bw + 10.0 };
    let x = if x < px + 8.0 || x + w > px + pw - 8.0 { bx + (bw - w) / 2.0 } else { x };
    let x = x.clamp(px + 8.0, (px + pw - w - 8.0).max(px + 8.0));
    let _ = bh;
    let y = by.clamp(ptop + 8.0, (pbot - h - 8.0).max(ptop + 8.0));
    let r = (t.radius * 0.7).min(8.0);
    c.rrect(x + 2.0, y + 4.0, w, h, r, Rgba(0, 0, 0, 120));
    c.rrect(x, y, w, h, r, t.surface_2);
    c.border(x, y, w, h, r, t.border, t.line);
    hits.push(x, y, w, h, Hit::ChatPop(PopHit::Panel));
    let sf = ui(t, t.fs_small, false);
    let bf = ui(t, t.fs_body, false);
    let mut ry = y + 5.0;
    if m.confirm {
        c.text(x + 12.0, ry + ROW / 2.0, "Delete this message?", bf, t.muted);
        ry += ROW;
    } else if m.quick {
        let ef = ui(t, 20.0, false);
        let mine_r = message(app, &m.id).map(|x| x.my_reaction.as_str()).unwrap_or("");
        let cw = (w - 10.0) / 7.0;
        for (i, e) in QUICK.iter().chain(std::iter::once(&"+")).enumerate() {
            let cx = x + 5.0 + i as f32 * cw;
            if *e == mine_r {
                c.rrect(cx + 2.0, ry + 2.0, cw - 4.0, QUICK_H - 4.0, 6.0, t.surface_hi);
                c.border(cx + 2.0, ry + 2.0, cw - 4.0, QUICK_H - 4.0, 6.0, t.border, t.accent);
            }
            let f = if i == 6 { bf } else { ef };
            let ew = c.measure(e, f);
            c.text(cx + (cw - ew) / 2.0, ry + QUICK_H / 2.0, e, f, if i == 6 { t.muted } else { t.text });
            hits.push(cx, ry, cw, QUICK_H, Hit::ChatPop(if i == 6 { PopHit::More } else { PopHit::Quick(i) }));
        }
        ry += QUICK_H;
        c.rect(x + 8.0, ry + 2.0, w - 16.0, t.border, t.line);
        ry += 6.0;
    }
    for (i, e) in m.entries.iter().enumerate() {
        let on = i == m.sel;
        if on {
            c.rrect(x + 5.0, ry, w - 10.0, ROW, 5.0, t.accent);
        }
        let danger = matches!(e, Entry::DeleteMe | Entry::DeleteAll);
        let col = if on { t.on_accent } else if danger { t.warn } else { t.text };
        c.text(x + 14.0, ry + ROW / 2.0, e.label(), bf, col);
        let kw = c.measure(e.key(), sf);
        c.text(x + w - 14.0 - kw, ry + ROW / 2.0, e.key(), sf, if on { t.on_accent } else { t.faint });
        hits.push(x + 5.0, ry, w - 10.0, ROW, Hit::ChatPop(PopHit::Entry(i)));
        ry += ROW;
    }
}

/// Paints the forward list over the messages area (x, top, w, bottom).
pub fn paint_forward(c: &mut Canvas, t: &Theme, app: &App, pane: [f32; 4], hits: &mut Hits) {
    let Some(f) = app.ui.chats.fwd.as_ref() else { return };
    let [px, ptop, pw, pbot] = pane;
    let a = t.surface;
    c.rect(px, ptop, pw, pbot - ptop, Rgba(a.0, a.1, a.2, 150));
    let w = (pw - 80.0).clamp(280.0, 520.0);
    let n = targets(app, &f.q).len().clamp(3, 10) as f32;
    let h = (50.0 + n * ROW + 78.0).min(pbot - ptop - 40.0).max(160.0);
    let (x, y) = (px + (pw - w) / 2.0, ptop + 20.0);
    let r = (t.radius * 0.7).min(10.0);
    c.rrect(x, y, w, h, r, t.surface_2);
    c.border(x, y, w, h, r, t.border, t.accent);
    hits.push(x, y, w, h, Hit::ChatPop(PopHit::Panel));
    let sf = ui(t, t.fs_small, false);
    let bf = ui(t, t.fs_body, false);
    // Query line with a chip.
    let qy = y + 22.0;
    let chip = "Forward";
    let cw = c.measure(chip, sf) + 14.0;
    c.rrect(x + 12.0, qy - 10.0, cw, 20.0, 5.0, t.accent);
    c.text(x + 19.0, qy, chip, sf, t.on_accent);
    let tx = x + 20.0 + cw;
    if f.q.is_empty() {
        c.text(tx, qy, "type a chat's name", bf, t.faint);
    } else {
        let tw = c.text(tx, qy, &f.q, bf, t.text);
        c.rect(tx + tw + 1.0, qy - 8.0, 1.5, 16.0, t.accent);
    }
    c.rect(x + 8.0, y + 44.0, w - 16.0, t.border, t.line);
    // Chats.
    let list = targets(app, &f.q);
    let foot = 74.0;
    let rows = ((h - 50.0 - foot) / ROW).floor().max(1.0) as usize;
    let top = f.sel.saturating_sub(rows - 1);
    let mut ry = y + 48.0;
    if list.is_empty() {
        c.text(x + 14.0, ry + ROW / 2.0, "no chat found", sf, t.muted);
    }
    for (i, (id, name)) in list.iter().enumerate().skip(top).take(rows) {
        if i == f.sel {
            c.rect(x + 1.0, ry, w - 2.0, ROW, t.surface_hi);
            c.rect(x + 1.0, ry, 3.0, ROW, t.accent);
        }
        let name = fit(c, name, bf, w - 70.0);
        c.text(x + 16.0, ry + ROW / 2.0, &name, bf, t.text);
        let on = f.marked.contains(id);
        let (bx, by) = (x + w - 30.0, ry + ROW / 2.0 - 8.0);
        c.rrect(bx, by, 16.0, 16.0, 3.0, if on { t.accent } else { t.surface });
        c.border(bx, by, 16.0, 16.0, 3.0, t.border, if on { t.accent } else { t.line });
        if on {
            let ck = "✓";
            let kw = c.measure(ck, sf);
            c.text(bx + (16.0 - kw) / 2.0, by + 8.0, ck, sf, t.on_accent);
        }
        hits.push(x, ry, w, ROW, Hit::ChatPop(PopHit::Row(i)));
        ry += ROW;
    }
    // What goes out, and the send button.
    let py = y + h - foot + 4.0;
    c.rrect(x + 12.0, py, w - 24.0, 28.0, 4.0, t.surface);
    c.rect(x + 12.0, py, 3.0, 28.0, t.accent);
    let pv = fit(c, &f.preview, sf, w - 44.0);
    c.text(x + 22.0, py + 14.0, &pv, sf, t.muted);
    let fy = y + h - 20.0;
    c.text(x + 14.0, fy, "space mark · enter send · esc cancel", sf, t.faint);
    let n = if f.marked.is_empty() { usize::from(!list.is_empty()) } else { f.marked.len() };
    let label = format!("Send to {n}");
    let lw = c.measure(&label, bf) + 20.0;
    let (sx, sy) = (x + w - lw - 12.0, fy - 13.0);
    c.rrect(sx, sy, lw, 26.0, 6.0, t.accent);
    c.text(sx + 10.0, sy + 13.0, &label, bf, t.on_accent);
    hits.push(sx, sy, lw, 26.0, Hit::ChatPop(PopHit::Send));
}

/// Byte ranges of the links in a text: http(s):// and www. words, without trailing punctuation.
pub fn links(text: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut i = 0;
    for word in text.split_inclusive(char::is_whitespace) {
        let w = word.trim_end();
        let lower = w.to_ascii_lowercase();
        let start = ["https://", "http://", "www."].iter().filter_map(|p| lower.find(p)).min();
        if let Some(s) = start
            // Inside a word only after an opening bracket or quote ("(https://…").
            && (s == 0 || w[..s].chars().all(|c| "([<\"'".contains(c)))
        {
            let mut e = w.len();
            while e > s {
                let ch = w[..e].chars().next_back().unwrap_or(' ');
                let unbalanced = ch == ')' && w[s..e].matches('(').count() < w[s..e].matches(')').count();
                if ".,;:!?\"'>]".contains(ch) || unbalanced {
                    e -= ch.len_utf8();
                } else {
                    break;
                }
            }
            let url = &lower[s..e];
            let body = url.trim_start_matches("https://").trim_start_matches("http://").trim_start_matches("www.");
            if body.contains('.') || url.starts_with("http") && !body.is_empty() {
                out.push((i + s, i + e));
            }
        }
        i += word.len();
    }
    out
}

/// The link at byte `at` of `text`.
pub fn link_at(text: &str, at: usize) -> Option<String> {
    links(text).into_iter().find(|&(s, e)| (s..e).contains(&at)).map(|(s, e)| text[s..e].to_string())
}

/// Opens a link in the browser; the panel stays (KC). Only web links ever get here.
pub fn open_link(app: &mut App, url: &str) {
    let url = if url.to_ascii_lowercase().starts_with("www.") { format!("https://{url}") } else { url.to_string() };
    if !url.to_ascii_lowercase().starts_with("http") {
        return;
    }
    // Test hook: a command that gets the URL instead of the browser (guest tests).
    let hook = std::env::var("LUNEO_OPEN_CMD");
    if hook.is_err() && crate::browser::links::via_extension(app, &url) {
        return;
    }
    let r = match hook {
        Ok(cmd) => crate::spawn::spawn(app, &[cmd, url.clone()], None),
        Err(_) => crate::spawn::spawn_launch(app, &crate::spawn::session_argv(&["xdg-open".into(), url.clone()]), None),
    };
    if let Err(e) = r {
        app.ui.chats.suggest_error = Some(format!("can't open the link: {e}"));
    }
}

pub fn state(app: &App) -> serde_json::Value {
    let c = &app.ui.chats;
    serde_json::json!({
        "menu": c.menu.as_ref().map(|m| serde_json::json!({
            "entries": m.entries.iter().map(|e| e.label()).collect::<Vec<_>>(),
            "selected": m.sel,
            "confirm": m.confirm,
            "quick": m.quick,
        })),
        "forward": c.fwd.as_ref().map(|f| serde_json::json!({
            "query_chars": f.q.chars().count(),
            "shown": targets(app, &f.q).len(),
            "marked": f.marked.len(),
            "selected": f.sel,
        })),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(t: &str) -> Vec<&str> {
        links(t).into_iter().map(|(s, e)| &t[s..e]).collect()
    }

    #[test]
    fn finds_web_links_without_trailing_punctuation() {
        assert_eq!(found("Schau: https://example.org/a?b=1. Danke"), ["https://example.org/a?b=1"]);
        assert_eq!(found("(www.example.com/weg) und http://x.de, ok"), ["www.example.com/weg", "http://x.de"]);
        assert_eq!(found("https://de.wikipedia.org/wiki/Foo_(Bar)!"), ["https://de.wikipedia.org/wiki/Foo_(Bar)"]);
        assert_eq!(found("Grüße 👋 www.ä.de"), ["www.ä.de"]);
        assert!(found("file:///etc/passwd mailto:a@b.c www. http:// wwwfoo.de").is_empty());
        assert!(found("xhttps://example.org").is_empty());
    }

    #[test]
    fn link_at_a_byte() {
        let t = "a https://x.org b";
        assert_eq!(link_at(t, 2).as_deref(), Some("https://x.org"));
        assert_eq!(link_at(t, 15), None);
        assert_eq!(link_at(t, 0), None);
    }
}
