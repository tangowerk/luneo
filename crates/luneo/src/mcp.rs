//! `luneo mcp`: MCP server (JSON-RPC 2.0, one message per line on stdin/stdout).
//!
//! A thin proxy: `tools/list` and `tools/call` go to luneod (`mcp.tools`, `mcp.call`), which
//! decides everything (undo journal, confirmations in the palette). `LUNEO_SESSION` is set when
//! luneod's claude-code provider started this server for a palette request.
//!
//! Calls run side by side on one luneod connection (the grant belongs to it): replies are matched by
//! request id. `notifications/cancelled` becomes `mcp.cancel` (luneod drops a waiting question and
//! stops waits and sequences) and the call's late reply is dropped. The tool list is cached on disk,
//! so a client that starts while luneod is down (a restart, no guest yet) still gets its tools; when
//! luneod's list later differs, `notifications/tools/list_changed` tells the client.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::process::ExitCode;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use luneo_proto::{Request, method};
use serde_json::{Value as Json, json};

/// MCP versions this server speaks, newest first: the client's is echoed when listed, else the newest.
const VERSIONS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

/// A call running this long gets progress notifications (when the client sent a progressToken),
/// so clients that reset their timeout on progress keep waiting for long waits and recordings.
const PROGRESS_EVERY: Duration = Duration::from_secs(5);

/// How often a waiting call looks for a luneod that went away, and for how long.
const RETRY: Duration = Duration::from_secs(1);
const BACK: Duration = Duration::from_secs(180);

const INSTRUCTIONS: &str = "luneo controls the user's Linux desktop (luneo-wm, luneo's own compositor). Tools are grouped: each takes `op` \
plus that op's parameters (listed in the tool description; `group:op` names one op). desktop_state reads windows \
(address, geometry, pid), monitors and what they show, audio, network, luneo's panel and its AI. Reversible changes can be \
undone by the user (`luneo undo`). Without a grant desktop_state shows the structure (no titles); anything more needs \
the user's grant once per connection (asked on screen; logout, reboot and shutdown ask each time), and the user can stop \
it any time. A grant may be limited (read, testmonitor, app, window): desktop_state's first line says yours, \
access:request asks for another. Ask first with access:request giving scope, project and reason: the user decides \
knowing what for (no question without them). The user may answer Not now: you hear \"postponed\" at once; keep \
working, the grant comes later. \
screen looks (capture, zoom, ocr, wait), screen_file saves, compares, annotates and records, mouse and keyboard act like a person at the desk (coordinates are \
pixels of the newest screenshot unless stated otherwise; pass screenshot: true to see the result), ui reads and ui_edit \
drives app content through accessibility, app:exec starts programs and window:wait returns their windows. \
event:wait waits for a notification, a window, a process ending or a state instead of polling; `luneo events` \
follows them in the background (one JSON line each). \
view:ask shows the user a small window with a choice (also between pictures), a list to tick, a question or a picture (before and after, a mockup to open in the browser) and view:answer fetches what they \
said: free, for a coding agent that needs a decision better made by looking than by reading. The user may answer hours later: always leave a view:answer \
waiting in the background (timeout 86400, or the command `luneo view answer N --wait`), their Send ends it and wakes you. \
test_monitor creates a virtual monitor the user doesn't see: app:exec with its name as monitor starts programs there. \
sequence runs several calls with pauses inside luneo (no model round trip between them: smooth flows and demos). \
While the user is using mouse or keyboard, input on their screens is refused for a few seconds: look again before retrying. Input on your test monitor isn't paused by the user's work.";

/// MCP resources (read-only views a client can attach as context).
struct Resource {
    uri: &'static str,
    name: &'static str,
    description: &'static str,
    /// The (grouped) tool and its JSON arguments that produce it.
    tool: &'static str,
    args: &'static str,
}

