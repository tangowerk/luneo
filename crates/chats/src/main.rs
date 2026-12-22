//! luneo-chats: the user's chats in their own window. Messages come from luneo-wa (link.rs), which holds the
//! WhatsApp connection and keeps running without this window.
//!
//! `luneo-chats [--theme T] [--override K=V]… [--scale120 N]` · `--snapshot FILE WxH [CHAT-NAME]` writes one
//! frame as PAM, for checks without a screen.

mod conv;
mod link;
mod list;
mod media;
mod model;

use std::collections::HashMap;

use luneo_kit::input::{Edit, Input};
use luneo_kit::window::Shape;
use luneo_kit::window::keyboard::{KeyEvent, Keysym};
use luneo_kit::{Cx, Hits, Options, Paste, Pointer, ThemeArgs};
use luneo_render::theme::{ICON_FONT, Theme};
use luneo_render::{Canvas, Font, Rgba};
use serde_json::{Value, json};

use crate::model::{Chat, Found, Msg};

pub const APP_ID: &str = "luneo-chats";
/// Below this window width the list and the chat take turns.
const NARROW: f32 = 700.0;
pub const LIST_W: f32 = 320.0;
/// Messages per page.
const PAGE: u32 = 60;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Focus {
    Find,
    Write,
}

/// What a click hits.
#[derive(Clone, PartialEq, Debug)]
pub enum Hit {
    Find,
    ClearFind,
    Chat(String),
    Found(usize),
    Back,
    Bubble(String),
    Play(String),
    Wave(String),
    Link(String),
    Input,
    Send,
    Newest,
}

#[derive(Default, Clone, Debug)]
pub struct Draft {
    pub text: String,
    pub ai: bool,
}

pub struct Chats {
    pub wa: link::Wa,
    /// luneo-wa's `status` state; empty until the first one.
    pub state: String,
    pub chats: Vec<Chat>,
    /// The chat on screen.
    pub open: String,
    pub msgs: Vec<Msg>,
    /// No older messages are stored; more were asked from the phone.
    pub all: bool,
    pub older: bool,
    pub drafts: HashMap<String, Draft>,
    pub find: Input,
    pub hits_q: String,
    pub found: Vec<Found>,
    pub write: Input,
    pub focus: Focus,
    /// Narrow windows: the list is on screen, not the chat.
    pub listing: bool,
    pub conv: conv::Conv,
    pub list: list::List,
    pub media: media::Media,
    pub hits: Hits<Hit>,
    pub hover: Option<Hit>,
    pub press: Option<(f32, f32, Hit)>,
    /// A line above the input: what went wrong.
    pub note: Option<String>,
    /// `--snapshot`: the chat to open by name.
    want: Option<String>,
    save: bool,
}

impl Chats {
    fn new(want: Option<String>) -> Chats {
        Chats {
            wa: link::Wa::default(),
            state: String::new(),
            chats: Vec::new(),
            open: String::new(),
            msgs: Vec::new(),
            all: false,
            older: false,
            drafts: HashMap::new(),
            find: Input::new(1),
            hits_q: String::new(),
            found: Vec::new(),
            write: Input::new(8),
            focus: Focus::Write,
            listing: true,
            conv: conv::Conv::default(),
            list: list::List::default(),
            media: media::Media::default(),
            hits: Hits::default(),
            hover: None,
            press: None,
            note: None,
            want,
            save: false,
        }
    }

    pub fn chat(&self) -> Option<&Chat> {
        self.chats.iter().find(|c| c.id == self.open)
    }

    pub fn narrow(&self, cx: &Cx<Self>) -> bool {
        cx.size().0 < NARROW
    }

    /// Whether the open chat is what the user sees right now.
    fn seen(&self, cx: &Cx<Self>) -> bool {
        !self.open.is_empty() && !(self.narrow(cx) && self.listing)
    }

    // ---- luneo-wa

