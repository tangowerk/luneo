//! The socket: luneod, the Chats window and the desk (desk.rs, inside luneo-wa) are clients of one luneo-wa. Commands and events are
//! the same JSON lines as on stdin/stdout; an answer goes to the client that asked, events go to all of them.
//!
//! Who may connect: only `luneod` and `luneo-chats` from the directory luneo-wa itself runs from, without
//! variables that load foreign code (`Kind::of`). It keeps other programs and agents away from the chats;
//! a program that debugs or replaces luneo's own binaries as the same user isn't stopped by it.
//!
//! Connection commands (answered here, not by the account): `viewing {chat|null}` (the chat on screen: luneod
//! shows no toast for it), `show {chat|account}` (luneod asks the
//! Chats window to open a chat or the account; kept until one connects). `FOR_DESK` go to the desk.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::mpsc;

/// The longest command line (texts are short, files go by path).
const MAX_LINE: u64 = 1 << 20;
/// A client that doesn't read loses the connection past this much queued output.
const MAX_QUEUED: usize = 64 << 20;

/// A line for one client (`to`) or for all.
pub struct Line {
    pub to: Option<u64>,
    pub text: String,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Luneod,
    Chats,
    Desk,
}

/// Commands the desk answers.
const FOR_DESK: &[&str] = &["desk", "settings", "suggest", "transcribe", "toast_send", "toast_read", "toast_reply"];

struct Client {
    kind: Kind,
    tx: mpsc::UnboundedSender<String>,
    queued: Arc<AtomicUsize>,
    viewing: Option<String>,
}

#[derive(Default)]
struct State {
    clients: HashMap<u64, Client>,
    next: u64,
    /// The last `status` event and the pairing code still valid: what a new client missed.
    status: Option<String>,
    qr: Option<(String, std::time::Instant)>,
    /// What to open once a Chats window connects.
    show: Option<Value>,
}

#[derive(Default)]
pub struct Hub {
    st: Mutex<State>,
}

impl Hub {
    /// Passes a line on; `status` and `qr` are kept for clients that connect later.
    pub fn route(&self, l: Line) {
        let mut st = self.st.lock().unwrap();
        match l.to {
            Some(id) => {
                if let Some(c) = st.clients.get(&id) {
                    c.send(l.text);
                }
            }
            None => {
                if l.text.starts_with("{\"ev\":\"status\"") {
                    if !l.text.contains("\"state\":\"linking\"") {
                        st.qr = None;
                    }
                    st.status = Some(l.text.clone());
                } else if l.text.starts_with("{\"ev\":\"qr\"") {
                    let secs = serde_json::from_str::<Value>(&l.text).ok().and_then(|v| v["valid_s"].as_u64()).unwrap_or(20);
                    st.qr = Some((l.text.clone(), std::time::Instant::now() + std::time::Duration::from_secs(secs)));
                }
                for c in st.clients.values() {
                    c.send(l.text.clone());
                }
            }
        }
    }

    fn add(&self, kind: Kind, tx: mpsc::UnboundedSender<String>, queued: Arc<AtomicUsize>) -> u64 {
        let mut st = self.st.lock().unwrap();
        st.next += 1;
        let id = st.next;
        let windows = st.clients.values().filter(|c| c.kind == Kind::Chats).count();
        let c = Client { kind, tx, queued, viewing: None };
        let show = if kind == Kind::Chats { st.show.take() } else { None };
        c.send(json!({ "ev": "hello", "windows": windows, "show": show, "viewing": viewing(&st) }).to_string());
        if let Some(s) = &st.status {
            c.send(s.clone());
        }
        if let Some((q, until)) = &st.qr
            && *until > std::time::Instant::now()
        {
            c.send(q.clone());
        }
        st.clients.insert(id, c);
        id
    }

    /// The desk's place among the clients: its number, and what it hears.
    pub fn desk(&self) -> (u64, mpsc::UnboundedReceiver<String>) {
        let (tx, rx) = mpsc::unbounded_channel();
        (self.add(Kind::Desk, tx, Arc::default()), rx)
    }