const RESOURCES: &[Resource] = &[
    Resource {
        uri: "luneo://desktop",
        name: "Desktop state",
        description: "Windows, monitors, audio, network, luneo's UI and its AI (as desktop_state)",
        tool: "desktop_state",
        args: "{}",
    },
    Resource {
        uri: "luneo://notifications",
        name: "Notifications",
        description: "Desktop notifications and the panel's items, newest first",
        tool: "notify",
        args: r#"{"op":"list"}"#,
    },
    Resource {
        uri: "luneo://health",
        name: "System health",
        description: "Load, pressure, memory, temperatures, battery, disks, failed units",
        tool: "debug",
        args: r#"{"op":"health"}"#,
    },
    Resource {
        uri: "luneo://journal",
        name: "luneod journal",
        description: "The last 200 lines of luneod's own log",
        tool: "debug",
        args: r#"{"op":"journal","unit":"luneod","lines":200}"#,
    },
    Resource {
        uri: "luneo://config",
        name: "luneo.toml",
        description: "luneo's settings file (only what differs from the defaults)",
        tool: "",
        args: "{}",
    },
];

/// What a request sent to luneod was for.
#[derive(Clone)]
enum Kind {
    /// `tools/list` of the client.
    Tools,
    /// The list fetched again after a (re)connect, compared with what the client has.
    Refresh,
    /// `tools/call` of the client (its progress token, when it sent one). `again`: only waits (view:answer), so it is
    /// asked again when luneod restarts meanwhile.
    Call { token: Option<Json>, since: Instant, last: Instant, again: Option<Json> },
    /// `resources/read`: the resource's index; `introspect` first for the config file.
    Resource(usize),
    /// A reply nobody waits for (mcp.cancel).
    Ignore,
}

#[derive(Clone)]
struct Pend {
    /// The client's request id (Null for our own requests).
    id: Json,
    kind: Kind,
    /// The connection it went out on (set by `send`).
    on: u64,
}

enum Msg {
    Client(String),
    /// The client closed stdin.
    Eof,
    /// A line from luneod on connection `seq`.
    Daemon(u64, Json),
    /// Connection `seq` closed.
    Gone(u64),
}

struct Server {
    /// Talks to the guest luneod of scripts/wm-guest.sh instead of the session's.
    guest: bool,
    /// Writer of the luneod connection and its generation.
    conn: Option<(UnixStream, u64)>,
    seq: u64,
    next: u64,
    pending: HashMap<u64, Pend>,
    tx: Sender<Msg>,
    /// `LUNEO_SESSION` (set for the panel AI's proxy): a hint; luneod recognises that proxy by its process.
    session: Option<String>,
    agent: Option<String>,
    profile: Option<String>,
    /// `--scope`: the access the registration asks for (B-187).
    scope: Option<String>,
    /// The tool list the client was given (to notice changes).
    served: Option<Json>,
    /// Waits whose luneod went away: asked again once it is back, given up at the time.
    retry: Vec<(Pend, Json, Instant)>,
    tried: Instant,
}

impl Server {
    /// Sends a request to luneod; connects first when needed. A write that fails is retried once on a
    /// new connection (luneod never got it). Ok: the luneod request id.
    fn send(&mut self, m: &str, params: Json, mut pend: Pend) -> Result<u64, String> {
        for attempt in 0..2 {
            if self.conn.is_none() {
                self.connect()?;
            }
            let id = self.next;
            self.next += 1;
            let mut line = serde_json::to_vec(&Request { id, method: m.into(), params: params.clone() }).map_err(|e| e.to_string())?;
            line.push(b'\n');
            let (w, on) = self.conn.as_mut().expect("connected");
            pend.on = *on;
            match w.write_all(&line) {
                Ok(()) => {
                    self.pending.insert(id, pend);
                    return Ok(id);
                }
                Err(e) => {
                    self.drop_conn();
                    if attempt == 1 {
                        return Err(format!("luneod: {e}"));
                    }
                }
            }
        }
        unreachable!()
    }

    fn connect(&mut self) -> Result<(), String> {
        let path = if self.guest { guest_socket()? } else { luneo_proto::socket_path()? };
        let stream = UnixStream::connect(&path).map_err(|e| format!("luneod not reachable at {}: {e}", path.display()))?;
        let reader = stream.try_clone().map_err(|e| e.to_string())?;
        self.seq += 1;
        let (seq, tx) = (self.seq, self.tx.clone());
        std::thread::spawn(move || {
            for line in BufReader::new(reader).lines() {
                let Ok(line) = line else { break };
                // Events (subscriptions) aren't used here; anything unparsable is skipped.
                if let Ok(v) = serde_json::from_str::<Json>(&line)
                    && v.get("event").is_none()
                    && tx.send(Msg::Daemon(seq, v)).is_err()
                {
                    return;
                }
            }
            let _ = tx.send(Msg::Gone(seq));
        });
        self.conn = Some((stream, seq));
        // A new luneod (or the first one) may offer other tools than the client got.
        if self.served.is_some() {
            let _ = self.send(method::MCP_TOOLS, json!({ "profile": self.profile }), Pend { id: Json::Null, kind: Kind::Refresh, on: 0 });
        }
        Ok(())
    }

