//! luneo-remind: reminds of the tasks in the notes. One with a time gets a notification then; the ones for a day, and what
//! is overdue, come in one notification in the morning. It sleeps until the next one is due or the notes change.
//!
//! `luneo-remind`          the service (started by luneo_proto::apps::start)
//! `luneo-remind --quick`  the quick note of the window's program (luneod runs an app's actions with its service)

mod plan;
mod wake;

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::time::Duration;

use luneo_notes_store::{Store, task, watch};
use luneo_proto::service::{self, Clients, Net};
use serde_json::{Value, json};

use plan::{Item, State};

const NAME: &str = "luneo-remind";
/// luneod isn't there or restarts: again after this.
const AGAIN: Duration = Duration::from_secs(20);

enum Ev {
    Net(Net),
    /// The open tasks of the notes in a folder.
    Tasks(PathBuf, Vec<Item>),
    /// The time that was waited for, or the clock was set.
    Time,
}

impl From<Net> for Ev {
    fn from(n: Net) -> Ev {
        Ev::Net(n)
    }
}

/// One question to luneod.
fn luneod(method: &str, params: Value) -> Result<Value, String> {
    let e = |e: std::io::Error| e.to_string();
    let mut s = UnixStream::connect(luneo_proto::socket_path()?).map_err(e)?;
    s.set_read_timeout(Some(Duration::from_secs(5))).map_err(e)?;
    writeln!(s, "{}", json!({ "id": 1, "method": method, "params": params })).map_err(e)?;
    let mut l = String::new();
    BufReader::new(s).read_line(&mut l).map_err(e)?;
    let v: Value = serde_json::from_str(&l).map_err(|e| e.to_string())?;
    if v["ok"] == true { Ok(v["result"].clone()) } else { Err(v["error"]["message"].as_str().unwrap_or("no answer").into()) }
}

struct Remind {
    tx: Sender<Ev>,
    store: Option<Store>,
    /// None: the folder wasn't read yet.
    tasks: Option<Vec<Item>>,
    /// Minute of the day of the morning's notification.
    morning: Option<u16>,
    /// The settings are luneod's: asked for until it answers.
    known: bool,
    state: State,
}

impl Remind {
    fn settings(&mut self, v: &Value) {
        self.known = true;
        self.morning = v["morning"].as_u64().filter(|h| (1..24).contains(h)).map(|h| h as u16 * 60);
        let root = match luneo_notes_store::root(v["folder"].as_str().unwrap_or("")) {
            Ok(r) => r,
            Err(e) => return eprintln!("{NAME}: {e}"),
        };
        if self.store.as_ref().is_some_and(|s| s.root() == root) {
            return;
        }
        let s = Store::new(root.clone());
        if let Err(e) = s.make_folder("") {
            eprintln!("{NAME}: {e}");
        }
        (self.store, self.tasks) = (Some(s.clone()), None);
        let tx = self.tx.clone();
        // The one that follows the folder of before ends with its next change: what it says isn't heard.
        std::thread::spawn(move || watch::follow(&s, || tx.send(Ev::Tasks(root.clone(), plan::items(&s.notes()))).is_ok()));
    }

    /// Says what is due; returns when to look again.
    fn look(&mut self, clock: &wake::Clock) -> Option<Duration> {
        if !self.known {
            match luneod("app.hello", json!({ "app": "notes" })) {
                Ok(v) if v["settings"].is_object() => self.settings(&v["settings"]),
                _ => return Some(AGAIN),
            }
        }
        let tasks = self.tasks.as_ref()?;
        let now = task::epoch_now();
        let p = plan::plan(tasks, &self.state, now, self.morning);
        for t in &p.toasts {
            if let Err(e) = luneod("app.toast", json!({ "app": "notes", "toast": t })) {
                eprintln!("{NAME}: {e}");
                return Some(AGAIN);
            }
        }
        let said = !p.toasts.is_empty() || p.state.morning != self.state.morning;
        self.state = p.state;
        if said {
            self.state.keep();
        }
        clock.set(p.next);
        None
    }

    fn command(&mut self, v: &Value) -> Result<Value, String> {
        let store = || self.store.clone().ok_or("the notes aren't read yet");
        let place = || (v["path"].as_str().unwrap_or(""), v["at"].as_u64().unwrap_or(0) as usize, v["line"].as_str().unwrap_or(""));
        match v["cmd"].as_str().unwrap_or("") {
            "settings" => self.settings(&v["settings"]),
            // The window that is open.
            "show" => {
                let what = v["note"].as_u64().map_or("tasks".into(), |n| format!("note {n}"));
                let mut s = UnixStream::connect(luneo_proto::apps::socket("luneo-notes")?).map_err(|e| e.to_string())?;
                writeln!(s, "{what}").map_err(|e| e.to_string())?;
            }
            "done" => {
                let (path, at, line) = place();
                let (s, done) = (store()?, task::ticked(line, true));
                if let Err(e) = s.change_line(path, at, line, &done) {
                    // Ticked in the note meanwhile: that is what was wanted.
                    if !s.read(path)?.0.lines().any(|l| l == done) {
                        return Err(e);
                    }
                }
            }
            "later" => {
                let (path, at, line) = place();
                let to = task::local(task::epoch_now() + v["minutes"].as_i64().unwrap_or(60).clamp(1, 60 * 24 * 7) * 60);
                store()?.change_line(path, at, line, &task::moved(line, task::Due { day: to.day, min: Some(to.min) }))?;
            }
            c => return Err(format!("unknown command {c:?}")),
        }
        Ok(Value::Null)
    }
}

fn serve() -> Result<(), String> {
    let (_door, tx, rx) = service::open::<Ev>(NAME)?;
    let clock = wake::Clock::start(tx.clone())?;
    let mut r = Remind { tx, store: None, tasks: None, morning: None, known: false, state: State::read(task::epoch_now()) };
    let mut clients = Clients::default();
    loop {
        let wait = r.look(&clock);
        match service::next(&rx, wait) {
            Some(Ev::Net(Net::Client(c, s))) => clients.add(c, s),
            Some(Ev::Net(Net::Line(c, v))) => {
                let a = r.command(&v);
                clients.reply(c, &v["req"], a);
            }
            Some(Ev::Net(Net::Gone(c))) => clients.remove(c),
            Some(Ev::Net(Net::Term)) => {
                r.state.keep();
                return Ok(());
            }
            Some(Ev::Tasks(root, t)) if r.store.as_ref().is_some_and(|s| s.root() == root) => r.tasks = Some(t),
            Some(Ev::Tasks(..) | Ev::Time) | None => {}
        }
    }
}

fn main() {
    if std::env::args().nth(1).as_deref() == Some("--quick") {
        use std::os::unix::process::CommandExt;
        let e = luneo_proto::spawn::command(luneo_proto::apps::program("luneo-notes")).arg("--quick").exec();
        eprintln!("{NAME}: luneo-notes: {e}");
        std::process::exit(1);
    }
    service::main(NAME, env!("CARGO_PKG_VERSION"), serve);
}
