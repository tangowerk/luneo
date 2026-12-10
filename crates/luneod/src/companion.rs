//! Companion devices (B-115, docs/b115-companion.md): luneod starts `luneo-bridge` while
//! `[companion] enabled` and knows which of its connections carry a paired device. Network,
//! TLS, pairing and scopes are the bridge's; for luneod it is an ordinary client that marks
//! each device connection with `companion.attach`.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use calloop::timer::{TimeoutAction, Timer};
use luneo_proto::{Error, code};
use serde_json::{Value as Json, json};

use crate::app::App;

/// Restart delays after the bridge died on its own (doubling up to the last).
const RESTART: [u64; 5] = [2, 5, 15, 30, 60];
/// A bridge that ran this long resets the restart delay.
const STABLE: Duration = Duration::from_secs(60);

#[derive(Default)]
pub struct State {
    /// Attached device connections by IPC client id.
    devices: HashMap<u64, Device>,
    bridge: Option<Bridge>,
    /// Consecutive early exits (index into [`RESTART`]).
    fails: usize,
    restart_due: bool,
    last_exit: Option<String>,
}

struct Device {
    device: String,
    name: String,
    addr: Option<String>,
    since: u64,
}

struct Bridge {
    pid: u32,
    argv: Vec<String>,
    started: Instant,
}

/// The luneo-bridge binary: next to luneod, else from PATH.
pub fn bridge_binary() -> PathBuf {
    if let Some(p) = std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.join("luneo-bridge")))
        && p.exists()
    {
        return p;
    }
    PathBuf::from("luneo-bridge")
}

/// `companion.attach {device, name, addr?}` from the bridge.
pub fn attach(app: &mut App, client: u64, p: &Json) -> Result<Json, Error> {
    let device = p["device"].as_str().filter(|d| !d.is_empty()).ok_or_else(|| Error::new(code::INVALID_PARAMS, "device: missing"))?;
    let d = Device {
        device: device.to_string(),
        name: p["name"].as_str().unwrap_or(device).to_string(),
        addr: p["addr"].as_str().map(str::to_string),
        since: crate::journal::now_ms(),
    };
    eprintln!("luneod: companion {} connected{}", d.device, d.addr.as_deref().map(|a| format!(" from {a}")).unwrap_or_default());
    app.core.companion.devices.insert(client, d);
    crate::setup_companion::devices_changed(app);
    Ok(json!({ "origin": luneo_proto::companion_origin(device) }))
}

pub fn client_gone(app: &mut App, client: u64) {
    if let Some(d) = app.core.companion.devices.remove(&client) {
        eprintln!("luneod: companion {} disconnected", d.device);
        crate::setup_companion::devices_changed(app);
    }
}

/// Journal origin forced for a device connection.
pub fn origin_of(app: &App, client: u64) -> Option<String> {
    app.core.companion.devices.get(&client).map(|d| luneo_proto::companion_origin(&d.device))
}

fn wanted_argv(app: &App) -> Option<Vec<String>> {
    let c = &app.core.config.companion;
    if !c.enabled {
        return None;
    }
    let sock = luneo_proto::socket_path().ok()?;
    let mut argv = vec![
        bridge_binary().to_string_lossy().into_owned(),
        "serve".into(),
        "--socket".into(),
        sock.to_string_lossy().into_owned(),
        "--port".into(),
        c.port.to_string(),
        "--listen".into(),
        c.listen.join(","),
    ];
    if c.notify_bodies {
        argv.push("--notify-bodies".into());
    }
    Some(argv)
}

/// Starts, restarts or stops the bridge to match the config.
pub fn sync(app: &mut App) {
    let want = wanted_argv(app);
    let have = app.core.companion.bridge.as_ref().map(|b| b.argv.clone());
    if want == have {
        return;
    }
    if let Some(b) = app.core.companion.bridge.take() {
        // SAFETY: plain syscall on a child we started (reaped by its pidfd source).
        unsafe { libc::kill(b.pid as libc::pid_t, libc::SIGTERM) };
        eprintln!("luneod: companion bridge stopped");
    }
    let Some(argv) = want else {
        app.core.companion.fails = 0;
        return;
    };
    let slot = std::rc::Rc::new(std::cell::Cell::new(0u32));
    let mine = slot.clone();
    let on_exit: crate::spawn::OnExit = Box::new(move |app: &mut App, code: Option<i32>| exited(app, mine.get(), code));
    match crate::spawn::spawn(app, &argv, Some(on_exit)) {
        Ok(pid) => {
            slot.set(pid);
            eprintln!("luneod: companion bridge started (pid {pid}, port {})", app.core.config.companion.port);
            app.core.companion.bridge = Some(Bridge { pid, argv, started: Instant::now() });
        }
        Err(e) => {
            eprintln!("luneod: companion bridge: {e}");
            app.core.companion.last_exit = Some(e);
            restart_later(app);
        }
    }
}

fn exited(app: &mut App, pid: u32, code: Option<i32>) {
    let c = &mut app.core.companion;
    // A bridge we stopped ourselves (config change) was already taken out.
    let Some(b) = c.bridge.take_if(|b| b.pid == pid) else { return };
    let msg = format!("exited ({})", code.map_or("signal".into(), |c| c.to_string()));
    eprintln!("luneod: companion bridge {msg}");
    c.last_exit = Some(msg);
    if b.started.elapsed() >= STABLE {
        c.fails = 0;
    }
    restart_later(app);
}

fn restart_later(app: &mut App) {
    let c = &mut app.core.companion;
    if c.restart_due {
        return;
    }
    c.restart_due = true;
    let secs = RESTART[c.fails.min(RESTART.len() - 1)];
    c.fails += 1;
    let _ = app.handle().insert_source(Timer::from_duration(Duration::from_secs(secs)), |_, _, app: &mut App| {
        app.core.companion.restart_due = false;
        sync(app);
        TimeoutAction::Drop
    });
}

impl State {
    pub fn running(&self) -> bool {
        self.bridge.is_some()
    }

    pub fn last_exit(&self) -> Option<&str> {
        self.last_exit.as_deref()
    }
}

/// Connected devices: (device id, peer address).
pub fn connected(app: &App) -> Vec<(String, Option<String>)> {
    app.core.companion.devices.values().map(|d| (d.device.clone(), d.addr.clone())).collect()
}

pub fn state(app: &App) -> Json {
    let c = &app.core.companion;
    json!({
        "enabled": app.core.config.companion.enabled,
        "port": app.core.config.companion.port,
        "listen": app.core.config.companion.listen,
        "bridge": c.bridge.as_ref().map(|b| json!({ "pid": b.pid, "running_s": b.started.elapsed().as_secs() })),
        "last_exit": c.last_exit,
        "devices": c.devices.values().map(|d| json!({ "device": d.device, "name": d.name, "addr": d.addr, "since": d.since })).collect::<Vec<_>>(),
    })
}
