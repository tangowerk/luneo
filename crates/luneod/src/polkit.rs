//! polkit authentication agent.
//!
//! luneod registers as the agent of the graphical session (system bus) and receives
//! `BeginAuthentication` calls from polkitd. Requests are queued; for the one at the head we
//! start `luneo-lock --polkit` (separate process: the password never enters luneod), hand it
//! the request as a JSON line on stdin, and answer polkitd when it exits (`ok` → success, else
//! `Cancelled`). polkitd learns the actual result from its helper, which the dialog talks to.
//! `CancelAuthentication` (the requesting app gave up) ends the dialog or drops the queued one.
//!
//! Dev override (debug builds only): `LUNEO_POLKIT_PROCESS=<pid>` registers for that process
//! instead of the session, so a test shell's `pkexec` reaches luneo while another agent serves
//! the session.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::io::Write;
use std::os::fd::{AsFd, BorrowedFd, RawFd};
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::time::Duration;

use calloop::generic::Generic;
use calloop::{Interest, Mode, PostAction};
use dbus::arg::{PropMap, RefArg, Variant};
use dbus::blocking::LocalConnection;
use dbus::channel::{MatchingReceiver, Sender};
use dbus::message::MatchRule;
use dbus::{Message, MessageType};
use serde_json::{Value as Json, json};

use crate::app::App;

const POLKIT: &str = "org.freedesktop.PolicyKit1";
const AUTHORITY_PATH: &str = "/org/freedesktop/PolicyKit1/Authority";
const AUTHORITY: &str = "org.freedesktop.PolicyKit1.Authority";
const AGENT_IFACE: &str = "org.freedesktop.PolicyKit1.AuthenticationAgent";
const PATH: &str = "/org/luneo/PolkitAgent";
const CALL: Duration = Duration::from_secs(5);
/// Queued requests beyond this are refused (a misbehaving client can't pile up dialogs).
const MAX_QUEUE: usize = 8;

const INTROSPECT: &str = r#"<!DOCTYPE node PUBLIC "-//freedesktop//DTD D-BUS Object Introspection 1.0//EN" "http://www.freedesktop.org/standards/dbus/1.0/introspect.dtd">
<node>
  <interface name="org.freedesktop.PolicyKit1.AuthenticationAgent">
    <method name="BeginAuthentication">
      <arg type="s" name="action_id" direction="in"/>
      <arg type="s" name="message" direction="in"/>
      <arg type="s" name="icon_name" direction="in"/>
      <arg type="a{ss}" name="details" direction="in"/>
      <arg type="s" name="cookie" direction="in"/>
      <arg type="a(sa{sv})" name="identities" direction="in"/>
    </method>
    <method name="CancelAuthentication">
      <arg type="s" name="cookie" direction="in"/>
    </method>
  </interface>
</node>"#;

struct Request {
    /// The pending method call (always set once queued).
    call: Option<Message>,
    cookie: String,
    action: String,
    message: String,
    program: Option<String>,
    users: Vec<String>,
}

struct Active {
    cookie: String,
    pid: u32,
    call: Message,
}

pub struct Polkit {
    conn: LocalConnection,
    inbox: Rc<RefCell<Vec<Message>>>,
    /// polkitd's unique bus name: only it may call us.
    authority: Option<String>,
    registered: bool,
    queue: VecDeque<Request>,
    active: Option<Active>,
    last_error: Option<String>,
    /// Registration failed because luneod runs in another login session (B-147).
    outside_session: bool,
}

struct Fd(RawFd);
impl AsFd for Fd {
    fn as_fd(&self) -> BorrowedFd<'_> {
        // SAFETY: the fd belongs to a connection/pipe that outlives the source.
        unsafe { BorrowedFd::borrow_raw(self.0) }
    }
}

/// An authentication dialog is on screen (agents may neither see nor touch it).
pub fn dialog_open(app: &App) -> bool {
    app.core.polkit.as_ref().is_some_and(|p| p.active.is_some())
}

