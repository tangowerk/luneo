//! mpv as a service's player: started as its child, driven over its JSON socket (`--input-ipc-server`).

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// An mpv that doesn't open its socket within this isn't going to.
const START: Duration = Duration::from_secs(10);

/// What an mpv says to whoever started it.
pub enum Said {
    /// It listens: hand it to [`Mpv::connected`].
    Up(UnixStream),
    Event(Value),
    /// It ended, or never listened.
    Gone,
}

pub struct Mpv {
    child: Child,
    sock: PathBuf,
    out: Option<UnixStream>,
    /// Said before it listened.
    early: Vec<Value>,
}

impl Mpv {
    /// Starts mpv with `cmd`'s arguments; its socket belongs to `service`, one per `run`. `said` runs on a thread of
    /// its own and says whether to go on.
    pub fn start(service: &str, run: u64, mut cmd: Command, mut said: impl FnMut(Said) -> bool + Send + 'static) -> Result<Mpv, String> {
        let sock = crate::apps::socket(service)?.with_extension(format!("mpv{run}"));
        let _ = std::fs::remove_file(&sock);
        cmd.arg(format!("--input-ipc-server={}", sock.display()));
        let child = cmd.stdin(Stdio::null()).stdout(Stdio::null()).spawn().map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => "mpv isn't installed".to_string(),
            _ => format!("mpv: {e}"),
        })?;
        let (pid, at) = (child.id(), sock.clone());
        let follow = move || {
            if let Some(s) = connect(pid, &at)
                && let Ok(w) = s.try_clone()
                && said(Said::Up(w))
            {
                for l in BufReader::new(s).lines().map_while(Result::ok) {
                    if let Ok(v) = serde_json::from_str(&l)
                        && !said(Said::Event(v))
                    {
                        return;
                    }
                }
            }
            said(Said::Gone);
        };
        std::thread::Builder::new().name("mpv".into()).spawn(follow).map_err(|e| e.to_string())?;
        Ok(Mpv { child, sock, out: None, early: Vec::new() })
    }

    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    pub fn up(&self) -> bool {
        self.out.is_some()
    }

    pub fn connected(&mut self, out: UnixStream) -> Result<(), String> {
        let _ = out.set_write_timeout(Some(Duration::from_secs(1)));
        self.out = Some(out);
        std::mem::take(&mut self.early).iter().try_for_each(|v| self.send(v))
    }

    /// Runs a command; one said before mpv listens waits until it does.
    pub fn cmd(&mut self, c: Value) -> Result<(), String> {
        self.send(&json!({ "command": c }))
    }

    /// The same as a whole request (`command`, `request_id`).
    pub fn send(&mut self, v: &Value) -> Result<(), String> {
        let Some(out) = self.out.as_mut() else {
            self.early.push(v.clone());
            return Ok(());
        };
        out.write_all(format!("{v}\n").as_bytes()).map_err(|e| format!("mpv: {e}"))
    }

    /// Ends it: it gets a moment to do it itself.
    pub fn quit(mut self) {
        if self.up() && self.cmd(json!(["quit"])).is_ok() {
            for _ in 0..50 {
                if self.child.try_wait().is_ok_and(|s| s.is_some()) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_file(&self.sock);
    }
}

fn connect(pid: u32, sock: &std::path::Path) -> Option<UnixStream> {
    let there = || std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|s| !s.contains(") Z "));
    let until = Instant::now() + START;
    loop {
        if let Ok(s) = UnixStream::connect(sock) {
            return Some(s);
        }
        if !there() || Instant::now() >= until {
            return None;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// For tests of a player: an mpv that isn't one.
#[doc(hidden)]
pub fn fake() -> Mpv {
    Mpv { child: crate::spawn::command("true").spawn().expect("true"), sock: PathBuf::new(), out: None, early: Vec::new() }
}
