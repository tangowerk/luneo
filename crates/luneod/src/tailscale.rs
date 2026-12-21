//! Tailscale on/off from the panel (network mode, search, `network.tailscale`).
//!
//! Talks to tailscaled's local API on its Unix socket (what the `tailscale` CLI does): status and
//! prefs to read, `PATCH prefs {WantRunning}` to start and stop (as `tailscale up` / `down` do,
//! without `up`'s check that every earlier flag is repeated), `login-interactive` when the node
//! needs a sign-in (the login page opens in the browser). Writes need root or the operator user
//! (`sudo tailscale set --operator=$USER`, once; docs/system-requirements.md).
//!
//! Every request runs on a short-lived thread and answers through a calloop channel: luneod never
//! waits on tailscaled. The state is read when the network mode opens and after each change;
//! there is no polling otherwise.

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use calloop::channel::{Sender, channel};
use calloop::timer::{TimeoutAction, Timer};
use serde_json::{Value as Json, json};

use crate::app::App;

const SOCKET: &str = "/run/tailscale/tailscaled.sock";
const IO_TIMEOUT: Duration = Duration::from_secs(4);
/// After a change: re-read until the backend reached the wanted state, at most this long.
const SETTLE: Duration = Duration::from_secs(10);
const SETTLE_STEP: Duration = Duration::from_millis(500);

#[derive(Default)]
pub struct State {
    /// Last read; None before the first answer.
    pub info: Option<Info>,
    /// "starting", "stopping", "signing in" while a change runs.
    pub busy: Option<&'static str>,
    pub error: Option<String>,
    tx: Option<Sender<Reply>>,
    /// Re-read until the backend is running (Some(true)) or stopped (Some(false)).
    settle: Option<(bool, Instant)>,
    /// A sign-in was asked for: open the login URL once it appears.
    login_asked: Option<Instant>,
}

#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct Info {
    /// tailscaled answered (false: socket missing or not answering).
    pub daemon: bool,
    /// "Running", "Stopped", "NeedsLogin", "NeedsMachineAuth", "Starting", "NoState".
    pub backend: String,
    pub want_running: bool,
    pub ip: Option<String>,
    pub tailnet: Option<String>,
    pub exit_node: Option<String>,
    pub auth_url: Option<String>,
    pub operator: Option<String>,
}

impl Info {
    pub fn running(&self) -> bool {
        self.backend == "Running"
    }
    pub fn needs_login(&self) -> bool {
        matches!(self.backend.as_str(), "NeedsLogin" | "NoState") && self.daemon
    }
}

enum Reply {
    Read(Result<Info, String>),
    /// A write finished (what it was for: running wanted / sign-in).
    Wrote(Job, Result<(), String>),
}

#[derive(Clone, Copy)]
enum Job {
    Run(bool),
    Login,
}

fn socket() -> PathBuf {
    std::env::var_os("LUNEO_TAILSCALE_SOCKET").map_or_else(|| PathBuf::from(SOCKET), PathBuf::from)
}

/// Tailscale is installed (the CLI or the daemon's socket exists): the panel shows its row.
pub fn present() -> bool {
    socket().exists() || ["/usr/bin/tailscale", "/usr/local/bin/tailscale"].iter().any(|p| std::path::Path::new(p).exists())
}

