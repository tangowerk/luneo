//! What lies over the conversation: a message's menu (six quick reactions, Reply, React…, Forward…, Copy,
//! Delete), the forward list, the emoji grid, the media viewer (view.rs) and the key help.

use luneo_kit::emoji::{self, Emoji};
use luneo_kit::input::Input;
use luneo_kit::window::keyboard::{KeyEvent, Keysym};
use luneo_kit::{Cx, Pointer};
use luneo_render::theme::Theme;
use luneo_render::{Canvas, Rgba};
use serde_json::json;

use crate::media::File;
use crate::model::Msg;
use crate::view::View;
use crate::{Chats, Hit, centred, fit, icon, ui};

/// The quick reactions (WhatsApp's default row).
const QUICK: [&str; 6] = ["👍", "❤️", "😂", "😮", "😢", "🙏"];

pub enum Pop {
    Menu(Menu),
    Forward(Forward),
    Emoji(Box<Picker>),
    View(Box<View>),
    Help,
    /// The account: linking, unlinking (account.rs).
    Account,
}

/// What a click on one of them hits.
#[derive(Clone, PartialEq, Debug)]
pub enum PopHit {
    /// Beside it: closes it.
    Outside,
    /// On it, but on nothing.
    Panel,
    Quick(usize),
    More,
    Entry(usize),
    Row(usize),
    Send,
    Cell(usize),
    Prev,
    Next,
    Toggle,
    Seek,
    Outer,
    /// Link or Unlink.
    Account,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Entry {
    Reply,
    React,
    Forward,
    Copy,
    DeleteMe,
    DeleteAll,
    Cancel,
}

impl Entry {
    fn label(self) -> (&'static str, &'static str) {
        match self {
            Entry::Reply => ("Reply", "R"),
            Entry::React => ("React…", "E"),
            Entry::Forward => ("Forward…", "F"),
            Entry::Copy => ("Copy", "C"),
            Entry::DeleteMe => ("Delete for me", "Del"),
            Entry::DeleteAll => ("Delete for everyone", "Shift+Del"),
            Entry::Cancel => ("Cancel", "Esc"),
        }
    }
}

pub struct Menu {
    id: String,
    /// Where it opened: the pointer, or none for beside the bubble.
    at: Option<(f32, f32)>,
    entries: Vec<Entry>,
    sel: usize,
    /// The delete question instead of the full menu.
    confirm: bool,
    quick: bool,
}

pub struct Forward {
    id: String,
    q: Input,
    marked: Vec<String>,
    sel: usize,
    preview: String,
}

const COLS: usize = 10;
const ROWS: usize = 6;
const CELL: f32 = 40.0;
/// Recently used emoji shown before the rest.
const RECENT: usize = 20;

pub struct Picker {
    all: Vec<Emoji>,
    /// Lowercase search text of each emoji, and its names alone (a match there comes first).
    hay: Vec<String>,
    names: Vec<String>,
    q: Input,
    shown: Vec<usize>,
    recent: usize,
    sel: usize,
    top: usize,
    /// A reaction to this message instead of text.
    react: Option<String>,
}

/// Every word of the query starts a word of the text.
fn matches(hay: &str, q: &str) -> bool {
    q.split_whitespace().all(|w| hay.split(|c: char| !c.is_alphanumeric()).any(|h| h.starts_with(w)))
}

/// Emoji used in chats: the newest first.
fn recents_file() -> Option<std::path::PathBuf> {
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".local/state")))?;
    Some(base.join("luneo/chats-emoji.json"))
}

fn recents() -> Vec<String> {
    let Some(f) = recents_file() else { return Vec::new() };
    if let Some(v) = std::fs::read(&f).ok().and_then(|b| serde_json::from_slice(&b).ok()) {
        return v;
    }
    // The first time: the ones used in luneo's palette.
    let used = std::fs::read(f.with_file_name("frecency.json")).ok().and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok());
    let mut v: Vec<(u64, String)> = used
        .as_ref()
        .and_then(|u| u.as_object())
        .into_iter()
        .flatten()
        .filter_map(|(k, u)| Some((u["last"].as_u64()?, k.strip_prefix("emoji:")?.to_string())))
        .collect();
    v.sort_by(|a, b| b.cmp(a));
    v.into_iter().map(|x| x.1).take(RECENT).collect()
}

