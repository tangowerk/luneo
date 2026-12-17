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
    /// Messages scrolled up from the newest (logical px), and where an animation heads.
    pub scroll: f32,
    target: f32,
    animating: bool,
    /// First visible row of the list.
    top: usize,
    /// Right edge of the list on the card surface (last paint), for the wheel.
    pub list_right: std::cell::Cell<f32>,
    /// The furthest the messages may scroll up (px; infinite until the oldest one was laid out), the
    /// height of the message area and the messages on screen (index range), from the last paint.
    max_scroll: std::cell::Cell<f32>,
    view_h: std::cell::Cell<f32>,
    visible: std::cell::Cell<(usize, usize)>,
    /// Wheel movement not yet worth a row (fine-grained wheels send small steps).
    wheel: f32,
    /// Reply suggestion: the request running (its number; 0 none), for which chat, the last suggestion
    /// put into the input (Tab again asks for a different one) and the last error.
    pub asking: u64,
    asking_chat: String,
    seq: u64,
    pub(crate) suggested: Option<String>,
    pub suggest_error: Option<String>,
    /// The input's cursor (byte offset in the draft); None: at the end.
    cur: Option<usize>,
    /// The other end of a text selection in the input (byte offset); None or equal to the cursor: none.
    anchor: Option<usize>,
    /// The pointer is selecting text in the input (button held after a press into it).
    selecting: bool,
    /// The last press into the input (time, byte offset, presses in a row): double click picks a word,
    /// triple click everything.
    last_press: Option<(std::time::Instant, usize, u8)>,
    /// The input's lines as wrapped at the last paint (byte ranges), for Up/Down/Home/End.
    lines: std::cell::RefCell<Vec<(usize, usize)>>,
    /// Wrapped bubbles by (text hash, width, font size): scrolling repaints every frame, and wrapping
    /// a long chat each time took ~45 ms.
    wrapped: std::cell::RefCell<std::collections::HashMap<(u64, u32, u32), (Vec<(usize, usize)>, f32)>>,
    /// The input's visible lines as last painted: (text x, line centre y, byte range), for clicks.
    input_rows: std::cell::RefCell<Vec<(f32, f32, usize, usize)>>,
    /// The media viewer over the chats (images, videos, voice).
    pub viewer: Option<crate::chatview::Viewer>,
    /// Files to send with the next Enter, per chat.
    pub attach: std::collections::HashMap<String, Vec<std::path::PathBuf>>,
    /// Attached videos too big for WhatsApp being shrunk.
    pub shrink: crate::chatshrink::Shrink,
    /// Messages picked for copying: (anchor, head) ids, the range between them.
    pick: Option<(String, String)>,
    /// A press on a media message: opens it on release, drags it out when moved.
    press: Option<(f32, f32, String)>,
    /// A drag with files or text is over the open chat, or over a row of the list.
    drop_over: bool,
    drop_row: Option<usize>,
    /// A media message dragged before its file was there: the drag starts when it arrives
    /// (the button still held).
    drag_wait: Option<String>,
    /// Text selected in the messages (mouse, Ctrl+A in the message area).
    pub(crate) msel: crate::chatsel::Sel,
    /// The emoji picker above the input (chatemoji.rs) and where it was painted (for the wheel).
    pub emoji: Option<crate::chatemoji::Picker>,
    emoji_at: std::cell::Cell<[f32; 4]>,
    /// C1: the menu on the picked message and the forward list (chatmenu.rs).
    pub(crate) menu: Option<crate::chatmenu::Menu>,
    pub(crate) fwd: Option<crate::chatmenu::Forward>,
    /// Where the one picked message's bubble was painted (the menu goes beside it).
    pick_at: std::cell::Cell<Option<[f32; 4]>>,
}

impl Ui {
    /// Drops the whole-message pick (a text selection in the messages replaces it).
    pub(crate) fn pick_clear(&mut self) {
        self.pick = None;
    }
}

const LIST_W: f32 = 470.0;
const ROW_H: f32 = 58.0;
const AVATAR: f32 = 38.0;
const INPUT_H: f32 = 40.0;
/// Extra room for a day label between two messages of different days.
const DAY_H: f32 = 26.0;
/// Lines the input grows to before it scrolls.
const INPUT_LINES: usize = 6;

/// Chats shown for the current query (archived ones only when searched).
pub fn shown(app: &App) -> Vec<Chat> {
    let q = crate::palette::query_of(app).trim().to_lowercase();
    app.core
        .whatsapp
        .chats
        .iter()
        .filter(|c| {
            if q.is_empty() {
                !c.archived
            } else {
                display_name(c).to_lowercase().contains(&q) || c.name.to_lowercase().contains(&q) || c.preview.to_lowercase().contains(&q)
            }
        })
        .cloned()
        .collect()
}

fn sel_index(app: &App, list: &[Chat]) -> usize {
    list.iter().position(|c| c.id == app.ui.chats.sel).unwrap_or(0)
}

/// The mode opened: select the first chat (or keep the last one) and show it.
pub fn enter(app: &mut App) {
    crate::chatview::close(app);
    app.ui.chats.focus = Focus::List;
    reset_scroll(app);
    select(app, None);
}

