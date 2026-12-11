//! Chats mode (B-116, mockup variant A in mockups/b116-chats): WhatsApp chats on the left, the selected chat on
//! the right with its messages and an input field. ↑↓ moves through the chats and the right side follows without
//! read receipts; → or Enter goes into the chat (marks it read, typing goes into the input), Esc goes back.

use smithay_client_toolkit::seat::keyboard::Keysym;

use crate::app::{App, KeyIn};
use crate::panel::{Hit, Hits, fit, ui};
use crate::theme::Theme;
use crate::whatsapp::{Chat, Msg};
use luneo_render::{Canvas, Rgba};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Focus {
    #[default]
    List,
    Chat,
}

#[derive(Default, Debug)]
pub struct Ui {
    /// Selected chat (id), kept across list changes.
    pub sel: String,
    pub focus: Focus,
    /// Message being written, per chat.
    pub drafts: std::collections::HashMap<String, String>,
    /// Messages scrolled up from the newest.
    pub scroll: usize,
    /// First visible row of the list.
    top: usize,
    /// Right edge of the list on the card surface (last paint), for the wheel.
    pub list_right: std::cell::Cell<f32>,
}

const LIST_W: f32 = 470.0;
const ROW_H: f32 = 58.0;
const AVATAR: f32 = 38.0;
const INPUT_H: f32 = 40.0;

/// Chats shown for the current query (archived ones only when searched).
pub fn shown(app: &App) -> Vec<Chat> {
    let q = crate::palette::query_of(app).trim().to_lowercase();
    app.core
        .whatsapp
        .chats
        .iter()
        .filter(|c| if q.is_empty() { !c.archived } else { c.name.to_lowercase().contains(&q) || c.preview.to_lowercase().contains(&q) })
        .cloned()
        .collect()
}

fn sel_index(app: &App, list: &[Chat]) -> usize {
    list.iter().position(|c| c.id == app.ui.chats.sel).unwrap_or(0)
}

/// The mode opened: select the first chat (or keep the last one) and show it.
pub fn enter(app: &mut App) {
    app.ui.chats.focus = Focus::List;
    app.ui.chats.scroll = 0;
    select(app, None);
}

/// Selects a chat (None: keep the current one if it is still listed, else the first) and shows it unread.
fn select(app: &mut App, id: Option<String>) {
    let list = shown(app);
    let id = id.or_else(|| list.iter().find(|c| c.id == app.ui.chats.sel).map(|c| c.id.clone())).or_else(|| list.first().map(|c| c.id.clone()));
    let Some(id) = id else { return };
    if app.ui.chats.sel != id {
        app.ui.chats.scroll = 0;
    }
    app.ui.chats.sel = id.clone();
    crate::whatsapp::open(app, &id, false);
}

/// Goes into a chat: it is read now.
pub fn focus_chat(app: &mut App, id: &str) {
    select(app, Some(id.to_string()));
    app.ui.chats.focus = Focus::Chat;
    crate::whatsapp::open(app, id, true);
}

/// The query changed: the list filters, the selection moves to the first hit.
pub fn query_changed(app: &mut App) {
    app.ui.chats.top = 0;
    let first = shown(app).first().map(|c| c.id.clone());
    if let Some(id) = first {
        select(app, Some(id));
    }
}

/// The chat list changed: keep the selection.
pub fn list_changed(app: &mut App) {
    if app.ui.chats.sel.is_empty() || !shown(app).iter().any(|c| c.id == app.ui.chats.sel) {
        select(app, None);
    }
}

fn draft(app: &mut App) -> &mut String {
    let id = app.ui.chats.sel.clone();
    app.ui.chats.drafts.entry(id).or_default()
}

