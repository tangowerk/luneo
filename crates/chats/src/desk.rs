//! What Chats asks luneod for: the theme, AI reply suggestions, voice messages as text and the file dialog.
//! Without luneod these are missing and everything else works.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::time::Duration;

use luneo_kit::{Cx, ThemeArgs};
use serde_json::{Value, json};

use crate::Chats;
use crate::model::{self, Msg};

type Answer = Box<dyn FnOnce(&mut Chats, &mut Cx<Chats>, Result<Value, String>)>;

/// The history for a suggestion: luneod takes lines up to 64 KiB.
const HISTORY: usize = 40_000;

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
    /// Voice messages luneod was asked for.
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
        writeln!(s, "{}", json!({ "id": 1, "method": "chats.hello" })).ok()?;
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
                    let old = std::mem::take(&mut a.desk);
                    for (_, f) in old.waiting {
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

/// The chat as text for the model: oldest first, "me" for the user.
fn history(a: &Chats) -> String {
    let name = a.chat().map(|c| c.name.clone()).unwrap_or_default();
    let mut out: Vec<String> = Vec::new();
    let mut size = 0;
    for m in a.msgs.iter().filter(|m| !m.id.starts_with(crate::PENDING)).rev().take(40) {
        let who = if m.mine { "me" } else if m.sender.is_empty() { &name } else { &m.sender };
        let body: String = m.line().chars().take(600).collect::<String>().replace('\n', " / ");
        let l = format!("[{} {}] {who}: {body}\n", model::date(m.ts), model::hm(m.ts));
        size += l.len();
        if size > HISTORY {
            break;
        }
        out.push(l);
    }
    out.into_iter().rev().collect()
}

impl Chats {
    /// Asks again what luneod offers: at the start and when the window gets the focus (settings may have changed).
    pub fn desk_hello(&mut self, _: &mut Cx<Self>) {
        self.desk.ask("chats.hello", Value::Null, |a, cx, r| {
            let Ok(v) = r else { return };
            a.desk.ai = v["suggest"].as_str().map(String::from);
            a.desk.mark_ai = v["mark_ai"] == true;
            a.desk.transcribe = v["transcribe"] == true;
            cx.theme = theme_of(&v).theme();
            a.conv.changed();
        });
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
        let p = json!({
            "name": c.name, "group": c.group, "history": history(self),
            "draft": if same { "" } else { &draft }, "previous": if same { &draft } else { "" },
        });
        self.note = None;
        let chat = c.id.clone();
        let n = self.desk.next + 1;
        self.desk.asking = self
            .desk
            .ask("chats.suggest", p, move |a, _, r| {
                if a.desk.asking.as_ref().is_none_or(|x| x.0 != n) {
                    return;
                }
                a.desk.asking = None;
                match r {
                    Ok(v) => {
                        let text = v["text"].as_str().unwrap_or("").trim().to_string();
                        a.ai_text.insert(chat.clone(), text.clone());
                        if a.open == chat {
                            a.write.set(&text);
                            a.keep_draft();
                        }
                    }
                    Err(e) => a.note = Some(format!("No suggestion: {e}")),
                }
            })
            .map(|n| (n, c.id));
    }

    /// A voice message on screen without its text: luneod writes it down (it arrives as a changed message).
    pub fn want_text(&mut self, m: &Msg) {
        if self.desk.transcribe && m.kind == "voice" && m.transcript.is_empty() && !m.deleted && self.desk.asked.insert(m.id.clone()) {
            self.desk.ask("chats.transcribe", json!({ "chat": m.chat, "id": m.id }), |_, _, _| {});
        }
    }

    pub fn pick_files(&mut self, _: &mut Cx<Self>) {
        let chat = self.open.clone();
        if chat.is_empty() {
            return;
        }
        let asked = self.desk.ask("chats.pick", Value::Null, move |a, cx, r| match r {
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

    /// Setup → WhatsApp: linking and options are there.
    pub fn setup(&mut self) {
        self.desk.ask("chats.setup", Value::Null, |_, _, _| {});
    }
}