pub fn start(app: &mut App) {
    if crate::guest() || !app.core.config.polkit.enabled || app.core.polkit.is_some() {
        return;
    }
    let conn = match dbus::channel::Channel::get_private(dbus::channel::BusType::System) {
        Ok(mut ch) => {
            ch.set_watch_enabled(true);
            LocalConnection::from(ch)
        }
        Err(e) => {
            eprintln!("luneod: system bus: {e}; no polkit agent");
            return;
        }
    };
    let rule = format!("type='signal',sender='org.freedesktop.DBus',member='NameOwnerChanged',arg0='{POLKIT}'");
    if let Err(e) = conn.add_match_no_cb(&rule) {
        eprintln!("luneod: polkit match: {e}");
    }
    let inbox: Rc<RefCell<Vec<Message>>> = Default::default();
    let ib = inbox.clone();
    conn.start_receive(
        MatchRule::new(),
        Box::new(move |m, _| {
            ib.borrow_mut().push(m);
            true
        }),
    );
    let fd = conn.channel().watch().fd;
    app.core.polkit = Some(Polkit {
        conn,
        inbox,
        authority: None,
        registered: false,
        queue: VecDeque::new(),
        active: None,
        last_error: None,
        outside_session: false,
    });
    let res = app.handle().insert_source(Generic::new(Fd(fd), Interest::READ, Mode::Level), |_, _, app: &mut App| {
        let Some(p) = &app.core.polkit else { return Ok(PostAction::Remove) };
        if p.conn.channel().read_write(Some(Duration::ZERO)).is_err() {
            eprintln!("luneod: system bus connection lost; polkit agent off");
            drop_all(app);
            app.core.polkit = None;
            return Ok(PostAction::Remove);
        }
        pump(app);
        Ok(PostAction::Continue)
    });
    if let Err(e) = res {
        eprintln!("luneod: polkit source: {e}");
        app.core.polkit = None;
        return;
    }
    register(app);
    pump(app);
}

/// Unregisters (config switched off); a running dialog is cancelled.
pub fn stop(app: &mut App) {
    drop_all(app);
    if let Some(p) = app.core.polkit.take()
        && p.registered
        && let Some(subject) = subject(&p.conn)
    {
        let proxy = p.conn.with_proxy(POLKIT, AUTHORITY_PATH, CALL);
        let r: Result<(), _> = proxy.method_call(AUTHORITY, "UnregisterAuthenticationAgent", (subject, PATH));
        if let Err(e) = r {
            eprintln!("luneod: polkit unregister: {e}");
        }
    }
}

type Subject = (String, HashMap<String, Variant<Box<dyn RefArg>>>);

/// Our graphical session (or the dev override process).
fn subject(conn: &LocalConnection) -> Option<Subject> {
    let mut m: HashMap<String, Variant<Box<dyn RefArg>>> = HashMap::new();
    // Dev override, debug builds only (a release agent always serves the whole session).
    let dev = if cfg!(debug_assertions) { std::env::var("LUNEO_POLKIT_PROCESS").ok() } else { None };
    if let Some(pid) = dev.and_then(|v| v.parse::<u32>().ok()) {
        m.insert("pid".into(), Variant(Box::new(pid)));
        m.insert("start-time".into(), Variant(Box::new(0u64)));
        return Some(("unix-process".into(), m));
    }
    let path = crate::lock::session_path(conn)?;
    use dbus::blocking::stdintf::org_freedesktop_dbus::Properties;
    let id: String = conn.with_proxy("org.freedesktop.login1", path, CALL).get("org.freedesktop.login1.Session", "Id").ok()?;
    m.insert("session-id".into(), Variant(Box::new(id)));
    Some(("unix-session".into(), m))
}

