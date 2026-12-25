//! Control from the phone (M17c, B-118): the account owner writes a command into their own chat
//! ("Message yourself"), e.g. `luneo status`, and luneo answers there. Off by default
//! (`[app.chats] control`); only the own chat, only messages written by the account, only recent
//! live ones, a fixed list of commands, a rate limit. Nothing that can't be undone is on the
//! list (no shutdown, no logout, no sending to others): those stay at the desk.
//!
//! It only sees messages and sends to the own chat; what it runs are luneod's actions.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::desk::{Desk, now_s, plain};
use crate::store::Msg;

/// Commands older than this (s) are history, not orders.
const FRESH_S: i64 = 120;
/// At most this many commands per minute.
const PER_MINUTE: usize = 6;

#[derive(Default)]
pub struct Ctl {
    /// Message ids already handled (a message can arrive again when its status changes).
    seen: VecDeque<String>,
    /// When the recent commands came (rate limit).
    recent: VecDeque<Instant>,
    /// The "too many" answer went out for this minute.
    warned: bool,
}

/// The command in a message: the text after the trigger word (`luneo status` → `status`).
/// The word must be the whole first token (a trailing comma is allowed), so luneo's own
/// answers ("luneo: …") never trigger.
fn command_of<'a>(text: &'a str, word: &str) -> Option<&'a str> {
    let t = text.trim();
    let first = t.split_whitespace().next()?;
    let w = first.strip_suffix(',').unwrap_or(first);
    if word.is_empty() || !w.eq_ignore_ascii_case(word) {
        return None;
    }
    Some(t[first.len()..].trim())
}

/// A new message: runs it when it is a command for luneo.
pub fn message(d: &mut Desk, m: &Msg) {
    if !d.set.control || !m.mine || m.deleted || m.kind != "text" {
        return;
    }
    let own = d.sh.own();
    if !own.contains(&m.chat) && !d.sh.store.lock().unwrap().chat(&m.chat, &own).is_some_and(|c| c.own) {
        return;
    }
    let Some(cmd) = command_of(&m.text, &d.set.control_word).map(str::to_string) else { return };
    let c = &mut d.ctl;
    if m.ts < now_s() - FRESH_S || c.seen.contains(&m.id) {
        return;
    }
    c.seen.push_back(m.id.clone());
    while c.seen.len() > 64 {
        c.seen.pop_front();
    }
    let t = Instant::now();
    while c.recent.front().is_some_and(|x| t.duration_since(*x) > Duration::from_secs(60)) {
        c.recent.pop_front();
    }
    if c.recent.len() >= PER_MINUTE {
        if !std::mem::replace(&mut c.warned, true) {
            answer(d, &m.chat, "too many commands: wait a minute");
        }
        return log(&cmd, "rate limited");
    }
    c.recent.push_back(t);
    c.warned = false;
    run(d, &m.chat, &cmd);
}

fn log(cmd: &str, outcome: &str) {
    let word = cmd.split_whitespace().next().unwrap_or("").to_lowercase();
    eprintln!("luneo-wa: control from the phone: {word}: {outcome}");
}

/// Writes into the own chat. The "luneo:" prefix keeps answers from being read as commands.
fn answer(d: &mut Desk, chat: &str, text: &str) {
    d.send_text(chat, &format!("luneo: {text}"));
}

const HELP: &str = "status · lock · volume 30 / +10 / -10 · mute · unmute · play · pause · next · previous · \
                    dnd on / off · notify <text> · screenshot · ask <question> · help";

/// The end of a command: into the log and the own chat.
fn done(d: &mut Desk, chat: &str, cmd: &str, r: Result<String, String>) {
    match r {
        Ok(t) => {
            log(cmd, "ok");
            answer(d, chat, &t);
        }
        Err(e) => {
            log(cmd, &format!("refused: {e}"));
            answer(d, chat, &e);
        }
    }
}