    fn connected(&mut self, cx: &mut Cx<Self>) {
        self.load_chats();
        self.wa.ask(json!({ "cmd": "drafts" }), |a, _, v| {
            for d in v["drafts"].as_array().into_iter().flatten() {
                let draft = Draft { text: d["text"].as_str().unwrap_or("").into(), ai: d["ai"] == true };
                a.drafts.insert(d["chat"].as_str().unwrap_or("").into(), draft);
            }
            // Typed before the drafts were there: kept.
            if a.write.text().is_empty() {
                a.show_draft();
            }
        });
        if !self.open.is_empty() {
            let id = self.open.clone();
            self.load(cx, &id);
        }
    }

    fn lost(&mut self, _: &mut Cx<Self>) {
        self.state.clear();
        self.older = false;
        self.media.lost();
    }

    fn load_chats(&mut self) {
        self.wa.ask(json!({ "cmd": "chats", "limit": 1000 }), |a, cx, v| {
            let Ok(c) = serde_json::from_value(v["chats"].clone()) else { return };
            a.chats = c;
            if let Some(n) = a.want.take() {
                if let Some(id) = a.chats.iter().find(|c| c.name == n).map(|c| c.id.clone()) {
                    a.go(cx, &id);
                }
            }
            if a.open.is_empty()
                && let Some(id) = a.chats.iter().find(|c| !c.archived).map(|c| c.id.clone())
            {
                // Shown, not entered: it stays unread until the user is in it.
                a.open_chat(cx, &id);
            }
        });
    }