/// One HTTP/1.0 request to the local API; the body on 2xx, else the error text.
fn request(method: &str, path: &str, body: Option<&str>) -> Result<String, String> {
    let mut s = UnixStream::connect(socket()).map_err(|e| format!("tailscaled not reachable ({e})"))?;
    s.set_read_timeout(Some(IO_TIMEOUT)).ok();
    s.set_write_timeout(Some(IO_TIMEOUT)).ok();
    let body = body.unwrap_or("");
    let req = format!(
        "{method} {path} HTTP/1.0\r\nHost: local-tailscaled.sock\r\nSec-Tailscale: localapi\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    s.write_all(req.as_bytes()).map_err(|e| format!("tailscaled: {e}"))?;
    let mut out = Vec::new();
    s.read_to_end(&mut out).map_err(|e| format!("tailscaled: {e}"))?;
    let text = String::from_utf8_lossy(&out);
    let (head, rest) = text.split_once("\r\n\r\n").ok_or("tailscaled: bad answer")?;
    let code: u16 = head.split_whitespace().nth(1).and_then(|c| c.parse().ok()).ok_or("tailscaled: bad answer")?;
    if (200..300).contains(&code) {
        Ok(rest.to_string())
    } else {
        Err(rest.trim().to_string())
    }
}

fn read() -> Result<Info, String> {
    let status: Json = serde_json::from_str(&request("GET", "/localapi/v0/status?peers=true", None)?).map_err(|e| e.to_string())?;
    let prefs: Json = request("GET", "/localapi/v0/prefs", None).ok().and_then(|p| serde_json::from_str(&p).ok()).unwrap_or(Json::Null);
    let s = |v: &Json| v.as_str().filter(|s| !s.is_empty()).map(str::to_string);
    let exit_id = status.pointer("/ExitNodeStatus/ID").and_then(|v| v.as_str()).filter(|s| !s.is_empty());
    let exit_node = exit_id.and_then(|id| {
        status.get("Peer")?.as_object()?.values().find(|p| p.get("ID").and_then(|v| v.as_str()) == Some(id)).and_then(|p| {
            let dns = p.get("DNSName").and_then(|v| v.as_str()).unwrap_or("");
            s(p.get("HostName").unwrap_or(&Json::Null)).or_else(|| dns.split('.').next().map(str::to_string))
        })
    });
    Ok(Info {
        daemon: true,
        backend: status.get("BackendState").and_then(|v| v.as_str()).unwrap_or("").to_string(),
        want_running: prefs.get("WantRunning").and_then(|v| v.as_bool()).unwrap_or(false),
        ip: status.pointer("/Self/TailscaleIPs/0").and_then(s),
        tailnet: status.pointer("/CurrentTailnet/Name").and_then(s),
        exit_node: exit_node.or_else(|| exit_id.map(|_| "exit node".into())),
        auth_url: status.get("AuthURL").and_then(s),
        operator: prefs.get("OperatorUser").and_then(s),
    })
}

fn write(job: Job) -> Result<(), String> {
    match job {
        Job::Run(on) => {
            let body = json!({ "WantRunningSet": true, "WantRunning": on }).to_string();
            request("PATCH", "/localapi/v0/prefs", Some(&body)).map(|_| ())
        }
        Job::Login => {
            // Make it want to run, then start the interactive login (AuthURL follows in status).
            let body = json!({ "WantRunningSet": true, "WantRunning": true }).to_string();
            request("PATCH", "/localapi/v0/prefs", Some(&body))?;
            request("POST", "/localapi/v0/login-interactive", None).map(|_| ())
        }
    }
}

fn sender(app: &mut App) -> Option<Sender<Reply>> {
    if app.core.tailscale.tx.is_none() {
        let (tx, rx) = channel::<Reply>();
        let ok = app.handle().insert_source(rx, |ev, _, app: &mut App| {
            if let calloop::channel::Event::Msg(r) = ev {
                reply(app, r);
            }
        });
        if ok.is_err() {
            return None;
        }
        app.core.tailscale.tx = Some(tx);
    }
    app.core.tailscale.tx.clone()
}

/// Reads the state in the background (the network mode opened, after a change).
pub fn refresh(app: &mut App) {
    if !present() {
        return;
    }
    let Some(tx) = sender(app) else { return };
    std::thread::spawn(move || {
        let _ = tx.send(Reply::Read(read()));
    });
}

/// Starts (`on`) or stops Tailscale; a node that needs a sign-in opens the login page instead.
/// Returns what happens, for the action's effect.
pub fn set(app: &mut App, on: bool) -> Result<String, String> {
    crate::guest_gate("network.tailscale")?;
    let info = app.core.tailscale.info.clone().unwrap_or_default();
    if !socket().exists() {
        return Err("tailscaled isn't running (sudo systemctl enable --now tailscaled)".into());
    }
    let job = if on && info.needs_login() { Job::Login } else { Job::Run(on) };
    let Some(tx) = sender(app) else { return Err("no event loop".into()) };
    let t = &mut app.core.tailscale;
    t.error = None;
    t.busy = Some(match job {
        Job::Login => "signing in",
        Job::Run(true) => "starting",
        Job::Run(false) => "stopping",
    });
    if matches!(job, Job::Login) {
        t.login_asked = Some(Instant::now());
    }
    std::thread::spawn(move || {
        let _ = tx.send(Reply::Wrote(job, write(job)));
    });
    crate::palette::network_changed(app);
    Ok(match job {
        Job::Login => "Tailscale: opening the sign-in page".into(),
        Job::Run(true) => "Tailscale starting".into(),
        Job::Run(false) => "Tailscale stopping".into(),
    })
}

fn reply(app: &mut App, r: Reply) {
    match r {
        Reply::Read(res) => {
            let t = &mut app.core.tailscale;
            match res {
                Ok(info) => {
                    t.info = Some(info);
                    if t.busy.is_none() {
                        t.error = None;
                    }
                }
                Err(e) => {
                    t.info = Some(Info { daemon: false, ..Default::default() });
                    if t.busy.is_some() {
                        t.error = Some(e);
                    }
                }
            }
            let info = t.info.clone().unwrap_or_default();
            // A sign-in: open the login page as soon as tailscaled has one.
            if let Some(since) = t.login_asked {
                if let Some(url) = info.auth_url.clone() {
                    t.login_asked = None;
                    t.busy = None;
                    open_url(app, &url);
                } else if since.elapsed() < SETTLE {
                    schedule_read(app);
                } else {
                    t.login_asked = None;
                    t.busy = None;
                    t.error = Some("no sign-in page from tailscaled".into());
                }
            } else if let Some((want, since)) = t.settle {
                // Started, but the node has no login (any more): go on to the sign-in page.
                if want && info.backend == "NeedsLogin" {
                    t.settle = None;
                    t.busy = Some("signing in");
                    t.login_asked = Some(Instant::now());
                    if let Some(tx) = sender(app) {
                        std::thread::spawn(move || {
                            let _ = tx.send(Reply::Wrote(Job::Login, write(Job::Login)));
                        });
                    }
                    crate::palette::network_changed(app);
                    return;
                }
                let done = if want { info.running() } else { !info.running() };
                if done || since.elapsed() >= SETTLE {
                    t.settle = None;
                    t.busy = None;
                    if !done {
                        t.error = Some(format!("Tailscale is still {}", info.backend));
                    }
                } else {
                    schedule_read(app);
                }
            }
            crate::palette::network_changed(app);
        }
        Reply::Wrote(job, res) => {
            let t = &mut app.core.tailscale;
            match res {
                Ok(()) => {
                    if let Job::Run(on) = job {
                        t.settle = Some((on, Instant::now()));
                    }
                    if matches!(job, Job::Login) && t.login_asked.is_none() {
                        t.login_asked = Some(Instant::now());
                    }
                    refresh(app);
                }
                Err(e) => {
                    t.busy = None;
                    t.login_asked = None;
                    let msg = if e.to_lowercase().contains("access denied") || e.contains("403") {
                        "luneo may not switch Tailscale: run `sudo tailscale set --operator=$USER` once".to_string()
                    } else {
                        format!("Tailscale: {e}")
                    };
                    t.error = Some(msg.clone());
                    crate::palette::set_note(app, msg, true);
                    crate::palette::network_changed(app);
                }
            }
        }
    }
}

fn schedule_read(app: &mut App) {
    let _ = app.handle().insert_source(Timer::from_duration(SETTLE_STEP), |_, _, app: &mut App| {
        refresh(app);
        TimeoutAction::Drop
    });
}

fn open_url(app: &mut App, url: &str) {
    // Test hook: a command that gets the URL instead of the browser (guest tests).
    let hook = std::env::var("LUNEO_TAILSCALE_OPEN").ok();
    if hook.is_none() && crate::browser::links::via_extension(app, url) {
        return;
    }
    let opener = hook.unwrap_or_else(|| "xdg-open".into());
    let argv = vec![opener, url.to_string()];
    if let Err(e) = crate::spawn::spawn(app, &argv, None) {
        crate::palette::set_note(app, format!("open {url}: {e}"), true);
    }
}

/// The row text: (detail, running).
pub fn detail(app: &App) -> (String, bool) {
    let t = &app.core.tailscale;
    if let Some(b) = t.busy {
        return (format!("{b} …"), t.info.as_ref().is_some_and(Info::running));
    }
    if let Some(e) = &t.error {
        return (e.clone(), t.info.as_ref().is_some_and(Info::running));
    }
    match &t.info {
        None => ("…".into(), false),
        Some(i) if !i.daemon => ("service not running · sudo systemctl enable --now tailscaled".into(), false),
        Some(i) if i.needs_login() => ("sign-in needed · Enter opens the login page".into(), false),
        Some(i) if i.running() => {
            let mut parts = vec!["connected".to_string()];
            if let Some(ip) = &i.ip {
                parts.push(ip.clone());
            }
            if let Some(n) = &i.tailnet {
                parts.push(n.clone());
            }
            if let Some(x) = &i.exit_node {
                parts.push(format!("exit node {x}"));
            }
            (parts.join(" · "), true)
        }
        Some(i) if i.backend == "Starting" => ("starting …".into(), false),
        Some(_) => ("off".into(), false),
    }
}

pub fn state(app: &App) -> Json {
    let t = &app.core.tailscale;
    json!({
        "present": present(),
        "info": t.info,
        "busy": t.busy,
        "error": t.error,
    })
}