    /// Hands a command to the desk, which answers it. False: it isn't the desk's.
    fn to_desk(&self, id: u64, req: &Value, v: &Value) -> bool {
        if !v["cmd"].as_str().is_some_and(|c| FOR_DESK.contains(&c)) {
            return false;
        }
        let st = self.st.lock().unwrap();
        if let Some(d) = st.clients.values().find(|c| c.kind == Kind::Desk) {
            d.send(json!({ "ev": "ask", "from": id, "req": req, "v": v }).to_string());
        }
        true
    }

    fn remove(&self, id: u64) {
        let mut st = self.st.lock().unwrap();
        if st.clients.remove(&id).is_some_and(|c| c.viewing.is_some()) {
            tell_viewing(&st);
        }
    }

    /// Commands about the connections. None: not one of them.
    fn command(&self, id: u64, v: &Value) -> Option<(bool, Value)> {
        let chat = v["chat"].as_str().filter(|s| !s.is_empty()).map(str::to_string);
        let mut st = self.st.lock().unwrap();
        match v["cmd"].as_str()? {
            "viewing" => {
                if let Some(c) = st.clients.get_mut(&id)
                    && c.viewing != chat
                {
                    c.viewing = chat;
                    tell_viewing(&st);
                }
                Some((true, json!({})))
            }
            "show" => {
                let show = json!({ "chat": chat, "account": v["account"] == true });
                let open: Vec<&Client> = st.clients.values().filter(|c| c.kind == Kind::Chats).collect();
                for c in &open {
                    c.send(json!({ "ev": "show", "show": show }).to_string());
                }
                let n = open.len();
                if n == 0 {
                    st.show = Some(show);
                }
                Some((true, json!({ "windows": n })))
            }
            _ => None,
        }
    }
}

/// The chats on screen in Chats windows.
fn viewing(st: &State) -> Vec<&str> {
    st.clients.values().filter_map(|c| c.viewing.as_deref()).collect()
}

fn tell_viewing(st: &State) {
    let l = json!({ "ev": "viewing", "chats": viewing(st) }).to_string();
    for c in st.clients.values().filter(|c| c.kind == Kind::Desk) {
        c.send(l.clone());
    }
}

impl Client {
    fn send(&self, line: String) {
        self.queued.fetch_add(line.len(), Ordering::Relaxed);
        let _ = self.tx.send(line);
    }
}

/// What a client may not ask for: only the user links and unlinks (in the window), settings come from luneod.
fn allowed(kind: Kind, cmd: &str) -> bool {
    match cmd {
        "quit" => false,
        "link" | "unlink" => kind == Kind::Chats,
        "settings" => kind == Kind::Luneod,
        "options" => false,
        _ => true,
    }
}

/// The path of a process' program; one replaced by an update meanwhile still counts as its path.
fn exe(pid: i32) -> Option<PathBuf> {
    let p = std::fs::read_link(format!("/proc/{pid}/exe")).ok()?;
    let s = p.to_str()?;
    Some(PathBuf::from(s.strip_suffix(" (deleted)").unwrap_or(s)))
}

/// Variables that make the loader run foreign code inside luneo's own programs.
fn injects_code(environ: &[u8]) -> bool {
    environ.split(|b| *b == 0).any(|e| {
        ["LD_PRELOAD=", "LD_AUDIT=", "LD_LIBRARY_PATH="].iter().any(|k| e.len() > k.len() && e.starts_with(k.as_bytes()))
    })
}

impl Kind {
    /// What the program at `exe` is, when it lies beside luneo-wa (`dir`).
    fn of(exe: &Path, dir: &Path) -> Option<Kind> {
        if exe.parent() != Some(dir) {
            return None;
        }
        match exe.file_name()?.to_str()? {
            "luneod" => Some(Kind::Luneod),
            "luneo-chats" => Some(Kind::Chats),
            _ => None,
        }
    }
}