    fn event(&mut self, cx: &mut Cx<Self>, v: Value) {
        let msg = || serde_json::from_value::<Msg>(v["msg"].clone()).ok();
        match v["ev"].as_str().unwrap_or("") {
            "hello" => {
                if let Some(id) = v["show"].as_str() {
                    self.go(cx, id);
                }
            }
            "show" => {
                if let Some(id) = v["chat"].as_str() {
                    self.go(cx, id);
                }
            }
            "status" => {
                let s = v["state"].as_str().unwrap_or("").to_string();
                if s == "unlinked" && self.state != s {
                    self.chats.clear();
                    self.msgs.clear();
                    self.open.clear();
                    self.drafts.clear();
                    self.write.set("");
                }
                self.state = s;
            }
            "chats_changed" => {
                self.load_chats();
                if !self.open.is_empty() {
                    let id = self.open.clone();
                    self.load(cx, &id);
                }
            }
            "chat" => {
                let Ok(c) = serde_json::from_value::<Chat>(v["chat"].clone()) else { return };
                self.chats.retain(|x| x.id != c.id);
                let key = |c: &Chat| (!c.pinned, -c.last_ts);
                let at = self.chats.partition_point(|x| key(x) <= key(&c));
                self.chats.insert(at, c);
            }
            "msg" => {
                let Some(m) = msg() else { return };
                if m.chat != self.open {
                    return;
                }
                let mine = m.mine;
                self.put(m);
                if mine {
                    self.conv.to_newest();
                } else if cx.focused && self.seen(cx) {
                    self.read();
                }
            }
            "msg_changed" => {
                if let Some(m) = msg()
                    && let Some(x) = self.msgs.iter_mut().find(|x| x.id == m.id && x.chat == m.chat)
                {
                    *x = m;
                    self.conv.changed();
                }
            }
            "deleted" => {
                let id = v["id"].as_str().unwrap_or("");
                if v["chat"] == self.open.as_str() {
                    self.msgs.retain(|m| m.id != id);
                    self.conv.changed();
                }
            }
            "receipt" | "changed" => {
                if v["chat"] != self.open.as_str() {
                    return;
                }
                if let Some(st) = v["status"].as_u64() {
                    let ids: Vec<&str> = v["ids"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
                    for m in self.msgs.iter_mut().filter(|m| m.mine && ids.contains(&m.id.as_str())) {
                        m.status = m.status.max(st as u8);
                    }
                    self.conv.changed();
                } else {
                    let id = self.open.clone();
                    self.load(cx, &id);
                }
            }
            "older" => {
                if v["chat"] == self.open.as_str() {
                    self.older = false;
                    self.all = v["count"].as_u64().unwrap_or(0) == 0;
                    if !self.all {
                        self.page(cx);
                    }
                }
            }
            "draft" => {
                let chat = v["chat"].as_str().unwrap_or("").to_string();
                let d = Draft { text: v["text"].as_str().unwrap_or("").into(), ai: v["ai"] == true };
                // The own ones come back too; what is on screen is newer.
                if chat == self.open && (!d.ai || !self.write.text().is_empty()) {
                    return;
                }
                self.drafts.insert(chat.clone(), d);
                if chat == self.open {
                    self.show_draft();
                }
            }
            _ => {}
        }
    }

    fn put(&mut self, m: Msg) {
        self.msgs.retain(|x| x.id != m.id);
        let at = self.msgs.partition_point(|x| (x.ts, &x.id) <= (m.ts, &m.id));
        self.msgs.insert(at, m);
        self.conv.changed();
    }

    // ---- chats

    /// Goes to a chat as the user: it is read now.
    pub fn go(&mut self, cx: &mut Cx<Self>, id: &str) {
        self.open_chat(cx, id);
        self.listing = false;
        self.focus = Focus::Write;
        self.read();
        self.tell_viewing(cx);
    }

    fn open_chat(&mut self, cx: &mut Cx<Self>, id: &str) {
        if self.open == id {
            return;
        }
        self.keep_draft();
        self.open = id.to_string();
        self.msgs.clear();
        self.all = false;
        self.older = false;
        self.note = None;
        self.conv = conv::Conv::default();
        self.media.stop(cx);
        self.show_draft();
        self.load(cx, id);
        let t = self.chat().map(|c| format!("{} – Chats", c.title())).unwrap_or_else(|| "Chats".into());
        cx.set_title(&t);
    }

    /// The newest messages (as many as are shown already).
    fn load(&mut self, _: &mut Cx<Self>, id: &str) {
        let id = id.to_string();
        let limit = (self.msgs.len() as u32).max(PAGE);
        self.wa.ask(json!({ "cmd": "open", "chat": id, "limit": limit }), move |a, _, v| {
            if a.open == id
                && let Ok(m) = serde_json::from_value::<Vec<Msg>>(v["messages"].clone())
            {
                a.all = (m.len() as u32) < limit && a.all;
                a.msgs = m;
                a.conv.changed();
            }
        });
    }

    /// The next older page: from the store, then from the phone.
    pub fn page(&mut self, _: &mut Cx<Self>) {
        let Some(first) = self.msgs.first().cloned() else { return };
        if self.older || self.all {
            return;
        }
        self.older = true;
        let chat = self.open.clone();
        let ask = json!({ "cmd": "open", "chat": chat, "limit": PAGE, "before": first.ts, "before_id": first.id });
        self.wa.ask(ask, move |a, _, v| {
            if a.open != chat {
                return;
            }
            let m = serde_json::from_value::<Vec<Msg>>(v["messages"].clone()).unwrap_or_default();
            if m.is_empty() {
                // Nothing older stored: the phone may have some (answered by `older`).
                a.wa.ask(json!({ "cmd": "history", "chat": chat }), |a, _, v| {
                    if v["ok"] != true {
                        a.older = false;
                        a.all = true;
                    }
                });
                return;
            }
            a.older = false;
            a.msgs.splice(0..0, m);
            a.conv.changed();
        });
    }

    /// Everything in the open chat is read.
    fn read(&mut self) {
        if self.chat().is_some_and(|c| c.unread > 0) {
            let id = self.open.clone();
            if let Some(c) = self.chats.iter_mut().find(|c| c.id == id) {
                c.unread = 0;
            }
            self.wa.tell(json!({ "cmd": "read", "chat": id }));
        }
    }

    /// Tells luneo-wa which chat is in front of the user (no notifications for it).
    fn tell_viewing(&mut self, cx: &Cx<Self>) {
        let chat = (cx.focused && self.seen(cx)).then(|| self.open.clone());
        self.wa.tell(json!({ "cmd": "viewing", "chat": chat }));
    }

    // ---- writing

    fn show_draft(&mut self) {
        let t = self.drafts.get(&self.open).map(|d| d.text.clone()).unwrap_or_default();
        self.write.set(&t);
    }

    /// Hands what is typed to luneo-wa, where it outlives the window.
    fn keep_draft(&mut self) {
        let text = self.write.text().to_string();
        let old = self.drafts.get(&self.open).map_or("", |d| d.text.as_str());
        if self.open.is_empty() || text == old {
            return;
        }
        self.wa.tell(json!({ "cmd": "draft", "chat": self.open, "text": text }));
        self.drafts.insert(self.open.clone(), Draft { text, ai: false });
    }

    /// Saved a moment after the last key, not on every one.
    fn typed(&mut self, cx: &mut Cx<Self>) {
        self.note = None;
        if !std::mem::replace(&mut self.save, true) {
            cx.after(std::time::Duration::from_millis(800), |a: &mut Chats, _| {
                a.save = false;
                a.keep_draft();
            });
        }
    }

    pub fn send(&mut self, _: &mut Cx<Self>) {
        let text = self.write.text().trim().to_string();
        if text.is_empty() || self.open.is_empty() {
            return;
        }
        let chat = self.open.clone();
        let back = text.clone();
        let c2 = chat.clone();
        let sent = self.wa.ask(json!({ "cmd": "send", "chat": chat, "text": text }), move |a, _, v| {
            if v["ok"] == true {
                return;
            }
            // Not lost: back into the input when that is free, else into the chat's draft.
            let e = v["error"].as_str().unwrap_or("unknown error");
            a.note = Some(format!("Not sent: {e}"));
            if a.open == c2 && a.write.text().is_empty() {
                a.write.set(&back);
            } else {
                a.wa.tell(json!({ "cmd": "draft", "chat": c2, "text": back, "if_empty": true }));
            }
        });
        if !sent {
            self.note = Some("Not sent: WhatsApp isn't running".into());
            return;
        }
        self.write.set("");
        self.keep_draft();
        self.note = None;
        self.read();
        self.conv.to_newest();
    }

    // ---- search

    fn search(&mut self) {
        let q = self.find.text().trim().to_string();
        if q == self.hits_q {
            return;
        }
        self.hits_q = q.clone();
        self.list.top();
        if q.chars().count() < 2 {
            self.found.clear();
            return;
        }
        self.wa.ask(json!({ "cmd": "search", "q": q, "limit": 60 }), move |a, _, v| {
            if a.hits_q == q {
                a.found = serde_json::from_value(v["hits"].clone()).unwrap_or_default();
                a.list.clamp(list::rows(a).len());
            }
        });
    }

    pub fn clear_find(&mut self) {
        self.find.set("");
        self.search();
        self.focus = Focus::Write;
    }

    /// Opens a chat at a message, also one older than what is loaded.
    pub fn jump(&mut self, cx: &mut Cx<Self>, chat: &str, id: &str) {
        self.go(cx, chat);
        self.conv.aim(id);
        if self.msgs.iter().any(|m| m.id == id) {
            return;
        }
        let (chat, id) = (chat.to_string(), id.to_string());
        self.wa.ask(json!({ "cmd": "around", "chat": chat, "id": id }), move |a, _, v| {
            if a.open == chat
                && v["ok"] == true
                && let Ok(m) = serde_json::from_value::<Vec<Msg>>(v["messages"].clone())
            {
                a.all = false;
                a.msgs = m;
                a.conv.changed();
                a.conv.aim(&id);
            }
        });
    }

    // ---- input

    fn click(&mut self, cx: &mut Cx<Self>, h: Hit, x: f32) {
        match h {
            Hit::Find => self.focus = Focus::Find,
            Hit::ClearFind => self.clear_find(),
            Hit::Chat(id) => self.go(cx, &id),
            Hit::Found(i) => {
                if let Some(f) = self.found.get(i).cloned() {
                    self.jump(cx, &f.chat, &f.id);
                }
            }
            Hit::Back => {
                self.listing = true;
                self.keep_draft();
                self.tell_viewing(cx);
            }
            Hit::Play(id) => self.play(cx, &id),
            Hit::Wave(id) => self.seek(cx, &id, x),
            Hit::Link(url) => {
                if let Some(u) = model::web_url(&url)
                    && let Err(e) = luneo_proto::spawn::command("xdg-open").arg(u).spawn()
                {
                    self.note = Some(format!("Can't open the link: {e}"));
                }
            }
            Hit::Bubble(_) | Hit::Input => {}
            Hit::Send => self.send(cx),
            Hit::Newest => self.conv.to_newest(),
        }
    }

    fn field(&mut self) -> &mut Input {
        if self.focus == Focus::Find { &mut self.find } else { &mut self.write }
    }

    fn edited(&mut self, cx: &mut Cx<Self>, e: Edit) {
        let changed = matches!(e, Edit::Changed | Edit::Cut(_));
        match e {
            Edit::Copy(s) | Edit::Cut(s) => cx.copy_text(s),
            Edit::Paste => cx.paste(),
            _ => {}
        }
        if changed {
            if self.focus == Focus::Find { self.search() } else { self.typed(cx) }
        }
    }
}

impl luneo_kit::App for Chats {
    fn prepare(&mut self, cx: &mut Cx<Self>) {
        self.media.upload(cx);
    }

