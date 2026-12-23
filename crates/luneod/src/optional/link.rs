//! A lasting connection to the service of an app that is a part of the desktop (dictation, agent sessions): one for as long
//! as the app is on. It comes back by itself when the service was restarted.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

use serde_json::{Value as Json, json};

use crate::app::App;

/// Who listens to which service.
pub struct Service {
    /// The app.
    pub id: &'static str,
    pub program: &'static str,
    /// Connected.
    pub up: fn(&mut App),
    /// It says something.
    pub heard: fn(&mut App, &Json),
    /// The connection ended.
    pub lost: fn(&mut App),
}

type To = &'static Service;

/// How long the service may take to start.
const START: Duration = Duration::from_secs(10);

type Answer = Box<dyn FnOnce(&mut App, Result<String, String>)>;

#[derive(Default)]
pub(super) struct Link {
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

fn link<'a>(app: &'a mut App, s: To) -> &'a mut Link {
    app.core.optional.links.entry(s.id).or_default()
}

/// Whether the service listens.
pub fn up(app: &App, s: To) -> bool {
    app.core.optional.links.get(s.id).is_some_and(|l| l.out.is_some())
}

enum Said {
    Up(UnixStream),
    Line(Json),
    Gone(String),
}

/// The app was switched on or off, or a setting changed: connects, ends, or passes the settings on.
pub fn sync(app: &mut App, to: To) {
    if !super::is_on(to.id) {
        link(app, to).run += 1;
        close(app, to, "switched off");
    } else if up(app, to) {
        settings(app, to);
    } else {
        connect(app, to);
    }
}

fn settings(app: &mut App, to: To) {
    let v = json!({ "cmd": "settings", "settings": super::settings_of(app, to.id) });
    write(app, to, &v);
}

/// Sends `v`, once the service is there.
pub fn send(app: &mut App, to: To, v: Json) {
    if up(app, to) {
        write(app, to, &v);
    } else {
        link(app, to).early.push(v);
        connect(app, to);
    }
}

/// Sends `v` and hands `done` the text of the answer.
pub fn ask(app: &mut App, to: To, mut v: Json, done: impl FnOnce(&mut App, Result<String, String>) + 'static) {
    let l = link(app, to);
    l.req += 1;
    v["req"] = json!(l.req);
    l.asked.insert(l.req, Box::new(done));
    send(app, to, v);
}

fn write(app: &mut App, to: To, v: &Json) {
    let l = link(app, to);
    if let Some(e) = l.out.as_mut().and_then(|s| writeln!(s, "{v}").err()) {
        // Its reader says that it is gone.
        eprintln!("luneod: {}: {e}", to.program);
        if let Some(s) = &l.out {
            let _ = s.shutdown(std::net::Shutdown::Both);
        }
    }
}

fn close(app: &mut App, to: To, why: &str) {
    let l = link(app, to);
    if let Some(s) = l.out.take() {
        let _ = s.shutdown(std::net::Shutdown::Both);
    }
    l.connecting = false;
    l.early.clear();
    let asked: Vec<Answer> = std::mem::take(&mut l.asked).into_values().collect();
    asked.into_iter().for_each(|f| f(app, Err(why.into())));
    (to.lost)(app);
}

fn connect(app: &mut App, to: To) {
    let l = link(app, to);
    if l.connecting || l.out.is_some() {
        return;
    }
    l.connecting = true;
    l.run += 1;
    let run = l.run;
    let (tx, rx) = calloop::channel::channel::<Said>();
    let src = app.handle().insert_source(rx, move |ev, _, app: &mut App| {
        if let calloop::channel::Event::Msg(m) = ev
            && link(app, to).run == run
        {
            said(app, to, m);
        }
    });
    let reader = move || {
        let s = match open(to.program) {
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
    if let Err(e) = made.and_then(|()| std::thread::Builder::new().name(format!("{}-link", to.id)).spawn(reader).map(drop).map_err(|e| e.to_string())) {
        eprintln!("luneod: {}: {e}", to.program);
        close(app, to, &e);
    }
}

/// Connects, starting the service when it isn't there.
fn open(program: &str) -> Result<UnixStream, String> {
    let sock = luneo_proto::apps::socket(program)?;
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
                luneo_proto::apps::start(program, true)?;
            }
            Err(e) if Instant::now() >= until => return Err(e.to_string()),
            Err(_) => std::thread::sleep(Duration::from_millis(30)),
        }
    }
}

fn said(app: &mut App, to: To, m: Said) {
    match m {
        Said::Up(s) => {
            let l = link(app, to);
            l.out = Some(s);
            l.connecting = false;
            let early = std::mem::take(&mut l.early);
            settings(app, to);
            early.iter().for_each(|v| write(app, to, v));
            (to.up)(app);
        }
        Said::Line(v) if v["ev"] == "reply" => {
            let asked = v["req"].as_u64().and_then(|r| link(app, to).asked.remove(&r));
            let error = v["error"].as_str().map(str::to_string);
            match asked {
                Some(f) => f(app, error.map_or_else(|| Ok(v["text"].as_str().unwrap_or("").to_string()), Err)),
                None => error.into_iter().for_each(|e| eprintln!("luneod: {}: {e}", to.program)),
            }
        }
        Said::Line(v) => (to.heard)(app, &v),
        Said::Gone(e) => {
            eprintln!("luneod: {}: {e}", to.program);
            let was_up = up(app, to);
            close(app, to, &e);
            // Updated or crashed: it is back in a moment. One that doesn't start is tried again when it is next needed.
            if was_up {
                crate::capture::control::later(app, Duration::from_secs(1), move |app| {
                    if super::is_on(to.id) {
                        connect(app, to);
                    }
                });
            }
        }
    }
}