fn register(app: &mut App) {
    let Some(p) = &mut app.core.polkit else { return };
    let owner: Result<(String,), _> =
        p.conn.with_proxy("org.freedesktop.DBus", "/org/freedesktop/DBus", CALL).method_call(
            "org.freedesktop.DBus",
            "GetNameOwner",
            (POLKIT,),
        );
    p.authority = owner.ok().map(|o| o.0);
    let Some(subject) = subject(&p.conn) else {
        p.last_error = Some("no graphical session found".into());
        eprintln!("luneod: polkit: no graphical session found; not registered");
        return;
    };
    let locale = std::env::var("LC_ALL")
        .or_else(|_| std::env::var("LC_MESSAGES"))
        .or_else(|_| std::env::var("LANG"))
        .unwrap_or_else(|_| "C.UTF-8".into());
    let proxy = p.conn.with_proxy(POLKIT, AUTHORITY_PATH, CALL);
    let r: Result<(), dbus::Error> =
        proxy.method_call(AUTHORITY, "RegisterAuthenticationAgent", (subject, locale, PATH));
    match r {
        Ok(()) => {
            p.registered = true;
            p.last_error = None;
            p.outside_session = false;
            eprintln!("luneod: polkit agent registered");
        }
        Err(e) => {
            p.registered = false;
            let msg = e.message().unwrap_or("unknown error").to_string();
            p.outside_session = outside_session(&p.conn);
            if p.outside_session {
                // polkitd only accepts an agent from inside the session it serves ("Passed session
                // and the session the caller is in differs"): luneod was started from another
                // session (ssh, a TTY, another desktop) instead of its unit or the Hyprland session.
                eprintln!("luneod: polkit agent: {OUTSIDE}; system password prompts will use another agent");
                p.last_error = Some(OUTSIDE.into());
            } else {
                eprintln!("luneod: polkit agent not registered: {msg}");
                p.last_error = Some(msg);
            }
        }
    }
}

const OUTSIDE: &str = "luneod runs outside the login session (started by hand?)";

