//! What Chats asks luneod for: the theme and the file dialog; and what luneo-wa offers through luneod: AI reply
//! suggestions and voice messages as text. Without luneod these are missing and everything else works.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::time::Duration;

use luneo_kit::{Cx, ThemeArgs};
use serde_json::{Value, json};

use crate::Chats;
use crate::model::Msg;

type Answer = Box<dyn FnOnce(&mut Chats, &mut Cx<Chats>, Result<Value, String>)>;

#[derive(Default)]
pub struct Desk {
    out: Option<UnixStream>,
    next: u64,
    waiting: HashMap<u64, Answer>,
    /// Suggestions are on and a provider is there: its name.
    pub ai: Option<String>,
    /// Messages the AI wrote, sent unchanged, start with 🤖.
    pub mark_ai: bool,
    pub transcribe: bool,
    /// The suggestion being written: its number and chat.
    pub asking: Option<(u64, String)>,
    asks: u64,
    /// Voice messages the service was asked for.
    asked: std::collections::HashSet<String>,
}

fn connect() -> Option<UnixStream> {
    UnixStream::connect(luneo_proto::socket_path().ok()?).ok()
}

/// The theme before the first frame; the default one when luneod doesn't answer at once.
pub fn theme() -> ThemeArgs {
    let ask = || {
        let mut s = connect()?;
        s.set_read_timeout(Some(Duration::from_millis(200))).ok()?;
        writeln!(s, "{}", json!({ "id": 1, "method": "app.hello", "params": { "app": "chats" } })).ok()?;
        let mut l = String::new();
        BufReader::new(s).read_line(&mut l).ok()?;
        serde_json::from_str::<Value>(&l).ok()
    };
    ask().map(|v| theme_of(&v["result"])).unwrap_or_default()
}

fn theme_of(v: &Value) -> ThemeArgs {
    let mut t = ThemeArgs::default();
    let mut it = v["theme"].as_array().into_iter().flatten().filter_map(Value::as_str).map(String::from);
    while let Some(a) = it.next() {
        if let Err(e) = t.take(&a, || it.next()) {
            eprintln!("luneo-chats: theme: {e}");
        }
    }
    t
}

pub fn start(cx: &Cx<Chats>) {
    let tx = cx.sender();
    let _ = std::thread::Builder::new().name("luneo-desk".into()).spawn(move || {
        loop {
            if let Some(s) = connect()
                && let Ok(w) = s.try_clone()
            {
                let up = move |a: &mut Chats, cx: &mut Cx<Chats>| {
                    a.desk.out = Some(w);
                    a.desk_hello(cx);
                };
                if tx.send(Box::new(up)).is_err() {
                    return;
                }
                for l in BufReader::new(s).lines().map_while(Result::ok) {
                    let Ok(v) = serde_json::from_str::<Value>(&l) else { continue };
                    let got = move |a: &mut Chats, cx: &mut Cx<Chats>| {
                        let Some(f) = v["id"].as_u64().and_then(|i| a.desk.waiting.remove(&i)) else { return };
                        let r = if v["ok"] == true { Ok(v["result"].clone()) } else { Err(v["error"]["message"].as_str().unwrap_or("no answer").to_string()) };
                        f(a, cx, r);
                        cx.redraw();
                    };
                    if tx.send(Box::new(got)).is_err() {
                        return;
                    }
                }
                let down = |a: &mut Chats, cx: &mut Cx<Chats>| {
                    a.desk.out = None;
                    for (_, f) in std::mem::take(&mut a.desk.waiting) {
                        f(a, cx, Err("luneo isn't running".into()));
                    }
                    cx.redraw();
                };
                if tx.send(Box::new(down)).is_err() {
                    return;
                }
            }
            std::thread::sleep(Duration::from_secs(2));
        }
    });
}

impl Desk {
    pub fn up(&self) -> bool {
        self.out.is_some()
    }

    fn ask(&mut self, method: &str, params: Value, done: impl FnOnce(&mut Chats, &mut Cx<Chats>, Result<Value, String>) + 'static) -> Option<u64> {
        let out = self.out.as_mut()?;
        self.next += 1;
        writeln!(out, "{}", json!({ "id": self.next, "method": method, "params": params })).ok()?;
        self.waiting.insert(self.next, Box::new(done));
        Some(self.next)
    }
}

impl Chats {
    /// The theme, and what the service offers: at the start and when the window gets the focus (settings may have changed).
    pub fn desk_hello(&mut self, _: &mut Cx<Self>) {
        self.desk.ask("app.hello", json!({ "app": "chats" }), |a, cx, r| {
            let Ok(v) = r else { return };
            cx.theme = theme_of(&v).theme();
            a.conv.changed();
        });
        self.wa.tell(json!({ "cmd": "desk" }));
    }

    /// The service's `desk` event.
    pub fn offered(&mut self, v: &Value) {
        self.desk.ai = v["suggest"].as_str().map(String::from);
        self.desk.mark_ai = v["mark_ai"] == true;
        self.desk.transcribe = v["transcribe"] == true;
        self.conv.changed();
    }

    /// Asks for a reply; it goes into the input, nothing is sent.
    pub fn suggest(&mut self, _: &mut Cx<Self>) {
        if self.desk.ai.is_none() || self.open.is_empty() {
            return;
        }
        if self.desk.asking.take().is_some() {
            return;
        }
        let Some(c) = self.chat().cloned() else { return };
        let draft = self.write.text().trim().to_string();
        let same = !draft.is_empty() && self.ai_text.get(&c.id).is_some_and(|s| *s == draft);
        let (draft, previous) = if same { (String::new(), draft) } else { (draft, String::new()) };
        self.note = None;
        let chat = c.id.clone();
        self.desk.asks += 1;
        let n = self.desk.asks;
        let asked = self.wa.ask(json!({ "cmd": "suggest", "chat": c.id, "draft": draft, "previous": previous }), move |a, _, v| {
            if a.desk.asking.as_ref().is_none_or(|x| x.0 != n) {
                return;
            }
            a.desk.asking = None;
            if v["ok"] != true {
                a.note = Some(format!("No suggestion: {}", v["error"].as_str().unwrap_or("no answer")));
                return;
            }
            let text = v["text"].as_str().unwrap_or("").trim().to_string();
            a.ai_text.insert(chat.clone(), text.clone());
            if a.open == chat {
                a.write.set(&text);
                a.keep_draft();
            }
        });
        self.desk.asking = asked.then_some((n, c.id));
    }

    /// A voice message on screen without its text: the service writes it down (it arrives as a changed message).
    pub fn want_text(&mut self, m: &Msg) {
        if self.desk.transcribe && m.kind == "voice" && m.transcript.is_empty() && !m.deleted && self.desk.asked.insert(m.id.clone()) {
            self.wa.tell(json!({ "cmd": "transcribe", "chat": m.chat, "id": m.id }));
        }
    }

    pub fn pick_files(&mut self, _: &mut Cx<Self>) {
        let chat = self.open.clone();
        if chat.is_empty() {
            return;
        }
        let asked = self.desk.ask("app.pick", json!({ "app": "chats", "title": "Attach files", "multiple": true }), move |a, cx, r| match r {
            Ok(v) => {
                let f = v["files"].as_array().into_iter().flatten().filter_map(Value::as_str).map(Into::into).collect();
                a.attach(cx, &chat, f);
            }
            Err(e) => a.note = Some(format!("No file dialog: {e}")),
        });
        if asked.is_none() {
            self.note = Some("The file dialog needs luneod; files can be dropped or pasted here".into());
        }
    }
}
