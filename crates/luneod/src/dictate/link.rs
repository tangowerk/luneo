//! The connection to `luneo-ear`, the dictation's service: one for as long as Dictation is on, so that a key press is
//! heard at once. It comes back by itself when the service was restarted.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

use serde_json::{Value as Json, json};

use super::{ID, heard, lost, on};
use crate::app::App;

const SERVICE: &str = "luneo-ear";
/// How long the service may take to start.
const START: Duration = Duration::from_secs(10);

type Answer = Box<dyn FnOnce(&mut App, Result<String, String>)>;

#[derive(Default)]
pub struct Link {
    out: Option<UnixStream>,
    /// Number of the connection (a former one's end is no news).
    run: u64,
    connecting: bool,
    /// Said before the connection was there.
    early: Vec<Json>,
    /// Who waits for an answer.
    asked: HashMap<u64, Answer>,
    req: u64,
}

impl Link {
    pub fn up(&self) -> bool {
        self.out.is_some()
    }
}

enum Said {
    Up(UnixStream),
    Line(Json),
    Gone(String),
}

/// Dictation was switched on or off, or a setting changed: connects, ends, or passes the settings on.
pub fn sync(app: &mut App) {
    if !on() {
        super::cancel(app);
        app.core.dictate.link.run += 1;
        close(app, "Dictation was switched off");
        return;
    }
    if app.core.dictate.link.up() {
        settings(app);
    } else {
        connect(app);
    }
}

fn settings(app: &mut App) {
    let v = json!({ "cmd": "settings", "settings": crate::optional::settings_of(app, ID) });
    write(app, &v);
}

/// Sends `v`, once the service is there.
pub fn send(app: &mut App, v: Json) {
    if app.core.dictate.link.up() {
        write(app, &v);
    } else {
        app.core.dictate.link.early.push(v);
        connect(app);
    }
}

/// Sends `v` and hands `done` the text of the answer.
pub fn ask(app: &mut App, mut v: Json, done: impl FnOnce(&mut App, Result<String, String>) + 'static) {
    let l = &mut app.core.dictate.link;
    l.req += 1;
    v["req"] = json!(l.req);
    l.asked.insert(l.req, Box::new(done));
    send(app, v);
}

fn write(app: &mut App, v: &Json) {
    let l = &mut app.core.dictate.link;
    if let Some(e) = l.out.as_mut().and_then(|s| writeln!(s, "{v}").err()) {
        // Its reader says that it is gone.
        eprintln!("luneod: {SERVICE}: {e}");
        if let Some(s) = &l.out {
            let _ = s.shutdown(std::net::Shutdown::Both);
        }
    }
}

fn close(app: &mut App, why: &str) {
    let l = &mut app.core.dictate.link;
    if let Some(s) = l.out.take() {
        let _ = s.shutdown(std::net::Shutdown::Both);
    }
    l.connecting = false;
    l.early.clear();
    let asked: Vec<Answer> = std::mem::take(&mut l.asked).into_values().collect();
    asked.into_iter().for_each(|f| f(app, Err(why.into())));
    lost(app);
}

fn connect(app: &mut App) {
    let l = &mut app.core.dictate.link;
    if l.connecting || l.up() {
        return;
    }
    l.connecting = true;
    l.run += 1;
    let run = l.run;
    let (tx, rx) = calloop::channel::channel::<Said>();
    let src = app.handle().insert_source(rx, move |ev, _, app: &mut App| {
        if let calloop::channel::Event::Msg(m) = ev
            && app.core.dictate.link.run == run
        {
            said(app, m);
        }
    });
    let reader = move || {
        let s = match open() {
            Ok(s) => s,
            Err(e) => return drop(tx.send(Said::Gone(e))),
        };
        let Ok(out) = s.try_clone() else { return drop(tx.send(Said::Gone("no more files".into()))) };
        let _ = tx.send(Said::Up(out));
        for l in BufReader::new(s).lines().map_while(Result::ok) {
            if let Ok(v) = serde_json::from_str(&l)
                && tx.send(Said::Line(v)).is_err()
            {
                return;
            }
        }
        let _ = tx.send(Said::Gone("the service ended".into()));
    };
    let made = src.map(drop).map_err(|e| e.to_string());
    if let Err(e) = made.and_then(|()| std::thread::Builder::new().name("dictate-link".into()).spawn(reader).map(drop).map_err(|e| e.to_string())) {
        eprintln!("luneod: {SERVICE}: {e}");
        close(app, &e);
    }
}