fn used(e: &str) {
    let mut v = recents();
    v.retain(|x| x != e);
    v.insert(0, e.to_string());
    v.truncate(RECENT);
    let Some(f) = recents_file() else { return };
    if let Some(d) = f.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let tmp = f.with_extension("json.tmp");
    if serde_json::to_vec(&v).is_ok_and(|b| std::fs::write(&tmp, b).is_ok()) {
        let _ = std::fs::rename(&tmp, &f);
    }
}

impl Picker {
    fn new(react: Option<String>) -> Picker {
        let all = emoji::load();
        let hay = all.iter().map(|e| format!("{} {} {} {} {}", e.name, e.keywords, e.name_de, e.words_de, e.words_en).to_lowercase()).collect();
        let names = all.iter().map(|e| format!("{} {}", e.name, e.name_de).to_lowercase()).collect();
        let mut p = Picker { all, hay, names, q: Input::new(1), shown: Vec::new(), recent: 0, sel: 0, top: 0, react };
        p.search();
        p
    }

    fn search(&mut self) {
        let q = self.q.text().trim().to_lowercase();
        self.shown = if q.is_empty() {
            recents().iter().filter_map(|e| self.all.iter().position(|x| x.emoji == *e)).collect()
        } else {
            Vec::new()
        };
        self.recent = self.shown.len();
        let mut found: Vec<usize> = (0..self.all.len()).filter(|&i| matches(&self.hay[i], &q)).collect();
        if !q.is_empty() {
            found.sort_by_key(|&i| {
                let e = &self.all[i];
                let starts = e.name.to_lowercase().starts_with(&q) || e.name_de.to_lowercase().starts_with(&q);
                if starts { 0 } else if matches(&self.names[i], &q) { 1 } else { 2 }
            });
        }
        self.shown.extend(found);
        self.sel = 0;
        self.top = 0;
    }

    fn step(&mut self, d: i64) {
        self.sel = (self.sel as i64 + d).clamp(0, (self.shown.len() as i64 - 1).max(0)) as usize;
        let row = self.sel / COLS;
        self.top = self.top.clamp((row + 1).saturating_sub(ROWS), row);
    }
}

fn forwardable(m: &Msg) -> bool {
    !m.deleted && !m.id.starts_with(crate::PENDING) && ((m.kind == "text" && !m.text.is_empty()) || m.media)
}

/// The chats a message can go to.
fn targets(a: &Chats, q: &str) -> Vec<(String, String)> {
    let q = q.trim().to_lowercase();
    a.chats
        .iter()
        .filter(|c| !c.archived || !q.is_empty())
        .map(|c| (c.id.clone(), if c.own { "You · notes to yourself".to_string() } else { c.name.clone() }))
        .filter(|(_, n)| q.is_empty() || n.to_lowercase().contains(&q))
        .collect()
}

impl Chats {
    pub fn msg(&self, id: &str) -> Option<&Msg> {
        self.msgs.iter().find(|m| m.id == id)
    }

    /// Opens the menu of a message (`confirm`: only the delete question).
    pub fn menu(&mut self, id: &str, at: Option<(f32, f32)>, confirm: bool) {
        let Some(m) = self.msg(id).filter(|m| !m.id.starts_with(crate::PENDING)) else { return };
        let mut e = Vec::new();
        let all = m.mine && !m.deleted;
        if confirm {
            e.extend(all.then_some(Entry::DeleteAll));
            e.extend([Entry::DeleteMe, Entry::Cancel]);
        } else {
            e.extend((!m.deleted).then_some([Entry::Reply, Entry::React]).into_iter().flatten());
            e.extend(forwardable(m).then_some(Entry::Forward));
            e.extend((!m.words().is_empty() || m.media).then_some(Entry::Copy));
            e.push(Entry::DeleteMe);
            e.extend(all.then_some(Entry::DeleteAll));
        }
        let quick = !m.deleted && !confirm;
        self.conv.mark = Some(id.to_string());
        self.pop = Some(Pop::Menu(Menu { id: id.into(), at, entries: e, sel: 0, confirm, quick }));
    }

