//! luneo-chats: the user's chats in their own window. Messages come from luneo-wa (link.rs), which holds the
//! WhatsApp connection and keeps running without this window.
//!
//! `luneo-chats [--theme T] [--override K=V]… [--scale120 N]` · `--snapshot FILE WxH [CHAT-NAME]` writes one
//! frame as PAM, for checks without a screen.

mod account;
mod attach;
mod conv;
mod desk;
mod link;
mod list;
mod media;
mod model;
mod pop;
mod view;
mod voice;

use std::collections::HashMap;

use luneo_kit::input::{Edit, Input};
use luneo_kit::window::Shape;
use luneo_kit::window::keyboard::{KeyEvent, Keysym};
pub use luneo_kit::draw::{centred, fit, icon, mix, tint, ui};
use luneo_kit::{Cx, Hits, Options, Paste, Pointer, ThemeArgs};
use luneo_render::theme::Theme;
use luneo_render::{Canvas, Rgba};
use serde_json::{Value, json};

use crate::model::{Chat, Found, Msg};
use crate::pop::{Pop, PopHit};

pub const APP_ID: &str = "luneo-chats";
/// Below this window width the list and the chat take turns.
const NARROW: f32 = 700.0;
pub const LIST_W: f32 = 320.0;
/// Ids of messages still on their way out start with this.
pub const PENDING: &str = "sending:";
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
    /// A quoted message: goes to it.
    Quote(String),
    Unreply,
    Play(String),
    Wave(String),
    Link(String),
    Input,
    Send,
    Newest,
    /// A picture, video or document: opens in the viewer.
    Media(String),
    Newest1,
    Clip,
    Detach(usize),
    Emoji,
    Mic,
    DropVoice,
    Suggest,
    Setup,
    Pop(PopHit),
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
    /// The text `found` belongs to, and Enter pressed before it was there.
    found_q: String,
    enter: bool,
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
    pub pop: Option<Pop>,
    pub desk: desk::Desk,
    pub account: account::Account,
    pub rec: Option<voice::Rec>,
    /// Files on the chips, by chat, and the chats that send them once their videos are small enough.
    pub files: HashMap<String, Vec<attach::File>>,
    pub send_after: std::collections::HashSet<String>,
    /// The message the next one answers, by chat.
    pub replies: HashMap<String, model::Quote>,
    /// The AI's last words for a chat: unchanged ones are marked.
    pub ai_text: HashMap<String, String>,
    /// On their way out, shown until luneo-wa answers.
    out: Vec<Msg>,
    out_n: u64,
    /// Files are being dragged over the window.
    pub dropping: bool,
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
            found_q: String::new(),
            enter: false,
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
            pop: None,
            desk: desk::Desk::default(),
            account: account::Account::default(),
            rec: None,
            files: HashMap::new(),
            send_after: Default::default(),
            replies: HashMap::new(),
            ai_text: HashMap::new(),
            out: Vec::new(),
            out_n: 0,
            dropping: false,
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
                a.got_draft(d["chat"].as_str().unwrap_or("").into(), draft);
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
            // Asked for a chat at the start: its name comes with the list.
            a.title(cx);
        });
    }

    fn event(&mut self, cx: &mut Cx<Self>, v: Value) {
        let msg = || serde_json::from_value::<Msg>(v["msg"].clone()).ok();
        match v["ev"].as_str().unwrap_or("") {
            "hello" => {
                self.show(cx, &v["show"]);
                link::tell(&mut self.wa, json!({ "cmd": "desk" }));
            }
            "show" => self.show(cx, &v["show"]),
            "desk" => self.offered(&v),
            "qr" => {
                self.account.code(&v);
                self.state = "linking".into();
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
                self.account.status(&v);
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
                let here = c.id == self.open;
                self.chats.insert(at, c);
                // Its messages are in front of the user.
                if here && cx.focused && self.seen(cx) {
                    self.read();
                }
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
                self.replies.retain(|_, q| q.id != id);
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
                // The own ones come back too; what is on screen is newer. Two changes from outside count: a
                // suggestion for an empty input, and one that was sent from its notification.
                let gone = d.text.is_empty() && self.is_ai(self.write.text());
                if chat == self.open && !gone && (!d.ai || !self.write.text().is_empty()) {
                    return;
                }
                self.got_draft(chat.clone(), d);
                if chat == self.open {
                    self.show_draft();
                }
            }
            _ => {}
        }
    }

    /// What luneod asks for: a chat or the account.
    fn show(&mut self, cx: &mut Cx<Self>, v: &Value) {
        if v["account"] == true {
            self.show_account(cx);
        } else if let Some(id) = v["chat"].as_str() {
            self.go(cx, id);
        }
    }

    fn got_draft(&mut self, chat: String, d: Draft) {
        if d.ai {
            self.ai_text.insert(chat.clone(), d.text.clone());
        }
        self.drafts.insert(chat, d);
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
        self.close_pop(cx);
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
        self.rec = None;
        self.close_pop(cx);
        self.media.stop(cx);
        self.show_draft();
        self.load(cx, id);
        self.title(cx);
    }

    fn title(&self, cx: &mut Cx<Self>) {
        let t = self.chat().map(|c| format!("{} – Chats", c.title())).unwrap_or_else(|| "Chats".into());
        cx.set_title(&t);
    }

    /// The newest messages (as many as are shown already).
    fn load(&mut self, cx: &mut Cx<Self>, id: &str) {
        let id = id.to_string();
        let limit = (self.msgs.len() as u32).max(PAGE);
        if self.msgs.is_empty() {
            cx.hold(std::time::Duration::from_millis(150));
        }
        self.wa.ask(json!({ "cmd": "open", "chat": id, "limit": limit }), move |a, cx, v| {
            cx.show();
            if a.open == id
                && let Ok(m) = serde_json::from_value::<Vec<Msg>>(v["messages"].clone())
            {
                a.all = (m.len() as u32) < limit && a.all;
                a.msgs = m;
                a.show_out();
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
            link::tell(&mut self.wa, json!({ "cmd": "read", "chat": id }));
        }
    }

    /// Tells luneo-wa which chat is in front of the user (no notifications for it).
    fn tell_viewing(&mut self, cx: &Cx<Self>) {
        let chat = (cx.focused && self.seen(cx)).then(|| self.open.clone());
        link::tell(&mut self.wa, json!({ "cmd": "viewing", "chat": chat }));
    }

    // ---- writing

    fn show_draft(&mut self) {
        let t = self.drafts.get(&self.open).map(|d| d.text.clone()).unwrap_or_default();
        self.write.set(&t);
    }

    /// Hands what is typed to luneo-wa, where it outlives the window.
    pub fn keep_draft(&mut self) {
        let text = self.write.text().to_string();
        let old = self.drafts.get(&self.open).map_or("", |d| d.text.as_str());
        if self.open.is_empty() || text == old {
            return;
        }
        let ai = self.is_ai(&text);
        link::tell(&mut self.wa, json!({ "cmd": "draft", "chat": self.open, "text": text, "ai": ai }));
        self.drafts.insert(self.open.clone(), Draft { text, ai });
    }

    /// The input holds the AI's words, unchanged.
    pub fn is_ai(&self, text: &str) -> bool {
        !text.trim().is_empty() && self.ai_text.get(&self.open).is_some_and(|s| s.trim() == text.trim())
    }

    /// Saved a moment after the last key, not on every one.
    pub fn typed(&mut self, cx: &mut Cx<Self>) {
        self.note = None;
        // The user's own words win over a suggestion being written.
        self.desk.asking = None;
        if !std::mem::replace(&mut self.save, true) {
            cx.after(std::time::Duration::from_millis(800), |a: &mut Chats, _| {
                a.save = false;
                a.keep_draft();
            });
        }
    }

    /// Shows a message on its way out; returns its id for [`Self::sent`].
    pub fn pending(&mut self, chat: &str, text: String, quote: Option<model::Quote>) -> String {
        self.out_n += 1;
        let id = format!("{PENDING}{}", self.out_n);
        self.out.push(Msg { chat: chat.into(), id: id.clone(), ts: model::now(), mine: true, kind: "text".into(), text, quote, ..Default::default() });
        self.show_out();
        id
    }

    /// The answer wasn't sent: it is still one when it is tried again.
    pub fn not_answered(&mut self, chat: &str, q: Option<model::Quote>) {
        if let Some(q) = q {
            self.replies.entry(chat.into()).or_insert(q);
        }
    }

    /// The next message answers this one.
    pub fn reply(&mut self, id: &str) {
        let Some(q) = self.msg(id).filter(|m| !m.deleted && !m.id.starts_with(PENDING)).map(|m| m.as_quote()) else { return };
        self.replies.insert(self.open.clone(), q);
        self.conv.mark = None;
        self.focus = Focus::Write;
    }

    pub fn sent(&mut self, id: &str) {
        self.out.retain(|m| m.id != id);
        self.msgs.retain(|m| m.id != id);
        self.conv.changed();
    }

    /// Puts the open chat's outgoing messages at the end.
    fn show_out(&mut self) {
        self.msgs.retain(|m| !m.id.starts_with(PENDING));
        self.msgs.extend(self.out.iter().filter(|m| m.chat == self.open).cloned());
        self.conv.changed();
    }

    /// Not lost: back into the input when that is free, else into the chat's draft.
    pub fn not_sent(&mut self, chat: &str, text: &str, v: &Value) {
        self.note = Some(format!("Not sent: {}", v["error"].as_str().unwrap_or("unknown error")));
        if text.is_empty() {
            return;
        }
        if self.open == chat && self.write.text().is_empty() {
            self.write.set(text);
            self.keep_draft();
        } else {
            link::tell(&mut self.wa, json!({ "cmd": "draft", "chat": chat, "text": text, "if_empty": true }));
        }
    }

    pub fn send(&mut self, cx: &mut Cx<Self>) {
        if self.rec.is_some() {
            return self.send_voice(cx);
        }
        if self.has_files() {
            let chat = self.open.clone();
            return self.send_files(cx, &chat);
        }
        let text = self.write.text().trim().to_string();
        if text.is_empty() || self.open.is_empty() {
            return;
        }
        if !self.wa.up() {
            self.note = Some("Not sent: WhatsApp isn't running".into());
            return;
        }
        let chat = self.open.clone();
        let mark = self.is_ai(&text) && self.desk.mark_ai && !text.starts_with('🤖');
        let words = if mark { format!("🤖 {text}") } else { text.clone() };
        let quote = self.replies.remove(&chat);
        let ask = json!({ "cmd": "send", "chat": chat, "text": words, "quote": quote.as_ref().map(|q| &q.id) });
        let id = self.pending(&chat, words, quote.clone());
        let c2 = chat.clone();
        self.wa.ask(ask, move |a, _, v| {
            a.sent(&id);
            if v["ok"] != true {
                a.not_answered(&c2, quote);
                a.not_sent(&c2, &text, &v);
            }
        });
        self.ai_text.remove(&chat);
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
        self.enter = false;
        self.list.top();
        if q.chars().count() < 2 {
            self.found.clear();
            self.found_q = q;
            return;
        }
        self.wa.ask(json!({ "cmd": "search", "q": q, "limit": 60 }), move |a, cx, v| {
            if a.hits_q == q {
                a.found = serde_json::from_value(v["hits"].clone()).unwrap_or_default();
                a.found_q = q;
                a.list.clamp(list::rows(a).len());
                if std::mem::take(&mut a.enter) {
                    a.open_found(cx);
                }
            }
        });
    }

    /// The chosen row of the list; results still on their way open when they come.
    fn open_found(&mut self, cx: &mut Cx<Self>) {
        if self.found_q != self.hits_q {
            self.enter = true;
        } else if let Some(h) = list::rows(self).get(self.list.sel).cloned() {
            self.click(cx, h, 0.0);
        }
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
                && m.iter().any(|m| m.id == id)
            {
                a.all = false;
                a.msgs = m;
                a.show_out();
                a.conv.aim(&id);
            } else if a.open == chat {
                a.conv.miss();
                a.note = Some("That message isn't on this computer".into());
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
                if let Some(u) = model::web_url(&url) {
                    self.xdg_open(cx, u.into());
                }
            }
            Hit::Quote(id) => {
                let chat = self.open.clone();
                self.jump(cx, &chat, &id);
            }
            Hit::Unreply => drop(self.replies.remove(&self.open)),
            Hit::Bubble(_) | Hit::Input => {}
            Hit::Send => self.send(cx),
            Hit::Newest => self.conv.to_newest(),
            Hit::Media(id) => self.view(cx, &id),
            Hit::Newest1 => self.newest_picture(cx),
            Hit::Clip => self.pick_files(cx),
            Hit::Detach(i) => self.detach(i),
            Hit::Emoji => self.emoji(None),
            Hit::Mic => self.record(cx),
            Hit::DropVoice => self.rec = None,
            Hit::Suggest => self.suggest(cx),
            Hit::Setup => self.show_account(cx),
            Hit::Pop(h) => self.pop_click(cx, h, x),
        }
    }

    fn newest_picture(&mut self, cx: &mut Cx<Self>) {
        if let Some(id) = self.msgs.iter().rev().find(|m| view::showable(m) && m.kind != "document").map(|m| m.id.clone()) {
            self.view(cx, &id);
        }
    }

    /// Opens a link or a file in its app. Test hook: `LUNEO_OPEN_CMD` gets it instead.
    pub fn xdg_open(&mut self, cx: &mut Cx<Self>, what: std::ffi::OsString) {
        let cmd = std::env::var_os("LUNEO_OPEN_CMD").unwrap_or_else(|| "xdg-open".into());
        cx.spawn(
            move || luneo_proto::spawn::command(cmd).arg(what).stdin(std::process::Stdio::null()).status(),
            |a: &mut Chats, cx, r| {
                if !r.is_ok_and(|s| s.success()) {
                    a.note = Some("No app opened it".into());
                    cx.redraw();
                }
            },
        );
    }

    /// ↑/↓ from the empty input: picks a message.
    fn pick(&mut self, down: bool) {
        let i = self.conv.mark.as_ref().and_then(|id| self.msgs.iter().position(|m| m.id == *id));
        let next = match (i, down) {
            (None, false) => self.conv.last_seen.or(self.msgs.len().checked_sub(1)),
            (None, true) => return,
            (Some(i), false) => Some(i.saturating_sub(1)),
            (Some(i), true) if i + 1 < self.msgs.len() => Some(i + 1),
            (Some(_), true) => None,
        };
        match next.and_then(|i| self.msgs.get(i)).map(|m| m.id.clone()) {
            Some(id) => self.conv.reveal(&id),
            None => self.conv.mark = None,
        }
    }

    pub fn field(&mut self) -> &mut Input {
        if self.focus == Focus::Find { &mut self.find } else { &mut self.write }
    }

    pub fn edited(&mut self, cx: &mut Cx<Self>, e: Edit) {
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
        self.view_prepare(cx);
    }

    fn paint(&mut self, cx: &mut Cx<Self>, c: &mut Canvas, w: f32, h: f32) {
        let t = cx.theme;
        self.hits = Hits::default();
        c.rect(0.0, 0.0, w, h, t.surface);
        let narrow = self.narrow(cx);
        if !narrow || self.listing {
            list::paint(self, cx, c, &t, if narrow { w } else { LIST_W }, h);
        }
        let area = if narrow { [0.0, 0.0, w, h] } else { [LIST_W, 0.0, w - LIST_W, h] };
        let mut input = h;
        if !narrow || !self.listing {
            input = conv::paint(self, cx, c, &t, area, narrow);
        }
        pop::paint(self, cx, c, &t, area, input);
    }

    fn key(&mut self, cx: &mut Cx<Self>, e: &KeyEvent, _: bool) {
        cx.redraw();
        if self.pop.is_some() {
            return self.pop_key(cx, e);
        }
        let m = cx.mods;
        let writing = self.focus == Focus::Write && self.seen(cx);
        if self.rec.is_some() {
            match e.keysym {
                Keysym::Escape => self.rec = None,
                Keysym::Return | Keysym::KP_Enter => self.send_voice(cx),
                Keysym::r if m.ctrl => self.send_voice(cx),
                _ => {}
            }
            return;
        }
        let empty = writing && self.write.text().is_empty();
        if let Some(id) = self.conv.mark.clone().filter(|_| empty) {
            let msg = self.msg(&id).cloned().unwrap_or_default();
            match e.keysym {
                Keysym::Return | Keysym::KP_Enter => return self.menu(&id, None, false),
                Keysym::Delete => return self.menu(&id, None, true),
                Keysym::space if msg.sound() => return self.play(cx, &id),
                Keysym::space if view::showable(&msg) => return self.view(cx, &id),
                Keysym::c if m.ctrl => return self.copy_msg(cx, &id),
                Keysym::Escape => return self.conv.unselect(),
                _ => {}
            }
        }
        match e.keysym {
            Keysym::F1 => {
                self.pop = Some(Pop::Help);
                return;
            }
            Keysym::Up | Keysym::Down if empty && !m.alt => return self.pick(e.keysym == Keysym::Down),
            Keysym::comma if m.ctrl => return self.show_account(cx),
            Keysym::Tab if writing => return self.suggest(cx),
            Keysym::e if m.ctrl && writing => return self.emoji(None),
            Keysym::u if m.ctrl && writing => return self.pick_files(cx),
            Keysym::r if m.ctrl && writing => return self.record(cx),
            Keysym::o if m.ctrl => return self.newest_picture(cx),
            Keysym::Escape if self.desk.asking.is_some() => {
                self.desk.asking = None;
                return;
            }
            Keysym::f | Keysym::k if m.ctrl => {
                self.focus = Focus::Find;
                self.find.field.select_all();
                if self.narrow(cx) {
                    self.listing = true;
                }
                return;
            }
            Keysym::Escape => {
                if self.focus == Focus::Write && self.replies.remove(&self.open).is_some() {
                    return;
                }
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
                    self.open_found(cx);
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
        self.conv.mark = None;
        let r = self.field().key(e, mods);
        self.edited(cx, r);
    }

    fn pointer(&mut self, cx: &mut Cx<Self>, x: f32, y: f32, p: Pointer) {
        if self.pop.is_some() && matches!(p, Pointer::Scroll { .. }) {
            self.pop_pointer(&p);
            return cx.redraw();
        }
        match p {
            Pointer::Move => {
                if let Some((px, py, h)) = self.press.clone() {
                    match h {
                        Hit::Input => self.write.drag(x, y),
                        Hit::Find => self.find.drag(x, y),
                        Hit::Media(id) if (x - px).abs().max((y - py).abs()) > 8.0 => {
                            // Dragged out of the window as a file.
                            if let Some(media::File::Ready(p)) = self.media.file(&id) {
                                self.press = None;
                                cx.drag_out(vec![p.clone()], None);
                            }
                            return;
                        }
                        Hit::Bubble(_) | Hit::Link(_) if conv::drag(self, (px, py), (x, y)) => {}
                        _ => return,
                    }
                    cx.redraw();
                    return;
                }
                let h = self.hits.at(x, y).map(|h| h.1.clone());
                if h != self.hover {
                    cx.cursor(match h {
                        None | Some(Hit::Pop(PopHit::Panel | PopHit::Outside)) => Shape::Default,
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
            Pointer::Press { button: 0x111, .. } if self.pop.is_none() => {
                if let Some(id) = self.conv.at(x, y) {
                    self.menu(&id, Some((x, y)), false);
                    cx.redraw();
                }
            }
            Pointer::Press { button: 0x111, .. } => {
                self.conv.mark = None;
                self.close_pop(cx);
                cx.redraw();
            }
            Pointer::Press { button: 0x110, clicks } => {
                let h = self.hits.at(x, y).map(|h| h.1.clone());
                if !matches!(h, Some(Hit::Pop(_))) {
                    self.conv.unselect();
                }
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
        self.take(cx, p);
    }

    fn drag_over(&mut self, cx: &mut Cx<Self>, at: Option<(f32, f32)>) -> bool {
        let to = at.and_then(|(x, y)| self.hits.at(x, y)).map(|h| h.1.clone()).filter(|h| matches!(h, Hit::Chat(_)));
        self.dropping = at.is_some() && to.is_none() && !self.open.is_empty();
        self.hover = to;
        cx.redraw();
        self.pop.is_none() && (self.dropping || self.hover.is_some())
    }

    /// Onto the open chat, or onto one in the list.
    fn dropped(&mut self, cx: &mut Cx<Self>, x: f32, y: f32, p: Paste) {
        self.dropping = false;
        if let Some(Hit::Chat(id)) = self.hits.at(x, y).map(|h| h.1.clone()) {
            self.go(cx, &id);
        }
        self.focus = Focus::Write;
        self.take(cx, p);
    }

    fn focus(&mut self, cx: &mut Cx<Self>, on: bool) {
        if on {
            self.ask_offers();
            if self.seen(cx) {
                self.read();
            }
        }
        self.tell_viewing(cx);
        cx.redraw();
    }

    fn themed(&mut self, _: &mut Cx<Self>) {
        self.conv.changed();
    }

    fn close(&mut self, cx: &mut Cx<Self>) -> bool {
        self.keep_draft();
        self.media.stop(cx);
        self.close_pop(cx);
        self.rec = None;
        self.drop_jobs();
        true
    }

    fn first_size(&self, _: f32) -> (u32, u32) {
        (1180, 820)
    }
}

pub fn avatar(c: &mut Canvas, t: &Theme, x: f32, y: f32, size: f32, chat: &Chat) {
    let col = if chat.own { t.accent } else { tint(&chat.name) };
    c.rrect(x, y, size, size, size / 2.0, col);
    let l = chat.title().chars().find(|c| c.is_alphanumeric()).map_or("#".into(), |c| c.to_uppercase().to_string());
    centred(c, x + size / 2.0, y + size / 2.0, &l, ui(t, (size * 0.4).round(), true), Rgba::hex(0x000000));
}

fn sentence(e: &str) -> String {
    let mut c = e.chars();
    c.next().map_or(String::new(), |f| f.to_uppercase().collect::<String>() + c.as_str())
}

fn run() -> Result<(), String> {
    let mut theme = ThemeArgs::default();
    let mut given = false;
    let mut scale120 = 120;
    let mut shot: Option<(String, (u32, u32), Option<String>, Option<String>)> = None;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        if theme.take(&a, || args.next())? {
            given = true;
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
    if !given {
        theme = luneo_kit::desk::theme().unwrap_or_default();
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
        std::thread::spawn(attach::sweep);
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
    luneo_kit::draw::write_pam(&file, w, h, &px).map_err(|e| e.to_string())
}

fn main() {
    if let Err(e) = run() {
        eprintln!("luneo-chats: {e}");
        std::process::exit(1);
    }
}