fn check(s: &UnixStream, dir: &Path) -> Result<Kind, String> {
    let cred = s.peer_cred().map_err(|e| e.to_string())?;
    // SAFETY: getuid has no preconditions.
    if cred.uid() != unsafe { libc::getuid() } {
        return Err("another user".into());
    }
    let pid = cred.pid().ok_or("no process")?;
    let exe = exe(pid).ok_or("unknown program")?;
    let kind = Kind::of(&exe, dir).ok_or_else(|| exe.file_name().map_or("?".into(), |n| n.to_string_lossy().into_owned()))?;
    match std::fs::read(format!("/proc/{pid}/environ")) {
        Ok(e) if !injects_code(&e) => Ok(kind),
        Ok(_) => Err("started with LD_* variables".into()),
        Err(_) => Err("its environment can't be read".into()),
    }
}

/// Binds the socket (0600; the umask 077 keeps others out until then). A live one is never taken over.
fn bind(path: &Path) -> Result<UnixListener, String> {
    if path.exists() {
        if std::os::unix::net::UnixStream::connect(path).is_ok() {
            return Err(format!("another luneo-wa is running ({})", path.display()));
        }
        std::fs::remove_file(path).map_err(|e| format!("{}: {e}", path.display()))?;
    }
    let l = UnixListener::bind(path).map_err(|e| format!("{}: {e}", path.display()))?;
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(l)
}

/// Accepts clients; their commands go to `cmds` with `req` as `[client, req]` (`crate::reply` answers that client).
pub fn listen(path: &Path, hub: Arc<Hub>, cmds: mpsc::UnboundedSender<Value>) -> Result<(), String> {
    let l = bind(path)?;
    let dir = exe(std::process::id() as i32).and_then(|e| e.parent().map(Path::to_path_buf)).ok_or("own program unknown")?;
    tokio::spawn(async move {
        loop {
            match l.accept().await {
                Ok((s, _)) => match check(&s, &dir) {
                    Ok(kind) => {
                        tokio::spawn(client(s, kind, hub.clone(), cmds.clone()));
                    }
                    Err(e) => eprintln!("luneo-wa: connection refused ({e})"),
                },
                Err(e) => {
                    eprintln!("luneo-wa: accept: {e}");
                    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                }
            }
        }
    });
    Ok(())
}

async fn client(s: UnixStream, kind: Kind, hub: Arc<Hub>, cmds: mpsc::UnboundedSender<Value>) {
    use tokio::io::AsyncReadExt;
    let (r, mut w) = s.into_split();
    let (tx, mut rx) = mpsc::unbounded_channel::<String>();
    let queued = Arc::new(AtomicUsize::new(0));
    let id = hub.add(kind, tx.clone(), queued.clone());
    let q = queued.clone();
    let mut writer = tokio::spawn(async move {
        while let Some(mut l) = rx.recv().await {
            let n = l.len();
            l.push('\n');
            if q.load(Ordering::Relaxed) > MAX_QUEUED || w.write_all(l.as_bytes()).await.is_err() {
                break;
            }
            q.fetch_sub(n, Ordering::Relaxed);
        }
    });
    let mut r = tokio::io::BufReader::new(r);
    let mut line = String::new();
    loop {
        line.clear();
        let mut one = (&mut r).take(MAX_LINE);
        let got = tokio::select! {
            g = one.read_line(&mut line) => g,
            _ = &mut writer => break,
        };
        // End, not UTF-8, or longer than a line may be.
        if !got.is_ok_and(|n| n > 0) || !line.ends_with('\n') {
            break;
        }
        let answer = |req: &Value, ok: bool, mut v: Value| {
            v["ev"] = json!("reply");
            v["req"] = req.clone();
            v["ok"] = json!(ok);
            let l = v.to_string();
            queued.fetch_add(l.len(), Ordering::Relaxed);
            let _ = tx.send(l);
        };
        let Ok(mut v) = serde_json::from_str::<Value>(&line) else {
            answer(&Value::Null, false, json!({ "error": "not JSON" }));
            continue;
        };
        if !v.is_object() {
            continue;
        }
        let req = v["req"].clone();
        if !allowed(kind, v["cmd"].as_str().unwrap_or("")) {
            answer(&req, false, json!({ "error": "not allowed" }));
        } else if hub.to_desk(id, &req, &v) {
            // Answered by the desk.
        } else if let Some((ok, r)) = hub.command(id, &v) {
            answer(&req, ok, r);
        } else {
            v["req"] = json!([id, req]);
            if cmds.send(v).is_err() {
                break;
            }
        }
    }
    hub.remove(id);
    writer.abort();
}