    fn paint(&mut self, cx: &mut Cx<Self>, c: &mut Canvas, w: f32, h: f32) {
        let t = cx.theme;
        self.hits = Hits::default();
        c.rect(0.0, 0.0, w, h, t.surface);
        let narrow = self.narrow(cx);
        if !narrow || self.listing {
            list::paint(self, cx, c, &t, if narrow { w } else { LIST_W }, h);
        }
        if !narrow {
            conv::paint(self, cx, c, &t, [LIST_W, 0.0, w - LIST_W, h], false);
        } else if !self.listing {
            conv::paint(self, cx, c, &t, [0.0, 0.0, w, h], true);
        }
    }

    fn key(&mut self, cx: &mut Cx<Self>, e: &KeyEvent, _: bool) {
        cx.redraw();
        let m = cx.mods;
        match e.keysym {
            Keysym::f | Keysym::k if m.ctrl => {
                self.focus = Focus::Find;
                self.find.field.select_all();
                if self.narrow(cx) {
                    self.listing = true;
                }
                return;
            }
            Keysym::Escape => {
                if self.focus == Focus::Find || !self.find.text().is_empty() {
                    self.clear_find();
                } else if self.media.playing() {
                    self.media.stop(cx);
                } else if self.narrow(cx) && !self.listing {
                    self.click(cx, Hit::Back, 0.0);
                }
                return;
            }
            Keysym::Up | Keysym::Down if m.alt || self.focus == Focus::Find => {
                self.list.step(e.keysym == Keysym::Down);
                let rows = list::rows(self);
                self.list.clamp(rows.len());
                if self.focus != Focus::Find {
                    // Alt+↑/↓: straight to the neighbouring chat.
                    let ids: Vec<&String> = rows.iter().filter_map(|r| if let Hit::Chat(id) = r { Some(id) } else { None }).collect();
                    let i = ids.iter().position(|id| **id == self.open).unwrap_or(0);
                    let j = if e.keysym == Keysym::Down { (i + 1).min(ids.len().saturating_sub(1)) } else { i.saturating_sub(1) };
                    if let Some(id) = ids.get(j).map(|s| s.to_string()) {
                        self.go(cx, &id);
                    }
                }
                return;
            }
            Keysym::Return | Keysym::KP_Enter if !m.shift => {
                if self.focus == Focus::Find {
                    if let Some(h) = list::rows(self).get(self.list.sel).cloned() {
                        self.click(cx, h, 0.0);
                    }
                } else {
                    self.send(cx);
                }
                return;
            }
            Keysym::Page_Up => return self.conv.scroll(cx.size().1 * 0.8),
            Keysym::Page_Down => return self.conv.scroll(-cx.size().1 * 0.8),
            Keysym::End if m.ctrl && self.write.text().is_empty() => return self.conv.to_newest(),
            Keysym::c if m.ctrl && self.write.field.sel().is_none() => {
                if let Some(s) = conv::selected(self) {
                    cx.copy_text(s);
                    return;
                }
            }
            _ => {}
        }
        let mods = cx.mods;
        let r = self.field().key(e, mods);
        self.edited(cx, r);
    }