    pub fn emoji(&mut self, react: Option<String>) {
        self.pop = Some(Pop::Emoji(Box::new(Picker::new(react))));
    }

    pub fn forward(&mut self, id: &str) {
        let Some(m) = self.msg(id).filter(|m| forwardable(m)) else { return };
        let who = if m.mine { "You" } else if m.sender.is_empty() { self.chat().map_or("", |c| c.title()) } else { &m.sender };
        let preview = format!("{who}: {}", m.line().replace('\n', " "));
        self.pop = Some(Pop::Forward(Forward { id: id.into(), q: Input::new(1), marked: Vec::new(), sel: 0, preview }));
    }

    /// The selected text, else the message: its words, a file as the file.
    pub fn copy_msg(&mut self, cx: &mut Cx<Self>, id: &str) {
        let Some(m) = self.msg(id).cloned() else { return };
        if let Some(File::Ready(p)) = self.media.file(id)
            && (m.picture() || m.kind == "document")
        {
            let mime = match p.extension().and_then(|e| e.to_str()) {
                Some("png") => Some("image/png"),
                Some("jpg" | "jpeg") => Some("image/jpeg"),
                _ => None,
            };
            return cx.copy_file(p.clone(), mime.filter(|_| m.kind != "video").map(String::from));
        }
        cx.copy_text(m.words());
    }

    /// The own reaction; the same emoji again takes it back.
    fn react(&mut self, id: &str, emoji: &str) {
        let e = if self.msg(id).is_some_and(|m| m.my_reaction == emoji) { "" } else { emoji };
        self.act("No reaction", json!({ "cmd": "react", "chat": self.open, "id": id, "emoji": e }));
    }

    /// Runs a command on a message; `what` starts the line that says it failed.
    fn act(&mut self, what: &'static str, v: serde_json::Value) {
        self.conv.mark = None;
        let sent = self.wa.ask(v, move |a, _, v| {
            if v["ok"] != true {
                a.note = Some(format!("{what}: {}", v["error"].as_str().unwrap_or("unknown error")));
            }
        });
        if !sent {
            self.note = Some(format!("{what}: WhatsApp isn't running"));
        }
    }

    fn run(&mut self, cx: &mut Cx<Self>, id: &str, e: Entry) {
        self.close_pop(cx);
        let chat = self.open.clone();
        match e {
            Entry::Reply => self.reply(id),
            Entry::React => self.emoji(Some(id.into())),
            Entry::Forward => self.forward(id),
            Entry::Copy => self.copy_msg(cx, id),
            Entry::DeleteMe => self.act("Not deleted", json!({ "cmd": "delete", "chat": chat, "id": id })),
            Entry::DeleteAll => self.act("Not deleted", json!({ "cmd": "revoke", "chat": chat, "id": id })),
            Entry::Cancel => {}
        }
    }

    fn send_forward(&mut self, cx: &mut Cx<Self>) {
        let Some(Pop::Forward(f)) = &self.pop else { return };
        let mut to = f.marked.clone();
        if to.is_empty()
            && let Some((id, _)) = targets(self, f.q.text()).get(f.sel)
        {
            to.push(id.clone());
        }
        let id = f.id.clone();
        if !to.is_empty() {
            self.close_pop(cx);
            self.act("Not forwarded", json!({ "cmd": "forward", "chat": self.open, "id": id, "to": to }));
        }
    }