/// Selects a chat (None: keep the current one if it is still listed, else the first) and shows it unread.
fn select(app: &mut App, id: Option<String>) {
    let list = shown(app);
    let id = id.or_else(|| list.iter().find(|c| c.id == app.ui.chats.sel).map(|c| c.id.clone())).or_else(|| list.first().map(|c| c.id.clone()));
    let Some(id) = id else { return };
    if app.ui.chats.sel != id {
        reset_scroll(app);
        app.ui.chats.cur = None;
        app.ui.chats.anchor = None;
        crate::chatmenu::close(app);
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

/// The cursor in the open chat's draft (on a char boundary).
fn cur(app: &App) -> usize {
    let c = &app.ui.chats;
    let d = c.drafts.get(&c.sel).map_or("", |d| d.as_str());
    let mut i = c.cur.unwrap_or(d.len()).min(d.len());
    while !d.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// The selected byte range of the open chat's draft (on char boundaries), if any.
fn selection(app: &App) -> Option<(usize, usize)> {
    let c = &app.ui.chats;
    let d = c.drafts.get(&c.sel).map_or("", |d| d.as_str());
    let mut a = c.anchor?.min(d.len());
    while !d.is_char_boundary(a) {
        a -= 1;
    }
    let i = cur(app);
    (a != i).then(|| (a.min(i), a.max(i)))
}

/// Moves the cursor; with `extend` the selection grows from where it was, else it goes away.
fn move_to(app: &mut App, n: usize, extend: bool) {
    if extend {
        if app.ui.chats.anchor.is_none() {
            app.ui.chats.anchor = Some(cur(app));
        }
    } else {
        app.ui.chats.anchor = None;
    }
    app.ui.chats.cur = Some(n);
}

/// Removes the selected text (the cursor stays where it was); its text, if there was one.
fn delete_selection(app: &mut App) -> Option<String> {
    let (lo, hi) = selection(app)?;
    let cut = draft(app).drain(lo..hi).collect();
    app.ui.chats.cur = Some(lo);
    app.ui.chats.anchor = None;
    Some(cut)
}

/// Inserts at the cursor (in place of a selection) and moves it behind the text.
fn insert(app: &mut App, text: &str) {
    // Text going into the input gives it the focus for Ctrl+A / Ctrl+C back.
    app.ui.chats.msel.focus = false;
    delete_selection(app);
    app.ui.chats.anchor = None;
    let i = cur(app);
    draft(app).insert_str(i, text);
    app.ui.chats.cur = Some(i + text.len());
}

/// Text from the emoji picker into the open chat's draft, at the cursor.
pub(crate) fn insert_text(app: &mut App, text: &str) {
    app.ui.chats.focus = Focus::Chat;
    insert(app, text);
}

/// The 📎 button / Ctrl+U: luneo's file dialog, the chosen files become attachments of the open chat.
fn pick_files(app: &mut App) {
    let chat = app.ui.chats.sel.clone();
    if chat.is_empty() {
        return;
    }
    app.ui.chats.emoji = None;
    crate::filechooser::ask(
        app,
        "Attach files",
        "Chats",
        true,
        Box::new(move |app, paths| {
            if !paths.is_empty() {
                attach(app, &chat, paths);
            }
            // The dialog held the keyboard; luneo-wm hands it to the window below, not back to the
            // (on-demand) panel: a fresh map of the card takes it back.
            crate::card::take_keyboard(app);
            crate::card::refresh(app);
        }),
    );
}

/// Ctrl+C / Ctrl+X on a selection in the input: copied (and cut). False: nothing selected.
fn copy_selection(app: &mut App, cut: bool) -> bool {
    let Some((lo, hi)) = selection(app) else { return false };
    let text = app.ui.chats.drafts.get(&app.ui.chats.sel).map_or(String::new(), |d| d[lo..hi].to_string());
    if let Err(e) = crate::clipboard::copy_text(app, &text) {
        eprintln!("luneod: copy: {e}");
        return true;
    }
    if cut {
        delete_selection(app);
    }
    true
}

/// Clipboard contents into the open chat: text at the cursor, files and images as attachments.
fn paste(app: &mut App) {
    app.ui.chats.msel.focus = false;
    let chat = app.ui.chats.sel.clone();
    crate::clipboard::read_paste(app, move |app, p| {
        match p {
            crate::clipboard::Paste::Text(t) if app.ui.chats.sel == chat => insert(app, &t),
            crate::clipboard::Paste::Text(t) => app.ui.chats.drafts.entry(chat).or_default().push_str(&t),
            crate::clipboard::Paste::Files(f) => attach_to(app, &chat, f),
            crate::clipboard::Paste::Image(mime, data) => match pasted_image(&mime, &data) {
                Ok(path) => attach_to(app, &chat, vec![path]),
                Err(e) => eprintln!("luneod: pasting an image: {e}"),
            },
        }
        crate::card::refresh(app);
    });
}

/// The word (run of non-space characters) around byte `i`.
pub(crate) fn word_at(d: &str, i: usize) -> (usize, usize) {
    let lo = d[..i].char_indices().rev().take_while(|(_, ch)| !ch.is_whitespace()).last().map_or(i, |(j, _)| j);
    let hi = i + d[i..].find(char::is_whitespace).unwrap_or(d.len() - i);
    (lo, hi)
}

fn prev_char(d: &str, i: usize) -> usize {
    d[..i].char_indices().next_back().map_or(0, |(j, _)| j)
}

fn next_char(d: &str, i: usize) -> usize {
    d[i..].chars().next().map_or(i, |ch| i + ch.len_utf8())
}

/// Start of the word before `i` (Ctrl+Left, Ctrl+BackSpace).
fn word_left(d: &str, i: usize) -> usize {
    let t = d[..i].trim_end();
    t.rfind(char::is_whitespace).map_or(0, |p| p + t[p..].chars().next().map_or(1, char::len_utf8))
}

/// End of the word after `i` (Ctrl+Right, Ctrl+Delete).
fn word_right(d: &str, i: usize) -> usize {
    let rest = &d[i..];
    let skip = rest.len() - rest.trim_start().len();
    let after = &rest[skip..];
    i + skip + after.find(char::is_whitespace).unwrap_or(after.len())
}

/// The wrapped line holding byte `i`.
fn line_of(lines: &[(usize, usize)], i: usize) -> usize {
    lines.iter().rposition(|(s, _)| *s <= i).unwrap_or(0)
}

/// Byte ranges of `text` wrapped to `w` (at spaces, else anywhere); line breaks end a line.
fn wrap_spans(c: &mut Canvas, text: &str, f: luneo_render::Font, w: f32) -> Vec<(usize, usize)> {
    wrap_by(text, w, |t| c.measure(t, f))
}

pub(crate) fn wrap_by(text: &str, w: f32, mut measure: impl FnMut(&str) -> f32) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut base = 0;
    for para in text.split('\n') {
        // Grapheme cluster boundaries of the paragraph (and its end): a break never splits an emoji.
        let idx: Vec<usize> = unicode_segmentation::UnicodeSegmentation::grapheme_indices(para, true)
            .map(|(i, _)| i)
            .chain(std::iter::once(para.len()))
            .collect();
        let mut k0 = 0; // index into idx where the line starts
        while k0 + 1 < idx.len() {
            let start = idx[k0];
            let last = idx.len() - 1;
            // Galloping, then binary search: the most characters (at least one) that still fit. Only
            // pieces about a line long are measured, so long drafts stay linear.
            let (mut lo, mut step) = (k0 + 1, 16);
            let mut hi = loop {
                let probe = (lo + step).min(last);
                if measure(&para[start..idx[probe]]) > w {
                    break probe - 1;
                }
                if probe == last {
                    break last;
                }
                lo = probe;
                step *= 2;
            };
            if hi == last && measure(&para[start..]) <= w {
                break;
            }
            hi = hi.max(lo);
            while lo < hi {
                let mid = (lo + hi).div_ceil(2);
                if measure(&para[start..idx[mid]]) <= w { lo = mid } else { hi = mid - 1 }
            }
            let fit = idx[lo];
            // Break after the last space inside the line, if any; else mid-word.
            let brk = para[start..fit].rfind(' ').map(|j| start + j + 1).filter(|&b| b > start).unwrap_or(fit);
            out.push((base + start, base + brk));
            k0 = idx.partition_point(|&j| j < brk);
        }
        out.push((base + idx[k0.min(idx.len() - 1)], base + para.len()));
        base += para.len() + 1;
    }
    out
}

/// Up/Down inside a wrapped draft: same column (in characters) on the line above/below.
fn move_line(app: &mut App, down: bool, extend: bool) {
    let i = cur(app);
    let lines = app.ui.chats.lines.borrow().clone();
    let d = app.ui.chats.drafts.get(&app.ui.chats.sel).cloned().unwrap_or_default();
    let l = line_of(&lines, i);
    let target = if down { l + 1 } else { l.wrapping_sub(1) };
    let Some(&(s, e)) = lines.get(target) else {
        move_to(app, if down { d.len() } else { 0 }, extend);
        return;
    };
    let col = d.get(lines[l].0..i).map_or(0, |t| t.chars().count());
    let seg = d.get(s..e).unwrap_or("");
    let off = seg.char_indices().nth(col).map_or(seg.len(), |(j, _)| j);
    move_to(app, s + off, extend);
}

/// Keys of the Chats mode. False: not handled (the search field takes it).
pub fn key(app: &mut App, k: &KeyIn) -> bool {
    if crate::chatview::is_open(app) {
        return crate::chatview::key(app, k);
    }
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
        Focus::Chat if crate::voicenote::recording_for(app, &app.ui.chats.sel) => {
            // Recording a voice message: Enter or Ctrl+R send it, Esc drops it, other keys wait.
            match k.sym {
                Keysym::Escape => crate::voicenote::cancel(app),
                Keysym::Return | Keysym::KP_Enter => voice_toggle(app),
                Keysym::r | Keysym::R if k.ctrl => voice_toggle(app),
                _ => {}
            }
            true
        }
        Focus::Chat if crate::chatemoji::is_open(app) => crate::chatemoji::key(app, k),
        Focus::Chat if crate::chatmenu::is_open(app) => crate::chatmenu::key(app, k),
        Focus::Chat => {
            app.core.voicenote.error = None;
            // Typing, sending or leaving while a suggestion is written: the user's input wins.
            let edits = k.text.as_deref().is_some_and(|t| !t.is_empty())
                || matches!(
                    k.sym,
                    Keysym::Return | Keysym::KP_Enter | Keysym::BackSpace | Keysym::Delete | Keysym::Left | Keysym::Right | Keysym::Home | Keysym::End
                );
            if app.ui.chats.asking != 0 && k.sym != Keysym::Tab && edits {
                app.ui.chats.asking = 0;
            }
            match k.sym {
                Keysym::Escape if app.ui.chats.asking != 0 => app.ui.chats.asking = 0,
                Keysym::Escape if selection(app).is_some() => app.ui.chats.anchor = None,
                Keysym::Escape if crate::chatsel::active(app) => app.ui.chats.msel.clear(),
                Keysym::Escape if app.ui.chats.pick.is_some() => app.ui.chats.pick = None,
                // C1: one picked message: Enter (empty draft) opens its menu, Delete asks how to delete it.
                Keysym::Return | Keysym::KP_Enter if draft(app).is_empty() && single_pick(app).is_some() => {
                    let id = single_pick(app).unwrap_or_default();
                    crate::chatmenu::open(app, &id, false);
                }
                Keysym::Delete if !k.shift && !k.ctrl && draft(app).is_empty() && single_pick(app).is_some() => {
                    let id = single_pick(app).unwrap_or_default();
                    crate::chatmenu::open(app, &id, true);
                }
                // Alt+↑↓ pick messages (from the newest on screen), Ctrl+C copies them; Shift+↑↓ always select
                // text, like in any editor (KC 2026-12-11).
                Keysym::Up | Keysym::Down if k.alt => {
                    app.ui.chats.msel.clear();
                    pick_step(app, k.sym == Keysym::Down)
                }
                Keysym::Up | Keysym::Down if k.shift => {
                    let down = k.sym == Keysym::Down;
                    if app.ui.chats.lines.borrow().len() > 1 {
                        move_line(app, down, true);
                    } else {
                        let n = if down { draft(app).len() } else { 0 };
                        move_to(app, n, true);
                    }
                }
                // Ctrl+A after a press on a message: every loaded message; else the input.
                Keysym::a | Keysym::A if k.ctrl && app.ui.chats.msel.focus => crate::chatsel::select_all(app),
                Keysym::a | Keysym::A if k.ctrl => {
                    let len = draft(app).len();
                    app.ui.chats.anchor = Some(0);
                    app.ui.chats.cur = Some(len);
                }
                Keysym::c | Keysym::C | Keysym::Insert if k.ctrl => copy_any(app),
                Keysym::x | Keysym::X if k.ctrl => {
                    copy_selection(app, true);
                }
                Keysym::Delete if k.shift && !k.ctrl => {
                    copy_selection(app, true);
                }
                Keysym::Insert if k.shift => paste(app),
                Keysym::Escape => app.ui.chats.focus = Focus::List,
                Keysym::Tab => suggest(app),
                Keysym::r | Keysym::R if k.ctrl => voice_toggle(app),
                Keysym::e | Keysym::E if k.ctrl => crate::chatemoji::toggle(app),
                Keysym::u | Keysym::U if k.ctrl => pick_files(app),
                Keysym::Left if draft(app).is_empty() => app.ui.chats.focus = Focus::List,
                // Without Shift an arrow ends a selection at its side.
                Keysym::Left | Keysym::Right if !k.shift && selection(app).is_some() => {
                    let (lo, hi) = selection(app).unwrap_or_default();
                    move_to(app, if k.sym == Keysym::Left { lo } else { hi }, false);
                }
                Keysym::Left | Keysym::Right => {
                    let (i, d) = (cur(app), draft(app).clone());
                    let n = match (k.sym == Keysym::Left, k.ctrl) {
                        (true, false) => prev_char(&d, i),
                        (true, true) => word_left(&d, i),
                        (false, false) => next_char(&d, i),
                        (false, true) => word_right(&d, i),
                    };
                    move_to(app, n, k.shift);
                }
                Keysym::Home | Keysym::End => {
                    let (i, len) = (cur(app), draft(app).len());
                    let lines = app.ui.chats.lines.borrow().clone();
                    let n = match (k.sym == Keysym::Home, k.ctrl) {
                        (true, true) => 0,
                        (false, true) => len,
                        (home, false) => lines.get(line_of(&lines, i)).map_or(if home { 0 } else { len }, |l| if home { l.0 } else { l.1.min(len) }),
                    };
                    move_to(app, n, k.shift);
                }
                Keysym::Delete | Keysym::BackSpace if selection(app).is_some() => {
                    delete_selection(app);
                }
                Keysym::Delete => {
                    let (i, ctrl) = (cur(app), k.ctrl);
                    let d = draft(app);
                    let end = if ctrl { word_right(d, i) } else { next_char(d, i) };
                    d.replace_range(i..end, "");
                    app.ui.chats.cur = Some(i);
                }
                // Within a draft of several lines Up/Down move the cursor; otherwise they scroll.
                Keysym::Up | Keysym::Down if !draft(app).is_empty() && app.ui.chats.lines.borrow().len() > 1 => {
                    move_line(app, k.sym == Keysym::Down, false)
                }
                Keysym::Return | Keysym::KP_Enter if k.shift => insert(app, "\n"),
                Keysym::Return | Keysym::KP_Enter if app.ui.chats.attach.get(&app.ui.chats.sel).is_some_and(|a| !a.is_empty()) => {
                    enter_files(app)
                }
                Keysym::Return | Keysym::KP_Enter => {
                    let text = std::mem::take(draft(app));
                    app.ui.chats.cur = None;
                    app.ui.chats.anchor = None;
                    if !text.trim().is_empty() {
                        let chat = app.ui.chats.sel.clone();
                        if let Err(e) = crate::whatsapp::send_reply(app, &chat, &text) {
                            eprintln!("luneod: whatsapp: {e}");
                            app.ui.chats.suggest_error = Some(format!("not sent: {e}"));
                            *draft(app) = text;
                        }
                        reset_scroll(app);
                    }
                }
                // At the start of the input BackSpace takes the last attachment back.
                Keysym::BackSpace if cur(app) == 0 && app.ui.chats.attach.get(&app.ui.chats.sel).is_some_and(|a| !a.is_empty()) => {
                    let sel = app.ui.chats.sel.clone();
                    if let Some(f) = app.ui.chats.attach.get_mut(&sel).and_then(|a| a.pop()) {
                        crate::chatshrink::forget(app, &sel, &f);
                    }
                }
                Keysym::BackSpace => {
                    let (i, ctrl) = (cur(app), k.ctrl);
                    let d = draft(app);
                    // Ctrl+BackSpace: the word before the cursor.
                    let start = if ctrl { word_left(d, i) } else { prev_char(d, i) };
                    d.replace_range(start..i, "");
                    app.ui.chats.cur = Some(start);
                }
                Keysym::Page_Up | Keysym::Up if draft(app).is_empty() || k.sym == Keysym::Page_Up => {
                    let page = app.ui.chats.view_h.get() * 0.85;
                    scroll_msgs(app, if k.sym == Keysym::Up { LINE_STEP } else { page })
                },
                Keysym::Page_Down | Keysym::Down if draft(app).is_empty() || k.sym == Keysym::Page_Down => {
                    let page = app.ui.chats.view_h.get() * 0.85;
                    scroll_msgs(app, if k.sym == Keysym::Down { -LINE_STEP } else { -page })
                }
                // Ctrl+O: the newest media message on screen opens in the viewer.
                Keysym::o | Keysym::O if k.ctrl => {
                    let chat = app.ui.chats.sel.clone();
                    let (lo, hi) = app.ui.chats.visible.get();
                    let id = app.core.whatsapp.open.as_ref().filter(|o| o.chat == chat).and_then(|o| {
                        let hi = hi.min(o.msgs.len());
                        o.msgs[lo.min(hi)..hi].iter().rev().find(|m| m.media && !m.deleted).map(|m| m.id.clone())
                    });
                    if let Some(id) = id {
                        crate::chatview::open(app, &chat, &id);
                    }
                }
                // Ctrl+V: text into the draft (in place of a selection); files and images become attachments.
                Keysym::v | Keysym::V if k.ctrl => paste(app),
                _ => {
                    let typed: String = k.text.as_deref().unwrap_or("").chars().filter(|c| !c.is_control()).collect();
                    if typed.is_empty() || k.ctrl || k.alt {
                        return true;
                    }
                    insert(app, &typed);
                }
            }
            true
        }
    }
}

/// The keys go into `chat`'s input (a voice message for it keeps recording only then).
pub fn writing_in(app: &App, chat: &str) -> bool {
    app.ui.chats.focus == Focus::Chat && app.ui.chats.sel == chat
}

/// Ctrl+R / the 🎤 chip: starts a voice message for the open chat, or sends the one being recorded.
fn voice_toggle(app: &mut App) {
    let chat = app.ui.chats.sel.clone();
    let r = if crate::voicenote::recording_for(app, &chat) {
        let r = crate::voicenote::send(app);
        if r.is_ok() {
            reset_scroll(app);
        }
        r
    } else {
        app.ui.chats.focus = Focus::Chat;
        app.ui.chats.asking = 0;
        crate::voicenote::start(app, &chat)
    };
    if let Err(e) = r {
        eprintln!("luneod: voice message: {e}");
        app.core.voicenote.error = Some(e);
    }
}

/// The input holds the last suggestion unchanged.
fn showing_suggestion(app: &App) -> bool {
    let c = &app.ui.chats;
    let d = c.drafts.get(&c.sel);
    c.suggested.as_ref().is_some_and(|s| d == Some(s)) || d.is_some_and(|d| app.core.whatsapp.ai_drafts.get(&c.sel) == Some(d))
}

fn suggest_on(app: &App) -> bool {
    app.core.config.whatsapp.suggest && app.core.config.ai.active().is_some()
}

/// The chat as text for the model: oldest first, "me" for the user, names in groups.
fn transcript(app: &App, chat: &Chat) -> String {
    let Some(open) = app.core.whatsapp.open.as_ref().filter(|o| o.chat == chat.id) else { return String::new() };
    transcript_of(chat, &open.msgs)
}

fn transcript_of(chat: &Chat, msgs: &[crate::whatsapp::Msg]) -> String {
    let mut out = String::new();
    let start = msgs.len().saturating_sub(40);
    for m in &msgs[start..] {
        let who = if m.mine {
            "me".to_string()
        } else if chat.group && !m.sender.is_empty() {
            m.sender.clone()
        } else {
            chat.name.clone()
        };
        let body = if m.kind == "text" && !m.deleted {
            m.text.clone()
        } else if m.kind == "voice" && !m.transcript.is_empty() {
            format!("(voice message) {}", m.transcript)
        } else {
            crate::whatsapp::preview(m)
        };
        let body: String = body.chars().take(600).collect::<String>().replace('\n', " / ");
        let when = local_time(m.ts).map_or(String::new(), |t| format!("{:04}-{:02}-{:02} {:02}:{:02}", t.year + 1900, t.mon + 1, t.mday, t.hour, t.min));
        out.push_str(&format!("[{when}] {who}: {body}\n"));
    }
    out
}

const DRAFT_SYSTEM: &str = "You write the user's next WhatsApp message in an ongoing chat. Match the chat's language, \
    tone and length (usually short and casual), answer what is open, never invent facts, dates or promises the user \
    didn't make (ask back instead). Write only the message text: no quotes, no preamble, no Markdown, no signature.";

fn draft_prompt(chat: &Chat, history: &str) -> (String, String) {
    let now = local_time(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64))
        .map_or(String::new(), |t| format!("{:04}-{:02}-{:02} {:02}:{:02}", t.year + 1900, t.mon + 1, t.mday, t.hour, t.min));
    let prompt = format!(
        "Chat: {} ({})\nNow: {now}\n\nMessages, oldest first (\"me\" is the user):\n{history}\n",
        chat.name,
        if chat.group { "group" } else { "one to one" }
    );
    (DRAFT_SYSTEM.to_string(), prompt)
}

