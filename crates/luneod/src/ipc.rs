//! IPC server: typed JSON lines on `$XDG_RUNTIME_DIR/luneo-$WAYLAND_DISPLAY.sock`.
//!
//! Never blocks the loop: every connection is a non-blocking calloop source with its own line
//! buffer (capped at [`MAX_LINE`]); replies that don't fit the socket buffer wait in an output
//! queue drained by a writable source. A live socket is never taken over, a stale one is.

use std::collections::HashMap;
use std::io::{ErrorKind, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;

use calloop::generic::Generic;
use calloop::{Interest, Mode, PostAction, RegistrationToken};
use luneo_proto::{Call, Error, Event, MAX_LINE, Request, Response, code, method};
use serde::Deserialize;
use serde_json::{Value as Json, json};

use crate::actions;
use crate::app::App;
use crate::daemon;

/// A client that doesn't read its events loses the connection past this much queued output.
const MAX_QUEUED: usize = 4 << 20;

struct Client {
    stream: UnixStream,
    out: Vec<u8>,
    writer: Option<RegistrationToken>,
    reader: Option<RegistrationToken>,
    /// None: not subscribed; Some(empty): all events; else event name prefixes.
    subscribed: Option<Vec<String>>,
    /// The process that connected (SO_PEERCRED at accept, with its start time).
    peer: Option<crate::procid::Proc>,
}

pub struct Ipc {
    path: PathBuf,
    clients: HashMap<u64, Client>,
    next: u64,
}

impl Drop for Ipc {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Binds the socket; fails when another luneod answers on it.
pub fn bind(app: &mut App) -> Result<PathBuf, String> {
    let path = luneo_proto::socket_path()?;
    if path.exists() {
        if UnixStream::connect(&path).is_ok() {
            return Err(format!("another luneod is running ({})", path.display()));
        }
        std::fs::remove_file(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    }
    let listener = UnixListener::bind(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).ok();
    app.handle()
        .insert_source(Generic::new(listener, Interest::READ, Mode::Level), |_, l, app: &mut App| {
            loop {
                match l.accept() {
                    Ok((s, _)) => add_client(app, s),
                    Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                    Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                    Err(e) => {
                        eprintln!("luneod: accept: {e}");
                        break;
                    }
                }
            }
            Ok(PostAction::Continue)
        })
        .map_err(|e| e.to_string())?;
    app.core.ipc = Some(Ipc { path: path.clone(), clients: HashMap::new(), next: 1 });
    Ok(path)
}

/// The program behind a client, as the kernel reports it (not the name the client gives itself):
/// `luneo mcp` proxies are skipped to the program that started them. E.g. "claude (pid 1234)".
/// The client is still connected.
pub fn alive(app: &App, client: u64) -> bool {
    app.core.ipc.as_ref().is_some_and(|i| i.clients.contains_key(&client))
}

pub fn peer_program(app: &App, client: u64) -> Option<String> {
    let c = app.core.ipc.as_ref()?.clients.get(&client)?;
    program_of(c.stream.as_raw_fd())
}

/// The process id behind a client, as the kernel reports it.
pub fn peer_pid(app: &App, client: u64) -> Option<i32> {
    let c = app.core.ipc.as_ref()?.clients.get(&client)?;
    cred_pid(c.stream.as_raw_fd())
}

/// The agent's own process behind a client (the `luneo mcp` proxy and shells skipped), e.g. Claude
/// Code's pid: the agents column matches its sessions by it.
pub fn peer_agent_pid(app: &App, client: u64) -> Option<i32> {
    let c = app.core.ipc.as_ref()?.clients.get(&client)?;
    agent_proc(cred_pid(c.stream.as_raw_fd())?).map(|(pid, _)| pid)
}

/// The process that connected as this client, while that very process still runs (not a later
/// one with the same pid).
pub fn peer(app: &App, client: u64) -> Option<crate::procid::Proc> {
    let c = app.core.ipc.as_ref()?.clients.get(&client)?;
    c.peer.filter(|p| p.alive())
}

pub(crate) fn cred_pid(fd: std::os::fd::RawFd) -> Option<i32> {
    let mut cred = libc::ucred { pid: 0, uid: 0, gid: 0 };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: getsockopt into a local ucred of the given size.
    let r = unsafe { libc::getsockopt(fd, libc::SOL_SOCKET, libc::SO_PEERCRED, &mut cred as *mut _ as *mut libc::c_void, &mut len) };
    (r == 0 && cred.pid > 0).then_some(cred.pid)
}

fn program_of(fd: std::os::fd::RawFd) -> Option<String> {
    let (pid, name) = agent_proc(cred_pid(fd)?)?;
    Some(format!("{name} (pid {pid})"))
}

/// The program behind a connection: the first process from `pid` up that isn't the MCP proxy
/// (`luneo`) or a shell in between, with its kernel name.
fn agent_proc(mut pid: i32) -> Option<(i32, String)> {
    if pid <= 0 {
        return None;
    }
    let comm = |pid: i32| std::fs::read_to_string(format!("/proc/{pid}/comm")).ok().map(|s| s.trim().to_string());
    let ppid = |pid: i32| {
        let st = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        st.rsplit_once(')')?.1.split_whitespace().nth(1)?.parse::<i32>().ok()
    };
    let mut name = comm(pid)?;
    for _ in 0..3 {
        if !matches!(name.as_str(), "luneo" | "sh" | "bash" | "zsh" | "node") {
            break;
        }
        let Some(p) = ppid(pid).filter(|&p| p > 1) else { break };
        let Some(n) = comm(p) else { break };
        pid = p;
        name = n;
    }
    Some((pid, name))
}

/// The program behind a client as the kernel sees it (B-187 remembered grants): kernel name,
/// executable (a version directory as the last part becomes `*`, so updates keep it) and
/// working directory.
pub fn peer_identity(app: &App, client: u64) -> Option<(String, String, String)> {
    let c = app.core.ipc.as_ref()?.clients.get(&client)?;
    let (pid, name) = agent_proc(cred_pid(c.stream.as_raw_fd())?)?;
    let exe = std::fs::read_link(format!("/proc/{pid}/exe")).ok()?;
    let cwd = std::fs::read_link(format!("/proc/{pid}/cwd")).ok()?;
    Some((name, program_key(&exe.to_string_lossy()), cwd.to_string_lossy().into_owned()))
}

/// `…/versions/2.1.3` → `…/versions/*`; other paths as they are (" (deleted)" dropped).
pub(crate) fn program_key(exe: &str) -> String {
    let exe = exe.strip_suffix(" (deleted)").unwrap_or(exe);
    match exe.rsplit_once('/') {
        Some((dir, last)) if last.starts_with(|c: char| c.is_ascii_digit()) && last.contains('.') => format!("{dir}/*"),
        _ => exe.to_string(),
    }
}

fn add_client(app: &mut App, stream: UnixStream) {
    let Some(ipc) = &mut app.core.ipc else { return };
    if stream.set_nonblocking(true).is_err() {
        return;
    }
    let Ok(read_half) = stream.try_clone() else { return };
    let id = ipc.next;
    ipc.next += 1;
    let peer = cred_pid(stream.as_raw_fd()).and_then(crate::procid::Proc::of);
    ipc.clients.insert(id, Client { stream, out: Vec::new(), writer: None, reader: None, subscribed: None, peer });
    let mut buf: Vec<u8> = Vec::new();
    let token = app.handle().insert_source(Generic::new(read_half, Interest::READ, Mode::Level), move |_, s, app: &mut App| {
        Ok(on_readable(app, id, s, &mut buf))
    });
    match token {
        Ok(t) => {
            if let Some(c) = app.core.ipc.as_mut().and_then(|i| i.clients.get_mut(&id)) {
                c.reader = Some(t);
            }
        }
        Err(_) => {
            app.core.ipc.as_mut().map(|i| i.clients.remove(&id));
        }
    }
}

fn on_readable(app: &mut App, id: u64, s: &UnixStream, buf: &mut Vec<u8>) -> PostAction {
    let mut chunk = [0u8; 4096];
    let mut eof = false;
    loop {
        match (&*s).read(&mut chunk) {
            Ok(0) => {
                eof = true;
                break;
            }
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(e) if e.kind() == ErrorKind::WouldBlock => break,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(_) => {
                eof = true;
                break;
            }
        }
        if buf.len() > MAX_LINE && !buf[..MAX_LINE].contains(&b'\n') {
            send(app, id, &Response::err(0, Error::new(code::PARSE, "request line longer than 64 KiB")));
            eof = true;
            break;
        }
    }
    while let Some(nl) = buf.iter().position(|&b| b == b'\n') {
        let line: Vec<u8> = buf.drain(..=nl).collect();
        let line = String::from_utf8_lossy(&line[..nl]);
        if line.trim().is_empty() {
            continue;
        }
        if let Some(resp) = handle_line(app, id, &line) {
            send(app, id, &resp);
        }
    }
    if eof {
        // A last request without newline still gets its answer.
        if !buf.is_empty() {
            let line = String::from_utf8_lossy(buf).into_owned();
            buf.clear();
            if let Some(resp) = handle_line(app, id, &line) {
                send(app, id, &resp);
            }
            flush(app, id);
        }
        drop_client(app, id, false);
        return PostAction::Remove;
    }
    PostAction::Continue
}

/// Forgets a client; `remove_reader`: also unregister its read source (not from inside it).
fn drop_client(app: &mut App, id: u64, remove_reader: bool) {
    let Some(c) = app.core.ipc.as_mut().and_then(|i| i.clients.remove(&id)) else { return };
    crate::ai::mcp::client_gone(app, id);
    crate::browser::client_gone(app, id);
    crate::events::client_gone(app, id);
    if c.subscribed.is_some() {
        crate::state::subs_changed(app);
    }
    if let Some(t) = c.writer {
        app.handle().remove(t);
    }
    if remove_reader && let Some(t) = c.reader {
        app.handle().remove(t);
    }
}

fn send(app: &mut App, id: u64, v: &impl serde::Serialize) {
    let Some(c) = app.core.ipc.as_mut().and_then(|i| i.clients.get_mut(&id)) else { return };
    let mut line = serde_json::to_vec(v).expect("serializes");
    line.push(b'\n');
    c.out.extend_from_slice(&line);
    flush(app, id);
}

/// Writes queued output; leftovers wait for a writable source.
fn flush(app: &mut App, id: u64) {
    let Some(c) = app.core.ipc.as_mut().and_then(|i| i.clients.get_mut(&id)) else { return };
    let mut dead = false;
    while !c.out.is_empty() {
        match (&c.stream).write(&c.out) {
            Ok(0) => {
                dead = true;
                break;
            }
            Ok(n) => {
                c.out.drain(..n);
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock => break,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(_) => {
                dead = true;
                break;
            }
        }
    }
    if dead || c.out.len() > MAX_QUEUED {
        let _ = c.stream.shutdown(std::net::Shutdown::Both);
        drop_client(app, id, true);
        return;
    }
    if c.out.is_empty() {
        if let Some(t) = c.writer.take() {
            app.handle().remove(t);
        }
    } else if c.writer.is_none() {
        let Ok(w) = c.stream.try_clone() else { return };
        let t = app.handle().insert_source(Generic::new(w, Interest::WRITE, Mode::Level), move |_, _, app: &mut App| {
            if let Some(c) = app.core.ipc.as_mut().and_then(|i| i.clients.get_mut(&id)) {
                c.writer = None; // flush re-registers if needed
            }
            flush(app, id);
            Ok(PostAction::Remove)
        });
        if let (Ok(t), Some(c)) = (t, app.core.ipc.as_mut().and_then(|i| i.clients.get_mut(&id))) {
            c.writer = Some(t);
        }
    }
}

/// Whether some client's subscription takes events named `event` (a prefix like `state.`
/// asks whether any `state.…` event is taken).
pub fn wants(app: &App, event: &str) -> bool {
    let Some(ipc) = &app.core.ipc else { return false };
    ipc.clients.values().any(|c| {
        c.subscribed.as_ref().is_some_and(|f| f.is_empty() || f.iter().any(|p| event.starts_with(p.as_str()) || p.starts_with(event)))
    })
}

/// Whether client `id` is still connected.
pub fn connected(app: &App, id: u64) -> bool {
    app.core.ipc.as_ref().is_some_and(|i| i.clients.contains_key(&id))
}

/// Clients whose subscription takes event `event` (they get it through [`send_event`]).
pub fn subscribers(app: &App, event: &str) -> Vec<u64> {
    let Some(ipc) = &app.core.ipc else { return Vec::new() };
    ipc.clients
        .iter()
        .filter(|(_, c)| c.subscribed.as_ref().is_some_and(|f| f.is_empty() || f.iter().any(|p| event.starts_with(p.as_str()))))
        .map(|(id, _)| *id)
        .collect()
}

/// Sends one event to one client (per-client content: B-191 events).
pub fn send_event(app: &mut App, id: u64, event: &str, data: Json) {
    send(app, id, &Event { event: event.into(), data });
}

/// Adds `prefix` to a client's subscription.
pub fn subscribe_to(app: &mut App, client: u64, prefix: &str) {
    if let Some(c) = app.core.ipc.as_mut().and_then(|i| i.clients.get_mut(&client)) {
        match &mut c.subscribed {
            None => c.subscribed = Some(vec![prefix.to_string()]),
            // Empty: everything already.
            Some(s) if s.is_empty() || s.iter().any(|p| p == prefix) => {}
            Some(s) => s.push(prefix.to_string()),
        }
    }
    crate::state::subs_changed(app);
}

/// Clients that subscribed to `event` by its name, not to everything.
fn only(app: &App, event: &str) -> Vec<u64> {
    let Some(ipc) = &app.core.ipc else { return Vec::new() };
    ipc.clients.iter().filter(|(_, c)| c.subscribed.as_ref().is_some_and(|f| f.iter().any(|p| p == event))).map(|(id, _)| *id).collect()
}

pub fn wants_only(app: &App, event: &str) -> bool {
    !only(app, event).is_empty()
}

/// An event that comes too often for those who follow everything.
pub fn tell_only(app: &mut App, event: &str, data: Json) {
    let ev = Event { event: event.into(), data };
    for id in only(app, event) {
        send(app, id, &ev);
    }
}

/// Sends an event to every subscribed client whose filter matches.
pub fn broadcast(app: &mut App, event: &str, data: Json) {
    // The curated state follows these (state/1).
    if matches!(event, "items" | "notify" | "capture") {
        crate::state::touch(app);
    }
    let Some(ipc) = &app.core.ipc else { return };
    let ids: Vec<u64> = ipc
        .clients
        .iter()
        .filter(|(_, c)| {
            c.subscribed.as_ref().is_some_and(|f| f.is_empty() || f.iter().any(|p| event.starts_with(p.as_str())))
        })
        .map(|(id, _)| *id)
        .collect();
    if ids.is_empty() {
        return;
    }
    let ev = Event { event: event.into(), data };
    for id in ids {
        send(app, id, &ev);
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RunParams {
    name: String,
    #[serde(default)]
    params: Json,
    #[serde(default)]
    dry_run: bool,
    #[serde(default)]
    confirm: bool,
    /// Who causes it (journal origin), e.g. `luneodeck`.
    #[serde(default)]
    origin: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct UndoParams {
    dry_run: bool,
    /// Undo only when the newest step is this origin's.
    origin: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct Limit {
    limit: Option<usize>,
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct Subscribe {
    events: Vec<String>,
}

fn p<T: for<'de> Deserialize<'de> + Default>(v: Json) -> Result<T, Error> {
    if v.is_null() {
        return Ok(T::default());
    }
    serde_json::from_value(v).map_err(|e| Error::new(code::INVALID_PARAMS, e.to_string()))
}

/// None: the reply comes later through [`reply`].
fn handle_line(app: &mut App, client: u64, line: &str) -> Option<Response> {
    let req: Request = match serde_json::from_str(line) {
        Ok(r) => r,
        Err(e) => return Some(Response::err(0, Error::new(code::PARSE, e.to_string()))),
    };
    let id = req.id;
    // luneo's old PermissionRequest hook (gone since B-189): no decision, Claude Code asks in its terminal.
    if req.method == method::AGENT_PERMISSION {
        return Some(Response::ok(id, serde_json::json!({ "behavior": null })));
    }
    if req.method.starts_with("app.") {
        return crate::optional::ipc(app, client, id, &req.method, req.params).map(|r| match r {
            Ok(v) => Response::ok(id, v),
            Err(e) => Response::err(id, e),
        });
    }
    if req.method == method::TEST_OUTPUT {
        crate::capture::testwm::ipc(app, client, id, req.params);
        return None;
    }
    if req.method == method::MCP_CALL {
        let outer = app.cap.agent.calling.replace(((client, id), false));
        let r = crate::ai::mcp::call(app, client, id, req.params);
        let replied = app.cap.agent.calling.is_some_and(|c| c.1);
        app.cap.agent.calling = outer;
        let Some(mut r) = r else {
            // Replied already inside the call: nothing waits any more.
            if !replied {
                app.cap.agent.deferred.insert((client, id));
            }
            return None;
        };
        match &mut r {
            Ok(v) => crate::ai::mcp::with_changes(app, client, v),
            Err(_) => crate::ai::mcp::note_taken(app, client),
        }
        return Some(match r {
            Ok(v) => Response::ok(id, v),
            Err(e) => Response::err(id, e),
        });
    }
    // A coding agent's shell is treated like its MCP connection (agentshell.rs).
    let mut for_agent = None;
    match req.method.as_str() {
        method::RUN => {
            let call = Call { name: req.params["name"].as_str().unwrap_or_default().to_string(), params: req.params["params"].clone() };
            match crate::agentshell::may_run(app, client, &call) {
                Ok(a) => for_agent = a,
                Err(e) => return Some(Response::err(id, e)),
            }
        }
        method::UNDO | method::JOURNAL | method::SUBSCRIBE | method::RELOAD => {
            if let Err(e) = crate::agentshell::needs_all(app, client, &req.method) {
                return Some(Response::err(id, e));
            }
        }
        _ => {}
    }
    if let Some(agent) = for_agent {
        // Journal and guards see an agent's call, as over MCP.
        let mut req = req;
        if req.params["origin"].as_str().is_none_or(str::is_empty) {
            req.params["origin"] = json!(agent);
        }
        return actions::by_agent(|| run_line(app, client, req));
    }
    run_line(app, client, req)
}

fn run_line(app: &mut App, client: u64, req: Request) -> Option<Response> {
    let id = req.id;
    if req.method == method::RUN && crate::optional::answers(req.params["name"].as_str().unwrap_or_default()) {
        let r: RunParams = match serde_json::from_value(req.params) {
            Ok(r) => r,
            Err(e) => return Some(Response::err(id, Error::new(code::INVALID_PARAMS, e.to_string()))),
        };
        let prev = app.core.journal.origin().map(String::from);
        if let Some(o) = r.origin.filter(|o| !o.is_empty()) {
            app.core.journal.set_origin(Some(o));
        }
        let later = move |app: &mut App, r: Result<_, Error>| reply(app, client, id, r.map(|r| json!(r)));
        let now = crate::optional::run_for(app, Call { name: r.name, params: r.params }, r.dry_run, r.confirm, later);
        app.core.journal.set_origin(prev);
        return now.map(|r| match r {
            Ok(r) => Response::ok(id, json!(r)),
            Err(e) => Response::err(id, e),
        });
    }
    let run = (req.method == method::RUN).then(|| req.params["name"].as_str().unwrap_or_default().to_string());
    let r = handle(app, client, req);
    // Stage ops answer once luneo-wm shows the result, like their MCP tools (a script's next
    // `luneo app swap` right after `app dual on` found no dual view yet).
    if let (Some(name), Ok(v)) = (run, &r)
        && v["dry_run"].as_bool() != Some(true)
    {
        let (state, v2, label) = (v["state"].clone(), v.clone(), name.clone());
        let waits = crate::settle::wait(
            app,
            &label,
            &state,
            Box::new(move |app: &mut App, done| {
                let mut v = v2;
                if !done {
                    eprintln!("luneod: {name}: luneo-wm doesn't show it after 0.8 s");
                    v["effect"] = format!("{} (asked; luneo-wm doesn't show it yet after 0.8 s)", v["effect"].as_str().unwrap_or_default()).into();
                }
                reply(app, client, id, Ok(v));
            }),
        );
        if waits {
            return None;
        }
    }
    Some(match r {
        Ok(v) => Response::ok(id, v),
        Err(e) => Response::err(id, e),
    })
}

/// Late reply to a request that [`handle_line`] deferred (client may be gone by now).
pub fn reply(app: &mut App, client: u64, id: u64, mut r: Result<Json, Error>) {
    // A step of a sequence (ai::seq): its result goes on to the next step.
    if let Some(hook) = crate::ai::seq::take_hook(app, id) {
        return hook(app, r);
    }
    let mut mcp = app.cap.agent.deferred.remove(&(client, id));
    if let Some((c, done)) = &mut app.cap.agent.calling
        && *c == (client, id)
    {
        *done = true;
        mcp = true;
    }
    app.cap.agent.cancelled.remove(&(client, id));
    if mcp {
        match &mut r {
            Ok(v) => crate::ai::mcp::with_changes(app, client, v),
            Err(_) => crate::ai::mcp::note_taken(app, client),
        }
    }
    // The first answer after the grant question says so (agents otherwise can't tell whether
    // the user was asked).
    if app.cap.agent.just_granted.remove(&client)
        && let Ok(v) = &mut r
        && let Some(t) = v["text"].as_str()
    {
        v["text"] = Json::String(format!("(the user just allowed desktop control for this connection on screen)\n{t}"));
    }
    let resp = match r {
        Ok(v) => Response::ok(id, v),
        Err(e) => Response::err(id, e),
    };
    send(app, client, &resp);
}

fn handle(app: &mut App, client: u64, req: Request) -> Result<Json, Error> {
    let to_json = |r| serde_json::to_value(r).expect("serializes");
    match req.method.as_str() {
        method::RUN => {
            let r: RunParams =
                serde_json::from_value(req.params).map_err(|e| Error::new(code::INVALID_PARAMS, e.to_string()))?;
            let prev = app.core.journal.origin().map(String::from);
            let origin = r.origin.filter(|o| !o.is_empty());
            if origin.is_some() {
                app.core.journal.set_origin(origin);
            }
            let res = actions::run(app, Call { name: r.name, params: r.params }, r.dry_run, r.confirm, true).map(to_json);
            app.core.journal.set_origin(prev);
            res
        }
        method::ACTIONS => Ok(json!(actions::list())),
        method::UNDO => {
            let d: UndoParams = p(req.params)?;
            match d.origin.filter(|o| !o.is_empty()) {
                Some(o) => actions::undo_of(app, &o, d.dry_run).map(to_json),
                None => actions::undo(app, d.dry_run).map(to_json),
            }
        }
        method::STATE if !crate::agentshell::sees_all(app, client) => Ok(crate::agentshell::structure(crate::state::snapshot(app))),
        method::STATE => Ok(crate::state::snapshot(app)),
        method::JOURNAL => {
            let l: Limit = p(req.params)?;
            Ok(json!(app.core.journal.recent(l.limit.unwrap_or(20))))
        }
        method::INTROSPECT if !crate::agentshell::sees_all(app, client) => Ok(crate::agentshell::structure(daemon::introspect(app))),
        method::INTROSPECT => Ok(daemon::introspect(app)),
        method::SUBSCRIBE => {
            let s: Subscribe = p(req.params)?;
            if let Some(c) = app.core.ipc.as_mut().and_then(|i| i.clients.get_mut(&client)) {
                c.subscribed = Some(s.events.clone());
            }
            crate::state::subs_changed(app);
            crate::media::tell(app);
            Ok(json!({ "subscribed": s.events }))
        }
        method::MCP_TOOLS => crate::ai::mcp::tools(&req.params).map(|t| json!(t)),
        method::MCP_CANCEL => {
            let id = req.params["id"].as_u64().ok_or_else(|| Error::new(code::INVALID_PARAMS, "id missing"))?;
            crate::ai::mcp::cancel(app, client, id);
            Ok(Json::Null)
        }
        method::PING => Ok(json!({ "version": env!("CARGO_PKG_VERSION") })),
        method::BROWSER_EVENT => {
            crate::browser::event(app, client, req.params);
            Ok(Json::Null)
        }
        method::RELOAD => match daemon::reload_config(app) {
            Ok(changed) => Ok(json!({ "changed": changed })),
            Err(e) => Err(Error::new(code::INVALID_PARAMS, e)),
        },
        other => Err(Error::new(code::UNKNOWN_METHOD, format!("unknown method {other:?}"))),
    }
}

#[cfg(test)]
mod peer_tests {
    #[test]
    fn names_the_process_behind_a_socket() {
        use std::os::fd::AsRawFd;
        let (a, _b) = std::os::unix::net::UnixStream::pair().unwrap();
        let p = super::program_of(a.as_raw_fd()).unwrap();
        assert!(p.ends_with(&format!("(pid {})", std::process::id())) || p.contains("(pid "), "{p}");
    }
}