    fn put_emoji(&mut self, cx: &mut Cx<Self>, i: usize) {
        let Some(Pop::Emoji(p)) = &self.pop else { return };
        let Some(e) = p.shown.get(i).map(|&k| p.all[k].emoji.clone()) else { return };
        used(&e);
        if let Some(id) = p.react.clone() {
            self.pop = None;
            self.react(&id, &e);
        } else {
            self.write.insert(&e);
            self.typed(cx);
        }
    }

    pub fn close_pop(&mut self, cx: &mut Cx<Self>) {
        if let Some(Pop::View(mut v)) = self.pop.take() {
            v.close(cx);
        }
    }

    /// Keys while something is open: all of them are its own.
    pub fn pop_key(&mut self, cx: &mut Cx<Self>, e: &KeyEvent) {
        let mods = cx.mods;
        let k = e.keysym;
        if k == Keysym::Escape {
            self.conv.mark = None;
            return self.close_pop(cx);
        }
        let typed = e.utf8.as_deref().unwrap_or("").to_lowercase();
        let n = match &self.pop {
            Some(Pop::Forward(f)) => targets(self, f.q.text()).len(),
            _ => 0,
        };
        match self.pop.as_mut() {
            Some(Pop::Menu(m)) => {
                let has = |e: Entry| m.entries.contains(&e).then_some(e);
                let len = m.entries.len();
                let act = match k {
                    Keysym::Down | Keysym::Tab => {
                        m.sel = (m.sel + 1) % len;
                        None
                    }
                    Keysym::Up | Keysym::ISO_Left_Tab => {
                        m.sel = (m.sel + len - 1) % len;
                        None
                    }
                    Keysym::Return | Keysym::KP_Enter => m.entries.get(m.sel).copied(),
                    Keysym::Delete if mods.shift => has(Entry::DeleteAll),
                    Keysym::Delete => has(Entry::DeleteMe),
                    _ if m.confirm => None,
                    _ if m.quick && matches!(typed.as_str(), "1" | "2" | "3" | "4" | "5" | "6") => {
                        let i = typed.as_bytes()[0] - b'1';
                        return self.pop_click(cx, PopHit::Quick(i as usize), 0.0);
                    }
                    _ => match typed.as_str() {
                        "r" => has(Entry::Reply),
                        "e" => has(Entry::React),
                        "f" => has(Entry::Forward),
                        "c" => has(Entry::Copy),
                        _ => None,
                    },
                };
                let id = m.id.clone();
                if let Some(e) = act {
                    self.run(cx, &id, e);
                }
            }
            Some(Pop::Forward(f)) => match k {
                Keysym::Down | Keysym::Tab => f.sel = (f.sel + 1).min(n.saturating_sub(1)),
                Keysym::Up | Keysym::ISO_Left_Tab => f.sel = f.sel.saturating_sub(1),
                Keysym::Return | Keysym::KP_Enter => self.send_forward(cx),
                Keysym::space => {
                    let i = f.sel;
                    self.pop_click(cx, PopHit::Row(i), 0.0);
                }
                _ => {
                    f.q.key(e, mods);
                    f.sel = 0;
                }
            },
            Some(Pop::Emoji(p)) => match k {
                Keysym::e | Keysym::E if mods.ctrl => self.pop = None,
                Keysym::Left => p.step(-1),
                Keysym::Right => p.step(1),
                Keysym::Up => p.step(-(COLS as i64)),
                Keysym::Down => p.step(COLS as i64),
                Keysym::Page_Up => p.step(-((COLS * ROWS) as i64)),
                Keysym::Page_Down => p.step((COLS * ROWS) as i64),
                Keysym::Return | Keysym::KP_Enter | Keysym::Tab => {
                    let i = p.sel;
                    self.put_emoji(cx, i);
                    self.pop = None;
                }
                _ => {
                    let old = p.q.text().to_string();
                    p.q.key(e, mods);
                    if p.q.text() != old {
                        p.search();
                    }
                }
            },
            Some(Pop::View(_)) => self.view_key(cx, k),
            Some(Pop::Help) => self.pop = None,
            Some(Pop::Account) => self.account_key(cx, k),
            None => {}
        }
    }