/// A reply draft for a toast (M17b): `msgs` are the chat's recent messages. False when nothing was asked.
pub fn draft_for(app: &mut App, chat_id: &str, msgs: &[crate::whatsapp::Msg]) -> bool {
    let Some(chat) = app.core.whatsapp.chats.iter().find(|c| c.id == chat_id).cloned() else { return false };
    if msgs.last().is_none_or(|m| m.mine) {
        return false;
    }
    let history = transcript_of(&chat, msgs);
    let (system, mut prompt) = draft_prompt(&chat, &history);
    prompt.push_str("Write the user's next message.\n");
    let id = chat_id.to_string();
    let r = crate::ai::oneshot::ask(app, "chats", system, prompt, move |app, r| {
        let r = r.map(|t| crate::ai::oneshot::plain(&t).trim_matches('"').trim().to_string());
        crate::whatsapp::drafted(app, &id, r);
    });
    if let Err(e) = r {
        eprintln!("luneod: whatsapp draft: {e}");
        return false;
    }
    true
}

/// Asks the AI provider for a reply to the open chat; the answer goes into the input (nothing is sent).
pub fn suggest(app: &mut App) {
    if !suggest_on(app) {
        app.ui.chats.suggest_error =
            Some(if app.core.config.ai.active().is_none() { "suggestion: no AI provider configured".into() } else { "suggestion: off (Setup → WhatsApp)".into() });
        return;
    }
    let Some(chat) = shown(app).into_iter().find(|c| c.id == app.ui.chats.sel) else { return };
    let history = transcript(app, &chat);
    if history.is_empty() {
        app.ui.chats.suggest_error = Some("suggestion: no messages to answer yet".into());
        return;
    }
    let draft = app.ui.chats.drafts.get(&chat.id).cloned().unwrap_or_default();
    // A draft the user wrote is what they want to say; the last suggestion unchanged means "another one".
    let previous = app.ui.chats.suggested.clone().filter(|s| *s == draft).or_else(|| app.core.whatsapp.ai_drafts.get(&chat.id).filter(|s| **s == draft).cloned());
    let intent = if previous.is_none() && !draft.trim().is_empty() { Some(draft.clone()) } else { None };
    let (system, mut prompt) = draft_prompt(&chat, &history);
    if let Some(i) = &intent {
        prompt.push_str(&format!("The user started this message; turn it into the message they want to send, keep its meaning:\n{i}\n"));
    } else if let Some(p) = &previous {
        prompt.push_str(&format!("Suggest a different message than this one:\n{p}\n"));
    } else {
        prompt.push_str("Write the user's next message.\n");
    }
    app.ui.chats.seq += 1;
    let seq = app.ui.chats.seq;
    app.ui.chats.asking = seq;
    app.ui.chats.asking_chat = chat.id.clone();
    app.ui.chats.suggest_error = None;
    let r = crate::ai::oneshot::ask(app, "chats", system, prompt, move |app, r| {
        if app.ui.chats.asking != seq {
            return;
        }
        app.ui.chats.asking = 0;
        let chat = std::mem::take(&mut app.ui.chats.asking_chat);
        match r {
            Ok(text) => {
                let text = crate::ai::oneshot::plain(&text).trim_matches('"').trim().to_string();
                if text.is_empty() {
                    app.ui.chats.suggest_error = Some("suggestion: the AI gave no text".into());
                } else {
                    if app.ui.chats.sel == chat {
                        app.ui.chats.cur = None;
                        app.ui.chats.anchor = None;
                    }
                    app.ui.chats.drafts.insert(chat, text.clone());
                    app.ui.chats.suggested = Some(text);
                }
            }
            Err(e) => {
                eprintln!("luneod: whatsapp suggestion: {e}");
                app.ui.chats.suggest_error = Some(format!("suggestion: {e}"));
            }
        }
        crate::card::refresh(app);
    });
    if let Err(e) = r {
        app.ui.chats.asking = 0;
        app.ui.chats.suggest_error = Some(format!("suggestion: {e}"));
    }
}

/// Dictated text goes into the open chat's input (true) when the chat has the focus.
pub fn dictate(app: &mut App, text: &str) -> bool {
    if !crate::whatsapp::viewing_chats(app) || app.ui.chats.focus != Focus::Chat {
        return false;
    }
    let text = text.trim_start();
    let i = cur(app);
    let before = draft(app)[..i].to_string();
    let text = if !before.is_empty() && !before.ends_with(char::is_whitespace) { format!(" {text}") } else { text.to_string() };
    insert(app, &text);
    crate::card::refresh(app);
    true
}

/// px per arrow key; per wheel notch (a notch is 15 in `dy`).
const LINE_STEP: f32 = 48.0;
const WHEEL_PX: f32 = 4.0;

fn reset_scroll(app: &mut App) {
    let c = &mut app.ui.chats;
    c.pick = None;
    c.msel.clear();
    c.msel.focus = false;
    c.scroll = 0.0;
    c.target = 0.0;
    c.max_scroll.set(f32::INFINITY);
}

// ---------------------------------------------------------------------------------------------
// Attachments, copying, drag and drop