/// Keys of the Chats mode. False: not handled (the search field takes it).
pub fn key(app: &mut App, k: &KeyIn) -> bool {
    let list = shown(app);
    let i = sel_index(app, &list);
    match app.ui.chats.focus {
        Focus::List => match k.sym {
            Keysym::Down | Keysym::Up | Keysym::Page_Down | Keysym::Page_Up => {
                let step: i64 = match k.sym {
                    Keysym::Down => 1,
                    Keysym::Up => -1,
                    Keysym::Page_Down => 8,
                    _ => -8,
                };
                if let Some(c) = list.get((i as i64 + step).clamp(0, list.len().saturating_sub(1) as i64) as usize) {
                    select(app, Some(c.id.clone()));
                }
                true
            }
            Keysym::Right | Keysym::Return | Keysym::KP_Enter => {
                if let Some(c) = list.get(i) {
                    focus_chat(app, &c.id.clone());
                }
                true
            }
            _ => false,
        },
        Focus::Chat => {
            match k.sym {
                Keysym::Escape => app.ui.chats.focus = Focus::List,
                Keysym::Left if draft(app).is_empty() => app.ui.chats.focus = Focus::List,
                Keysym::Return | Keysym::KP_Enter if k.shift => draft(app).push('\n'),
                Keysym::Return | Keysym::KP_Enter => {
                    let text = std::mem::take(draft(app));
                    if !text.trim().is_empty() {
                        let chat = app.ui.chats.sel.clone();
                        if let Err(e) = crate::whatsapp::send_text(app, &chat, &text) {
                            eprintln!("luneod: whatsapp: {e}");
                            *draft(app) = text;
                        }
                        app.ui.chats.scroll = 0;
                    }
                }
                Keysym::BackSpace => {
                    let ctrl = k.ctrl;
                    let d = draft(app);
                    if ctrl {
                        // Ctrl+BackSpace: the last word.
                        let keep = d.trim_end().rfind(char::is_whitespace).map_or(0, |p| p + 1);
                        d.truncate(keep);
                    } else {
                        d.pop();
                    }
                }
                Keysym::Page_Up | Keysym::Up if draft(app).is_empty() || k.sym == Keysym::Page_Up => scroll_msgs(app, if k.sym == Keysym::Up { 1 } else { 6 }),
                Keysym::Page_Down | Keysym::Down if draft(app).is_empty() || k.sym == Keysym::Page_Down => {
                    scroll_msgs(app, if k.sym == Keysym::Down { -1 } else { -6 })
                }
                Keysym::v | Keysym::V if k.ctrl => {
                    let chat = app.ui.chats.sel.clone();
                    crate::clipboard::read_text(app, move |app, p| {
                        app.ui.chats.drafts.entry(chat).or_default().push_str(&p);
                        crate::card::refresh(app);
                    });
                }
                _ => {
                    let typed: String = k.text.as_deref().unwrap_or("").chars().filter(|c| !c.is_control()).collect();
                    if typed.is_empty() || k.ctrl || k.alt {
                        return true;
                    }
                    draft(app).push_str(&typed);
                }
            }
            true
        }
    }
}

/// Dictated text goes into the open chat's input (true) when the chat has the focus.
pub fn dictate(app: &mut App, text: &str) -> bool {
    if !crate::whatsapp::viewing_chats(app) || app.ui.chats.focus != Focus::Chat {
        return false;
    }
    let text = text.trim_start();
    let d = draft(app);
    if !d.is_empty() && !d.ends_with(char::is_whitespace) {
        d.push(' ');
    }
    d.push_str(text);
    crate::card::refresh(app);
    true
}

fn scroll_msgs(app: &mut App, by: i64) {
    let n = app.core.whatsapp.open.as_ref().map_or(0, |o| o.msgs.len());
    let s = (app.ui.chats.scroll as i64 + by).clamp(0, n.saturating_sub(1) as i64) as usize;
    app.ui.chats.scroll = s;
    // Near the top of what is loaded: fetch older ones.
    if s + 12 >= n {
        crate::whatsapp::older(app);
    }
}