/// luneod's own process sits in a login session other than the graphical one. A process outside
/// any session (the user unit) counts as inside: polkitd maps it to the user's display session.
fn outside_session(conn: &LocalConnection) -> bool {
    let Some(display) = crate::lock::session_path(conn) else { return false };
    let mgr = conn.with_proxy("org.freedesktop.login1", "/org/freedesktop/login1", CALL);
    let own: Result<(dbus::Path<'static>,), _> =
        mgr.method_call("org.freedesktop.login1.Manager", "GetSessionByPID", (std::process::id(),));
    own.is_ok_and(|(own,)| own != display)
}

fn pump(app: &mut App) {
    loop {
        let Some(p) = &app.core.polkit else { return };
        while let Ok(true) = p.conn.process(Duration::ZERO) {}
        let msgs = std::mem::take(&mut *p.inbox.borrow_mut());
        if msgs.is_empty() {
            p.conn.channel().flush();
            return;
        }
        for m in msgs {
            handle(app, m);
        }
    }
}

fn send(app: &App, m: Message) {
    if let Some(p) = &app.core.polkit {
        let _ = p.conn.send(m);
        p.conn.channel().flush();
    }
}

fn error(m: &Message, name: &str, text: &str) -> Message {
    let text = std::ffi::CString::new(text.replace('\0', "")).unwrap_or_default();
    m.error(&dbus::strings::ErrorName::new(name).expect("valid error name"), &text)
}

fn cancelled(m: &Message) -> Message {
    error(m, "org.freedesktop.PolicyKit1.Error.Cancelled", "Authentication dialog was dismissed")
}

fn handle(app: &mut App, m: Message) {
    match m.msg_type() {
        MessageType::Signal => {
            // Only the bus itself announces owner changes (anyone may unicast a forged signal).
            if m.member().as_deref() != Some("NameOwnerChanged") || m.sender().as_deref() != Some("org.freedesktop.DBus") {
                return;
            }
            let Ok((name, _old, new)) = m.read3::<String, String, String>() else { return };
            if name != POLKIT {
                return;
            }
            // polkitd restarted: it forgot us and every pending request.
            drop_all(app);
            if let Some(p) = &mut app.core.polkit {
                p.registered = false;
                p.authority = None;
            }
            if !new.is_empty() {
                register(app);
            }
        }
        MessageType::MethodCall => {
            let member = m.member().map(|s| s.to_string()).unwrap_or_default();
            let iface = m.interface().map(|s| s.to_string());
            if iface.as_deref() == Some("org.freedesktop.DBus.Introspectable") && member == "Introspect" {
                send(app, m.method_return().append1(INTROSPECT));
                return;
            }
            if iface.as_deref() == Some("org.freedesktop.DBus.Peer") && member == "Ping" {
                send(app, m.method_return());
                return;
            }
            if m.path().as_deref() != Some(PATH) {
                send(app, error(&m, "org.freedesktop.DBus.Error.UnknownObject", "no such object"));
                return;
            }
            let authority = app.core.polkit.as_ref().and_then(|p| p.authority.clone());
            let from_polkitd = authority.is_some() && m.sender().map(|s| s.to_string()) == authority;
            if !from_polkitd {
                send(app, error(&m, "org.freedesktop.DBus.Error.AccessDenied", "only polkitd may call this agent"));
                return;
            }
            match (iface.as_deref(), member.as_str()) {
                (None | Some(AGENT_IFACE), "BeginAuthentication") => match parse(&m) {
                    Ok(mut req) => {
                        req.call = Some(m);
                        begin(app, req)
                    }
                    Err(e) => send(app, error(&m, "org.freedesktop.DBus.Error.InvalidArgs", &e)),
                },
                (None | Some(AGENT_IFACE), "CancelAuthentication") => match m.read1::<String>() {
                    Ok(cookie) => {
                        cancel(app, &cookie);
                        send(app, m.method_return());
                    }
                    Err(e) => send(app, error(&m, "org.freedesktop.DBus.Error.InvalidArgs", &e.to_string())),
                },
                _ => send(app, error(&m, "org.freedesktop.DBus.Error.UnknownMethod", &format!("unknown method {member}"))),
            }
        }
        _ => {}
    }
}

type Identities = Vec<(String, PropMap)>;

fn parse(m: &Message) -> Result<Request, String> {
    let mut it = m.iter_init();
    let action: String = it.read().map_err(|e| e.to_string())?;
    let message: String = it.read().map_err(|e| e.to_string())?;
    let _icon: String = it.read().map_err(|e| e.to_string())?;
    let details: HashMap<String, String> = it.read().map_err(|e| e.to_string())?;
    let cookie: String = it.read().map_err(|e| e.to_string())?;
    let ids: Identities = it.read().map_err(|e| e.to_string())?;
    let users = users_of(&ids);
    if users.is_empty() {
        return Err("no user identity to authenticate as".into());
    }
    if cookie.is_empty() || cookie.contains('\n') {
        return Err("bad cookie".into());
    }
    Ok(Request { call: None, cookie, action, message, program: program_of(&details), users })
}

fn uid_of(p: &PropMap, key: &str) -> Option<u32> {
    p.get(key).and_then(|v| v.0.as_u64()).map(|v| v as u32)
}

/// User names for the identities: users directly, groups by their members; the current user
/// first when allowed (polkit asks for "an administrator", which usually includes us).
pub fn users_of(ids: &Identities) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for (kind, p) in ids {
        match kind.as_str() {
            "unix-user" => {
                if let Some(n) = uid_of(p, "uid").and_then(user_name) {
                    out.push(n);
                }
            }
            "unix-group" => {
                if let Some(g) = uid_of(p, "gid") {
                    out.extend(group_members(g));
                }
            }
            _ => {}
        }
    }
    let mut seen = std::collections::HashSet::new();
    out.retain(|n| seen.insert(n.clone()));
    // SAFETY: getuid has no preconditions.
    if let Some(me) = user_name(unsafe { libc::getuid() })
        && let Some(i) = out.iter().position(|n| *n == me)
    {
        let n = out.remove(i);
        out.insert(0, n);
    }
    out
}

