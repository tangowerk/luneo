//! What the chats do on the desktop, through luneod's interface for apps (docs/apps.md): notifications with an answer
//! field, reply drafts and suggestions by the AI, voice messages as text, the chats' names for the search and the
//! phone's commands (control.rs). It is one more client of the hub, on a thread of its own. Chat contents and names
//! only go to luneod's memory, never to its log or a file: the stores are encrypted.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};

use crate::Shared;
use crate::control::{self, Ctl};
use crate::serve::Line;
use crate::store::{Chat, Msg};

const SYSTEM: &str = "You write the user's next WhatsApp message in an ongoing chat. Match the chat's language, \
    tone and length (usually short and casual), answer what is open, never invent facts, dates or promises the user \
    didn't make (ask back instead). Write only the message text: no quotes, no preamble, no Markdown, no signature.";

/// luneod takes lines up to 64 KiB.
const MAX_PUBLISH: usize = 48 * 1024;
const MAX_HISTORY: usize = 36 * 1024;

/// `[app.chats]` as luneod hands it over.
#[derive(Deserialize, Debug, Clone)]
#[serde(default)]
pub struct Settings {
    pub notify: bool,
    pub read_receipts: bool,
    pub suggest: bool,
    pub drafts: bool,
    pub mark_ai: bool,
    pub transcribe: bool,
    pub control: bool,
    pub control_word: String,
}

/// Without luneod nothing is known of the user's choices: the quiet side of each.
impl Default for Settings {
    fn default() -> Self {
        Settings {
            notify: true,
            read_receipts: false,
            suggest: false,
            drafts: false,
            mark_ai: true,
            transcribe: false,
            control: false,
            control_word: "luneo".into(),
        }
    }
}

enum In {
    /// A line of the hub.
    Hub(String),
    Up(UnixStream),
    Luneod(Value),
    Down,
}

type Asked = Box<dyn FnOnce(&mut Desk, Result<Value, String>) + Send>;

pub struct Desk {
    pub sh: Arc<Shared>,
    cmds: UnboundedSender<Value>,
    me: u64,
    /// luneod, while it is there.
    out: Option<UnixStream>,
    next: u64,
    /// Questions to luneod and commands to luneo-wa, by number.
    waiting: HashMap<u64, Asked>,
    pub set: Settings,
    /// The AI's name, and whether speech becomes text.
    ai: Option<String>,
    speech: bool,
    status: String,
    /// Chats on screen in Chats windows: no toasts for them.
    viewing: Vec<String>,
    /// Per chat: the message its toast shows (to show it again with a draft).
    toasts: HashMap<String, Msg>,
    /// AI reply drafts per chat, waiting for the user's click.
    drafts: HashMap<String, String>,
    drafting: HashSet<String>,
    drafted_at: HashMap<String, Instant>,
    /// Voice messages being transcribed, and those that failed (not tried again this session).
    transcribing: HashSet<String>,
    failed: HashSet<String>,
    pub ctl: Ctl,
    /// When luneod gets the chats' names again.
    publish_at: Option<Instant>,
    published: String,
}

/// `rx`: what the hub sends client `me`.
pub fn start(sh: Arc<Shared>, cmds: UnboundedSender<Value>, me: u64, mut rx: UnboundedReceiver<String>) {
    let (tx, input) = channel();
    let hub = tx.clone();
    let _ = std::thread::Builder::new().name("desk-hub".into()).spawn(move || {
        while let Some(l) = rx.blocking_recv() {
            if hub.send(In::Hub(l)).is_err() {
                return;
            }
        }
    });
    let _ = std::thread::Builder::new().name("desk-luneod".into()).spawn(move || luneod(&tx));
    let _ = std::thread::Builder::new().name("desk".into()).spawn(move || {
        let mut d = Desk {
            sh,
            cmds,
            me,
            out: None,
            next: 0,
            waiting: HashMap::new(),
            set: Settings::default(),
            ai: None,
            speech: false,
            status: String::new(),
            viewing: Vec::new(),
            toasts: HashMap::new(),
            drafts: HashMap::new(),
            drafting: HashSet::new(),
            drafted_at: HashMap::new(),
            transcribing: HashSet::new(),
            failed: HashSet::new(),
            ctl: Ctl::default(),
            publish_at: None,
            published: String::new(),
        };
        d.run(&input);
    });
}

