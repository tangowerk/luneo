//! What the Chats window (`luneo-chats`, crates/chats) asks luneod for over the IPC socket: theme and
//! options, reply suggestions, voice messages as text, the file dialog. And opening that window.
//! Chat contents are only passed on to the AI provider, never logged.

use std::path::PathBuf;

use luneo_proto::{Error, code};
use serde_json::{Value as Json, json};

use crate::app::App;
use crate::whatsapp::{Chat, Msg};

/// The window's app_id.
pub const APP_ID: &str = "luneo-chats";

const SYSTEM: &str = "You write the user's next WhatsApp message in an ongoing chat. Match the chat's language, \
    tone and length (usually short and casual), answer what is open, never invent facts, dates or promises the user \
    didn't make (ask back instead). Write only the message text: no quotes, no preamble, no Markdown, no signature.";

fn stamp(ts: i64) -> String {
    // SAFETY: localtime_r fills the struct it is given.
    let t = unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&ts, &mut tm);
        tm
    };
    format!("{:04}-{:02}-{:02} {:02}:{:02}", t.tm_year + 1900, t.tm_mon + 1, t.tm_mday, t.tm_hour, t.tm_min)
}

fn prompt(name: &str, group: bool, history: &str) -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
    let kind = if group { "group" } else { "one to one" };
    format!("Chat: {name} ({kind})\nNow: {}\n\nMessages, oldest first (\"me\" is the user):\n{history}\n", stamp(now))
}

/// The chat as text for the model: oldest first, "me" for the user, names in groups.
fn transcript(chat: &Chat, msgs: &[Msg]) -> String {
    let mut out = String::new();
    for m in &msgs[msgs.len().saturating_sub(40)..] {
        let who = if m.mine {
            "me"
        } else if chat.group && !m.sender.is_empty() {
            &m.sender
        } else {
            &chat.name
        };
        let body = if m.kind == "text" && !m.deleted {
            m.text.clone()
        } else if m.kind == "voice" && !m.transcript.is_empty() {
            format!("(voice message) {}", m.transcript)
        } else {
            crate::whatsapp::preview(m)
        };
        let body: String = body.chars().take(600).collect::<String>().replace('\n', " / ");
        out.push_str(&format!("[{}] {who}: {body}\n", stamp(m.ts)));
    }
    out
}

fn plain(text: &str) -> String {
    crate::ai::oneshot::plain(text).trim_matches('"').trim().to_string()
}

/// A reply draft for a toast (M17b): `msgs` are the chat's recent messages. False when nothing was asked.
pub fn draft_for(app: &mut App, chat_id: &str, msgs: &[Msg]) -> bool {
    let Some(chat) = app.core.whatsapp.chats.iter().find(|c| c.id == chat_id).cloned() else { return false };
    if msgs.last().is_none_or(|m| m.mine) {
        return false;
    }
    let p = prompt(&chat.name, chat.group, &transcript(&chat, msgs)) + "Write the user's next message.\n";
    let id = chat_id.to_string();
    let r = crate::ai::oneshot::ask(app, "chats", SYSTEM.into(), p, move |app, r| {
        crate::whatsapp::drafted(app, &id, r.map(|t| plain(&t)));
    });
    if let Err(e) = r {
        eprintln!("luneod: whatsapp draft: {e}");
        return false;
    }
    true
}

/// `chats.hello`: the theme and what luneod can do for the window.
fn hello(app: &App) -> Json {
    let w = &app.core.config.whatsapp;
    let ai = app.core.config.ai.for_fn("chats").map(|(n, _)| n.to_string()).filter(|_| w.suggest);
    json!({ "theme": crate::capture::edit::theme_args(app), "suggest": ai, "mark_ai": w.mark_ai, "transcribe": w.transcribe })
}

