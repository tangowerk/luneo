//! What Chats has through luneod: the file dialog, and what luneo-wa offers with it: AI reply suggestions and voice
//! messages as text. Without luneod these are missing and everything else works.

use luneo_kit::{Cx, desk};
use serde_json::{Value, json};

use crate::Chats;
use crate::model::Msg;

#[derive(Default)]
pub struct Desk {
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

impl Chats {
    /// What the service offers: when the window gets the focus (settings may have changed).
    pub fn ask_offers(&mut self) {
        crate::link::tell(&mut self.wa, json!({ "cmd": "desk" }));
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
            crate::link::tell(&mut self.wa, json!({ "cmd": "transcribe", "chat": m.chat, "id": m.id }));
        }
    }

    pub fn pick_files(&mut self, cx: &mut Cx<Self>) {
        let chat = self.open.clone();
        if chat.is_empty() {
            return;
        }
        let ask = || desk::luneod("app.pick", json!({ "app": "chats", "title": "Attach files", "multiple": true }), None);
        cx.spawn(ask, move |a: &mut Chats, cx, r| {
            match r {
                Ok(v) => {
                    let f = v["files"].as_array().into_iter().flatten().filter_map(Value::as_str).map(Into::into).collect();
                    a.attach(cx, &chat, f);
                }
                Err(e) => a.note = Some(format!("No file dialog ({e}); files can be dropped or pasted here")),
            }
            cx.redraw();
        });
    }
}