    fn pointer(&mut self, cx: &mut Cx<Self>, x: f32, y: f32, p: Pointer) {
        match p {
            Pointer::Move => {
                if let Some((px, py, h)) = self.press.clone() {
                    match h {
                        Hit::Input => self.write.drag(x, y),
                        Hit::Find => self.find.drag(x, y),
                        Hit::Bubble(_) | Hit::Link(_) if conv::drag(self, (px, py), (x, y)) => {}
                        _ => return,
                    }
                    cx.redraw();
                    return;
                }
                let h = self.hits.at(x, y).map(|h| h.1.clone());
                if h != self.hover {
                    cx.cursor(match h {
                        None => Shape::Default,
                        Some(Hit::Input | Hit::Find | Hit::Bubble(_)) => Shape::Text,
                        Some(_) => Shape::Pointer,
                    });
                    self.hover = h;
                    cx.redraw();
                }
            }
            Pointer::Leave => {
                if self.press.is_none() && self.hover.take().is_some() {
                    cx.redraw();
                }
            }
            Pointer::Press { button: 0x110, clicks } => {
                let h = self.hits.at(x, y).map(|h| h.1.clone());
                self.conv.unselect();
                match &h {
                    Some(Hit::Input) => {
                        self.focus = Focus::Write;
                        self.write.press(x, y, clicks, cx.mods.shift);
                    }
                    Some(Hit::Find) => {
                        self.focus = Focus::Find;
                        self.find.press(x, y, clicks, cx.mods.shift);
                    }
                    Some(Hit::Bubble(id)) if clicks > 1 => conv::pick(self, id.clone(), x, y, clicks),
                    _ => {}
                }
                self.press = h.map(|h| (x, y, h));
                cx.redraw();
            }
            // Mouse buttons back and forward.
            Pointer::Press { button: 0x113, .. } if self.narrow(cx) => self.click(cx, Hit::Back, 0.0),
            Pointer::Press { .. } => {}
            Pointer::Release { button: 0x110 } => {
                let Some((px, py, h)) = self.press.take() else { return };
                let moved = (x - px).abs().max((y - py).abs()) > 4.0;
                if !moved && self.hits.at(x, y).is_some_and(|q| q.1 == h) {
                    self.click(cx, h, x);
                }
                cx.redraw();
            }
            Pointer::Release { .. } => {}
            Pointer::Scroll { dy, .. } => {
                let narrow = self.narrow(cx);
                if (narrow && self.listing) || (!narrow && x < LIST_W) {
                    self.list.scroll(dy);
                } else {
                    self.conv.scroll(-dy);
                }
                cx.redraw();
            }
        }
    }

