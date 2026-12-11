//! Control from the phone (M17c, B-118): the account owner writes a command into their own chat
//! ("Message yourself"), e.g. `luneo status`, and luneo answers there. Off by default
//! (`[whatsapp] control`); only the own chat, only messages written by the account, only recent
//! live ones, a fixed list of commands, a rate limit. Nothing that can't be undone is on the
//! list (no shutdown, no logout, no sending to others): those stay at the desk.
//!
//! The module only sees messages and a "send to the own chat" function, so other messengers
//! (B-119) can feed it the same way.
use std::collections::VecDeque;
use std::time::{Duration, Instant};

use serde_json::{Value as Json, json};

use crate::app::App;
use crate::whatsapp::Msg;

/// Commands older than this (s) are history, not orders.
const FRESH_S: i64 = 120;
/// At most this many commands per minute.
const PER_MINUTE: usize = 6;
const LOG_MAX: usize = 20;

#[derive(Default)]
pub struct Ctl {
    /// Message ids already handled (a message can arrive again when its status changes).
    seen: VecDeque<String>,
    /// When the recent commands came (rate limit).
    recent: VecDeque<Instant>,
    /// The "too many" answer went out for this minute.
    warned: bool,
    /// Recent commands: (unix s, command word, outcome), newest last.
    pub log: VecDeque<(i64, String, String)>,
}

fn now_s() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

/// The command in a message: the text after the trigger word (`luneo status` → `status`).
/// The word must be the whole first token (a trailing comma is allowed), so luneo's own
/// answers ("luneo: …") never trigger.
pub fn command_of<'a>(text: &'a str, word: &str) -> Option<&'a str> {
    let t = text.trim();
    let first = t.split_whitespace().next()?;
    let w = first.strip_suffix(',').unwrap_or(first);
    if !w.eq_ignore_ascii_case(word) {
        return None;
    }
    Some(t[first.len()..].trim())
}

fn is_own_chat(app: &App, chat: &str) -> bool {
    let w = &app.core.whatsapp;
    (!w.own_chat.is_empty() && w.own_chat == chat) || w.chats.iter().any(|c| c.id == chat && c.own)
}

/// A new or changed message: runs it when it is a command for luneo.
pub fn message(app: &mut App, m: &Msg) {
    let cfg = &app.core.config.whatsapp;
    if !cfg.control || !m.mine || m.deleted || m.kind != "text" || !is_own_chat(app, &m.chat) {
        return;
    }
    let Some(cmd) = command_of(&m.text, &cfg.control_word).map(str::to_string) else { return };
    if m.ts < now_s() - FRESH_S || app.core.chatctl.seen.contains(&m.id) {
        return;
    }
    let c = &mut app.core.chatctl;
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
            let chat = m.chat.clone();
            answer(app, &chat, "too many commands: wait a minute");
        }
        log(app, &cmd, "rate limited");
        return;
    }
    c.recent.push_back(t);
    c.warned = false;
    let chat = m.chat.clone();
    run(app, &chat, &cmd);
}

fn log(app: &mut App, cmd: &str, outcome: &str) {
    let word = cmd.split_whitespace().next().unwrap_or("").to_lowercase();
    eprintln!("luneod: control from the phone: {word}: {outcome}");
    let l = &mut app.core.chatctl.log;
    l.push_back((now_s(), word, outcome.to_string()));
    while l.len() > LOG_MAX {
        l.pop_front();
    }
}

/// Writes into the own chat. The "luneo:" prefix keeps answers from being read as commands.
fn answer(app: &mut App, chat: &str, text: &str) {
    if let Err(e) = crate::whatsapp::send_text(app, chat, &format!("luneo: {text}")) {
        eprintln!("luneod: control answer: {e}");
    }
}

pub const HELP: &str = "status · lock · volume 30 / +10 / -10 · mute · unmute · play · pause · next · previous · \
                        dnd on / off · notify <text> · screenshot · ask <question> · help";