/// Wheel: over the list it scrolls the list, over the chat the messages.
pub fn scroll(app: &mut App, x: f32, dy: f32, list_right: f32) {
    let rows = (dy / 15.0).round() as i64;
    if rows == 0 {
        return;
    }
    if x < list_right {
        let n = shown(app).len();
        app.ui.chats.top = (app.ui.chats.top as i64 + rows).clamp(0, n.saturating_sub(1) as i64) as usize;
    } else {
        scroll_msgs(app, -rows);
    }
}

pub fn click(app: &mut App, h: &Hit) {
    match h {
        Hit::ChatRow(i) => {
            if let Some(c) = shown(app).get(*i) {
                let id = c.id.clone();
                focus_chat(app, &id);
            }
        }
        Hit::ChatInput => {
            app.ui.chats.focus = Focus::Chat;
            let id = app.ui.chats.sel.clone();
            crate::whatsapp::open(app, &id, true);
        }
        Hit::ChatMedia(id) => {
            let chat = app.ui.chats.sel.clone();
            crate::whatsapp::open_media(app, &chat, id);
        }
        _ => {}
    }
}

/// Footer hint.
pub fn hint(app: &App) -> String {
    match app.core.whatsapp.status.as_str() {
        "connected" => {}
        "off" | "" => return "WhatsApp is off · link it in Setup → WhatsApp".into(),
        "unlinked" | "linking" | "logged_out" => return "not linked · Setup → WhatsApp shows the code".into(),
        "failed" => return "luneo-wa keeps ending · see the journal".into(),
        s => return format!("WhatsApp: {s} …"),
    }
    match app.ui.chats.focus {
        Focus::List => "↑↓ chats · → or enter into the chat · type to search · esc close".into(),
        Focus::Chat => "enter send · shift+enter new line · pgup older · ← or esc back to the list".into(),
    }
}

/// A stable colour per chat for its avatar.
fn hue(id: &str) -> Rgba {
    const P: [(u8, u8, u8); 8] =
        [(0xe6, 0xa1, 0x5c), (0x7f, 0xb0, 0x69), (0x6f, 0xa8, 0xdc), (0xc2, 0x7b, 0xa0), (0xa4, 0xc2, 0xf4), (0xff, 0xd9, 0x66), (0xb6, 0xd7, 0xa8), (0xea, 0x99, 0x99)];
    let h = id.bytes().fold(5381u32, |h, b| h.wrapping_mul(33) ^ b as u32);
    let (r, g, b) = P[(h % P.len() as u32) as usize];
    Rgba(r, g, b, 255)
}

/// The own chat is "You" (WhatsApp shows the account's number or name there).
fn display_name(chat: &Chat) -> String {
    if chat.own { "You · notes to yourself".into() } else { chat.name.clone() }
}

fn avatar(c: &mut Canvas, t: &Theme, x: f32, y: f32, size: f32, chat: &Chat) {
    let col = if chat.own { Rgba(0x25, 0xd3, 0x66, 255) } else { hue(&chat.id) };
    c.rrect(x, y, size, size, size / 2.0, col);
    let name = if chat.own { "You" } else { chat.name.as_str() };
    let letter: String = name.chars().find(|ch| ch.is_alphanumeric()).map(|ch| ch.to_uppercase().collect()).unwrap_or_else(|| "#".into());
    let f = ui(t, (size * 0.42).round(), true);
    let w = c.measure(&letter, f);
    c.text(x + (size - w) / 2.0, y + size / 2.0, &letter, f, Rgba(0, 0, 0, 255));
}

struct Tm {
    year: i32,
    yday: i32,
    wday: i32,
    mon: i32,
    mday: i32,
    hour: i32,
    min: i32,
}

fn local_time(ts: i64) -> Option<Tm> {
    if ts <= 0 {
        return None;
    }
    // SAFETY: localtime_r with valid pointers; tm is plain data.
    let tm = unsafe {
        let t: libc::time_t = ts as libc::time_t;
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&t, &mut tm).is_null() {
            return None;
        }
        tm
    };
    Some(Tm { year: tm.tm_year, yday: tm.tm_yday, wday: tm.tm_wday, mon: tm.tm_mon, mday: tm.tm_mday, hour: tm.tm_hour, min: tm.tm_min })
}