    fn pasted(&mut self, cx: &mut Cx<Self>, p: Paste) {
        if let Paste::Text(s) = p {
            self.field().insert(&s);
            self.edited(cx, Edit::Changed);
        }
        cx.redraw();
    }

    fn focus(&mut self, cx: &mut Cx<Self>, on: bool) {
        if on && self.seen(cx) {
            self.read();
        }
        self.tell_viewing(cx);
        cx.redraw();
    }

    fn close(&mut self, cx: &mut Cx<Self>) -> bool {
        self.keep_draft();
        self.media.stop(cx);
        true
    }

    fn first_size(&self, _: f32) -> (u32, u32) {
        (1180, 820)
    }
}

pub fn ui(t: &Theme, size: f32, strong: bool) -> Font {
    Font { family: t.font_ui, size, weight: if strong { t.weight_strong } else { 400 } }
}

pub fn icon(size: f32) -> Font {
    Font { family: ICON_FONT, size, weight: 400 }
}

/// `s` cut to `w` with an ellipsis.
pub fn fit(c: &mut Canvas, s: &str, f: Font, w: f32) -> String {
    if c.measure(s, f) <= w {
        return s.to_string();
    }
    // Never more than what could fit at a third of the size per character.
    let chars: Vec<char> = s.chars().take((w / f.size * 6.0) as usize + 8).collect();
    let (mut lo, mut hi) = (0, chars.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let t: String = chars[..mid].iter().collect::<String>() + "…";
        if c.measure(&t, f) <= w { lo = mid } else { hi = mid - 1 }
    }
    chars[..lo].iter().collect::<String>().trim_end().to_string() + "…"
}

pub fn centred(c: &mut Canvas, cx: f32, cy: f32, s: &str, f: Font, col: Rgba) {
    let w = c.measure(s, f);
    c.text(cx - w / 2.0, cy, s, f, col);
}

/// The colour of a person or chat, always the same one.
pub fn tint(name: &str) -> Rgba {
    const C: [u32; 9] = [0xffd75f, 0xb5d8a4, 0x8fc7c0, 0xe8c26a, 0xea9999, 0xe69f5c, 0x7fae6b, 0x6fa8dc, 0xc9a4d8];
    let h = name.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ b as u64).wrapping_mul(0x0100_0000_01b3));
    Rgba::hex(C[(h >> 7) as usize % C.len()])
}