/// The chat a drop at (x, y) on the card goes to (a row of the list or the open chat; None:
/// nothing takes it there), and its highlight. `at` None clears the highlight.
/// Returns (target, highlight changed).
pub fn drop_target(app: &mut App, at: Option<(f32, f32)>) -> (Option<String>, bool) {
    let (mut over, mut row, mut target) = (false, None, None);
    if let Some((x, y)) = at
        && crate::whatsapp::viewing_chats(app)
        && app.ui.chats.viewer.is_none()
    {
        match app.hits(&crate::app::Role::Card).and_then(|h| h.at(x, y)).cloned() {
            Some(Hit::ChatRow(_, id)) => {
                row = shown(app).iter().position(|c| c.id == id);
                target = row.map(|_| id);
            }
            _ if x >= app.ui.chats.list_right.get() && !app.ui.chats.sel.is_empty() => {
                target = Some(app.ui.chats.sel.clone());
                over = true;
            }
            _ => {}
        }
    }
    let c = &mut app.ui.chats;
    let changed = c.drop_over != over || c.drop_row != row;
    c.drop_over = over;
    c.drop_row = row;
    (target, changed)
}

/// Files dropped on a chat: it opens, they are attached.
pub fn attach(app: &mut App, chat: &str, files: Vec<std::path::PathBuf>) {
    if app.ui.chats.sel != chat || app.ui.chats.focus != Focus::Chat {
        focus_chat(app, chat);
    }
    attach_to(app, chat, files);
}

fn attach_to(app: &mut App, chat: &str, files: Vec<std::path::PathBuf>) {
    let list = app.ui.chats.attach.entry(chat.to_string()).or_default();
    for f in files {
        if f.is_file() && !list.contains(&f) {
            list.push(f);
        }
    }
}

/// Text dropped on a chat goes into its draft at the cursor.
pub fn drop_text(app: &mut App, chat: &str, text: &str) {
    if app.ui.chats.sel != chat || app.ui.chats.focus != Focus::Chat {
        focus_chat(app, chat);
    }
    insert(app, text.trim_end_matches(['\r', '\n']));
}

/// A pasted image as a file to send (kept in the cache until the next start).
fn pasted_image(mime: &str, data: &[u8]) -> Result<std::path::PathBuf, String> {
    let dir = std::env::var_os("XDG_CACHE_HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".cache"))
        .join("luneo/pasted");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let ext = mime.strip_prefix("image/").unwrap_or("png").replace("jpeg", "jpg");
    let ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis());
    let path = dir.join(format!("pasted-{ms}.{ext}"));
    std::fs::write(&path, data).map_err(|e| e.to_string())?;
    Ok(path)
}

/// Enter (or the send button) with attachments: a file too large stops it, too big videos are
/// shrunk first (then they go out by themselves), else everything is sent.
fn enter_files(app: &mut App) {
    let chat = app.ui.chats.sel.clone();
    if let Some(e) = crate::chatshrink::blocked(app, &chat) {
        app.ui.chats.suggest_error = Some(e);
        return;
    }
    if crate::chatshrink::pending(app, &chat) {
        crate::chatshrink::shrink_then_send(app, &chat);
        return;
    }
    send_attachments(app, &chat);
}

/// Sends `chat`'s attachments, its draft as the first one's caption.
pub(crate) fn send_attachments(app: &mut App, chat: &str) {
    let files = app.ui.chats.attach.remove(chat).unwrap_or_default();
    let mut caption = app.ui.chats.drafts.get_mut(chat).map(std::mem::take).unwrap_or_default().trim().to_string();
    let open = app.ui.chats.sel == chat;
    if open {
        app.ui.chats.cur = None;
        app.ui.chats.anchor = None;
    }
    app.ui.chats.suggest_error = None;
    for (k, f) in files.iter().enumerate() {
        if let Err(e) = crate::whatsapp::send_file(app, chat, f, &caption) {
            eprintln!("luneod: whatsapp: {e}");
            app.ui.chats.suggest_error = Some(format!("not sent: {e}"));
            // Nothing went out: everything back.
            if k == 0 {
                app.ui.chats.attach.insert(chat.to_string(), files.clone());
                app.ui.chats.drafts.insert(chat.to_string(), caption);
                return;
            }
        }
        caption.clear();
    }
    if open {
        reset_scroll(app);
    }
}

/// A file luneo-wa could not send: back on the chat's chips (the chat may be another by now).
pub(crate) fn send_failed(app: &mut App, chat: &str, f: std::path::PathBuf, e: &str) {
    let list = app.ui.chats.attach.entry(chat.to_string()).or_default();
    if f.is_file() && !list.contains(&f) {
        list.push(f);
    }
    app.ui.chats.suggest_error = Some(format!("not sent: {e}"));
}

/// Index range of the picked messages in the open chat.
fn picked(app: &App) -> Option<(usize, usize)> {
    let (a, b) = app.ui.chats.pick.as_ref()?;
    let o = app.core.whatsapp.open.as_ref().filter(|o| o.chat == app.ui.chats.sel)?;
    let ia = o.msgs.iter().position(|m| m.id == *a)?;
    let ib = o.msgs.iter().position(|m| m.id == *b)?;
    Some((ia.min(ib), ia.max(ib)))
}

/// Shift+↑↓: the head of the pick moves one message (starts at the newest on screen).
fn pick_step(app: &mut App, down: bool) {
    let Some(o) = app.core.whatsapp.open.as_ref().filter(|o| o.chat == app.ui.chats.sel) else { return };
    if o.msgs.is_empty() {
        return;
    }
    let id_at = |i: usize| o.msgs[i.min(o.msgs.len() - 1)].id.clone();
    let pick = match &app.ui.chats.pick {
        None => {
            let (_, hi) = app.ui.chats.visible.get();
            let i = hi.clamp(1, o.msgs.len()) - 1;
            Some((id_at(i), id_at(i)))
        }
        Some((a, h)) => {
            let ih = o.msgs.iter().position(|m| m.id == *h).unwrap_or(o.msgs.len() - 1);
            let n = if down { (ih + 1).min(o.msgs.len() - 1) } else { ih.saturating_sub(1) };
            Some((a.clone(), id_at(n)))
        }
    };
    app.ui.chats.pick = pick;
}

/// A message as copied text.
fn copy_text_of(m: &Msg) -> String {
    if !m.text.is_empty() && !m.deleted {
        m.text.clone()
    } else if !m.transcript.is_empty() {
        m.transcript.clone()
    } else {
        crate::whatsapp::preview(m)
    }
}

/// Who wrote a message of the open chat, as copied lines name it.
pub(crate) fn sender_name(app: &App, m: &Msg) -> String {
    let chat = app.core.whatsapp.chats.iter().find(|c| c.id == app.ui.chats.sel);
    if m.mine {
        "Me".to_string()
    } else if !m.sender.is_empty() && chat.is_some_and(|c| c.group) {
        m.sender.clone()
    } else {
        chat.map_or(String::new(), display_name)
    }
}

/// A downloaded file of a media message, if luneo has one.
fn media_file(app: &App, m: &Msg) -> Option<std::path::PathBuf> {
    crate::whatsapp::local_file(app, &m.id)
}

fn image_mime(p: &std::path::Path) -> Option<&'static str> {
    match p.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "jpg" | "jpeg" => Some("image/jpeg"),
        "png" => Some("image/png"),
        "webp" => Some("image/webp"),
        _ => None,
    }
}

/// Ctrl+C / Ctrl+Insert: the text selected where the focus is (messages or input), else the
/// other selection, else the picked messages or the draft.
fn copy_any(app: &mut App) {
    if app.ui.chats.msel.focus && crate::chatsel::copy(app) {
        return;
    }
    if copy_selection(app, false) || crate::chatsel::copy(app) {
        return;
    }
    copy(app);
}

/// Ctrl+C: the picked messages (one image: the image itself), else the draft.
fn copy(app: &mut App) {
    let Some((lo, hi)) = picked(app) else {
        let d = app.ui.chats.drafts.get(&app.ui.chats.sel).cloned().unwrap_or_default();
        if !d.is_empty()
            && let Err(e) = crate::clipboard::copy_text(app, &d)
        {
            eprintln!("luneod: copy: {e}");
        }
        return;
    };
    let Some(o) = app.core.whatsapp.open.as_ref() else { return };
    let msgs: Vec<Msg> = o.msgs[lo..=hi].to_vec();
    let r = if let [m] = msgs.as_slice()
        && let Some(f) = media_file(app, m)
    {
        match image_mime(&f) {
            Some(mime) => crate::clipboard::copy_file(app, mime, &f),
            None => crate::clipboard::copy_files(app, &[f]),
        }
    } else if let [m] = msgs.as_slice() {
        crate::clipboard::copy_text(app, &copy_text_of(m))
    } else {
        let text: Vec<String> = msgs.iter().map(|m| format!("{}: {}", sender_name(app, m), copy_text_of(m))).collect();
        crate::clipboard::copy_text(app, &text.join("\n"))
    };
    match r {
        Ok(()) => app.ui.chats.pick = None,
        Err(e) => eprintln!("luneod: copy: {e}"),
    }
}

/// A press on the chat's surface (card hits).
pub fn press(app: &mut App, h: &Hit, x: f32, y: f32) {
    match h {
        // Shift/Ctrl on a media message picks it; a plain press waits for release or a drag.
        Hit::ChatMedia(id) if !app.mods.shift && !app.mods.ctrl => {
            app.ui.chats.press = Some((x, y, id.clone()));
            // Fetched now, the file is there for a drag (or the viewer opening on release).
            if crate::whatsapp::local_file(app, id).is_none() {
                let chat = app.ui.chats.sel.clone();
                crate::whatsapp::fetch_media(app, &chat, id);
            }
        }
        Hit::ChatMedia(id) => pick_click(app, id),
        // A press on a message: a click picks it (on release), a drag selects text (chatsel.rs).
        Hit::ChatMsg(id) if !app.mods.ctrl && crate::chatsel::press(app, id, x, y) => {}
        Hit::ChatInput => {
            app.ui.chats.msel.focus = false;
            click_input(app, x, y)
        }
        _ => click(app, h),
    }
}

/// A press into the input: it takes the keys, the cursor goes where the press was. Holding the button and
/// moving selects; Shift extends the selection, a double press picks a word, a triple press everything.
fn click_input(app: &mut App, x: f32, y: f32) {
    let id = app.ui.chats.sel.clone();
    let opened = app.core.whatsapp.open.as_ref().is_some_and(|o| o.chat == id);
    app.ui.chats.focus = Focus::Chat;
    app.ui.chats.pick = None;
    if !opened {
        crate::whatsapp::open(app, &id, true);
        return;
    }
    let Some(at) = input_offset(app, x, y) else {
        app.ui.chats.anchor = None;
        return;
    };
    let now = std::time::Instant::now();
    let n = match app.ui.chats.last_press {
        Some((t, i, n)) if i == at && now.duration_since(t) < std::time::Duration::from_millis(400) => n % 3 + 1,
        _ => 1,
    };
    app.ui.chats.last_press = Some((now, at, n));
    let d = draft(app).clone();
    match n {
        2 => {
            let (lo, hi) = word_at(&d, at);
            app.ui.chats.anchor = Some(lo);
            app.ui.chats.cur = Some(hi);
        }
        3 => {
            app.ui.chats.anchor = Some(0);
            app.ui.chats.cur = Some(d.len());
        }
        _ => {
            let shift = app.mods.shift;
            move_to(app, at, shift);
            app.ui.chats.selecting = true;
        }
    }
}