/// `chats.suggest {name, group, history, draft, previous}` → `{text}`, later.
fn suggest(app: &mut App, client: u64, id: u64, p: &Json) -> Result<(), String> {
    let s = |k: &str| p[k].as_str().unwrap_or("").trim().to_string();
    if !app.core.config.whatsapp.suggest {
        return Err("off in Setup → WhatsApp".into());
    }
    let history = s("history");
    if history.is_empty() {
        return Err("no messages to answer yet".into());
    }
    let mut q = prompt(&s("name"), p["group"] == true, &history);
    // A text the user wrote is what they want to say; the last suggestion unchanged means "another one".
    match (s("draft"), s("previous")) {
        (d, _) if !d.is_empty() => {
            q.push_str(&format!("The user started this message; turn it into the message they want to send, keep its meaning:\n{d}\n"));
        }
        (_, o) if !o.is_empty() => q.push_str(&format!("Suggest a different message than this one:\n{o}\n")),
        _ => q.push_str("Write the user's next message.\n"),
    }
    crate::ai::oneshot::ask(app, "chats", SYSTEM.into(), q, move |app, r| {
        let r = r.map(|t| plain(&t)).and_then(|t| if t.is_empty() { Err("the AI gave no text".into()) } else { Ok(json!({ "text": t })) });
        crate::ipc::reply(app, client, id, r.map_err(|e: String| Error::new(code::FAILED, e)));
    })
}

/// The `chats.…` methods. None: answered later.
pub fn ipc(app: &mut App, client: u64, id: u64, method: &str, p: Json) -> Option<Result<Json, Error>> {
    let failed = |e: String| Error::new(code::FAILED, e);
    Some(match method {
        "chats.hello" => Ok(hello(app)),
        "chats.suggest" => match suggest(app, client, id, &p) {
            Ok(()) => return None,
            Err(e) => Err(failed(e)),
        },
        "chats.transcribe" => {
            crate::whatsapp::transcribe(app, p["chat"].as_str().unwrap_or(""), p["id"].as_str().unwrap_or(""));
            Ok(json!({}))
        }
        "chats.pick" => {
            let done = move |app: &mut App, paths: Vec<PathBuf>| {
                crate::ipc::reply(app, client, id, Ok(json!({ "files": paths })));
            };
            crate::filechooser::ask(app, "Attach files", "Chats", true, Box::new(done));
            return None;
        }
        "chats.setup" => {
            let call = luneo_proto::Call { name: "panel.show".into(), params: json!({ "mode": "setup", "page": "whatsapp" }) };
            crate::actions::run(app, call, false, false, true).map(|_| json!({}))
        }
        m => Err(Error::new(code::UNKNOWN_METHOD, format!("no method {m:?}"))),
    })
}

/// Shows the Chats window (at `chat`): the open one, else a new one. The chat's id goes through luneo-wa,
/// never into a command line.
pub fn open(app: &mut App, chat: Option<&str>) {
    if let Some(c) = chat {
        crate::whatsapp::show(app, c);
    }
    if crate::palette::is_open(app) {
        crate::card::close(app);
    }
    let there = crate::wmc::recent_window(&app.core.wm, |a| a == APP_ID).map(|w| w.id);
    if let Some(id) = there {
        return crate::wmc::focus_window(app, id);
    }
    let bin = std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.join(APP_ID))).filter(|p| p.exists());
    let bin = bin.unwrap_or_else(|| PathBuf::from(APP_ID)).to_string_lossy().into_owned();
    // In a scope of its own: it stays open while luneod restarts.
    if let Err(e) = crate::ui::exec_app(app, &format!("exec '{}'", bin.replace('\'', "'\\''")), Some(APP_ID)) {
        eprintln!("luneod: luneo-chats: {e}");
    }
}

/// Whether the Chats window has the keyboard, and its id.
pub fn focused(app: &App) -> Option<u32> {
    let st = &app.core.wm;
    st.windows.iter().find(|w| w.app_id == APP_ID && w.id == st.focus.0).map(|w| w.id)
}