/// Connects, starting the service when it isn't there.
fn open() -> Result<UnixStream, String> {
    let sock = luneo_proto::apps::socket(SERVICE)?;
    let until = Instant::now() + START;
    let mut started = false;
    loop {
        match UnixStream::connect(&sock) {
            Ok(s) => {
                let _ = s.set_write_timeout(Some(Duration::from_millis(200)));
                return Ok(s);
            }
            Err(_) if !started => {
                started = true;
                luneo_proto::apps::start(SERVICE, true)?;
            }
            Err(e) if Instant::now() >= until => return Err(e.to_string()),
            Err(_) => std::thread::sleep(Duration::from_millis(30)),
        }
    }
}

fn said(app: &mut App, m: Said) {
    match m {
        Said::Up(s) => {
            let l = &mut app.core.dictate.link;
            l.out = Some(s);
            l.connecting = false;
            let early = std::mem::take(&mut l.early);
            settings(app);
            early.iter().for_each(|v| write(app, v));
        }
        Said::Line(v) if v["ev"] == "reply" => {
            let asked = v["req"].as_u64().and_then(|r| app.core.dictate.link.asked.remove(&r));
            let error = v["error"].as_str().map(str::to_string);
            match asked {
                Some(f) => f(app, error.map_or_else(|| Ok(v["text"].as_str().unwrap_or("").to_string()), Err)),
                None => error.into_iter().for_each(|e| eprintln!("luneod: {SERVICE}: {e}")),
            }
        }
        Said::Line(v) => heard(app, &v),
        Said::Gone(e) => {
            eprintln!("luneod: {SERVICE}: {e}");
            let was_up = app.core.dictate.link.up();
            close(app, &e);
            // Updated or crashed: it is back in a moment. One that doesn't start is tried again with the next key press.
            if was_up {
                crate::capture::control::later(app, Duration::from_secs(1), |app| {
                    if on() {
                        connect(app);
                    }
                });
            }
        }
    }
}

/// What is spoken: the setting `language`, else luneo's language as a code.
pub fn language(app: &App) -> String {
    let set = crate::optional::text(app, ID, "language").unwrap_or_default().trim().to_lowercase();
    if set.is_empty() { lang_code(&crate::capture::out::user_lang_code(app)) } else { set }
}

/// Two-letter code from `de`, `de_DE.UTF-8`, `German`/`Deutsch` (empty when unknown).
fn lang_code(v: &str) -> String {
    let l = v.trim().to_lowercase();
    let named = [
        ("deutsch", "de"),
        ("german", "de"),
        ("english", "en"),
        ("englisch", "en"),
        ("français", "fr"),
        ("french", "fr"),
        ("español", "es"),
        ("spanish", "es"),
        ("italiano", "it"),
        ("italian", "it"),
    ];
    if let Some((_, c)) = named.iter().find(|(n, _)| l == *n) {
        return c.to_string();
    }
    let code: String = l.chars().take_while(|c| c.is_ascii_alphabetic()).collect();
    if code.len() == 2 { code } else { String::new() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn language_codes() {
        assert_eq!(lang_code("de_DE.UTF-8"), "de");
        assert_eq!(lang_code("Deutsch"), "de");
        assert_eq!(lang_code("en"), "en");
        assert_eq!(lang_code("auto"), "");
    }
}