/// The byte offset in the draft nearest to (x, y) on the input's lines as last painted.
fn input_offset(app: &mut App, x: f32, y: f32) -> Option<usize> {
    let rows = app.ui.chats.input_rows.borrow().clone();
    let d = draft(app).clone();
    if d.is_empty() {
        return None;
    }
    // The nearest line, then the nearest character boundary on it.
    let &(x0, _, s, e) = rows.iter().min_by(|a, b| (a.1 - y).abs().total_cmp(&(b.1 - y).abs()))?;
    // The rows are from the last paint: the draft may have changed since (paste, suggestion), so snap them.
    let snap = |mut i: usize| {
        i = i.min(d.len());
        while !d.is_char_boundary(i) {
            i -= 1;
        }
        i
    };
    let (s, e) = (snap(s), snap(e));
    let e = e.max(s);
    let f = ui(&app.theme, app.theme.fs_body, false);
    Some(app.measure(1.0, |_, c| {
        let mut best = (f32::MAX, e);
        let mut at = s;
        loop {
            let dx = (x0 + c.measure(&d[s..at], f) - x).abs();
            if dx < best.0 {
                best = (dx, at);
            }
            if at >= e {
                break;
            }
            at = next_char(&d, at);
        }
        best.1
    }))
}

/// The one picked message of the open chat (none when a range is picked).
fn single_pick(app: &App) -> Option<String> {
    let (a, b) = app.ui.chats.pick.as_ref().filter(|(a, b)| a == b)?;
    picked(app).map(|_| a.clone()).filter(|_| a == b)
}

/// Right click on a message: it alone is picked and its menu opens.
pub fn menu_on(app: &mut App, id: &str) {
    app.ui.chats.focus = Focus::Chat;
    app.ui.chats.msel.clear();
    app.ui.chats.pick = Some((id.to_string(), id.to_string()));
    crate::chatmenu::open(app, id, false);
}

/// Ctrl+C / the menu's Copy text: the picked messages.
pub(crate) fn copy_picked(app: &mut App) {
    copy(app);
}

pub(crate) fn pick_none(app: &mut App) {
    app.ui.chats.pick = None;
}

/// A click on a message (released without a drag): picks it as before.
pub(crate) fn pick_message(app: &mut App, id: &str) {
    pick_click(app, id);
}

fn pick_click(app: &mut App, id: &str) {
    app.ui.chats.focus = Focus::Chat;
    app.ui.chats.msel.clear();
    let c = &mut app.ui.chats;
    c.pick = match c.pick.take() {
        Some((a, _)) if app.mods.shift => Some((a, id.to_string())),
        Some((a, b)) if a == id && b == id => None,
        _ => Some((id.to_string(), id.to_string())),
    };
}

/// For introspect: the open chat's input as counts (never its text).
pub fn input_state(app: &App) -> serde_json::Value {
    let c = &app.ui.chats;
    let d = c.drafts.get(&c.sel).map_or("", |d| d.as_str());
    serde_json::json!({
        "focus": format!("{:?}", c.focus),
        "chars": d.chars().count(),
        "cursor": d[..cur(app)].chars().count(),
        "selected": selection(app).map_or(0, |(lo, hi)| d[lo..hi].chars().count()),
        "emoji": crate::chatemoji::state(app),
        "actions": crate::chatmenu::state(app),
        "picked": picked_count(app),
        "attached": c.attach.get(&c.sel).map_or(0, Vec::len),
    })
}

pub fn picked_count(app: &App) -> usize {
    picked(app).map_or(0, |(lo, hi)| hi - lo + 1)
}

pub fn pressing(app: &App) -> bool {
    app.ui.chats.press.is_some() || app.ui.chats.drag_wait.is_some() || app.ui.chats.selecting || crate::chatsel::pressing(app)
}

/// A media file arrived: a drag waiting for it starts now.
pub fn fetched(app: &mut App, id: &str) {
    if app.ui.chats.drag_wait.as_deref() == Some(id) {
        app.ui.chats.drag_wait = None;
        start_drag(app, id);
    }
}

fn start_drag(app: &mut App, id: &str) {
    let Some(f) = crate::whatsapp::local_file(app, id) else { return };
    let mime = image_mime(&f).map(str::to_string);
    let serial = app.press_serial;
    crate::dnd::drag_out(app, serial, vec![f], mime);
}

/// Moved far enough with a media message held: it is dragged out as a file.
pub fn press_motion(app: &mut App, x: f32, y: f32) {
    if crate::chatsel::pressing(app) {
        crate::chatsel::motion(app, x, y);
        return;
    }
    if app.ui.chats.selecting {
        // Selecting text in the input: the cursor follows the pointer, the press point stays the anchor.
        if let Some(at) = input_offset(app, x, y)
            && Some(at) != app.ui.chats.cur
        {
            move_to(app, at, true);
            crate::card::refresh_soon(app);
        }
        return;
    }
    let Some((px, py, id)) = app.ui.chats.press.clone() else { return };
    if (x - px).hypot(y - py) < 8.0 {
        return;
    }
    app.ui.chats.press = None;
    if crate::whatsapp::local_file(app, &id).is_some() {
        start_drag(app, &id);
    } else if app.core.whatsapp.fetching.contains(&id) {
        app.ui.chats.drag_wait = Some(id);
    }
}

/// Released without a drag: the media message opens.
pub fn press_release(app: &mut App, _: f32, _: f32) {
    app.ui.chats.selecting = false;
    if crate::chatsel::pressing(app) {
        crate::chatsel::release(app);
        crate::card::refresh(app);
        return;
    }
    // Let go before the file came: no drag, no viewer.
    app.ui.chats.drag_wait = None;
    if let Some((_, _, id)) = app.ui.chats.press.take() {
        let chat = app.ui.chats.sel.clone();
        crate::chatview::open(app, &chat, &id);
        crate::card::refresh(app);
    }
}

/// Moves the messages by `px` (positive: towards older ones), smoothly.
fn scroll_msgs(app: &mut App, px: f32) {
    let c = &mut app.ui.chats;
    let max = c.max_scroll.get();
    c.target = (c.target + px).clamp(0.0, max.max(0.0));
    // Near the top of what is loaded: fetch older ones.
    if max.is_finite() && c.target >= max - c.view_h.get() {
        crate::whatsapp::older(app);
    }
    animate(app);
}

/// Moves the messages by `px` at once (auto-scroll while selecting text), loading older ones near the top.
pub(crate) fn scroll_now(app: &mut App, px: f32) {
    let c = &mut app.ui.chats;
    let max = c.max_scroll.get();
    c.target = (c.scroll + px).clamp(0.0, max.max(0.0));
    c.scroll = c.target;
    if max.is_finite() && c.target >= max - c.view_h.get() {
        crate::whatsapp::older(app);
    }
}

/// Eases `scroll` towards `target`, one step per frame.
fn animate(app: &mut App) {
    if app.ui.chats.animating {
        return;
    }
    app.ui.chats.animating = true;
    let r = app.handle().insert_source(calloop::timer::Timer::immediate(), |_, _, app: &mut App| {
        let c = &mut app.ui.chats;
        // The content may have become shorter than the target (last paint).
        c.target = c.target.min(c.max_scroll.get().max(0.0));
        let d = c.target - c.scroll;
        if d.abs() < 0.75 {
            c.scroll = c.target;
            c.animating = false;
            crate::card::refresh(app);
            return calloop::timer::TimeoutAction::Drop;
        }
        c.scroll += d * 0.35;
        crate::card::refresh(app);
        calloop::timer::TimeoutAction::ToDuration(std::time::Duration::from_millis(16))
    });
    if r.is_err() {
        app.ui.chats.animating = false;
        app.ui.chats.scroll = app.ui.chats.target;
    }
}

/// Wheel: over the list it scrolls the list, over the chat the messages.
pub fn scroll(app: &mut App, x: f32, y: f32, dy: f32, list_right: f32) {
    // Over the emoji picker: its grid, a row per notch.
    let [ex, ey, ew, eh] = app.ui.chats.emoji_at.get();
    if crate::chatemoji::is_open(app) && x >= ex && x < ex + ew && y >= ey && y < ey + eh {
        app.ui.chats.wheel += dy;
        let rows = (app.ui.chats.wheel / 15.0).trunc() as i64;
        app.ui.chats.wheel -= rows as f32 * 15.0;
        for _ in 0..rows.unsigned_abs() {
            crate::chatemoji::scroll(app, rows > 0);
        }
        return;
    }
    if x >= list_right {
        // Messages: in pixels, also the small steps of fine wheels and touchpads.
        scroll_msgs(app, -dy * WHEEL_PX);
        return;
    }
    app.ui.chats.wheel += dy;
    let rows = (app.ui.chats.wheel / 15.0).trunc() as i64;
    if rows == 0 {
        return;
    }
    app.ui.chats.wheel -= rows as f32 * 15.0;
    let n = shown(app).len();
    app.ui.chats.top = (app.ui.chats.top as i64 + rows).clamp(0, n.saturating_sub(1) as i64) as usize;
}

pub fn click(app: &mut App, h: &Hit) {
    match h {
        Hit::ChatRow(_, id) => {
            if shown(app).iter().any(|c| &c.id == id) {
                focus_chat(app, &id.clone());
            }
        }
        Hit::ChatInput => {
            app.ui.chats.focus = Focus::Chat;
            let id = app.ui.chats.sel.clone();
            crate::whatsapp::open(app, &id, true);
        }
        Hit::ChatSuggest => {
            app.ui.chats.focus = Focus::Chat;
            suggest(app);
        }
        Hit::ChatVoice => {
            app.ui.chats.pick = None;
            voice_toggle(app);
        }
        Hit::ChatEmoji => {
            app.ui.chats.focus = Focus::Chat;
            crate::chatemoji::toggle(app);
        }
        Hit::ChatFile => {
            app.ui.chats.focus = Focus::Chat;
            pick_files(app);
        }
        Hit::ChatEmojiCell(i) => crate::chatemoji::click(app, *i),
        Hit::ChatEmojiPanel => {}
        Hit::ChatPop(p) => crate::chatmenu::click(app, p),
        Hit::ChatMedia(id) => {
            let chat = app.ui.chats.sel.clone();
            crate::chatview::open(app, &chat, id);
        }
        Hit::ChatMsg(id) => pick_click(app, id),
        Hit::ChatAttach(i) => {
            let sel = app.ui.chats.sel.clone();
            if let Some(a) = app.ui.chats.attach.get_mut(&sel)
                && *i < a.len()
            {
                let f = a.remove(*i);
                crate::chatshrink::forget(app, &sel, &f);
            }
        }
        Hit::ChatShrink(i) => {
            let sel = app.ui.chats.sel.clone();
            if let Some(f) = app.ui.chats.attach.get(&sel).and_then(|a| a.get(*i)).cloned() {
                crate::chatshrink::request(app, &sel, &f);
            }
        }
        Hit::ChatSendFiles => enter_files(app),
        _ => {}
    }
}