/// Keeps the line to luneod up; it comes and goes (restarts, updates).
fn luneod(tx: &Sender<In>) {
    loop {
        let s = luneo_proto::socket_path().ok().and_then(|p| UnixStream::connect(p).ok());
        if let Some(s) = s
            && let Ok(w) = s.try_clone()
        {
            // A luneod that doesn't read must not hold the chats up.
            let _ = w.set_write_timeout(Some(Duration::from_secs(2)));
            if tx.send(In::Up(w)).is_err() {
                return;
            }
            for l in BufReader::new(s).lines().map_while(Result::ok) {
                if let Ok(v) = serde_json::from_str(&l)
                    && tx.send(In::Luneod(v)).is_err()
                {
                    return;
                }
            }
            if tx.send(In::Down).is_err() {
                return;
            }
        }
        std::thread::sleep(Duration::from_secs(1));
    }
}

impl Desk {
    fn run(&mut self, input: &Receiver<In>) {
        loop {
            let got = match self.publish_at {
                Some(t) => input.recv_timeout(t.saturating_duration_since(Instant::now())),
                None => input.recv().map_err(|_| RecvTimeoutError::Disconnected),
            };
            match got {
                Ok(In::Hub(l)) => {
                    if let Ok(v) = serde_json::from_str(&l) {
                        self.event(&v);
                    }
                }
                Ok(In::Up(s)) => {
                    self.out = Some(s);
                    self.published.clear();
                    self.hello();
                    self.publish_soon();
                }
                Ok(In::Luneod(v)) => {
                    let Some(f) = v["id"].as_u64().and_then(|i| self.waiting.remove(&i)) else { continue };
                    let r = if v["ok"] == true { Ok(v["result"].clone()) } else { Err(v["error"]["message"].as_str().unwrap_or("no answer").to_string()) };
                    f(self, r);
                }
                Ok(In::Down) => {
                    self.out = None;
                    // Commands to luneo-wa itself are answered by the hub; only luneod's are lost.
                    self.lost();
                }
                Err(RecvTimeoutError::Timeout) => {
                    self.publish_at = None;
                    self.publish();
                }
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }

    // ---- The two lines

    /// Asks luneod; without it (or when it goes away) `done` gets an error.
    pub fn ask(&mut self, method: &str, params: Value, done: impl FnOnce(&mut Desk, Result<Value, String>) + Send + 'static) {
        self.next += 1;
        // Even numbers are luneod's, odd ones luneo-wa's.
        let n = self.next * 2;
        let l = json!({ "id": n, "method": method, "params": params }).to_string();
        let sent = l.len() < luneo_proto::MAX_LINE && self.out.as_mut().is_some_and(|s| writeln!(s, "{l}").is_ok());
        if sent {
            self.waiting.insert(n, Box::new(done));
        } else {
            done(self, Err("luneo isn't running".into()));
        }
    }

    fn lost(&mut self) {
        let gone: Vec<u64> = self.waiting.keys().copied().filter(|n| n % 2 == 0).collect();
        for n in gone {
            if let Some(f) = self.waiting.remove(&n) {
                f(self, Err("luneo isn't running".into()));
            }
        }
    }

    /// A command to luneo-wa.
    pub fn wa(&mut self, mut v: Value, done: impl FnOnce(&mut Desk, Result<Value, String>) + Send + 'static) {
        self.next += 1;
        let n = self.next * 2 + 1;
        v["req"] = json!([self.me, n]);
        self.waiting.insert(n, Box::new(done));
        let _ = self.cmds.send(v);
    }

    fn answer(&self, ask: &Value, r: Result<Value, String>) {
        let mut l = match r {
            Ok(v) => v,
            Err(e) => json!({ "error": e }),
        };
        l["ok"] = json!(l["error"].is_null());
        l["ev"] = json!("reply");
        l["req"] = ask["req"].clone();
        let _ = self.sh.out.send(Line { to: ask["from"].as_u64(), text: l.to_string() });
    }

    // ---- luneod

    /// Asks luneod for the settings and what it offers.
    fn hello(&mut self) {
        self.ask("app.hello", json!({ "app": "chats" }), |d, r| {
            let Ok(v) = r else { return };
            d.ai = v["ai"].as_str().map(String::from);
            d.speech = v["speech"] == true;
            d.settings(&v["settings"]);
        });
    }

    fn settings(&mut self, v: &Value) {
        let Ok(s) = Settings::deserialize(v) else { return };
        self.set = s;
        self.wa(json!({ "cmd": "options", "receipts": self.set.read_receipts }), |_, _| {});
        self.offer();
    }

    /// Tells the windows what they can offer.
    fn offer(&self) {
        let ai = self.ai.as_ref().filter(|_| self.set.suggest);
        self.sh.emit(json!({ "ev": "desk", "suggest": ai, "mark_ai": self.set.mark_ai, "transcribe": self.set.transcribe && self.speech }));
    }

    fn publish_soon(&mut self) {
        self.publish_at.get_or_insert_with(|| Instant::now() + Duration::from_millis(400));
    }

    /// The chats by name for the search, and a line for Setup.
    fn publish(&mut self) {
        let own = self.sh.own();
        let linked = !matches!(self.status.as_str(), "" | "unlinked" | "linking" | "logged_out" | "pair_failed" | "qr_expired" | "store_locked");
        let chats = if linked { self.sh.store.lock().unwrap().chats(400, &own) } else { Vec::new() };
        let mut size = 0;
        let rows: Vec<Value> = chats.iter().filter(|c| !c.name.is_empty()).map(entry).take_while(|e| {
            size += e.to_string().len() + 1;
            size < MAX_PUBLISH
        }).collect();
        let unread: u32 = chats.iter().filter(|c| !c.muted && !c.archived).map(|c| c.unread).sum();
        let (status, warn) = self.status_line(unread);
        let p = json!({ "entries": rows, "status": status, "warn": warn });
        let text = p.to_string();
        if text != self.published {
            self.published = text;
            self.ask("app.publish", json!({ "app": "chats", "publish": p }), |_, _| {});
        }
    }

    /// How the link and its store are, without names; whether something needs the user.
    fn status_line(&self, unread: u32) -> (String, bool) {
        let store = {
            let c = self.sh.crypt.lock().unwrap();
            if c.prep.key_lost {
                Some("the key of the stored chats is gone")
            } else if c.on_disk && !c.prep.encrypted() {
                Some("the stored chats aren't encrypted: no keyring")
            } else {
                None
            }
        };
        let (s, warn) = match self.status.as_str() {
            "connected" if unread > 0 => (format!("WhatsApp connected · {unread} unread"), false),
            "connected" => ("WhatsApp connected".to_string(), false),
            "store_locked" => ("waits for the keyring: unlock it".into(), true),
            "unlinked" | "qr_expired" | "pair_failed" => ("not linked with your phone yet".into(), false),
            "linking" => ("waits for the code to be scanned".into(), false),
            "logged_out" => ("the phone removed this desktop: link it again".into(), true),
            "outdated" => ("WhatsApp refuses this version: update luneo".into(), true),
            _ => ("connecting …".into(), false),
        };
        match store {
            Some(e) if !warn => (format!("{s} · {e}"), true),
            _ => (s, warn),
        }
    }

    // ---- Events

    fn event(&mut self, v: &Value) {
        let msg = || {
            let (c, id) = (v["msg"]["chat"].as_str()?, v["msg"]["id"].as_str()?);
            self.sh.store.lock().unwrap().message(c, id)
        };
        match v["ev"].as_str().unwrap_or("") {
            "hello" | "viewing" => {
                let l = if v["chats"].is_array() { &v["chats"] } else { &v["viewing"] };
                self.viewing = serde_json::from_value(l.clone()).unwrap_or_default();
            }
            "status" => {
                let s = v["state"].as_str().unwrap_or("").to_string();
                let was = std::mem::replace(&mut self.status, s);
                if self.status == "logged_out" && was != "logged_out" {
                    self.say("WhatsApp was unlinked", "The phone removed luneo from its linked devices. Link it again in Chats.");
                }
                self.publish_soon();
            }
            "chats_changed" => self.publish_soon(),
            "chat" => {
                // Read or answered (in Chats or on the phone): its toast has done its job.
                if v["chat"]["unread"] == 0
                    && let Some(id) = v["chat"]["id"].as_str()
                {
                    self.untoast(id);
                }
                self.publish_soon();
            }
            "msg" => {
                let Some(m) = msg() else { return };
                if m.mine {
                    // Answered (here or on the phone): a waiting draft is stale.
                    self.drafts.remove(&m.chat);
                    self.toasts.remove(&m.chat);
                } else if !self.viewing.contains(&m.chat) {
                    self.toast(&m);
                }
                if m.kind == "voice" && !m.deleted {
                    self.transcribe(&m.chat, &m.id);
                }
                control::message(self, &m);
            }
            // A voice message's transcript arrived: its toast can get a draft now.
            "msg_changed" => {
                let Some(m) = msg() else { return };
                if !m.mine && m.kind == "voice" && !m.transcript.is_empty() && self.toasts.get(&m.chat).is_some_and(|t| t.id == m.id) {
                    let chat = m.chat.clone();
                    self.toasts.insert(chat.clone(), m);
                    self.want_draft(&chat);
                }
            }
            "reply" => {
                let Some(f) = v["req"].as_u64().and_then(|r| self.waiting.remove(&r)) else { return };
                let r = if v["ok"] == true { Ok(v.clone()) } else { Err(v["error"].as_str().unwrap_or("failed").to_string()) };
                f(self, r);
            }
            "ask" => self.asked(v),
            _ => {}
        }
    }

    /// What a window or luneod wants from the desk (`serve::FOR_DESK`).
    fn asked(&mut self, v: &Value) {
        let cmd = &v["v"];
        let s = |k: &str| cmd[k].as_str().unwrap_or("").to_string();
        match cmd["cmd"].as_str().unwrap_or("") {
            // A window came up or got the focus: the AI may be another one now.
            "desk" => {
                self.hello();
                self.offer();
            }
            "settings" => self.settings(&cmd["settings"]),
            "transcribe" => self.transcribe(&s("chat"), &s("id")),
            "suggest" => {
                let ask = v.clone();
                return self.suggest(&s("chat"), &s("draft"), &s("previous"), move |d, r| d.answer(&ask, r.map(|t| json!({ "text": t }))));
            }
            // The buttons and the answer field of a toast.
            "toast_send" => self.send_draft(&s("chat")),
            "toast_read" => self.mark_read(&s("chat")),
            "toast_reply" => {
                self.send_reply(&s("chat"), &s("text"));
                self.mark_read(&s("chat"));
            }
            _ => return self.answer(v, Err("unknown command".into())),
        }
        self.answer(v, Ok(json!({})));
    }

    // ---- Toasts

    fn chat(&self, id: &str) -> Option<Chat> {
        let own = self.sh.own();
        self.sh.store.lock().unwrap().chat(id, &own)
    }

    fn toast(&mut self, m: &Msg) {
        if !self.set.notify {
            return;
        }
        let Some(c) = self.chat(&m.chat).filter(|c| !c.muted && !c.archived) else { return };
        // A new message makes an older draft stale.
        self.drafts.remove(&c.id);
        self.toasts.insert(c.id.clone(), m.clone());
        self.show(&c, m, None);
        // A voice message waits for its transcript.
        let waits = m.kind == "voice" && m.transcript.is_empty() && self.set.transcribe && self.speech;
        if !c.group && !c.own && !waits {
            self.want_draft(&c.id);
        }
    }

    fn show(&mut self, c: &Chat, m: &Msg, draft: Option<&str>) {
        let title = if c.group && !m.sender.is_empty() { format!("{} · {}", m.sender, c.name) } else { c.name.clone() };
        let mut body = preview(m);
        let mut buttons = vec![json!({ "label": "Open", "action": "open", "params": { "chat": c.id } })];
        if let Some(d) = draft {
            body.push_str(&format!("\n🤖 {d}"));
            buttons.push(json!({ "label": "🤖 Send", "send": { "cmd": "toast_send", "chat": c.id } }));
        }
        buttons.push(json!({ "label": "Mark read", "send": { "cmd": "toast_read", "chat": c.id } }));
        let t = json!({ "tag": c.id, "title": title, "body": body, "icon": "chat", "category": "im.received", "buttons": buttons,
                        "reply": { "label": "Reply", "send": { "cmd": "toast_reply", "chat": c.id } } });
        self.ask("app.toast", json!({ "app": "chats", "toast": t }), |_, _| {});
    }

    fn untoast(&mut self, chat: &str) {
        if self.toasts.remove(chat).is_some() {
            self.ask("app.untoast", json!({ "app": "chats", "tag": chat }), |_, _| {});
        }
    }

    fn say(&mut self, title: &str, body: &str) {
        let t = json!({ "title": title, "body": body, "icon": "dialog-information", "buttons": [{ "label": "Open", "action": "open" }] });
        self.ask("app.toast", json!({ "app": "chats", "toast": t }), |_, _| {});
    }

    fn mark_read(&mut self, chat: &str) {
        self.wa(json!({ "cmd": "read", "chat": chat, "receipts": self.set.read_receipts }), |_, _| {});
        self.untoast(chat);
    }

    // ---- Sending

    pub fn send_text(&mut self, chat: &str, text: &str) {
        let text = text.trim();
        if !text.is_empty() {
            self.wa(json!({ "cmd": "send", "chat": chat, "text": text }), |d, r| d.sent("Message not sent", r));
        }
    }

    pub fn send_file(&mut self, chat: &str, path: &str, caption: &str) {
        self.wa(json!({ "cmd": "send_file", "chat": chat, "path": path, "caption": caption }), |d, r| d.sent("File not sent", r));
    }

    fn sent(&mut self, what: &str, r: Result<Value, String>) {
        if let Err(e) = r {
            eprintln!("luneo-wa: {what}: {e}");
            self.say(what, &e);
        }
    }

    /// Sends a message; one the AI wrote (unchanged) starts with 🤖 when the user wants that.
    fn send_reply(&mut self, chat: &str, text: &str) {
        let ai = self.drafts.remove(chat).is_some_and(|d| d.trim() == text.trim());
        if ai && self.set.mark_ai && !text.trim_start().starts_with('🤖') {
            self.send_text(chat, &format!("🤖 {}", text.trim()));
        } else {
            self.send_text(chat, text);
        }
    }

    /// "🤖 Send" in a toast: the click is the confirmation. Without a draft (stale) it only opens the chat.
    fn send_draft(&mut self, chat: &str) {
        let Some(text) = self.drafts.get(chat).cloned() else {
            return self.ask("app.open", json!({ "app": "chats", "params": { "chat": chat } }), |_, _| {});
        };
        self.send_reply(chat, &text);
        // Out of the chat's input again, if it is still there unchanged.
        self.wa(json!({ "cmd": "draft", "chat": chat, "text": "", "if_text": text }), |_, _| {});
        self.mark_read(chat);
    }

    // ---- The AI

    /// A reply for `chat`: from the user's own start (`draft`), or another one than `previous`.
    fn suggest(&mut self, chat: &str, draft: &str, previous: &str, done: impl FnOnce(&mut Desk, Result<String, String>) + Send + 'static) {
        if !self.set.suggest {
            return done(self, Err("off in Setup → Features".into()));
        }
        let msgs = self.sh.store.lock().unwrap().messages(chat, 40, 0, None);
        let Some(c) = self.chat(chat).filter(|_| !msgs.is_empty()) else { return done(self, Err("no messages to answer yet".into())) };
        let mut q = prompt(&c, &msgs);
        // A text the user wrote is what they want to say; the last suggestion unchanged means "another one".
        match (draft.trim(), previous.trim()) {
            ("", "") => q.push_str("Write the user's next message.\n"),
            ("", o) => q.push_str(&format!("Suggest a different message than this one:\n{o}\n")),
            (d, _) => q.push_str(&format!("The user started this message; turn it into the message they want to send, keep its meaning:\n{d}\n")),
        }
        self.ask("app.ai", json!({ "app": "chats", "system": SYSTEM, "prompt": q }), move |d, r| {
            let text = r.and_then(|v| match plain(v["text"].as_str().unwrap_or("")) {
                t if t.is_empty() => Err("the AI gave no text".to_string()),
                t => Ok(t),
            });
            done(d, text);
        });
    }

    /// A reply draft for a one-to-one chat with a fresh toast: one request per chat at a time, at most one per 20 s.
    fn want_draft(&mut self, chat: &str) {
        if !self.set.drafts || !self.set.suggest || self.ai.is_none() || self.drafting.contains(chat) {
            return;
        }
        if self.drafted_at.get(chat).is_some_and(|t| t.elapsed() < Duration::from_secs(20)) {
            return;
        }
        self.drafting.insert(chat.to_string());
        self.drafted_at.insert(chat.to_string(), Instant::now());
        let id = chat.to_string();
        self.suggest(chat, "", "", move |d, r| {
            d.drafting.remove(&id);
            match r {
                Ok(t) => d.drafted(&id, t),
                Err(e) => eprintln!("luneo-wa: reply draft: {e}"),
            }
        });
    }

    fn drafted(&mut self, chat: &str, text: String) {
        // Answered or read meanwhile: the toast is gone, so is the reason for a draft.
        let Some(m) = self.toasts.get(chat).cloned() else { return };
        let Some(c) = self.chat(chat).filter(|c| !c.preview_mine) else { return };
        self.drafts.insert(chat.to_string(), text.clone());
        // Into the chat's input too, unless the user started a message there.
        self.wa(json!({ "cmd": "draft", "chat": chat, "text": text, "ai": true, "if_empty": true }), |_, _| {});
        self.show(&c, &m, Some(&text));
    }

    // ---- Voice messages

    /// Writes a voice message down (downloads it, then luneod's speech to text) unless it is done or failed.
    fn transcribe(&mut self, chat: &str, id: &str) {
        if !self.set.transcribe || !self.speech || self.transcribing.contains(id) || self.failed.contains(id) || self.transcribing.len() >= 8 {
            return;
        }
        self.transcribing.insert(id.to_string());
        let (chat, id) = (chat.to_string(), id.to_string());
        self.wa(json!({ "cmd": "media", "chat": chat, "id": id }), move |d, r| {
            let Some(path) = r.ok().and_then(|v| v["path"].as_str().map(String::from)) else { return d.transcribed(&chat, &id, Err("no file".into())) };
            d.ask("app.transcribe", json!({ "app": "chats", "path": path }), move |d, r| {
                // Only needed for the transcript: the download goes again.
                let _ = std::fs::remove_file(&path);
                d.transcribed(&chat, &id, r.map(|v| v["text"].as_str().unwrap_or("").trim().to_string()));
            });
        });
    }

    fn transcribed(&mut self, chat: &str, id: &str, r: Result<String, String>) {
        self.transcribing.remove(id);
        match r {
            // Silence comes back as a lone "-".
            Ok(t) if t.chars().any(char::is_alphanumeric) => self.wa(json!({ "cmd": "transcript", "chat": chat, "id": id, "text": t }), |_, _| {}),
            r => {
                if let Err(e) = r {
                    eprintln!("luneo-wa: voice transcript: {e}");
                }
                self.failed.insert(id.to_string());
            }
        }
    }
}

/// A chat as a row of the search; message texts are not in it.
fn entry(c: &Chat) -> Value {
    let name: String = if c.own { "You · notes to yourself".into() } else { c.name.chars().take(80).collect() };
    let detail = match (c.unread, c.group) {
        (0, false) => "WhatsApp chat".to_string(),
        (0, true) => "WhatsApp group".to_string(),
        (n, _) => format!("WhatsApp · {n} unread"),
    };
    json!({ "key": c.id, "title": name, "detail": detail, "words": "whatsapp chat", "action": "open", "params": { "chat": c.id } })
}

/// One line for a message.
fn preview(m: &Msg) -> String {
    let dur = format!("{}:{:02}", m.secs / 60, m.secs % 60);
    let t = m.text.lines().next().unwrap_or("");
    match m.kind.as_str() {
        _ if m.deleted => "🚫 deleted".into(),
        "image" if t.is_empty() => "📷 Photo".into(),
        "image" => format!("📷 {t}"),
        "video" => format!("🎥 {}", if t.is_empty() { &dur } else { t }),
        "voice" if !m.transcript.is_empty() => format!("🎤 {}", m.transcript.lines().next().unwrap_or("")),
        "voice" => format!("🎤 {dur}"),
        "audio" => format!("🎵 {dur}"),
        "document" => format!("📄 {t}"),
        "sticker" => "Sticker".into(),
        "location" => format!("📍 {t}"),
        "contact" => format!("👤 {t}"),
        "poll" => format!("📊 {t}"),
        _ => t.into(),
    }
}

pub fn now_s() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

fn stamp(ts: i64) -> String {
    // SAFETY: localtime_r fills the struct it is given.
    let t = unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&ts, &mut tm);
        tm
    };
    format!("{:04}-{:02}-{:02} {:02}:{:02}", t.tm_year + 1900, t.tm_mon + 1, t.tm_mday, t.tm_hour, t.tm_min)
}

/// The chat for the model: the newest messages that fit, oldest first, "me" for the user, names in groups.
fn prompt(c: &Chat, msgs: &[Msg]) -> String {
    let mut lines = Vec::new();
    let mut size = 0;
    for m in msgs.iter().rev() {
        let who = if m.mine { "me" } else if c.group && !m.sender.is_empty() { &m.sender } else { &c.name };
        let body = if m.kind == "text" && !m.deleted { m.text.clone() } else { preview(m) };
        let body: String = body.chars().take(600).collect::<String>().replace('\n', " / ");
        let l = format!("[{}] {who}: {body}\n", stamp(m.ts));
        size += l.len();
        if size > MAX_HISTORY {
            break;
        }
        lines.push(l);
    }
    lines.reverse();
    let kind = if c.group { "group" } else { "one to one" };
    format!("Chat: {} ({kind})\nNow: {}\n\nMessages, oldest first (\"me\" is the user):\n{}\n", c.name, stamp(now_s()), lines.concat())
}

/// A model's answer without Markdown emphasis and quotes around it.
pub fn plain(s: &str) -> String {
    s.replace("**", "").trim().trim_matches('"').trim().to_string()
}
