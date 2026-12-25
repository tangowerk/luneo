//! What the services of luneo's features (`apps/NAME/service`) share: the socket (JSON lines), their clients, the signals
//! and the program around them. A service is one loop over its events; [`Net`] is what reaches it from outside.
//!
//! Commands are `{"cmd": …, "req": N}`; [`Clients::reply`] answers with `{"ev": "reply", "req": N, "ok": …}` and the
//! answer's fields or `error`; everything else a service says is `{"ev": …}`.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::Duration;

use serde_json::{Value, json};

/// A client that doesn't read for this long loses the connection (it connects again).
const DEAF: Duration = Duration::from_millis(500);

/// What reaches a service from outside.
pub enum Net {
    Client(u64, UnixStream),
    /// A line of client .0 (what isn't JSON is left out).
    Line(u64, Value),
    Gone(u64),
    /// SIGTERM or SIGINT: end in order.
    Term,
}

/// The socket a service listens on; dropping it takes the file away, so nobody connects to a service that ends.
pub struct Door(PathBuf);

impl Drop for Door {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Opens `name`'s socket. Call it first: it sets the signal mask and the umask for all threads. Fails when `name` runs already.
pub fn open<E: From<Net> + Send + 'static>(name: &str) -> Result<(Door, Sender<E>, Receiver<E>), String> {
    let sock = crate::apps::socket(name)?;
    if UnixStream::connect(&sock).is_ok() {
        return Err("already running".into());
    }
    // What an app keeps is the user's alone. SAFETY: before any thread starts.
    unsafe { libc::umask(0o077) };
    let (tx, rx) = channel::<E>();
    signals(tx.clone());
    let _ = std::fs::remove_file(&sock);
    let l = UnixListener::bind(&sock).map_err(|e| format!("{}: {e}", sock.display()))?;
    let t = tx.clone();
    thread("clients", move || {
        for (id, s) in (1..).zip(l.incoming().flatten()) {
            let Ok(r) = s.try_clone() else { continue };
            let _ = s.set_write_timeout(Some(DEAF));
            if t.send(Net::Client(id, s).into()).is_err() {
                return;
            }
            let t = t.clone();
            thread("client", move || {
                for l in BufReader::new(r).lines().map_while(Result::ok) {
                    if let Ok(v) = serde_json::from_str(&l)
                        && t.send(Net::Line(id, v).into()).is_err()
                    {
                        return;
                    }
                }
                let _ = t.send(Net::Gone(id).into());
            });
        }
    });
    Ok((Door(sock), tx, rx))
}

fn thread(name: &str, f: impl FnOnce() + Send + 'static) {
    if let Err(e) = std::thread::Builder::new().name(name.into()).spawn(f) {
        eprintln!("thread {name}: {e}");
    }
}

/// The next event; None when `wait` is over first (None: waits for as long as it takes).
pub fn next<E: From<Net>>(rx: &Receiver<E>, wait: Option<Duration>) -> Option<E> {
    let r = match wait {
        Some(d) => rx.recv_timeout(d),
        None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
    };
    match r {
        Ok(e) => Some(e),
        Err(RecvTimeoutError::Timeout) => None,
        Err(RecvTimeoutError::Disconnected) => Some(Net::Term.into()),
    }
}

fn signals<E: From<Net> + Send + 'static>(tx: Sender<E>) {
    // SAFETY: plain signal-set calls; the mask is inherited by the threads started later.
    let set = unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        libc::sigaddset(&mut set, libc::SIGTERM);
        libc::sigaddset(&mut set, libc::SIGINT);
        libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
        set
    };
    thread("signals", move || {
        let mut n = 0;
        // SAFETY: waits for the blocked signals above.
        unsafe { libc::sigwait(&set, &mut n) };
        let _ = tx.send(Net::Term.into());
    });
}

/// Who is connected. One that doesn't hear any more is dropped.
#[derive(Default)]
pub struct Clients(HashMap<u64, UnixStream>);

impl Clients {
    pub fn add(&mut self, id: u64, s: UnixStream) {
        self.0.insert(id, s);
    }

    pub fn remove(&mut self, id: u64) {
        self.0.remove(&id);
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn has(&self, id: u64) -> bool {
        self.0.contains_key(&id)
    }

    /// To one client.
    pub fn say(&mut self, id: u64, v: &Value) {
        self.say_line(id, &v.to_string());
    }

    pub fn say_line(&mut self, id: u64, l: &str) {
        if self.0.get_mut(&id).is_some_and(|c| !write(c, l)) {
            self.0.remove(&id);
        }
    }

    /// To all of them.
    pub fn tell(&mut self, v: &Value) {
        self.tell_line(&v.to_string());
    }

    pub fn tell_line(&mut self, l: &str) {
        self.0.retain(|_, c| write(c, l));
    }

    /// The answer to a command that came with `req`: the fields of an object, or why it failed.
    pub fn reply(&mut self, id: u64, req: &Value, r: Result<Value, String>) {
        let ok = r.is_ok();
        let mut v = match r {
            Ok(v) if v.is_object() => v,
            Ok(_) => json!({}),
            Err(e) => json!({ "error": e }),
        };
        (v["ok"], v["ev"], v["req"]) = (json!(ok), json!("reply"), req.clone());
        self.say(id, &v);
    }
}

fn write(s: &mut UnixStream, l: &str) -> bool {
    s.write_all(format!("{l}\n").as_bytes()).is_ok()
}

/// `main` of a service: no argument runs `serve`, `--version` says which one it is.
pub fn main(name: &str, version: &str, serve: fn() -> Result<(), String>) {
    let r = match std::env::args().nth(1).as_deref() {
        None => serve(),
        Some("--version") => {
            println!("{name} {version}");
            Ok(())
        }
        _ => Err(format!("usage: {name} [--version]")),
    };
    if let Err(e) = r {
        eprintln!("{name}: {e}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replies() {
        let (a, b) = UnixStream::pair().unwrap();
        let mut c = Clients::default();
        c.add(1, a);
        c.reply(1, &json!(7), Ok(json!({ "x": 2 })));
        c.reply(1, &json!(8), Ok(Value::Null));
        c.reply(1, &json!(9), Err("no".into()));
        c.reply(2, &json!(1), Ok(Value::Null));
        let mut l = BufReader::new(b).lines().map(|l| serde_json::from_str::<Value>(&l.unwrap()).unwrap());
        assert_eq!(l.next(), Some(json!({ "ev": "reply", "req": 7, "ok": true, "x": 2 })));
        assert_eq!(l.next(), Some(json!({ "ev": "reply", "req": 8, "ok": true })));
        assert_eq!(l.next(), Some(json!({ "ev": "reply", "req": 9, "ok": false, "error": "no" })));
        drop(l);
        c.tell(&Value::Null);
        assert!(c.is_empty(), "one that is gone is dropped");
    }
}