/// Footer hint.
pub fn hint(app: &App) -> String {
    if let Some(h) = crate::chatview::hint(app) {
        return h;
    }
    match app.core.whatsapp.status.as_str() {
        "connected" => {}
        "off" | "" => return "WhatsApp is off · link it in Setup → WhatsApp".into(),
        "unlinked" | "linking" | "logged_out" => return "not linked · Setup → WhatsApp shows the code".into(),
        "failed" => return "luneo-wa keeps ending · see the journal".into(),
        s => return format!("WhatsApp: {s} …"),
    }
    match app.ui.chats.focus {
        Focus::List => "↑↓ chats · → or enter into the chat · type to search · esc close".into(),
        Focus::Chat if crate::voicenote::progress(app).is_some_and(|p| p.2) => "15 minutes reached · enter sends the voice message · esc drops it".into(),
        Focus::Chat if crate::voicenote::recording_for(app, &app.ui.chats.sel) => {
            "recording a voice message · enter or ctrl+r sends it · esc drops it".into()
        }
        Focus::Chat if app.ui.chats.emoji.as_ref().is_some_and(|p| p.react.is_some()) => {
            "type to search · arrows choose · enter reacts · esc closes".into()
        }
        Focus::Chat if crate::chatemoji::is_open(app) => "type to search · arrows choose · enter inserts · esc closes".into(),
        Focus::Chat if app.ui.chats.fwd.is_some() => "type to filter · ↑↓ choose · space mark · enter send · esc cancel".into(),
        Focus::Chat if app.ui.chats.menu.is_some() => "↑↓ choose · enter run · 1–6 react · esc close".into(),
        Focus::Chat if single_pick(app).is_some() => {
            "enter or right click: react, forward, delete · del delete · ctrl+c copy · alt+↑↓ more · esc done".into()
        }
        Focus::Chat if app.ui.chats.asking != 0 => "writing a suggestion … · esc stops".into(),
        Focus::Chat if app.ui.chats.pick.is_some() => "ctrl+c copy · alt+↑↓ or shift+click more · esc done".into(),
        Focus::Chat if app.ui.chats.attach.get(&app.ui.chats.sel).is_some_and(|a| !a.is_empty()) => {
            if crate::chatshrink::pending(app, &app.ui.chats.sel) {
                "enter shrinks the video for WhatsApp and sends it · backspace takes the last one back · esc back".into()
            } else {
                "enter sends the files (the text as caption) · backspace takes the last one back · esc back".into()
            }
        }
        Focus::Chat if showing_suggestion(app) => "suggestion: edit freely · enter sends · tab another one · esc back".into(),
        Focus::Chat if suggest_on(app) => "enter send · tab suggest a reply · ctrl+e emoji · ctrl+u attach · ctrl+r voice · ctrl+o media · esc back".into(),
        Focus::Chat => "enter send · shift+enter new line · ctrl+e emoji · ctrl+u attach · ctrl+r voice · ctrl+o media · esc back".into(),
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
    crate::chatview::paint(c, t, app, x, y, w, h, hits);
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
        if app.ui.chats.drop_row == Some(k) {
            c.border(x + 3.0, ry + 2.0, w - 6.0, ROW_H - 4.0, 8.0, 2.0, t.accent);
        }
        hits.push(x, ry, w, ROW_H, Hit::ChatRow(k, chat.id.clone()));
    }
    if list.is_empty() {
        let s = if crate::palette::query_of(app).trim().is_empty() { "No chats yet" } else { "No chat matches" };
        c.text(x + 16.0, top_y + 20.0, s, nf, t.muted);
    }
}

/// Lines of a bubble: wraps `text` into `w`.
pub fn wrap_text(c: &mut Canvas, text: &str, f: luneo_render::Font, w: f32) -> Vec<String> {
    wrap(c, text, f, w)
}

/// "today 11:58", "Mon 09:12", a date further back.
pub fn when_long(ts: i64) -> String {
    format!("{} {}", day_label(ts), clock(ts))
}

/// The text a message's bubble shows (and a text selection in it refers to).
pub(crate) fn bubble_text(app: &App, m: &Msg) -> String {
    let dur = format!("{}:{:02}", m.secs / 60, m.secs % 60);
    if m.kind == "text" && !m.deleted {
        m.text.clone()
    } else if m.kind == "voice" && !m.deleted && !m.transcript.is_empty() {
        format!("🎤 {dur}\n{}", m.transcript)
    } else if m.kind == "voice" && !m.deleted && app.core.whatsapp.transcribing.contains(&m.id) {
        format!("🎤 {dur} · transcribing …")
    } else {
        crate::whatsapp::preview(m)
    }
}

/// A bubble's lines (byte ranges, wrapped at spaces, else anywhere) plus the widest line, remembered
/// per text and width.
fn wrap_cached(app: &App, c: &mut Canvas, text: &str, f: luneo_render::Font, w: f32) -> (Vec<(usize, usize)>, f32) {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut h);
    (f.family, f.weight).hash(&mut h);
    let key = (h.finish(), w.to_bits(), f.size.to_bits());
    if let Some(v) = app.ui.chats.wrapped.borrow().get(&key) {
        return v.clone();
    }
    let lines = wrap_spans(c, text, f, w);
    let tw = lines.iter().map(|&(s, e)| c.measure(text[s..e].trim_end_matches(' '), f)).fold(0.0f32, f32::max);
    let mut m = app.ui.chats.wrapped.borrow_mut();
    if m.len() > 4000 {
        m.clear();
    }
    m.insert(key, (lines.clone(), tw));
    (lines, tw)
}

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