fn action(app: &mut App, name: &str, params: Json) -> Result<String, String> {
    let call = luneo_proto::Call { name: name.into(), params };
    crate::actions::run(app, call, false, false, true).map(|r| r.effect).map_err(|e| e.message)
}

fn run(app: &mut App, chat: &str, cmd: &str) {
    let (word, rest) = cmd.split_once(char::is_whitespace).map_or((cmd, ""), |(a, b)| (a, b.trim()));
    let word = word.to_lowercase();
    let r: Result<String, String> = match word.as_str() {
        "" | "help" | "hilfe" | "?" => Ok(format!("commands: {HELP}")),
        "status" => Ok(status(app)),
        "lock" | "sperren" => {
            if crate::lock::is_locked(app) {
                Ok("the screen is locked already".into())
            } else {
                action(app, "lock", json!({})).map(|_| "screen locked".into())
            }
        }
        "volume" | "lautstärke" | "vol" => volume(app, rest),
        "mute" => action(app, "audio.mute", json!({ "mute": true })),
        "unmute" => action(app, "audio.mute", json!({ "mute": false })),
        "play" | "pause" | "playpause" => action(app, "media.control", json!({ "cmd": "play-pause", "osd": false })),
        "next" | "weiter" => action(app, "media.control", json!({ "cmd": "next", "osd": false })),
        "previous" | "prev" | "zurück" => action(app, "media.control", json!({ "cmd": "previous", "osd": false })),
        "dnd" => match rest.to_lowercase().as_str() {
            "on" | "an" => action(app, "notify.dnd", json!({ "on": true })),
            "off" | "aus" => action(app, "notify.dnd", json!({ "on": false })),
            _ => Err("dnd on or dnd off".into()),
        },
        "notify" | "say" | "zeig" if !rest.is_empty() => {
            action(app, "notify.send", json!({ "summary": "From your phone", "body": rest, "app": "luneo" })).map(|_| "shown on the desktop".into())
        }
        "screenshot" | "screen" | "bildschirm" => return screenshot(app, chat, cmd),
        "ask" | "frag" if !rest.is_empty() => return ask(app, chat, cmd, rest),
        // Anything that can't be undone stays at the desk.
        "shutdown" | "poweroff" | "reboot" | "restart" | "logout" | "suspend" | "hibernate" | "send" | "unlink" => {
            Err(format!("{word} is not possible from the phone (only at the desk)"))
        }
        _ => Err(format!("unknown command {word:?}; {}", "write \"help\" after the word for the list")),
    };
    match r {
        Ok(text) => {
            log(app, cmd, "ok");
            answer(app, chat, &text);
        }
        Err(e) => {
            log(app, cmd, &format!("refused: {e}"));
            answer(app, chat, &e);
        }
    }
}

fn volume(app: &mut App, rest: &str) -> Result<String, String> {
    let v = rest.trim().trim_end_matches('%');
    let params = if let Some(d) = v.strip_prefix('+') {
        json!({ "delta": d.trim().parse::<i32>().map_err(|_| "volume 30, +10 or -10")? })
    } else if let Some(d) = v.strip_prefix('-') {
        json!({ "delta": -d.trim().parse::<i32>().map_err(|_| "volume 30, +10 or -10")? })
    } else if v.is_empty() {
        let a = app.core.audio.as_ref().and_then(|a| a.current(crate::audio::Target::Output));
        return Ok(a.map_or("no audio device".into(), |l| format!("volume {} %{}", l.percent, if l.muted { " (muted)" } else { "" })));
    } else {
        json!({ "value": v.parse::<u8>().map_err(|_| "volume 30, +10 or -10")?.min(100) })
    };
    action(app, "audio.volume", params)
}