/// Calendar days between two local times (0: same day).
fn days_between(t: &Tm, n: &Tm) -> i32 {
    if t.year == n.year {
        return n.yday - t.yday;
    }
    // Across new year: days left in t's year plus n's day of the year.
    let y = t.year + 1900;
    let len = if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 { 366 } else { 365 };
    if n.year == t.year + 1 { len - t.yday + n.yday } else { 400 }
}

/// "21:14", "yesterday", "Mon", "3 Dec".
fn when(ts: i64) -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
    let (Some(t), Some(n)) = (local_time(ts), local_time(now)) else { return String::new() };
    match days_between(&t, &n) {
        d if d <= 0 => format!("{:02}:{:02}", t.hour, t.min),
        1 => "yesterday".into(),
        2..=6 => ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"][t.wday as usize % 7].into(),
        _ => format!("{} {}", t.mday, ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"][t.mon as usize % 12]),
    }
}

/// Day separator: "today", "yesterday", else like [`when`].
fn day_label(ts: i64) -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
    match (local_time(ts), local_time(now)) {
        (Some(t), Some(n)) if days_between(&t, &n) <= 0 => "today".into(),
        _ => when(ts),
    }
}

fn clock(ts: i64) -> String {
    local_time(ts).map_or(String::new(), |t| format!("{:02}:{:02}", t.hour, t.min))
}