pub fn avatar(c: &mut Canvas, t: &Theme, x: f32, y: f32, size: f32, chat: &Chat) {
    let col = if chat.own { t.accent } else { tint(&chat.name) };
    c.rrect(x, y, size, size, size / 2.0, col);
    let l = chat.title().chars().find(|c| c.is_alphanumeric()).map_or("#".into(), |c| c.to_uppercase().to_string());
    centred(c, x + size / 2.0, y + size / 2.0, &l, ui(t, (size * 0.4).round(), true), Rgba::hex(0x000000));
}

/// `a` with `b` over it at strength `k`.
pub fn mix(a: Rgba, b: Rgba, k: f32) -> Rgba {
    let m = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * k).round() as u8;
    Rgba(m(a.0, b.0), m(a.1, b.1), m(a.2, b.2), a.3)
}

fn write_pam(path: &str, w: u32, h: u32, px: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut f = std::fs::File::create(path)?;
    write!(f, "P7\nWIDTH {w}\nHEIGHT {h}\nDEPTH 4\nMAXVAL 255\nTUPLTYPE RGB_ALPHA\nENDHDR\n")?;
    f.write_all(px)
}

fn run() -> Result<(), String> {
    let mut theme = ThemeArgs::default();
    let mut scale120 = 120;
    let mut shot: Option<(String, (u32, u32), Option<String>, Option<String>)> = None;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        if theme.take(&a, || args.next())? {
            continue;
        }
        match a.as_str() {
            "--scale120" => scale120 = args.next().and_then(|s| s.parse().ok()).ok_or("--scale120 needs a number")?,
            "--snapshot" => {
                let file = args.next().ok_or("--snapshot needs FILE WxH")?;
                let size = args.next().ok_or("--snapshot needs FILE WxH")?;
                let (w, h) = size.split_once('x').and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?))).ok_or("size as WxH")?;
                shot = Some((file, (w, h), args.next(), args.next()));
            }
            "-h" | "--help" => {
                println!("usage: luneo-chats [--theme T] [--override K=V]… [--scale120 N] [--snapshot FILE WxH [CHAT [SEARCH]]]");
                return Ok(());
            }
            _ => return Err(format!("unknown argument {a}")),
        }
    }
    let o = Options {
        app_id: APP_ID,
        title: "Chats".into(),
        min_size: Some((380, 420)),
        theme: theme.theme(),
        scale120,
        image_budget: 48 << 20,
    };
    let Some((file, size, chat, find)) = shot else {
        return luneo_kit::run(o, |cx| {
            link::start(cx);
            Ok(Chats::new(None))
        })
        .map(|_| ());
    };
    let make = |cx: &mut Cx<Chats>| {
        link::start(cx);
        cx.focused = true;
        let mut a = Chats::new(chat.clone());
        if let Some(q) = find {
            a.focus = Focus::Find;
            a.find.set(&q);
            cx.after(std::time::Duration::from_millis(500), |a, _| a.search());
        }
        Ok(a)
    };
    let t = std::time::Instant::now();
    let ready = |a: &Chats| t.elapsed().as_millis() > 1500 && !a.msgs.is_empty() && a.media.idle();
    let (_, w, h, px) = luneo_kit::snapshot(o, size, make, ready)?;
    write_pam(&file, w, h, &px).map_err(|e| e.to_string())
}

fn main() {
    if let Err(e) = run() {
        eprintln!("luneo-chats: {e}");
        std::process::exit(1);
    }
}