fn status(app: &App) -> String {
    let mut out = Vec::new();
    out.push(if crate::lock::is_locked(app) { "screen locked".to_string() } else { "screen unlocked".to_string() });
    if let Some(b) = app.core.sysbus.as_ref().and_then(|s| s.state.battery.as_ref()) {
        let how = if b.charging {
            " charging"
        } else if b.plugged {
            " on power"
        } else {
            ""
        };
        out.push(format!("battery {} %{how}", b.percent));
    }
    if let Some(l) = app.core.audio.as_ref().and_then(|a| a.current(crate::audio::Target::Output)) {
        out.push(format!("volume {} %{}", l.percent, if l.muted { " muted" } else { "" }));
    }
    if let Some(p) = app.core.media.as_ref().and_then(|m| m.players.iter().find(|p| p.playing())) {
        let what = if p.artist.is_empty() { p.title.clone() } else { format!("{} – {}", p.artist, p.title) };
        out.push(format!("playing: {what}"));
    }
    let unread = app.core.whatsapp.chats.iter().filter(|c| c.unread > 0 && !c.own).count();
    out.push(format!("{unread} unread chat{}", if unread == 1 { "" } else { "s" }));
    if app.core.config.notify.dnd {
        out.push("do not disturb on".into());
    }
    out.join(" · ")
}

/// The focused monitor as a PNG into the own chat (refused while locked: the lock screen hides it).
fn screenshot(app: &mut App, chat: &str, cmd: &str) {
    if crate::lock::is_locked(app) {
        log(app, cmd, "refused: locked");
        return answer(app, chat, "the screen is locked: no screenshot");
    }
    let Some(out) = app.core.hypr.as_ref().and_then(|h| h.model.focused_monitor.clone()).or_else(|| app.output_names().into_iter().next()) else {
        log(app, cmd, "refused: no monitor");
        return answer(app, chat, "no monitor");
    };
    let chat = chat.to_string();
    let cmd = cmd.to_string();
    crate::capture::wl::grab(
        app,
        crate::capture::wl::Source::Output(out),
        false,
        Box::new(move |app, r| {
            let file = r.and_then(|s| crate::capture::out::png(&s)).and_then(|png| {
                let dir = std::env::var_os("XDG_CACHE_HOME")
                    .map(std::path::PathBuf::from)
                    .unwrap_or_else(|| std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".cache"))
                    .join("luneo/pasted");
                std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
                let p = dir.join(format!("screenshot-{}.png", now_s()));
                std::fs::write(&p, png).map_err(|e| e.to_string())?;
                Ok(p)
            });
            match file.and_then(|p| crate::whatsapp::send_file(app, &chat, &p, "luneo: screenshot")) {
                Ok(()) => log(app, &cmd, "ok"),
                Err(e) => {
                    log(app, &cmd, &format!("failed: {e}"));
                    answer(app, &chat, &format!("screenshot failed: {e}"));
                }
            }
        }),
    );
}

/// A question for the configured AI provider; the answer goes into the own chat.
fn ask(app: &mut App, chat: &str, cmd: &str, question: &str) {
    let system = "You answer a question the user sent from their phone to their desktop assistant. Be brief \
                  (a few sentences, plain text, no Markdown), in the language of the question."
        .to_string();
    let c2 = chat.to_string();
    let cmd2 = cmd.to_string();
    let r = crate::ai::oneshot::ask(app, "phone", system, question.to_string(), move |app, r| match r {
        Ok(t) => {
            let t = crate::ai::oneshot::plain(&t).trim().to_string();
            log(app, &cmd2, "ok");
            answer(app, &c2, if t.is_empty() { "the AI gave no text" } else { &t });
        }
        Err(e) => {
            log(app, &cmd2, &format!("failed: {e}"));
            answer(app, &c2, &format!("ask failed: {e}"));
        }
    });
    if let Err(e) = r {
        log(app, cmd, &format!("refused: {e}"));
        answer(app, chat, &e);
    }
}

pub fn state(app: &App) -> Json {
    let c = &app.core.chatctl;
    json!({
        "on": app.core.config.whatsapp.control,
        "word": app.core.config.whatsapp.control_word,
        "log": c.log.iter().map(|(t, w, o)| json!({ "at": t, "cmd": w, "outcome": o })).collect::<Vec<_>>(),
    })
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
}