    pub fn pop_click(&mut self, cx: &mut Cx<Self>, h: PopHit, x: f32) {
        match (h, self.pop.as_mut()) {
            (PopHit::Panel, _) => {}
            (PopHit::Account, _) => self.account_press(cx),
            (PopHit::Outside, _) => {
                self.conv.mark = None;
                self.close_pop(cx);
            }
            (PopHit::Quick(i), Some(Pop::Menu(m))) => {
                let id = m.id.clone();
                self.pop = None;
                self.react(&id, QUICK[i]);
            }
            (PopHit::More, Some(Pop::Menu(m))) => {
                let id = m.id.clone();
                self.run(cx, &id, Entry::React);
            }
            (PopHit::Entry(i), Some(Pop::Menu(m))) => {
                if let Some(&e) = m.entries.get(i) {
                    let id = m.id.clone();
                    self.run(cx, &id, e);
                }
            }
            (PopHit::Row(i), Some(Pop::Forward(f))) => {
                let q = f.q.text().to_string();
                f.sel = i;
                if let Some((id, _)) = targets(self, &q).into_iter().nth(i)
                    && let Some(Pop::Forward(f)) = self.pop.as_mut()
                {
                    match f.marked.iter().position(|m| *m == id) {
                        Some(k) => drop(f.marked.remove(k)),
                        None => f.marked.push(id),
                    }
                }
            }
            (PopHit::Send, _) => self.send_forward(cx),
            (PopHit::Cell(i), Some(Pop::Emoji(p))) => {
                p.sel = i;
                self.put_emoji(cx, i);
            }
            (h, Some(Pop::View(_))) => self.view_click(cx, h, x),
            _ => {}
        }
    }

    /// Pointer events the open thing takes besides clicks.
    pub fn pop_pointer(&mut self, p: &Pointer) {
        if let (Pointer::Scroll { dy, .. }, Some(pop)) = (p, self.pop.as_mut()) {
            match pop {
                Pop::Emoji(p) => {
                    let max = p.shown.len().div_ceil(COLS).saturating_sub(ROWS);
                    p.top = if *dy > 0.0 { (p.top + 1).min(max) } else { p.top.saturating_sub(1) };
                }
                Pop::Forward(f) => f.sel = if *dy > 0.0 { f.sel + 1 } else { f.sel.saturating_sub(1) },
                Pop::View(v) => v.scroll(*dy),
                _ => {}
            }
        }
        if let Some(Pop::Forward(f)) = &self.pop {
            let max = targets(self, f.q.text()).len().saturating_sub(1);
            if let Some(Pop::Forward(f)) = self.pop.as_mut() {
                f.sel = f.sel.min(max);
            }
        }
    }
}

const ROW: f32 = 34.0;

pub fn panel(c: &mut Canvas, t: &Theme, r: [f32; 4]) {
    let [x, y, w, h] = r;
    c.rrect(x - 1.0, y + 5.0, w + 2.0, h, 14.0, Rgba(0, 0, 0, 110));
    c.rrect(x, y, w, h, 12.0, t.surface_2);
    c.border(x, y, w, h, 12.0, 1.0, t.line_strong);
}

/// Paints what is open; `area`: the conversation, `input`: the input box's top.
pub fn paint(a: &mut Chats, cx: &mut Cx<Chats>, c: &mut Canvas, t: &Theme, area: [f32; 4], input: f32) {
    let Some(mut pop) = a.pop.take() else { return };
    let (w, h) = cx.size();
    // Everything below is covered.
    a.hits.push([0.0, 0.0, w, h], Hit::Pop(PopHit::Outside));
    match &mut pop {
        Pop::Menu(m) => menu(a, c, t, m, area, h),
        Pop::Forward(f) => forward(a, cx, c, t, f, [w, h]),
        Pop::Emoji(p) => picker(a, cx, c, t, p, area, input),
        Pop::View(v) => crate::view::paint(a, cx, c, t, v, [w, h]),
        Pop::Help => help(a, c, t, [w, h]),
        Pop::Account => crate::account::paint(a, cx, c, t, [w, h]),
    }
    // Nothing painted here can have replaced it.
    a.pop = Some(pop);
}

