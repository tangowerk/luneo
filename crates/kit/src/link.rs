//! The line of a window to its feature's service (`luneo_proto::service`): commands and their answers, what the service
//! says by itself, and a new connection when the service comes back.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::time::Duration;

use serde_json::{Value, json};

use crate::{App, Cx, Job};

type Answer<A> = Box<dyn FnOnce(&mut A, &mut Cx<A>, Value)>;

/// A service that is just starting is there within a moment …
const SOON: Duration = Duration::from_millis(30);
/// … one that isn't after so many tries is asked for once a second, and started again every few seconds.
const TRIES: u32 = 33;
const LATER: Duration = Duration::from_secs(1);
const START: u32 = 5;

/// Lives in the app ([`Service::link`] finds it there).
pub struct Link<A: App> {
    out: Option<UnixStream>,
    next: u64,
    waiting: HashMap<u64, Answer<A>>,
}

impl<A: App> Default for Link<A> {
    fn default() -> Self {
        Link { out: None, next: 0, waiting: HashMap::new() }
    }
}

impl<A: App> Link<A> {
    pub fn up(&self) -> bool {
        self.out.is_some()
    }

    /// Sends a command; `done` gets the answer (`ok`: false with an `error`, also when the service ends meanwhile).
    /// False: it isn't connected, and `done` never runs.
    pub fn ask(&mut self, mut v: Value, done: impl FnOnce(&mut A, &mut Cx<A>, Value) + 'static) -> bool {
        let Some(out) = &mut self.out else { return false };
        self.next += 1;
        v["req"] = json!(self.next);
        let sent = out.write_all(format!("{v}\n").as_bytes()).is_ok();
        if sent {
            self.waiting.insert(self.next, Box::new(done));
        }
        sent
    }
}

pub enum Said {
    /// Connected (again).
    Up,
    /// Something it says by itself.
    Event(Value),
    /// The connection is over; every open question got its answer.
    Down,
    /// It can't be started: why.
    Failed(String),
}

/// A service and what its window does with it.
pub struct Service<A: App> {
    pub name: &'static str,
    /// It runs as long as the session does and luneod starts it (`start(…, true)`): this window only does when luneod didn't.
    pub keep: bool,
    /// Its first line says that it takes this client; one it refuses hears nothing.
    pub greets: bool,
    /// The error of questions still open when the connection ends.
    pub lost: &'static str,
    pub link: fn(&mut A) -> &mut Link<A>,
    pub said: fn(&mut A, &mut Cx<A>, Said),
}

/// Keeps the connection up for as long as the window is open.
pub fn start<A: App>(cx: &Cx<A>, s: Service<A>) {
    let tx = cx.sender();
    let app = cx.app_id();
    let run = move || {
        // Over when the window is.
        let _ = follow(&s, app, |j| tx.send(j).map_err(|_| ()));
    };
    if let Err(e) = std::thread::Builder::new().name("luneo-link".into()).stack_size(256 << 10).spawn(run) {
        eprintln!("{app}: thread: {e}");
    }
}

fn follow<A: App>(s: &Service<A>, app: &str, send: impl Fn(Job<A>) -> Result<(), ()>) -> Result<(), ()> {
    let (said, link, lost) = (s.said, s.link, s.lost);
    let mut tries = 0u32;
    loop {
        let mut refused = false;
        if let Some(c) = luneo_proto::apps::socket(s.name).ok().and_then(|p| UnixStream::connect(p).ok())
            && let Ok(w) = c.try_clone()
        {
            let up = move |w| -> Job<A> {
                Box::new(move |a, cx| {
                    link(a).out = Some(w);
                    said(a, cx, Said::Up);
                    cx.redraw();
                })
            };
            let mut w = Some(w);
            if !s.greets
                && let Some(w) = w.take()
            {
                send(up(w))?;
            }
            for l in BufReader::new(c).lines().map_while(Result::ok) {
                let Ok(v) = serde_json::from_str::<Value>(&l) else { continue };
                if let Some(w) = w.take() {
                    send(up(w))?;
                }
                send(Box::new(move |a, cx| {
                    if v["ev"] != "reply" {
                        said(a, cx, Said::Event(v));
                    } else if let Some(f) = v["req"].as_u64().and_then(|r| link(a).waiting.remove(&r)) {
                        f(a, cx, v);
                    }
                    cx.redraw();
                }))?;
            }
            refused = w.is_some();
            if !refused {
                tries = 0;
                send(Box::new(move |a, cx| {
                    let l = link(a);
                    l.out = None;
                    for (_, f) in std::mem::take(&mut l.waiting) {
                        f(a, cx, json!({ "ok": false, "error": lost }));
                    }
                    said(a, cx, Said::Down);
                    cx.redraw();
                }))?;
            }
        }
        if due(tries, s.keep)
            && let Err(e) = luneo_proto::apps::start(s.name, s.keep)
        {
            eprintln!("{app}: {e}");
            send(Box::new(move |a, cx| {
                said(a, cx, Said::Failed(e));
                cx.redraw();
            }))?;
        }
        std::thread::sleep(if tries < TRIES && !refused { SOON } else { LATER });
        tries = tries.saturating_add(1);
    }
}

/// Whether the service is started at this try.
fn due(tries: u32, keep: bool) -> bool {
    (tries == 0 && !keep) || (tries >= TRIES && (tries - TRIES).is_multiple_of(START))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn starts_now_and_then() {
        let at = |keep| (0..TRIES + 11).filter(|t| due(*t, keep)).collect::<Vec<_>>();
        assert_eq!(at(false), [0, 33, 38, 43]);
        assert_eq!(at(true), [33, 38, 43]);
    }
}