    fn drop_conn(&mut self) {
        if let Some((s, _)) = self.conn.take() {
            let _ = s.shutdown(std::net::Shutdown::Both);
        }
    }

    /// luneod closed connection `seq`: every request on it fails (it may have run).
    fn gone(&mut self, seq: u64, out: &mut impl Write) {
        if self.conn.as_ref().is_some_and(|(_, g)| *g == seq) {
            self.conn = None;
        }
        let ids: Vec<u64> = self.pending.iter().filter(|(_, p)| p.on == seq).map(|(k, _)| *k).collect();
        for p in ids.into_iter().filter_map(|k| self.pending.remove(&k)) {
            match p.kind {
                Kind::Call { again: Some(ref a), .. } => {
                    let a = a.clone();
                    self.retry.push((p, a, Instant::now() + BACK));
                }
                Kind::Call { .. } => {
                    let r = json!({ "content": [{ "type": "text", "text": "luneod closed the connection (restarted?): the call may or may not have run" }], "isError": true });
                    reply(out, &p.id, Ok(r));
                }
                Kind::Tools | Kind::Resource(_) => reply(out, &p.id, Err((-32603, "luneod closed the connection".into()))),
                Kind::Refresh | Kind::Ignore => {}
            }
        }
    }

    /// Asks again for what waited when luneod went away.
    fn retry(&mut self, out: &mut impl Write) {
        if self.retry.is_empty() || self.tried.elapsed() < RETRY {
            return;
        }
        self.tried = Instant::now();
        for (p, params, until) in std::mem::take(&mut self.retry) {
            match self.send(method::MCP_CALL, params.clone(), p.clone()) {
                Ok(_) => {}
                Err(_) if Instant::now() < until => self.retry.push((p, params, until)),
                Err(e) => reply(out, &p.id, Ok(json!({ "content": [{ "type": "text", "text": e }], "isError": true }))),
            }
        }
    }