fn menu(a: &mut Chats, c: &mut Canvas, t: &Theme, m: &Menu, area: [f32; 4], wh: f32) {
    let head = if m.quick { 54.0 } else if m.confirm { ROW } else { 0.0 };
    let (w, h) = (272.0, head + m.entries.len() as f32 * ROW + 12.0);
    let bub = a.conv.place(&m.id).unwrap_or([area[0] + 40.0, area[1] + 60.0, 0.0, 0.0]);
    let mine = a.msg(&m.id).is_some_and(|x| x.mine);
    let (x, y) = m.at.unwrap_or((if mine { bub[0] - w - 8.0 } else { bub[0] + bub[2] + 8.0 }, bub[1]));
    let x = x.clamp(area[0] + 8.0, (area[0] + area[2] - w - 8.0).max(area[0] + 8.0));
    let y = y.clamp(8.0, (wh - h - 8.0).max(8.0));
    panel(c, t, [x, y, w, h]);
    a.hits.push([x, y, w, h], Hit::Pop(PopHit::Panel));
    let bf = ui(t, t.fs_body, false);
    let sf = ui(t, t.fs_small, false);
    let mut ry = y + 6.0;
    if m.confirm {
        c.text(x + 16.0, ry + ROW / 2.0, "Delete this message?", bf, t.muted);
    } else if m.quick {
        let own = a.msg(&m.id).map(|x| x.my_reaction.clone()).unwrap_or_default();
        let cw = (w - 12.0) / 7.0;
        for (i, e) in QUICK.iter().enumerate() {
            let ex = x + 6.0 + i as f32 * cw;
            let hit = Hit::Pop(PopHit::Quick(i));
            if **e == own || a.hover.as_ref() == Some(&hit) {
                c.rrect(ex, ry + 3.0, cw, 38.0, 10.0, t.surface_hi);
            }
            centred(c, ex + cw / 2.0, ry + 22.0, e, ui(t, 21.0, false), t.text);
            a.hits.push([ex, ry, cw, 44.0], hit);
        }
        let ex = x + 6.0 + 6.0 * cw;
        centred(c, ex + cw / 2.0, ry + 22.0, "\u{f0415}", icon(18.0), t.muted);
        a.hits.push([ex, ry, cw, 44.0], Hit::Pop(PopHit::More));
        c.rect(x + 12.0, ry + 47.0, w - 24.0, 1.0, t.line);
    }
    ry += head;
    for (i, e) in m.entries.iter().enumerate() {
        let hit = Hit::Pop(PopHit::Entry(i));
        if i == m.sel || a.hover.as_ref() == Some(&hit) {
            c.rrect(x + 6.0, ry, w - 12.0, ROW, 8.0, t.surface_hi);
        }
        let (label, key) = e.label();
        let warn = matches!(e, Entry::DeleteMe | Entry::DeleteAll);
        c.text(x + 16.0, ry + ROW / 2.0, label, bf, if warn { t.warn } else { t.text });
        let kw = c.measure(key, sf);
        c.text(x + w - 16.0 - kw, ry + ROW / 2.0, key, sf, t.faint);
        a.hits.push([x + 6.0, ry, w - 12.0, ROW], hit);
        ry += ROW;
    }
}