fn user_name(uid: u32) -> Option<String> {
    let mut buf = vec![0u8; 4096];
    // SAFETY: getpwuid_r with a buffer we own; the result points into `pw`/`buf`.
    unsafe {
        let mut pw: libc::passwd = std::mem::zeroed();
        let mut res: *mut libc::passwd = std::ptr::null_mut();
        if libc::getpwuid_r(uid, &mut pw, buf.as_mut_ptr().cast(), buf.len(), &mut res) != 0 || res.is_null() {
            return None;
        }
        Some(std::ffi::CStr::from_ptr(pw.pw_name).to_string_lossy().into_owned())
    }
}

fn group_members(gid: u32) -> Vec<String> {
    let mut buf = vec![0u8; 16384];
    // SAFETY: getgrgid_r with a buffer we own; gr_mem is a NULL-terminated array into `buf`.
    unsafe {
        let mut gr: libc::group = std::mem::zeroed();
        let mut res: *mut libc::group = std::ptr::null_mut();
        if libc::getgrgid_r(gid, &mut gr, buf.as_mut_ptr().cast(), buf.len(), &mut res) != 0 || res.is_null() {
            return Vec::new();
        }
        let mut v = Vec::new();
        let mut p = gr.gr_mem;
        while !p.is_null() && !(*p).is_null() {
            v.push(std::ffi::CStr::from_ptr(*p).to_string_lossy().into_owned());
            p = p.add(1);
        }
        v
    }
}

/// What asks: pkexec's command line (set by pkexec, root), else the subject's executable path
/// (not its argv, which the process can rewrite), labelled as the requester.
fn program_of(d: &HashMap<String, String>) -> Option<String> {
    if let Some(c) = d.get("command_line").filter(|c| !c.is_empty()) {
        return Some(c.clone());
    }
    let pid: u32 = d.get("polkit.subject-pid").or_else(|| d.get("polkit.caller-pid"))?.parse().ok()?;
    let exe = std::fs::read_link(format!("/proc/{pid}/exe")).ok()?;
    Some(format!("requested by {}", exe.display()))
}

fn begin(app: &mut App, req: Request) {
    let Some(p) = &mut app.core.polkit else { return };
    if p.queue.len() >= MAX_QUEUE {
        if let Some(m) = &req.call {
            send(app, error(m, "org.freedesktop.PolicyKit1.Error.Failed", "too many pending authentication requests"));
        }
        return;
    }
    p.queue.push_back(req);
    next(app);
}

/// Starts the dialog for the head of the queue (if none is running).
fn next(app: &mut App) {
    loop {
        let Some(p) = &mut app.core.polkit else { return };
        if p.active.is_some() {
            return;
        }
        let Some(mut req) = p.queue.pop_front() else { return };
        let Some(call) = req.call.take() else { continue };
        match spawn(app, &req) {
            Ok(pid) => {
                if let Some(p) = &mut app.core.polkit {
                    p.active = Some(Active { cookie: req.cookie, pid, call });
                }
                return;
            }
            Err(e) => {
                eprintln!("luneod: polkit dialog: {e}");
                if let Some(p) = &mut app.core.polkit {
                    p.last_error = Some(e.clone());
                }
                send(app, error(&call, "org.freedesktop.PolicyKit1.Error.Failed", &e));
            }
        }
    }
}