fn run(d: &mut Desk, chat: &str, cmd: &str) {
    let (word, rest) = cmd.split_once(char::is_whitespace).map_or((cmd, ""), |(a, b)| (a, b.trim()));
    let word = word.to_lowercase();
    let (chat, cmd) = (chat.to_string(), cmd.to_string());
    // An action of luneod's; its own words are the answer unless `say` has better ones.
    let act = |d: &mut Desk, name: &str, params: Value, say: Option<&'static str>| {
        let (chat, cmd) = (chat.clone(), cmd.clone());
        d.ask(luneo_proto::method::RUN, json!({ "name": name, "params": params, "origin": "phone" }), move |d, r| {
            let r = r.map(|v| say.map_or_else(|| v["effect"].as_str().unwrap_or("done").to_string(), String::from));
            done(d, &chat, &cmd, r);
        });
    };
    match word.as_str() {
        "" | "help" | "hilfe" | "?" => done(d, &chat, &cmd, Ok(format!("commands: {HELP}"))),
        "status" => d.ask(luneo_proto::method::INTROSPECT, Value::Null, move |d, r| {
            let own = d.sh.own();
            let unread = d.sh.store.lock().unwrap().chats(400, &own).iter().filter(|c| c.unread > 0 && !c.own).count();
            done(d, &chat, &cmd, r.map(|v| status(&v, unread)));
        }),
        "lock" | "sperren" => act(d, "system.lock", json!({}), Some("screen locked")),
        "volume" | "lautstärke" | "vol" => match volume(rest) {
            Ok(Some(p)) => act(d, "audio.volume", p, None),
            Ok(None) => d.ask(luneo_proto::method::INTROSPECT, Value::Null, move |d, r| {
                done(d, &chat, &cmd, r.map(|v| loudness(&v).unwrap_or("no audio device".into())));
            }),
            Err(e) => done(d, &chat, &cmd, Err(e.into())),
        },
        "mute" => act(d, "audio.mute", json!({ "mute": true }), None),
        "unmute" => act(d, "audio.mute", json!({ "mute": false }), None),
        "play" | "pause" | "playpause" => act(d, "media.control", json!({ "cmd": "play-pause", "osd": false }), None),
        "next" | "weiter" => act(d, "media.control", json!({ "cmd": "next", "osd": false }), None),
        "previous" | "prev" | "zurück" => act(d, "media.control", json!({ "cmd": "previous", "osd": false }), None),
        "dnd" => match rest.to_lowercase().as_str() {
            "on" | "an" => act(d, "notify.dnd", json!({ "on": true }), None),
            "off" | "aus" => act(d, "notify.dnd", json!({ "on": false }), None),
            _ => done(d, &chat, &cmd, Err("dnd on or dnd off".into())),
        },
        "notify" | "say" | "zeig" if !rest.is_empty() => {
            act(d, "notify.send", json!({ "summary": "From your phone", "body": rest, "app": "luneo" }), Some("shown on the desktop"));
        }
        "screenshot" | "screen" | "bildschirm" => d.ask("app.screenshot", json!({ "app": "chats" }), move |d, r| match r {
            Ok(v) => {
                log(&cmd, "ok");
                d.send_file(&chat, v["path"].as_str().unwrap_or(""), "luneo: screenshot");
            }
            Err(e) => done(d, &chat, &cmd, Err(format!("no screenshot: {e}"))),
        }),
        "ask" | "frag" if !rest.is_empty() => {
            let system = "You answer a question the user sent from their phone to their desktop assistant. Be brief \
                          (a few sentences, plain text, no Markdown), in the language of the question.";
            d.ask("app.ai", json!({ "app": "chats", "for": "phone", "system": system, "prompt": rest }), move |d, r| {
                let r = r.map(|v| plain(v["text"].as_str().unwrap_or(""))).map_err(|e| format!("ask failed: {e}"));
                done(d, &chat, &cmd, r.map(|t| if t.is_empty() { "the AI gave no text".into() } else { t }));
            });
        }
        // Anything that can't be undone stays at the desk.
        "shutdown" | "poweroff" | "reboot" | "restart" | "logout" | "suspend" | "hibernate" | "send" | "unlink" => {
            done(d, &chat, &cmd, Err(format!("{word} is not possible from the phone (only at the desk)")));
        }
        _ => done(d, &chat, &cmd, Err(format!("unknown command {word:?}; write \"help\" after the word for the list"))),
    }
}

/// The parameters of `audio.volume`; none: only asked how loud it is.
fn volume(rest: &str) -> Result<Option<Value>, &'static str> {
    const HOW: &str = "volume 30, +10 or -10";
    let v = rest.trim().trim_end_matches('%');
    let n = |s: &str| s.trim().parse::<u8>().map(|n| n.min(100)).map_err(|_| HOW);
    Ok(match (v.strip_prefix('+'), v.strip_prefix('-')) {
        _ if v.is_empty() => None,
        (Some(d), _) => Some(json!({ "delta": n(d)? })),
        (_, Some(d)) => Some(json!({ "delta": -i32::from(n(d)?) })),
        _ => Some(json!({ "value": n(v)? })),
    })
}

fn loudness(v: &Value) -> Option<String> {
    let o = &v["audio"]["output"];
    let muted = if o["muted"] == true { " muted" } else { "" };
    Some(format!("volume {} %{muted}", o["percent"].as_u64()?))
}

/// The answer to `status` from luneod's introspection.
fn status(v: &Value, unread: usize) -> String {
    let mut out = vec![if v["lock"]["state"] == "unlocked" { "screen unlocked".to_string() } else { "screen locked".to_string() }];
    let b = &v["system"]["battery"];
    if let Some(p) = b["percent"].as_u64() {
        let how = if b["charging"] == true { " charging" } else if b["plugged"] == true { " on power" } else { "" };
        out.push(format!("battery {p} %{how}"));
    }
    out.extend(loudness(v));
    if let Some(p) = v["media"]["players"].as_array().into_iter().flatten().find(|p| p["status"].as_str().is_some_and(|s| s.eq_ignore_ascii_case("playing"))) {
        let (a, t) = (p["artist"].as_str().unwrap_or(""), p["title"].as_str().unwrap_or(""));
        out.push(format!("playing: {a}{}{t}", if a.is_empty() { "" } else { " – " }));
    }
    out.push(format!("{unread} unread chat{}", if unread == 1 { "" } else { "s" }));
    if v["notify"]["dnd"] == true {
        out.push("do not disturb on".into());
    }
    out.join(" · ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trigger() {
        assert_eq!(command_of("luneo status", "luneo"), Some("status"));
        assert_eq!(command_of("  Luneo, volume 30 ", "luneo"), Some("volume 30"));
        assert_eq!(command_of("luneo", "luneo"), Some(""));
        assert_eq!(command_of("luneo: screen locked", "luneo"), None);
        assert_eq!(command_of("luneostatus", "luneo"), None);
        assert_eq!(command_of("Einkaufsliste: luneo status", "luneo"), None);
    }

    #[test]
    fn volumes() {
        assert_eq!(volume("30 %").unwrap(), Some(json!({ "value": 30 })));
        assert_eq!(volume("-10").unwrap(), Some(json!({ "delta": -10 })));
        assert_eq!(volume("+5").unwrap(), Some(json!({ "delta": 5 })));
        assert_eq!(volume("").unwrap(), None);
        assert!(volume("loud").is_err());
    }
}