fn forward(a: &mut Chats, cx: &mut Cx<Chats>, c: &mut Canvas, t: &Theme, f: &mut Forward, win: [f32; 2]) {
    c.rect(0.0, 0.0, win[0], win[1], Rgba(0, 0, 0, 150));
    let list = targets(a, f.q.text());
    let w = (win[0] - 40.0).min(460.0);
    let rows = list.len().clamp(4, 9).min(((win[1] - 220.0) / 40.0).max(2.0) as usize);
    let h = 60.0 + rows as f32 * 40.0 + 96.0;
    let (x, y) = ((win[0] - w) / 2.0, ((win[1] - h) / 2.0).max(10.0));
    panel(c, t, [x, y, w, h]);
    a.hits.push([x, y, w, h], Hit::Pop(PopHit::Panel));
    let bf = ui(t, t.fs_body, false);
    let sf = ui(t, t.fs_small, false);
    c.rrect(x + 12.0, y + 12.0, w - 24.0, 36.0, 10.0, t.surface);
    c.text(x + 24.0, y + 30.0, "\u{f002}", icon(14.0), t.muted);
    f.q.paint(c, t, bf, x + 48.0, y + 30.0 - bf.size * 0.7, w - 72.0, cx.focused, "Forward to …", t.text);
    let top = f.sel.saturating_sub(rows - 1);
    let mut ry = y + 56.0;
    if list.is_empty() {
        c.text(x + 24.0, ry + 20.0, "No chat found", bf, t.muted);
    }
    for (i, (id, name)) in list.iter().enumerate().skip(top).take(rows) {
        let hit = Hit::Pop(PopHit::Row(i));
        if i == f.sel || a.hover.as_ref() == Some(&hit) {
            c.rrect(x + 8.0, ry, w - 16.0, 40.0, 9.0, t.surface_hi);
        }
        if let Some(ch) = a.chats.iter().find(|x| x.id == *id) {
            crate::avatar(c, t, x + 16.0, ry + 6.0, 28.0, ch);
        }
        let name = fit(c, name, bf, w - 110.0);
        c.text(x + 56.0, ry + 20.0, &name, bf, t.text);
        let on = f.marked.contains(id);
        let bx = x + w - 40.0;
        c.rrect(bx, ry + 11.0, 18.0, 18.0, 5.0, if on { t.accent } else { t.surface });
        if on {
            centred(c, bx + 9.0, ry + 20.0, "\u{f012c}", icon(13.0), t.on_accent);
        } else {
            c.border(bx, ry + 11.0, 18.0, 18.0, 5.0, 1.0, t.line_strong);
        }
        a.hits.push([x + 8.0, ry, w - 16.0, 40.0], hit);
        ry += 40.0;
    }
    let py = y + h - 88.0;
    c.rect(x + 12.0, py - 4.0, w - 24.0, 1.0, t.line);
    let p = fit(c, &f.preview, sf, w - 40.0);
    c.text(x + 20.0, py + 14.0, &p, sf, t.muted);
    c.text(x + 20.0, y + h - 30.0, "Space marks several", sf, t.faint);
    let n = if f.marked.is_empty() { usize::from(!list.is_empty()) } else { f.marked.len() };
    let label = if n > 1 { format!("Send to {n}") } else { "Send".into() };
    let lw = c.measure(&label, bf) + 32.0;
    c.rrect(x + w - lw - 16.0, y + h - 48.0, lw, 34.0, 10.0, if n > 0 { t.accent } else { t.surface_hi });
    c.text(x + w - lw, y + h - 31.0, &label, bf, t.on_accent);
    a.hits.push([x + w - lw - 16.0, y + h - 48.0, lw, 34.0], Hit::Pop(PopHit::Send));
}