#[allow(clippy::too_many_arguments)]
pub fn paint(c: &mut Canvas, t: &Theme, app: &App, x: f32, y: f32, w: f32, h: f32, hits: &mut Hits) {
    let st = app.core.whatsapp.status.as_str();
    if st != "connected" && app.core.whatsapp.chats.is_empty() {
        let f = ui(t, t.fs_body, false);
        let msg = match st {
            "off" | "" => "WhatsApp is off. Setup → WhatsApp links your account.",
            "unlinked" | "linking" | "logged_out" | "pair_failed" | "qr_expired" => "Not linked. Setup → WhatsApp shows the code to scan.",
            "failed" => "luneo-wa keeps ending (see journalctl --user -u luneod).",
            _ => "Connecting to WhatsApp …",
        };
        let mw = c.measure(msg, f);
        c.text(x + (w - mw) / 2.0, y + h / 2.0, msg, f, t.muted);
        return;
    }
    let list = shown(app);
    let sel = sel_index(app, &list);
    let lw = LIST_W.min(w * 0.4);
    app.ui.chats.list_right.set(x + lw);
    paint_list(c, t, app, &list, sel, x, y, lw, h, hits);
    c.rect(x + lw, y, t.border, h, t.line);
    if let Some(chat) = list.get(sel) {
        paint_chat(c, t, app, chat, x + lw + t.border, y, w - lw - t.border, h, hits);
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_list(c: &mut Canvas, t: &Theme, app: &App, list: &[Chat], sel: usize, x: f32, y: f32, w: f32, h: f32, hits: &mut Hits) {
    let lf = ui(t, t.fs_label, false);
    let unread = crate::whatsapp::unread(app);
    let head = if unread > 0 { format!("CHATS  {unread} unread") } else { "CHATS".into() };
    c.text(x + 16.0, y + 18.0, &head, lf, t.muted);
    let top_y = y + 34.0;
    let rows = ((h - 34.0) / ROW_H).floor().max(1.0) as usize;
    // Keep the selection in view.
    let mut top = app.ui.chats.top.min(list.len().saturating_sub(1));
    if sel < top {
        top = sel;
    } else if sel >= top + rows {
        top = sel + 1 - rows;
    }
    let nf = ui(t, t.fs_body, false);
    let pf = ui(t, t.fs_small, false);
    for (k, chat) in list.iter().enumerate().skip(top).take(rows) {
        let ry = top_y + (k - top) as f32 * ROW_H;
        if k == sel {
            crate::setup::selection(c, t, x, ry, w, ROW_H);
            if app.ui.chats.focus == Focus::List {
                c.rect(x, ry, 2.0, ROW_H, t.accent);
            }
        }
        avatar(c, t, x + 12.0, ry + (ROW_H - AVATAR) / 2.0, AVATAR, chat);
        let tx = x + 12.0 + AVATAR + 12.0;
        let tw = x + w - 12.0 - tx;
        let tm = when(chat.last_ts);
        let tmw = c.measure(&tm, pf);
        c.text(x + w - 12.0 - tmw, ry + 19.0, &tm, pf, if chat.unread > 0 { t.accent } else { t.faint });
        let name = display_name(chat);
        let name = fit(c, &name, nf, tw - tmw - 10.0);
        c.text(tx, ry + 19.0, &name, nf, t.text);
        // Preview line with markers and the unread badge.
        let mut px = tx;
        let mut room = tw;
        if chat.unread > 0 {
            let n = chat.unread.to_string();
            let bw = c.measure(&n, pf) + 12.0;
            let bx = x + w - 12.0 - bw;
            c.rrect(bx, ry + 32.0, bw, 18.0, 9.0, if chat.muted { t.faint } else { Rgba(0x25, 0xd3, 0x66, 255) });
            c.text(bx + 6.0, ry + 41.0, &n, pf, Rgba(0, 0, 0, 255));
            room -= bw + 8.0;
        }
        if chat.pinned {
            px += c.text(px, ry + 41.0, "📌 ", pf, t.faint);
        }
        if chat.muted {
            px += c.text(px, ry + 41.0, "🔕 ", pf, t.faint);
        }
        let pre = if chat.preview.is_empty() && chat.last_ts == 0 {
            "no messages on this computer yet".to_string()
        } else if chat.preview_mine {
            format!("you: {}", chat.preview)
        } else {
            chat.preview.clone()
        };
        let pre = fit(c, &pre, pf, room - (px - tx));
        c.text(px, ry + 41.0, &pre, pf, t.muted);
        hits.push(x, ry, w, ROW_H, Hit::ChatRow(k));
    }
    if list.is_empty() {
        let s = if crate::palette::query_of(app).trim().is_empty() { "No chats yet" } else { "No chat matches" };
        c.text(x + 16.0, top_y + 20.0, s, nf, t.muted);
    }
}

/// Lines of a bubble: wraps `text` into `w`.
fn wrap(c: &mut Canvas, text: &str, f: luneo_render::Font, w: f32) -> Vec<String> {
    let mut out = Vec::new();
    for para in text.split('\n') {
        let mut line = String::new();
        for word in para.split(' ') {
            let cand = if line.is_empty() { word.to_string() } else { format!("{line} {word}") };
            if c.measure(&cand, f) <= w || line.is_empty() {
                // A single word wider than the bubble is cut by characters.
                if c.measure(&cand, f) > w && line.is_empty() {
                    let mut part = String::new();
                    for ch in word.chars() {
                        part.push(ch);
                        if c.measure(&part, f) > w {
                            part.pop();
                            out.push(std::mem::take(&mut part));
                            part.push(ch);
                        }
                    }
                    line = part;
                } else {
                    line = cand;
                }
            } else {
                out.push(std::mem::replace(&mut line, word.to_string()));
            }
        }
        out.push(line);
    }
    out
}

fn tick(m: &Msg) -> &'static str {
    match m.status {
        0 => "🕓",
        1 => "✓",
        2 => "✓✓",
        _ => "✓✓",
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_chat(c: &mut Canvas, t: &Theme, app: &App, chat: &Chat, x: f32, y: f32, w: f32, h: f32, hits: &mut Hits) {
    // Header.
    let hh = 56.0;
    avatar(c, t, x + 16.0, y + (hh - 34.0) / 2.0, 34.0, chat);
    let nf = ui(t, t.fs_body + 1.0, false);
    let sf = ui(t, t.fs_small, false);
    let name = fit(c, &display_name(chat), nf, w - 200.0);
    c.text(x + 62.0, y + 20.0, &name, nf, t.text);
    let sub = if chat.own {
        "your own chat".to_string()
    } else if app.core.config.whatsapp.read_receipts {
        "you appear offline · read receipts on".into()
    } else {
        "you appear offline · read receipts off".into()
    };
    c.text(x + 62.0, y + 39.0, &sub, sf, t.muted);
    c.rect(x, y + hh, w, t.border, t.line);

    // Input at the bottom.
    let focus = app.ui.chats.focus == Focus::Chat;
    let iy = y + h - INPUT_H - 12.0;
    let ix = x + 14.0;
    let iw = w - 28.0;
    let r = (t.radius * 0.7).min(8.0);
    c.rrect(ix, iy, iw, INPUT_H, r, t.surface_2);
    c.border(ix, iy, iw, INPUT_H, r, t.border, if focus { t.accent } else { t.line_strong });
    let df = ui(t, t.fs_body, false);
    let draft = app.ui.chats.drafts.get(&chat.id).cloned().unwrap_or_default();
    let cy = iy + INPUT_H / 2.0;
    if draft.is_empty() {
        let ph = if focus { "Write a message · hold the dictation key to speak" } else { "→ or enter to write" };
        c.text(ix + 12.0, cy, ph, df, t.faint);
        if focus {
            c.rect(ix + 12.0, cy - 8.0, 1.5, 16.0, t.accent);
        }
    } else {
        // The end of a long draft stays visible; line breaks show as ⏎.
        let one = draft.replace('\n', " ⏎ ");
        let mut vis = one.clone();
        while vis.chars().count() > 1 && c.measure(&vis, df) > iw - 30.0 {
            vis = vis.chars().skip(1).collect();
        }
        let vw = c.text(ix + 12.0, cy, &vis, df, t.text);
        if focus {
            c.rect(ix + 12.0 + vw + 1.0, cy - 8.0, 1.5, 16.0, t.accent);
        }
    }
    hits.push(ix, iy, iw, INPUT_H, Hit::ChatInput);

    // Messages, newest at the bottom, laid out upwards.
    let top = y + hh + 8.0;
    let mut by = iy - 10.0;
    let Some(open) = app.core.whatsapp.open.as_ref().filter(|o| o.chat == chat.id) else { return };
    let mf = ui(t, t.fs_body, false);
    let lh = (t.fs_body * 1.45).round();
    let bubble_max = (w * 0.64).max(200.0);
    // Sends on their way, greyed under the newest.
    let mut list: Vec<Msg> = open.msgs.clone();
    for (_, ch, text) in app.core.whatsapp.sending.iter().filter(|(_, ch, _)| *ch == chat.id) {
        list.push(Msg { chat: ch.clone(), text: text.clone(), kind: "text".into(), mine: true, status: 0, ..Default::default() });
    }
    let skip = app.ui.chats.scroll.min(list.len().saturating_sub(1));
    let end = list.len() - skip;
    let mut day_of_prev: Option<i32> = None;
    for k in (0..end).rev() {
        let m = &list[k];
        let body = crate::whatsapp::preview(m);
        let text = if m.kind == "text" && !m.deleted { m.text.clone() } else { body };
        let who = if chat.group && !m.mine && !m.sender.is_empty() { Some(m.sender.clone()) } else { None };
        let lines = wrap(c, &text, mf, bubble_max - 24.0);
        let tw = lines.iter().map(|l| c.measure(l, mf)).fold(0.0f32, f32::max);
        let meta = format!("{}{}{}", if m.edited { "edited " } else { "" }, if m.ts > 0 { clock(m.ts) } else { String::new() }, if m.mine { format!(" {}", tick(m)) } else { String::new() });
        let metaw = c.measure(&meta, sf);
        let thumb = app.core.whatsapp.thumbs.get(&m.id).map(|p| app.images.file(p));
        let img_h = if thumb.is_some() { 150.0 } else { 0.0 };
        let who_h = if who.is_some() { lh } else { 0.0 };
        let bw = (tw.max(metaw + 10.0).max(if thumb.is_some() { 240.0 } else { 0.0 }) + 24.0).min(bubble_max);
        let bh = 12.0 + who_h + img_h + lines.len() as f32 * lh + 14.0;
        let bx = if m.mine { x + w - 16.0 - bw } else { x + 16.0 };
        let y0 = by - bh;
        if y0 < top {
            break;
        }
        // A day line between days.
        let day = local_time(m.ts).map(|t| t.yday + t.year * 400);
        if let (Some(d), Some(prev)) = (day, day_of_prev)
            && d != prev
        {
            // drawn below this message (between it and the newer one)
            let label = day_label(list[k + 1].ts);
            let lw2 = c.measure(&label, sf);
            c.text(x + (w - lw2) / 2.0, by + 2.0, &label, sf, t.faint);
        }
        day_of_prev = day;
        let (fill, edge) = if m.mine { (Rgba(0x0d, 0x1a, 0x10, 255), Rgba(0x1d, 0x3a, 0x24, 255)) } else { (t.surface_hi, t.line) };
        c.rrect(bx, y0, bw, bh, r, fill);
        c.border(bx, y0, bw, bh, r, t.border, edge);
        let mut ty = y0 + 12.0;
        if let Some(n) = &who {
            let nm = fit(c, n, sf, bw - 24.0);
            c.text(bx + 12.0, ty + lh / 2.0 - 2.0, &nm, sf, hue(n));
            ty += who_h;
        }
        if let Some(key) = thumb {
            let iw2 = bw - 24.0;
            c.image(bx + 12.0, ty, iw2, img_h - 8.0, 4.0, key);
            if m.media {
                hits.push(bx + 12.0, ty, iw2, img_h - 8.0, Hit::ChatMedia(m.id.clone()));
            }
            ty += img_h;
        } else if m.media && !m.deleted {
            hits.push(bx, y0, bw, bh, Hit::ChatMedia(m.id.clone()));
        }
        let col = if m.deleted || m.status == 0 && m.mine && m.ts == 0 { t.muted } else { t.text };
        for l in &lines {
            c.text(bx + 12.0, ty + lh / 2.0, l, mf, col);
            ty += lh;
        }
        c.text(bx + bw - 10.0 - metaw, y0 + bh - 9.0, &meta, sf, t.faint);
        if !m.reaction.is_empty() {
            let rw = c.measure(&m.reaction, sf) + 10.0;
            let rx = if m.mine { bx + 6.0 } else { bx + bw - rw - 6.0 };
            c.rrect(rx, y0 + bh - 6.0, rw, 18.0, 9.0, t.surface_2);
            c.text(rx + 5.0, y0 + bh + 3.0, &m.reaction, sf, t.text);
        }
        by = y0 - 10.0;
    }
    if !open.loading && open.msgs.is_empty() && !app.core.whatsapp.sending.iter().any(|(_, ch, _)| *ch == chat.id) {
        for (k, line) in ["No messages of this chat on this computer yet.", "WhatsApp sends only recent history when a device is linked; new messages appear here."]
            .iter()
            .enumerate()
        {
            let lw2 = c.measure(line, sf);
            c.text(x + (w - lw2) / 2.0, top + (h - hh - INPUT_H) / 2.0 + k as f32 * 22.0, line, sf, t.muted);
        }
    } else if open.loading && open.msgs.is_empty() {
        let s = "loading …";
        let sw = c.measure(s, sf);
        c.text(x + (w - sw) / 2.0, top + 30.0, s, sf, t.muted);
    } else if skip > 0 {
        let s = format!("↓ {skip} newer");
        let sw = c.measure(&s, sf);
        c.text(x + (w - sw) / 2.0, iy - 6.0, &s, sf, t.accent);
    }
}