fn spawn(app: &mut App, req: &Request) -> Result<u32, String> {
    let mut argv = crate::lock::lock_argv(app, false);
    argv.insert(1, "--polkit".into());
    let output = app.core.hypr.as_ref().and_then(|h| h.model.focused_monitor.clone());
    let line = json!({
        "cookie": req.cookie,
        "users": req.users,
        "message": req.message,
        "action": req.action,
        "program": req.program,
        "output": output,
    })
    .to_string();
    let mut cmd = Command::new(&argv[0]);
    // The result is the exit code (0 = authenticated); stdout is not needed.
    cmd.args(&argv[1..]).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::inherit());
    // SAFETY: only async-signal-safe calls between fork and exec.
    unsafe {
        use std::os::unix::process::CommandExt;
        cmd.pre_exec(|| {
            let mut set: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut set);
            libc::pthread_sigmask(libc::SIG_SETMASK, &set, std::ptr::null_mut());
            Ok(())
        });
    }
    let mut child = cmd.spawn().map_err(|e| format!("luneo-lock --polkit: {e}"))?;
    let pid = child.id();
    // The request is small (far below the pipe buffer): this write doesn't block.
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(format!("{line}\n").as_bytes());
    }
    let watched =
        crate::spawn::watch(app, child, Some(Box::new(move |app: &mut App, code| finished(app, pid, code == Some(0)))));
    if !watched {
        // Without an exit callback polkitd would never get an answer: refuse.
        // SAFETY: plain kill on our child (the waiting thread reaps it).
        unsafe { libc::kill(pid as i32, libc::SIGTERM) };
        return Err("cannot watch the dialog process".into());
    }
    Ok(pid)
}

fn finished(app: &mut App, pid: u32, success: bool) {
    let Some(p) = &mut app.core.polkit else { return };
    if p.active.as_ref().map(|a| a.pid) != Some(pid) {
        return;
    }
    let a = p.active.take().expect("active");
    let reply = if success { a.call.method_return() } else { cancelled(&a.call) };
    send(app, reply);
    next(app);
}

fn cancel(app: &mut App, cookie: &str) {
    let Some(p) = &mut app.core.polkit else { return };
    if let Some(i) = p.queue.iter().position(|r| r.cookie == cookie) {
        if let Some(call) = p.queue.remove(i).and_then(|r| r.call) {
            send(app, cancelled(&call));
        }
        return;
    }
    if let Some(a) = &p.active
        && a.cookie == cookie
    {
        // The exit callback replies and starts the next one.
        // SAFETY: plain kill on our own child (not reaped yet: the pidfd watch does that).
        unsafe { libc::kill(a.pid as i32, libc::SIGTERM) };
    }
}

/// Cancels everything (polkitd gone, agent switched off).
fn drop_all(app: &mut App) {
    let Some(p) = &mut app.core.polkit else { return };
    let queued: Vec<Request> = p.queue.drain(..).collect();
    let active = p.active.take();
    for call in queued.into_iter().filter_map(|r| r.call) {
        send(app, cancelled(&call));
    }
    if let Some(a) = active {
        // SAFETY: plain kill on our own child.
        unsafe { libc::kill(a.pid as i32, libc::SIGTERM) };
        send(app, cancelled(&a.call));
    }
}

pub fn state(app: &App) -> Json {
    match &app.core.polkit {
        None => json!({ "enabled": app.core.config.polkit.enabled, "registered": false }),
        Some(p) => json!({
            "enabled": true,
            "registered": p.registered,
            "dialog": p.active.as_ref().map(|a| a.pid),
            "queued": p.queue.len(),
            "error": p.last_error,
            "outside_session": p.outside_session,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn users_from_identities() {
        let me = user_name(unsafe { libc::getuid() }).expect("user");
        let mut root = PropMap::new();
        root.insert("uid".into(), Variant(Box::new(0u32)));
        let mut mine = PropMap::new();
        mine.insert("uid".into(), Variant(Box::new(unsafe { libc::getuid() })));
        let ids: Identities = vec![("unix-user".into(), root), ("unix-user".into(), mine)];
        // As root (CI container) both identities are the same user and come out once.
        let want = if me == "root" { vec![me] } else { vec![me, "root".to_string()] };
        assert_eq!(users_of(&ids), want);
    }
}