    fn cache_path(&self) -> Option<std::path::PathBuf> {
        let base = std::env::var_os("XDG_CACHE_HOME")
            .map(std::path::PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".cache")))?;
        let profile = self.profile.as_deref().filter(|p| !p.is_empty()).unwrap_or("full");
        let guest = if self.guest { "-guest" } else { "" };
        Some(base.join("luneo").join(format!("mcp-tools-{profile}{guest}.json")))
    }

    fn store_cache(&self, tools: &Json) {
        let Some(p) = self.cache_path() else { return };
        if std::fs::read(&p).ok().and_then(|b| serde_json::from_slice::<Json>(&b).ok()).as_ref() == Some(tools) {
            return;
        }
        if let Some(d) = p.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let tmp = p.with_extension(format!("tmp{}", std::process::id()));
        if std::fs::write(&tmp, tools.to_string()).is_ok() {
            let _ = std::fs::rename(&tmp, &p);
        }
    }

    fn cached(&self) -> Option<Json> {
        let b = std::fs::read(self.cache_path()?).ok()?;
        serde_json::from_slice::<Json>(&b).ok().filter(Json::is_array)
    }

    /// A message from the client.
    fn client(&mut self, line: &str, out: &mut impl Write) {
        let v = match serde_json::from_str::<Json>(line) {
            Ok(v) => v,
            Err(e) => return write(out, &json!({ "jsonrpc": "2.0", "id": null, "error": { "code": -32700, "message": e.to_string() } })),
        };
        let Some(m) = v["method"].as_str() else { return }; // a response to us: none expected
        let params = &v["params"];
        let Some(id) = v.get("id").cloned() else {
            // Notifications: only a cancel needs work.
            if m == "notifications/cancelled" {
                self.cancel(&params["requestId"]);
            }
            return;
        };
        match m {
            "initialize" => {
                self.agent = params["clientInfo"]["name"].as_str().map(str::to_string);
                let asked = params["protocolVersion"].as_str().unwrap_or("");
                let version = VERSIONS.iter().find(|v| **v == asked).unwrap_or(&VERSIONS[0]);
                reply(out, &id, Ok(json!({
                    "protocolVersion": version,
                    "capabilities": { "tools": { "listChanged": true }, "resources": {} },
                    "serverInfo": { "name": if self.guest { "luneo-guest" } else { "luneo" }, "version": env!("CARGO_PKG_VERSION") },
                    "instructions": if self.guest { format!("{GUEST_NOTE}{INSTRUCTIONS}") } else { INSTRUCTIONS.to_string() },
                })));
            }
            "ping" => reply(out, &id, Ok(json!({}))),
            "resources/list" => reply(out, &id, Ok(json!({ "resources": RESOURCES.iter().map(|r| json!({
                "uri": r.uri, "name": r.name, "description": r.description, "mimeType": "text/plain",
            })).collect::<Vec<_>>() }))),
            "resources/templates/list" => reply(out, &id, Ok(json!({ "resourceTemplates": [] }))),
            "resources/read" => {
                let uri = params["uri"].as_str().unwrap_or("");
                let Some(i) = RESOURCES.iter().position(|r| r.uri == uri) else {
                    return reply(out, &id, Err((-32002, format!("resource not found: {uri}"))));
                };
                let r = &RESOURCES[i];
                let sent = if r.uri == "luneo://config" {
                    self.send(method::INTROSPECT, Json::Null, Pend { id: id.clone(), kind: Kind::Resource(i), on: 0 })
                } else {
                    let args: Json = serde_json::from_str(r.args).unwrap_or(Json::Null);
                    let p = json!({ "tool": r.tool, "args": args, "session": self.session, "agent": self.agent, "profile": self.profile, "scope": self.scope });
                    self.send(method::MCP_CALL, p, Pend { id: id.clone(), kind: Kind::Resource(i), on: 0 })
                };
                if let Err(e) = sent {
                    reply(out, &id, Err((-32603, e)));
                }
            }
            "tools/list" => {
                let sent = self.send(method::MCP_TOOLS, json!({ "profile": self.profile }), Pend { id: id.clone(), kind: Kind::Tools, on: 0 });
                if let Err(e) = sent {
                    // luneod isn't there (yet): the last list it gave, if any; a later connect compares.
                    match self.cached() {
                        Some(tools) => {
                            self.served = Some(tools.clone());
                            reply(out, &id, Ok(json!({ "tools": tools })));
                        }
                        None => reply(out, &id, Err((-32603, e))),
                    }
                }
            }
            "tools/call" => {
                let Some(name) = params["name"].as_str() else {
                    return reply(out, &id, Err((-32602, "tools/call: name missing".into())));
                };
                let p = json!({ "tool": name, "args": params["arguments"], "session": self.session, "agent": self.agent,
                    "profile": self.profile, "scope": self.scope });
                let token = params["_meta"].get("progressToken").cloned();
                let now = Instant::now();
                let waits = name == "view" && params["arguments"]["op"] == "answer";
                let kind = Kind::Call { token, since: now, last: now, again: waits.then(|| p.clone()) };
                if let Err(e) = self.send(method::MCP_CALL, p, Pend { id: id.clone(), kind, on: 0 }) {
                    reply(out, &id, Ok(json!({ "content": [{ "type": "text", "text": e }], "isError": true })));
                }
            }
            other => reply(out, &id, Err((-32601, format!("method not found: {other}")))),
        }
    }

    /// `notifications/cancelled` for the client's request `id`: luneod stops it, its reply is dropped.
    fn cancel(&mut self, id: &Json) {
        self.retry.retain(|(p, ..)| &p.id != id);
        let Some(&daemon) = self.pending.iter().find(|(_, p)| &p.id == id && matches!(p.kind, Kind::Call { .. })).map(|(k, _)| k)
        else {
            return;
        };
        self.pending.remove(&daemon);
        let _ = self.send(method::MCP_CANCEL, json!({ "id": daemon }), Pend { id: Json::Null, kind: Kind::Ignore, on: 0 });
    }

    /// A reply from luneod.
    fn daemon(&mut self, seq: u64, v: Json, out: &mut impl Write) {
        if self.conn.as_ref().is_none_or(|(_, g)| *g != seq) {
            return;
        }
        let Some(p) = v["id"].as_u64().and_then(|i| self.pending.remove(&i)) else { return };
        let ok = v["ok"].as_bool() == Some(true);
        let result = v.get("result").cloned().unwrap_or(Json::Null);
        let err = || v["error"]["message"].as_str().unwrap_or("luneod failed").to_string();
        match p.kind {
            Kind::Ignore => {}
            Kind::Tools if ok => {
                self.store_cache(&result);
                self.served = Some(result.clone());
                reply(out, &p.id, Ok(json!({ "tools": result })));
            }
            Kind::Tools => reply(out, &p.id, Err((-32603, err()))),
            Kind::Refresh => {
                if ok && self.served.as_ref() != Some(&result) {
                    self.store_cache(&result);
                    self.served = Some(result);
                    write(out, &json!({ "jsonrpc": "2.0", "method": "notifications/tools/list_changed" }));
                }
            }
            Kind::Call { .. } => {
                let r = if ok {
                    let mut content = vec![json!({ "type": "text", "text": result["text"].as_str().unwrap_or("") })];
                    for img in result["images"].as_array().into_iter().flatten() {
                        if let Some(data) = img.as_str() {
                            content.push(json!({ "type": "image", "data": data, "mimeType": "image/jpeg" }));
                        }
                    }
                    json!({ "content": content, "isError": result["is_error"].as_bool().unwrap_or(false) })
                } else {
                    json!({ "content": [{ "type": "text", "text": err() }], "isError": true })
                };
                reply(out, &p.id, Ok(r));
            }
            Kind::Resource(i) => {
                let r = &RESOURCES[i];
                let text = if !ok {
                    Err(err())
                } else if r.uri == "luneo://config" {
                    config_text(&result)
                } else if result["is_error"].as_bool() == Some(true) {
                    Err(result["text"].as_str().unwrap_or("").to_string())
                } else {
                    Ok(result["text"].as_str().unwrap_or("").to_string())
                };
                match text {
                    Ok(t) => reply(out, &p.id, Ok(json!({ "contents": [{ "uri": r.uri, "mimeType": "text/plain", "text": t }] }))),
                    Err(e) => reply(out, &p.id, Err((-32603, e))),
                }
            }
        }
    }

    /// Progress for calls that run long (only those whose client asked with a progressToken).
    fn progress(&mut self, out: &mut impl Write) {
        let now = Instant::now();
        for p in self.pending.values_mut() {
            if let Kind::Call { token: Some(t), since, last, .. } = &mut p.kind
                && now.duration_since(*last) >= PROGRESS_EVERY
            {
                *last = now;
                let secs = now.duration_since(*since).as_secs();
                write(out, &json!({ "jsonrpc": "2.0", "method": "notifications/progress",
                    "params": { "progressToken": t, "progress": secs, "message": format!("still running after {secs} s") } }));
            }
        }
    }

    /// How long the main loop may sleep: until the next progress notification is due.
    fn next_tick(&self) -> Option<Duration> {
        self.pending
            .values()
            .filter_map(|p| match &p.kind {
                Kind::Call { token: Some(_), last, .. } => Some(PROGRESS_EVERY.saturating_sub(last.elapsed())),
                _ => None,
            })
            .chain((!self.retry.is_empty()).then(|| RETRY.saturating_sub(self.tried.elapsed())))
            .min()
    }
}