fn picker(a: &mut Chats, cx: &mut Cx<Chats>, c: &mut Canvas, t: &Theme, p: &mut Picker, area: [f32; 4], input: f32) {
    let (w, h) = (COLS as f32 * CELL + 16.0, 52.0 + ROWS as f32 * CELL + 30.0);
    let right = a.conv.column.0 + a.conv.column.1;
    let x = (right - w).max(area[0] + 4.0);
    let y = (input - h - 6.0).max(4.0);
    panel(c, t, [x, y, w, h]);
    a.hits.push([x, y, w, h], Hit::Pop(PopHit::Panel));
    let bf = ui(t, t.fs_body, false);
    let sf = ui(t, t.fs_small, false);
    c.rrect(x + 10.0, y + 10.0, w - 20.0, 34.0, 9.0, t.surface);
    let hint = if p.react.is_some() { "React with …" } else { "Search emoji" };
    p.q.paint(c, t, bf, x + 22.0, y + 27.0 - bf.size * 0.7, w - 44.0, cx.focused, hint, t.text);
    let gy = y + 50.0;
    if p.shown.is_empty() {
        c.text(x + 22.0, gy + CELL / 2.0, "Nothing found", bf, t.muted);
    }
    for (n, &i) in p.shown.iter().enumerate().skip(p.top * COLS).take(COLS * ROWS) {
        let ex = x + 8.0 + (n % COLS) as f32 * CELL;
        let ey = gy + (n / COLS - p.top) as f32 * CELL;
        let hit = Hit::Pop(PopHit::Cell(n));
        if n == p.sel || a.hover.as_ref() == Some(&hit) {
            c.rrect(ex, ey, CELL, CELL, 9.0, t.surface_hi);
        }
        centred(c, ex + CELL / 2.0, ey + CELL / 2.0, &p.all[i].emoji, ui(t, 23.0, false), t.text);
        a.hits.push([ex, ey, CELL, CELL], hit);
    }
    let over = match &a.hover {
        Some(Hit::Pop(PopHit::Cell(n))) => *n,
        _ => p.sel,
    };
    if let Some(e) = p.shown.get(over).map(|&i| &p.all[i]) {
        let name = if emoji::german_query(p.q.text(), &e.words_de, &e.words_en) { &e.name_de } else { &e.name };
        let name = fit(c, name, sf, w - 120.0);
        c.text(x + 16.0, y + h - 16.0, &name, sf, t.muted);
    }
    if over < p.recent {
        let s = "recently used";
        let sw = c.measure(s, sf);
        c.text(x + w - 16.0 - sw, y + h - 16.0, s, sf, t.faint);
    }
}

const KEYS: [(&str, &str); 15] = [
    ("Enter / Shift+Enter", "send / new line"),
    ("Tab", "suggest a reply"),
    ("Ctrl+E", "emoji"),
    ("Ctrl+U, paste, drop", "attach files or pictures"),
    ("Ctrl+R", "record a voice message"),
    ("↑ in an empty input", "pick a message (↑ ↓)"),
    ("Enter / Space on it", "menu / open or play"),
    ("Delete on it", "delete …"),
    ("Right click", "reply, react, forward, copy, delete"),
    ("Ctrl+F", "search chats and messages"),
    ("Alt+↑ / ↓", "previous / next chat"),
    ("Ctrl+O", "newest picture or video"),
    ("PgUp / PgDn", "scroll"),
    ("Ctrl+,", "account: link or unlink"),
    ("Esc", "back"),
];

fn help(a: &mut Chats, c: &mut Canvas, t: &Theme, win: [f32; 2]) {
    c.rect(0.0, 0.0, win[0], win[1], Rgba(0, 0, 0, 150));
    let w = (win[0] - 24.0).min(520.0);
    let h = KEYS.len() as f32 * 28.0 + 32.0;
    let (x, y) = ((win[0] - w) / 2.0, ((win[1] - h) / 2.0).max(8.0));
    panel(c, t, [x, y, w, h]);
    a.hits.push([x, y, w, h], Hit::Pop(PopHit::Panel));
    let f = ui(t, t.fs_body, false);
    for (i, (k, s)) in KEYS.iter().enumerate() {
        let ry = y + 16.0 + (i as f32 + 0.5) * 28.0;
        c.text(x + 22.0, ry, k, f, t.accent);
        let s = fit(c, s, f, w - 230.0);
        c.text(x + 206.0, ry, &s, f, t.text);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn words_match_at_their_start() {
        let hay = "thumbs up hand ok daumen hoch";
        assert!(super::matches(hay, "thu") && super::matches(hay, "daum ho") && super::matches(hay, ""));
        assert!(!super::matches(hay, "umbs"));
    }
}