/// Splits a routed request id: the client that asked and its own `req`.
pub fn origin(req: &Value) -> (Option<u64>, Value) {
    match req.as_array().map(Vec::as_slice) {
        Some([c, r]) => (c.as_u64(), r.clone()),
        _ => (None, req.clone()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_luneos_own_programs_beside_it() {
        let dir = Path::new("/usr/bin");
        assert_eq!(Kind::of(Path::new("/usr/bin/luneod"), dir), Some(Kind::Luneod));
        assert_eq!(Kind::of(Path::new("/usr/bin/luneo-chats"), dir), Some(Kind::Chats));
        assert_eq!(Kind::of(Path::new("/usr/bin/luneo"), dir), None);
        assert_eq!(Kind::of(Path::new("/usr/bin/python3"), dir), None);
        assert_eq!(Kind::of(Path::new("/tmp/luneod"), dir), None);
        assert_eq!(Kind::of(Path::new("/usr/bin/x/luneod"), dir), None);
        assert!(injects_code(b"HOME=/home/user\0LD_PRELOAD=/tmp/x.so\0"));
        assert!(!injects_code(b"HOME=/home/user\0LD_PRELOAD=\0MY_LD_PRELOAD=1\0"));
        assert!(allowed(Kind::Chats, "unlink") && !allowed(Kind::Luneod, "unlink") && !allowed(Kind::Chats, "settings") && !allowed(Kind::Luneod, "quit"));
    }

    fn join(hub: &Hub, kind: Kind) -> (u64, mpsc::UnboundedReceiver<String>) {
        let (tx, rx) = mpsc::unbounded_channel();
        (hub.add(kind, tx, Arc::default()), rx)
    }

    fn all(rx: &mut mpsc::UnboundedReceiver<String>) -> Vec<Value> {
        std::iter::from_fn(|| rx.try_recv().ok()).map(|l| serde_json::from_str(&l).unwrap()).collect()
    }

    #[test]
    fn answers_go_to_one_events_to_all() {
        let hub = Hub::default();
        hub.route(Line { to: None, text: json!({ "ev": "status", "state": "connected" }).to_string() });
        let (a, mut ra) = join(&hub, Kind::Luneod);
        let (_, mut rb) = join(&hub, Kind::Chats);
        let first = all(&mut ra);
        assert_eq!((first[0]["ev"].as_str(), first[1]["state"].as_str()), (Some("hello"), Some("connected")));
        all(&mut rb);
        hub.route(Line { to: Some(a), text: json!({ "ev": "reply" }).to_string() });
        hub.route(Line { to: None, text: json!({ "ev": "msg" }).to_string() });
        assert_eq!(all(&mut ra).len(), 2);
        assert_eq!(all(&mut rb).len(), 1);
        assert_eq!(origin(&json!([7, 3])), (Some(7), json!(3)));
        assert_eq!(origin(&json!(3)), (None, json!(3)));
    }

    #[test]
    fn show_waits_for_a_window_and_viewing_ends_with_it() {
        let hub = Hub::default();
        let (d, mut rd) = hub.desk();
        assert_eq!(hub.command(d, &json!({ "cmd": "show", "chat": "x" })).unwrap().1["windows"], 0);
        let (w, mut rw) = join(&hub, Kind::Chats);
        assert_eq!(all(&mut rw)[0]["show"]["chat"], "x");
        hub.command(w, &json!({ "cmd": "viewing", "chat": "x" }));
        assert_eq!(all(&mut rd).last().unwrap()["chats"], json!(["x"]));
        hub.remove(w);
        assert_eq!(all(&mut rd).last().unwrap()["chats"], json!([]));
        assert!(hub.command(d, &json!({ "cmd": "chats" })).is_none());
        assert!(!hub.to_desk(9, &json!(1), &json!({ "cmd": "chats" })) && hub.to_desk(9, &json!(1), &json!({ "cmd": "suggest" })));
        assert_eq!(all(&mut rd)[0]["from"], 9);
    }
}