/// The config resource: the file luneod's introspection names.
fn config_text(info: &Json) -> Result<String, String> {
    let path = info["config"]["path"].as_str().ok_or("no config path")?.to_string();
    std::fs::read_to_string(&path).or_else(|e| match e.kind() {
        std::io::ErrorKind::NotFound => Ok(format!("# {path} does not exist: all defaults\n")),
        _ => Err(format!("{path}: {e}")),
    })
}

fn reply(out: &mut impl Write, id: &Json, r: Result<Json, (i64, String)>) {
    write(out, &match r {
        Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
        Err((code, message)) => json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } }),
    });
}

fn write(out: &mut impl Write, v: &Json) {
    if writeln!(out, "{v}").is_err() || out.flush().is_err() {
        // The client is gone: nothing left to serve.
        std::process::exit(0);
    }
}

/// The guest luneod's socket, looked up on every connect (the guest may be restarted between calls). The
/// guest script (scripts/wm-guest.sh) writes the display name into `wd`. `LUNEO_GUEST_NAME` picks a named
/// instance (one per worktree).
fn guest_socket() -> Result<std::path::PathBuf, String> {
    let dir = std::path::PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").ok_or("XDG_RUNTIME_DIR is not set")?);
    let name = std::env::var("LUNEO_GUEST_NAME").unwrap_or_default();
    let sfx = if name.is_empty() { String::new() } else { format!("-{name}") };
    let wd = std::fs::read_to_string(dir.join(format!("luneo-wm-guest{sfx}/wd"))).map_err(|_| {
        let which = if name.is_empty() { String::new() } else { format!(" named '{name}'") };
        format!("no guest desktop{which} is running (start it with scripts/wm-guest.sh start)")
    })?;
    let sock = dir.join(format!("luneo-{}.sock", wd.trim()));
    if !sock.exists() {
        return Err("the guest desktop has no luneod (scripts/wm-guest.sh luneod)".into());
    }
    Ok(sock)
}