/// A hit inside the scrolled message area only (not over the header or the input).
#[allow(clippy::too_many_arguments)]
fn push_clipped(hits: &mut Hits, top: f32, bot: f32, x: f32, y: f32, w: f32, h: f32, hit: Hit) {
    let (y0, y1) = (y.max(top), (y + h).min(bot));
    if y1 > y0 {
        hits.push(x, y0, w, y1 - y0, hit);
    }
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

    // Input at the bottom: grows with the draft up to INPUT_LINES lines, then scrolls with the cursor.
    let focus = app.ui.chats.focus == Focus::Chat;
    // ☺ and 📎 left of the input (like WhatsApp), then the input.
    let bx0 = x + 14.0;
    let ix = bx0 + 2.0 * (INPUT_H + 6.0);
    let iw = w - 28.0 - 2.0 * (INPUT_H + 6.0);
    let r = (t.radius * 0.7).min(8.0);
    // The suggest chip at the input's right end.
    let sug_f = ui(t, t.fs_small, true);
    let asking = app.ui.chats.asking != 0 && app.ui.chats.asking_chat == chat.id;
    let chip = if !suggest_on(app) {
        None
    } else if asking {
        Some("✦ writing …".to_string())
    } else if showing_suggestion(app) {
        Some("✦ another · tab".to_string())
    } else {
        Some("✦ suggest · tab".to_string())
    };
    let chip_w = chip.as_ref().map_or(0.0, |s| c.measure(s, sug_f) + 20.0);
    let iw = iw - if chip_w > 0.0 { chip_w + 8.0 } else { 0.0 };
    // The 🎤 chip right of the input: record a voice message / send it.
    let voice = crate::voicenote::recording_for(app, &chat.id);
    // Labelled: the search field's microphone (dictation) looks the same and means something else.
    let mic_w = c.measure(if voice { "send ➤" } else { "🎤 voice" }, sug_f) + 20.0;
    let iw = iw - mic_w - 8.0;
    let df = ui(t, t.fs_body, false);
    let draft = app.ui.chats.drafts.get(&chat.id).cloned().unwrap_or_default();
    let spans = if draft.is_empty() { vec![(0, 0)] } else { wrap_spans(c, &draft, df, iw - 26.0) };
    let ci = if app.ui.chats.sel == chat.id { cur(app) } else { draft.len() };
    let cl = line_of(&spans, ci);
    let ilh = (t.fs_body * 1.45).round();
    let nvis = spans.len().min(INPUT_LINES);
    let first = (cl + 1).saturating_sub(nvis).min(spans.len() - nvis);
    let box_h = INPUT_H.max(nvis as f32 * ilh + 20.0);
    let iy = y + h - box_h - 12.0;
    *app.ui.chats.lines.borrow_mut() = spans.clone();
    {
        let by0 = iy + box_h - INPUT_H;
        let picking = crate::chatemoji::is_open(app);
        let bf = ui(t, t.fs_body + 3.0, false);
        for (k, (glyph, hit)) in [("☺", Hit::ChatEmoji), ("📎", Hit::ChatFile)].into_iter().enumerate() {
            let bx1 = bx0 + k as f32 * (INPUT_H + 6.0);
            let on = picking && k == 0;
            c.rrect(bx1, by0, INPUT_H, INPUT_H, r, if on { t.surface_hi } else { t.surface_2 });
            c.border(bx1, by0, INPUT_H, INPUT_H, r, t.border, if on { t.accent } else { t.line_strong });
            let gw = c.measure(glyph, bf);
            c.text(bx1 + (INPUT_H - gw) / 2.0, by0 + INPUT_H / 2.0, glyph, bf, if on { t.accent } else { t.text });
            hits.push(bx1, by0, INPUT_H, INPUT_H, hit);
        }
    }
    {
        let mx = ix + iw + 8.0;
        let my = iy + box_h - INPUT_H;
        c.rrect(mx, my, mic_w, INPUT_H, r, if voice { t.accent } else { t.surface_2 });
        c.border(mx, my, mic_w, INPUT_H, r, t.border, if voice { t.accent } else { t.line_strong });
        if voice {
            c.text(mx + 10.0, my + INPUT_H / 2.0, "send ➤", sug_f, t.on_accent);
        } else {
            c.text(mx + 10.0, my + INPUT_H / 2.0, "🎤 voice", sug_f, t.text);
        }
        hits.push(mx, my, mic_w, INPUT_H, Hit::ChatVoice);
    }
    if let Some(s) = &chip {
        let cx0 = ix + iw + 8.0 + mic_w + 8.0;
        let cy0 = iy + box_h - INPUT_H;
        c.rrect(cx0, cy0, chip_w, INPUT_H, r, if asking { t.surface_hi } else { t.surface_2 });
        c.border(cx0, cy0, chip_w, INPUT_H, r, t.border, t.line_strong);
        c.text(cx0 + 10.0, cy0 + INPUT_H / 2.0, s, sug_f, t.accent);
        hits.push(cx0, cy0, chip_w, INPUT_H, Hit::ChatSuggest);
    }
    // Attachments above the input: a chip per file (× removes it).
    let files = app.ui.chats.attach.get(&chat.id).cloned().unwrap_or_default();
    let above = if files.is_empty() { iy } else { iy - 44.0 };
    if !files.is_empty() {
        let (mut ax, ay, ah) = (ix, iy - 40.0, 32.0);
        // The send button at the right end of the row.
        let send = "Send ➤";
        let sw = c.measure(send, sf) + 24.0;
        let right = ix + iw + chip_w - sw - 6.0;
        for (k, f) in files.iter().enumerate() {
            use crate::chatshrink::State;
            let name = f.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let name = fit(c, &name, sf, 180.0);
            let img = image_mime(f).map(|_| app.images.file(f));
            let tw = c.measure(&name, sf);
            // A too big video: its size and "shrink" (or the progress); a file that can't go: its size.
            let (status, shrink) = match crate::chatshrink::state(app, &chat.id, f) {
                State::Fine => (String::new(), false),
                State::TooBig(b) => (format!("{} · shrink", crate::capture::convert::size_text(b)), true),
                State::TooLarge(b) => (format!("{} · too large", crate::capture::convert::size_text(b)), false),
                State::Waiting => ("waiting to shrink".into(), false),
                State::Running(p) => (format!("shrinking {p} %"), false),
            };
            let stw = if status.is_empty() { 0.0 } else { c.measure(&status, sf) + 10.0 };
            let cw = 10.0 + if img.is_some() { ah - 8.0 + 8.0 } else { c.measure("📎", sf) + 6.0 } + tw + stw + 26.0;
            if ax + cw > right {
                let more = format!("+{}", files.len() - k);
                c.text(ax + 4.0, ay + ah / 2.0, &more, sf, t.muted);
                break;
            }
            c.rrect(ax, ay, cw, ah, ah / 2.0, t.surface_hi);
            c.border(ax, ay, cw, ah, ah / 2.0, t.border, t.line_strong);
            let mut tx = ax + 10.0;
            if let Some(key) = img {
                c.image(tx - 4.0, ay + 4.0, ah - 8.0, ah - 8.0, 4.0, key);
                tx += ah - 8.0 + 4.0;
            } else {
                c.text(tx, ay + ah / 2.0, "📎", sf, t.muted);
                tx += c.measure("📎", sf) + 6.0;
            }
            c.text(tx, ay + ah / 2.0, &name, sf, t.text);
            if !status.is_empty() {
                let sx = tx + tw + 10.0;
                c.text(sx, ay + ah / 2.0, &status, sf, if shrink { t.warn } else { t.muted });
                if shrink {
                    hits.push(sx - 4.0, ay, stw, ah, Hit::ChatShrink(k));
                }
            }
            c.text(ax + cw - 18.0, ay + ah / 2.0, "×", sf, t.muted);
            hits.push(ax + cw - 24.0, ay, 24.0, ah, Hit::ChatAttach(k));
            ax += cw + 6.0;
        }
        let sx = right + 6.0;
        c.rrect(sx, ay, sw, ah, ah / 2.0, t.accent);
        c.text(sx + 12.0, ay + ah / 2.0, send, sf, t.on_accent);
        hits.push(sx, ay, sw, ah, Hit::ChatSendFiles);
    }
    // Above the input: the suggestion's origin or an error.
    let note_y = above - 12.0;
    let provider = app.core.config.ai.for_fn("chats").map_or(String::new(), |(n, _)| n.to_string());
    if let Some(e) = app.core.voicenote.error.as_ref().filter(|_| focus) {
        let s = fit(c, &format!("voice message: {e}"), sf, iw);
        c.text(ix + 4.0, note_y, &s, sf, t.warn);
    } else if let Some(e) = app.ui.chats.suggest_error.as_ref().filter(|_| focus) {
        let s = fit(c, e, sf, iw);
        c.text(ix + 4.0, note_y, &s, sf, t.warn);
    } else if app.ui.chats.shrink.send_after.contains(&chat.id) {
        let s = fit(c, &format!("the video is shrunk to fit WhatsApp's {} MB · it is sent when ready", crate::capture::convert::WA_VIDEO_MAX / 1_000_000), sf, iw);
        c.text(ix + 4.0, note_y, &s, sf, t.accent);
    } else if showing_suggestion(app) {
        let mark = if app.core.config.whatsapp.mark_ai { ", unchanged with 🤖" } else { "" };
        let s = fit(c, &format!("✦ suggestion by {provider} · only enter sends it{mark}"), sf, iw);
        c.text(ix + 4.0, note_y, &s, sf, t.accent);
    }
    c.rrect(ix, iy, iw, box_h, r, t.surface_2);
    c.border(ix, iy, iw, box_h, r, t.border, if focus { t.accent } else { t.line_strong });
    let cy = iy + INPUT_H / 2.0;
    app.ui.chats.input_rows.borrow_mut().clear();
    if let Some((len, level, full)) = crate::voicenote::progress(app).filter(|_| voice) {
        // Recording: a red dot, the time, the level, what the keys do.
        let s = len.as_secs();
        let dot = if full || len.as_millis() % 1000 < 600 { t.warn } else { t.surface_2 };
        c.rrect(ix + 14.0, cy - 5.0, 10.0, 10.0, 5.0, dot);
        let time = format!("{}:{:02}", s / 60, s % 60);
        c.text(ix + 32.0, cy, &time, df, t.text);
        let bx = ix + 32.0 + c.measure("00:00", df) + 14.0;
        let bars = 24usize;
        for b in 0..bars {
            let on = (b as f32 + 0.5) / bars as f32 <= level;
            c.rect(bx + b as f32 * 5.0, cy - 6.0, 3.0, 12.0, if on { t.accent } else { t.line_strong });
        }
        let tip = if full { "15 min reached · enter sends · esc drops" } else { "enter sends · esc drops" };
        c.text(bx + bars as f32 * 5.0 + 14.0, cy, tip, sf, t.faint);
    } else if draft.is_empty() {
        let ph = if focus { "Write a message · hold the dictation key to speak" } else { "→ or enter to write" };
        c.text(ix + 12.0, cy, ph, df, t.faint);
        if focus {
            c.rect(ix + 12.0, cy - 8.0, 1.5, 16.0, t.accent);
        }
    } else {
        let mut rows = app.ui.chats.input_rows.borrow_mut();
        let sel = selection(app).filter(|_| app.ui.chats.sel == chat.id);
        for (k, &(s, e)) in spans.iter().enumerate().skip(first).take(nvis) {
            let ly = iy + 10.0 + (k - first) as f32 * ilh + ilh / 2.0;
            rows.push((ix + 12.0, ly, s, e));
            // The selected part of this line, behind the text (a line break inside it shows as a small block).
            if let Some((lo, hi)) = sel
                && lo <= e
                && hi > s
            {
                let (a, b) = (lo.max(s), hi.min(e));
                let x0 = ix + 12.0 + c.measure(&draft[s..a], df);
                let mut x1 = ix + 12.0 + c.measure(&draft[s..b], df);
                if hi > e && draft[e..].starts_with('\n') {
                    x1 += 5.0;
                }
                let acc = t.accent;
                c.rect(x0, ly - ilh / 2.0, (x1 - x0).max(0.0), ilh, Rgba(acc.0, acc.1, acc.2, 90));
            }
            c.text(ix + 12.0, ly, &draft[s..e], df, t.text);
            if focus && k == cl {
                let cx = ix + 12.0 + c.measure(&draft[s..ci.max(s).min(e)], df);
                c.rect(cx + 1.0, ly - 8.0, 1.5, 16.0, t.accent);
            }
        }
        // More above or below the visible lines.
        if first > 0 {
            c.text(ix + iw - 16.0, iy + 12.0, "↑", sf, t.faint);
        }
        if first + nvis < spans.len() {
            c.text(ix + iw - 16.0, iy + box_h - 12.0, "↓", sf, t.faint);
        }
    }
    hits.push(ix, iy, iw, box_h, Hit::ChatInput);

    // Messages, newest at the bottom, laid out upwards.
    let iy = above;
    let top = y + hh + 8.0;
    // The message area, clipped: half-scrolled messages end at the header and the input.
    let (clip_top, clip_bot) = (y + hh + t.border, iy - 22.0);
    let mut by = iy - 26.0 + app.ui.chats.scroll;
    let Some(open) = app.core.whatsapp.open.as_ref().filter(|o| o.chat == chat.id) else { return };
    let mf = ui(t, t.fs_body, false);
    let lh = (t.fs_body * 1.45).round();
    let bubble_max = (w * 0.64).max(200.0);
    // Sends on their way, greyed under the newest.
    let mut list: Vec<Msg> = open.msgs.clone();
    for (_, ch, text) in app.core.whatsapp.sending.iter().filter(|(_, ch, _)| *ch == chat.id) {
        list.push(Msg { chat: ch.clone(), text: text.clone(), kind: "text".into(), mine: true, status: 0, ..Default::default() });
    }
    let end = list.len();
    let mut day_of_prev: Option<i32> = None;
    let mut oldest_drawn = end == 0;
    let mut oldest_top = top;
    let pick = picked(app).filter(|_| open.chat == app.ui.chats.sel);
    app.ui.chats.pick_at.set(None);
    // Messages wholly below the area (scrolled away).
    let mut skip = 0usize;
    let (mut vis_lo, mut vis_hi) = (end, 0usize);
    app.ui.chats.view_h.set(clip_bot - clip_top);
    app.ui.chats.msel.area.set((clip_top, clip_bot));
    let mut rows = Vec::new();
    c.clip(x, clip_top, w, clip_bot - clip_top);
    for k in (0..end).rev() {
        let m = &list[k];
        let text = bubble_text(app, m);
        let who = if chat.group && !m.mine && !m.sender.is_empty() { Some(m.sender.clone()) } else { None };
        let (lines, tw) = wrap_cached(app, c, &text, mf, bubble_max - 24.0);
        let meta = format!("{}{}{}", if m.edited { "edited " } else { "" }, if m.ts > 0 { clock(m.ts) } else { String::new() }, if m.mine { format!(" {}", tick(m)) } else { String::new() });
        let metaw = c.measure(&meta, sf);
        // The downloaded image is sharp; the thumbnail shows until it is decoded.
        let full = app.core.whatsapp.full.get(&m.id).map(|p| app.images.file(p));
        let small = app.core.whatsapp.thumbs.get(&m.id).map(|p| app.images.file(p));
        let thumb = full.or(small);
        let img_h = if thumb.is_some() { 150.0 } else { 0.0 };
        let who_h = if who.is_some() { lh } else { 0.0 };
        let bw = (tw.max(metaw + 10.0).max(if thumb.is_some() { 240.0 } else { 0.0 }) + 24.0).min(bubble_max);
        let bh = 12.0 + who_h + img_h + lines.len() as f32 * lh + 14.0;
        let bx = if m.mine { x + w - 16.0 - bw } else { x + 16.0 };
        // A new day between this message and the newer one: its label gets a line of its own, below this
        // message (it used to sit in the 10 px gap and overlap both bubbles).
        let day = local_time(m.ts).map(|t| t.yday + t.year * 400);
        let new_day = matches!((day, day_of_prev), (Some(d), Some(p)) if d != p);
        day_of_prev = day;
        if new_day {
            let label = day_label(list[k + 1].ts);
            let lw2 = c.measure(&label, sf);
            let ly = by + 10.0 - (10.0 + DAY_H) / 2.0;
            c.rrect(x + (w - lw2) / 2.0 - 10.0, ly - 10.0, lw2 + 20.0, 20.0, 10.0, t.surface_2);
            c.text(x + (w - lw2) / 2.0, ly, &label, sf, t.muted);
            by -= DAY_H;
        }
        let y0 = by - bh;
        if by < clip_top {
            break;
        }
        if k == 0 {
            oldest_drawn = true;
            oldest_top = y0;
        }
        if y0 > clip_bot {
            skip += 1;
            by = y0 - 10.0;
            continue;
        }
        vis_lo = vis_lo.min(k);
        vis_hi = vis_hi.max(k + 1);
        let (fill, edge) = if m.mine { (Rgba(0x0d, 0x1a, 0x10, 255), Rgba(0x1d, 0x3a, 0x24, 255)) } else { (t.surface_hi, t.line) };
        let is_picked = pick.is_some_and(|(lo, hi)| (lo..=hi).contains(&k));
        if is_picked {
            // The row behind a picked message, as in text selections.
            let a = t.accent;
            c.rrect(x + 6.0, y0 - 4.0, w - 12.0, bh + 8.0, 6.0, Rgba(a.0, a.1, a.2, 40));
        }
        c.rrect(bx, y0, bw, bh, r, fill);
        c.border(bx, y0, bw, bh, r, t.border, if is_picked { t.accent } else { edge });
        if is_picked && pick.is_some_and(|(lo, hi)| lo == hi) {
            app.ui.chats.pick_at.set(Some([bx, y0, bw, bh]));
        }
        if k < open.msgs.len() {
            push_clipped(hits, clip_top, clip_bot, bx, y0, bw, bh, Hit::ChatMsg(m.id.clone()));
        }
        let mut ty = y0 + 12.0;
        if let Some(n) = &who {
            let nm = fit(c, n, sf, bw - 24.0);
            c.text(bx + 12.0, ty + lh / 2.0 - 2.0, &nm, sf, hue(n));
            ty += who_h;
        }
        if let Some(key) = thumb {
            let iw2 = bw - 24.0;
            if !c.image(bx + 12.0, ty, iw2, img_h - 8.0, 4.0, key)
                && let Some(s) = small.filter(|s| *s != key)
            {
                c.image(bx + 12.0, ty, iw2, img_h - 8.0, 4.0, s);
            }
            if m.media {
                push_clipped(hits, clip_top, clip_bot, bx + 12.0, ty, iw2, img_h - 8.0, Hit::ChatMedia(m.id.clone()));
            }
            ty += img_h;
        } else if m.media && !m.deleted {
            push_clipped(hits, clip_top, clip_bot, bx, y0, bw, bh, Hit::ChatMedia(m.id.clone()));
        }
        let col = if m.deleted || m.status == 0 && m.mine && m.ts == 0 { t.muted } else { t.text };
        let links = if m.kind == "text" && !m.deleted { crate::chatmenu::links(&text) } else { Vec::new() };
        let selected = if k < open.msgs.len() { crate::chatsel::range_in(app, k, &text) } else { None };
        for &(s, e) in &lines {
            let ly = ty + lh / 2.0;
            // The selected part of this line, behind the text (a selected line break as a small block).
            if let Some((lo, hi)) = selected
                && lo <= e
                && hi > s
            {
                let (a, b) = (lo.max(s), hi.min(e));
                let x0 = bx + 12.0 + c.measure(&text[s..a], mf);
                let mut x1 = bx + 12.0 + c.measure(text[s..b].trim_end_matches(' '), mf);
                if hi > e {
                    x1 += 5.0;
                }
                let acc = t.accent;
                c.rect(x0, ly - lh / 2.0, (x1 - x0).max(0.0), lh, Rgba(acc.0, acc.1, acc.2, 90));
            }
            paint_line(c, t, bx + 12.0, ly, &text, (s, e), &links, mf, col);
            if k < open.msgs.len() && ly + lh / 2.0 > clip_top && ly - lh / 2.0 < clip_bot {
                rows.push(crate::chatsel::Row { id: m.id.clone(), x: bx + 12.0, y: ly, lh, s, e });
            }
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
    c.unclip();
    *app.ui.chats.msel.rows.borrow_mut() = rows;
    app.ui.chats.visible.set((vis_lo.min(vis_hi), vis_hi));
    if app.ui.chats.drop_over {
        let (ox, oy, ow, oh) = (x + 14.0, clip_top + 10.0, w - 28.0, clip_bot - clip_top - 20.0);
        let a = t.accent;
        c.rrect(ox, oy, ow, oh, 12.0, Rgba(t.surface.0, t.surface.1, t.surface.2, 225));
        c.border(ox, oy, ow, oh, 12.0, 2.0, a);
        let big = ui(t, t.fs_body + 2.0, true);
        let s1 = format!("Drop to send to {}", display_name(chat));
        let s2 = "files are attached · enter sends them";
        let (w1, w2) = (c.measure(&s1, big), c.measure(s2, sf));
        c.text(ox + (ow - w1) / 2.0, oy + oh / 2.0 - 10.0, &s1, big, t.text);
        c.text(ox + (ow - w2) / 2.0, oy + oh / 2.0 + 16.0, s2, sf, t.muted);
    }
    // Scrolling further up would only move the oldest message down.
    let sc = app.ui.chats.scroll;
    app.ui.chats.max_scroll.set(if oldest_drawn { (sc + (top - oldest_top)).max(0.0) } else { f32::INFINITY });
    // Older messages from the phone (scrolled to the top).
    let note = match open.phone {
        crate::whatsapp::Phone::Asking => Some(("asking your phone for older messages …", t.accent)),
        crate::whatsapp::Phone::Silent if by > top + 24.0 => Some(("no older messages from your phone", t.faint)),
        _ => None,
    };
    if let Some((s, col)) = note.filter(|_| !open.msgs.is_empty()) {
        let sw = c.measure(s, sf);
        let ny = (by - 6.0).max(top + 16.0);
        c.rrect(x + (w - sw) / 2.0 - 10.0, ny - 11.0, sw + 20.0, 22.0, 11.0, t.surface_2);
        c.text(x + (w - sw) / 2.0, ny, s, sf, col);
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
    // The emoji picker over the messages, above the ☺ button.
    if crate::chatemoji::is_open(app) {
        let (pw, ph) = crate::chatemoji::size();
        let bottom = iy - 8.0;
        crate::chatemoji::paint(c, t, app, bx0, bottom, hits);
        app.ui.chats.emoji_at.set([bx0, bottom - ph, pw, ph]);
    }
    // C1: the picked message's menu beside it (in the middle when it is off screen), the forward list.
    let pane = [x, clip_top, w, clip_bot];
    if app.ui.chats.menu.is_some() {
        let mid = [x + w / 2.0 - 1.0, (clip_top + clip_bot) / 2.0 - 1.0, 2.0, 2.0];
        let at = app.ui.chats.pick_at.get().unwrap_or(mid);
        crate::chatmenu::paint_menu(c, t, app, at, pane, hits);
    }
    crate::chatmenu::paint_forward(c, t, app, pane, hits);
}

/// One wrapped line of a bubble, its links (byte ranges of `text`) in the accent colour and underlined.
#[allow(clippy::too_many_arguments)]
fn paint_line(c: &mut Canvas, t: &Theme, x: f32, y: f32, text: &str, (s, e): (usize, usize), links: &[(usize, usize)], f: luneo_render::Font, col: Rgba) {
    let line = text[s..e].trim_end_matches(' ');
    let e = s + line.len();
    let mut at = s;
    let mut px = x;
    for &(ls, le) in links.iter().filter(|&&(ls, le)| ls < e && le > s) {
        let (a, b) = (ls.max(s), le.min(e));
        if a > at {
            px += c.text(px, y, &text[at..a], f, col);
        }
        let w = c.text(px, y, &text[a..b], f, t.accent);
        c.rect(px, y + f.size * 0.62, w, 1.0, t.accent);
        px += w;
        at = b;
    }
    if at < e {
        c.text(px, y, &text[at..e], f, col);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_words() {
        let d = "Hallo schöne Welt";
        // "ö" is two bytes: "Welt" starts at 14.
        assert_eq!(word_left(d, d.len()), 14);
        assert_eq!(word_left(d, 14), 6);
        assert_eq!(word_left(d, 3), 0);
        assert_eq!(word_right(d, 0), 5);
        assert_eq!(word_right(d, 5), 13);
        assert_eq!(prev_char(d, 11), 9);
        assert_eq!(next_char(d, 9), 11);
        assert_eq!(next_char(d, d.len()), d.len());
    }

    #[test]
    fn wrapping_splits_at_spaces_and_long_words() {
        let m = |t: &str| t.chars().count() as f32;
        assert_eq!(super::wrap_by("aaa bbb ccc", 7.0, m), vec![(0, 4), (4, 11)]);
        assert_eq!(super::wrap_by("abcdefghij", 4.0, m), vec![(0, 4), (4, 8), (8, 10)]);
        assert_eq!(super::wrap_by("ab\ncd", 9.0, m), vec![(0, 2), (3, 5)]);
        let long = "wort ".repeat(200);
        let spans = super::wrap_by(&long, 23.0, m);
        assert_eq!(spans.len(), 50);
        assert!(spans.iter().all(|&(s, e)| e - s <= 23));
    }

    #[test]
    fn words_for_double_click() {
        let d = "Hallo schöne Welt";
        assert_eq!(word_at(d, 8), (6, 13));
        assert_eq!(word_at(d, 6), (6, 13));
        assert_eq!(word_at(d, 0), (0, 5));
        assert_eq!(word_at(d, d.len()), (14, d.len()));
    }

    #[test]
    fn lines() {
        let l = [(0, 6), (6, 12), (13, 20)];
        assert_eq!(line_of(&l, 0), 0);
        assert_eq!(line_of(&l, 6), 1);
        assert_eq!(line_of(&l, 12), 1);
        assert_eq!(line_of(&l, 20), 2);
    }
}