/// Prepended to the instructions of `luneo mcp --guest`.
const GUEST_NOTE: &str = "GUEST DESKTOP: these tools act on an isolated nested desktop (luneo-wm via scripts/wm-guest.sh) with its own luneod, not on the user's screen. Its keyboard, pointer and focus are its own: input here never reaches the user, and access needs no grant. Actions that would reach the real system (audio, Bluetooth, network, drives, media, music, power and session, lock, brightness, dictation, WhatsApp, default apps, the user's agent sessions) are refused, and so are commands naming pkexec, sudo or a systemctl/loginctl power verb. Recordings get no desktop sound, microphone or webcam. It is not a sandbox: programs started here (app:exec) run as the user, with the user's files and network. ";

/// How long requests the client sent before closing stdin may still run (the process ends at once
/// when none is open).
const GRACE: Duration = Duration::from_secs(2);

pub fn serve(profile: Option<String>, scope: Option<String>, guest: bool) -> ExitCode {
    let session = std::env::var("LUNEO_SESSION").ok().filter(|s| !s.is_empty());
    let (tx, rx): (Sender<Msg>, Receiver<Msg>) = std::sync::mpsc::channel();
    let mut srv = Server {
        guest,
        conn: None,
        seq: 0,
        next: 1,
        pending: HashMap::new(),
        tx: tx.clone(),
        session,
        agent: None,
        profile,
        scope,
        served: None,
        retry: Vec::new(),
        tried: Instant::now(),
    };
    // stdin on its own thread: the end of the client is noticed while a call waits in luneod (a grant or a
    // confirmation question). After a short grace the process exits; that closes the luneod connection, and
    // luneod ends the grant and drops the questions this client left.
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            if tx.send(Msg::Client(line)).is_err() {
                return;
            }
        }
        let _ = tx.send(Msg::Eof);
        std::thread::sleep(GRACE);
        std::process::exit(0);
    });
    let mut out = std::io::stdout().lock();
    let mut eof = false;
    loop {
        let msg = match srv.next_tick() {
            Some(d) => match rx.recv_timeout(d) {
                Ok(m) => Some(m),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => break,
            },
            None => match rx.recv() {
                Ok(m) => Some(m),
                Err(_) => break,
            },
        };
        match msg {
            Some(Msg::Client(line)) if !line.trim().is_empty() => srv.client(&line, &mut out),
            Some(Msg::Client(_)) => {}
            Some(Msg::Eof) => eof = true,
            Some(Msg::Daemon(seq, v)) => srv.daemon(seq, v, &mut out),
            Some(Msg::Gone(seq)) => srv.gone(seq, &mut out),
            None => {}
        }
        srv.retry(&mut out);
        srv.progress(&mut out);
        if eof && srv.pending.is_empty() {
            break;
        }
    }
    ExitCode::SUCCESS
}
