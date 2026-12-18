//! The host's shared state and its line protocol with luneod (stdin/stdout, JSON lines).
//!
//! To luneod (stdout):
//! - `{"event":"ready"}` once the ports are open.
//! - `{"event":"pin","device":NAME}`: a device wants to pair; luneod asks the person for the PIN
//!   the device shows.
//! - `{"event":"paired","id":ID,"name":NAME}`, `{"event":"pair_failed","name":NAME,"reason":…}`.
//! - `{"event":"launch","device":ID,"name":NAME,"app":N,"width":W,"height":H,"fps":F}`: a
//!   device starts streaming (stream config from its ANNOUNCE).
//! - `{"event":"ended","device":ID,"quit":B}` (quit: the device's person quit the app).
//!
//! - `{"event":"applist"}`: a device read the app list (luneod sends the games again).
//!
//! From luneod (stdin): `{"cmd":"pin","pin":"1234"}`, `{"cmd":"pin_refuse"}`,
//! `{"cmd":"unpair","id":ID}`, `{"cmd":"stop","device":ID}`,
//! `{"cmd":"games","list":[{"id":N,"name":S,"art":PNG path or null}]}`. EOF ends the host.

use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::ident::{Device, Devices, Ident};
use crate::pair::Session;

/// The apps every device lists (stable ids: devices cache them).
pub const APP_EXTEND: u32 = 1;
pub const APP_MIRROR: u32 = 2;

/// A /launch waiting for (or running) its stream.
#[derive(Clone, Debug)]
pub struct Launch {
    pub device: String,
    pub device_name: String,
    pub app: u32,
    pub key: [u8; 16],
    pub key_id: u32,
    /// X-SS-Ping-Payload (16 hex chars).
    pub ping: String,
    /// X-SS-Connect-Data (ENet connect data).
    pub connect_data: u32,
    /// The mode asked for at /launch (WxHxFPS); RTSP's ANNOUNCE decides, this is for the log.
    #[allow(dead_code)]
    pub mode: Option<(u32, u32, u32)>,
    /// The device's address (RTSP connections are matched to it).
    pub ip: Option<std::net::IpAddr>,
}

enum Pin {
    None,
    Waiting,
    Given(String),
    Refused,
}

pub struct Host {
    pub name: String,
    pub ident: Ident,
    pub hevc: bool,
    devices: Mutex<Devices>,
    pairing: Mutex<Option<Session>>,
    pin: Mutex<Pin>,
    pin_cv: Condvar,
    /// Launches by device id: waiting for RTSP, or running.
    pub launches: Mutex<HashMap<String, Launch>>,
    /// Running apps by device id.
    running: Mutex<HashMap<String, u32>>,
    /// Games luneod lists after Extend and Mirror: (id, title, box art PNG).
    games: Mutex<Vec<(u32, String, Option<std::path::PathBuf>)>>,
    out: Mutex<std::io::Stdout>,
}

/// How long a refused or forgotten PIN prompt keeps the device waiting at most.
const PIN_WAIT: Duration = Duration::from_secs(300);

impl Host {
    pub fn new(name: String, ident: Ident, devices: Devices, hevc: bool) -> Host {
        Host {
            name,
            ident,
            hevc,
            devices: Mutex::new(devices),
            pairing: Mutex::new(None),
            pin: Mutex::new(Pin::None),
            pin_cv: Condvar::new(),
            launches: Mutex::new(HashMap::new()),
            running: Mutex::new(HashMap::new()),
            games: Mutex::new(Vec::new()),
            out: Mutex::new(std::io::stdout()),
        }
    }

    pub fn emit(&self, v: Value) {
        let mut o = self.out.lock().unwrap();
        let _ = writeln!(o, "{v}");
        let _ = o.flush();
    }

    pub fn device_by_cert(&self, der: &[u8]) -> Option<Device> {
        self.devices.lock().unwrap().by_cert(der).cloned()
    }

    pub fn apps(&self) -> Vec<(u32, String)> {
        let mut v = vec![(APP_EXTEND, "Extend".into()), (APP_MIRROR, "Mirror".into())];
        v.extend(self.games.lock().unwrap().iter().map(|(id, name, _)| (*id, name.clone())));
        v
    }

    /// The box art of app `id` (PNG bytes).
    pub fn art(&self, id: u32) -> Option<Vec<u8>> {
        let path = self.games.lock().unwrap().iter().find(|g| g.0 == id)?.2.clone()?;
        std::fs::read(path).ok().filter(|b| b.starts_with(b"\x89PNG"))
    }

    pub fn running_app(&self, device: &str) -> Option<u32> {
        self.running.lock().unwrap().get(device).copied()
    }

    pub fn set_running(&self, device: &str, app: Option<u32>) {
        let mut r = self.running.lock().unwrap();
        match app {
            Some(a) => {
                r.insert(device.to_string(), a);
            }
            None => {
                r.remove(device);
            }
        }
    }

    /// Phase 1: asks luneod for the PIN and waits for it.
    pub fn pair_start(&self, device: &str, salt: &str, cert: &str) -> Result<String, String> {
        {
            let mut p = self.pin.lock().unwrap();
            if matches!(*p, Pin::Waiting) {
                return Err("another pairing is waiting for its PIN".into());
            }
            *p = Pin::Waiting;
        }
        self.emit(json!({"event": "pin", "device": device}));
        let start = Instant::now();
        let mut p = self.pin.lock().unwrap();
        let pin = loop {
            match std::mem::replace(&mut *p, Pin::Waiting) {
                Pin::Given(pin) => break Some(pin),
                Pin::Refused | Pin::None => break None,
                Pin::Waiting => {}
            }
            let left = PIN_WAIT.saturating_sub(start.elapsed());
            if left.is_zero() {
                break None;
            }
            p = self.pin_cv.wait_timeout(p, left).unwrap().0;
        };
        *p = Pin::None;
        drop(p);
        let Some(pin) = pin else {
            self.emit(json!({"event": "pair_failed", "name": device, "reason": "refused"}));
            return Err("the PIN was refused".into());
        };
        let (s, cert_hex) = Session::start(device, salt, cert, &pin, &self.ident)?;
        *self.pairing.lock().unwrap() = Some(s);
        Ok(cert_hex)
    }

    /// Phases 2 and 3.
    pub fn pair_step(&self, f: impl FnOnce(&mut Session, &Ident) -> Result<String, String>) -> Result<String, String> {
        let mut g = self.pairing.lock().unwrap();
        let s = g.as_mut().ok_or("no pairing in progress")?;
        let r = f(s, &self.ident);
        if r.is_err() {
            *g = None;
        }
        r
    }

    /// Phase 4: the device is paired when it proves the PIN.
    pub fn pair_finish(&self, secret: &str) -> Result<(), String> {
        let Some(mut s) = self.pairing.lock().unwrap().take() else { return Err("no pairing in progress".into()) };
        match s.client_secret(secret) {
            Ok(cert) => {
                let d = self.devices.lock().unwrap().add(&s.device, &cert)?;
                self.emit(json!({"event": "paired", "id": d.id, "name": d.name}));
                self.emit_devices();
                Ok(())
            }
            Err(e) => {
                self.emit(json!({"event": "pair_failed", "name": s.device, "reason": e}));
                Err(e)
            }
        }
    }

    /// /unpair over HTTP: only a pairing in progress ends (paired devices stay).
    pub fn pair_abort(&self) {
        if let Some(s) = self.pairing.lock().unwrap().take() {
            self.emit(json!({"event": "pair_failed", "name": s.device, "reason": "cancelled on the device"}));
        }
    }

    pub fn launch(&self, l: Launch) {
        self.launches.lock().unwrap().insert(l.device.clone(), l);
    }

    /// /cancel or luneod's stop: the device's stream ends.
    pub fn cancel(&self, device: &str) {
        self.end(device, false);
    }

    /// The device quit the app (Moonlight's "Quit app", /cancel): luneod closes a game too.
    pub fn quit(&self, device: &str) {
        self.end(device, true);
    }

    fn end(&self, device: &str, quit: bool) {
        self.launches.lock().unwrap().remove(device);
        if self.running.lock().unwrap().remove(device).is_some() {
            crate::session::stop(device);
            self.emit(json!({"event": "ended", "device": device, "quit": quit}));
        }
    }

    /// One command line from luneod.
    /// The paired devices for luneod (Setup lists them).
    pub fn emit_devices(&self) {
        let list: Vec<Value> = self.devices.lock().unwrap().list.iter().map(|d| json!({"id": d.id, "name": d.name})).collect();
        self.emit(json!({"event": "devices", "list": list}));
    }

    pub fn command(self: &Arc<Self>, line: &str) {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            eprintln!("luneo-stream: not a command: {line}");
            return;
        };
        match v["cmd"].as_str().unwrap_or("") {
            "pin" => {
                let pin: String = v["pin"].as_str().unwrap_or("").chars().filter(|c| c.is_ascii_digit()).collect();
                *self.pin.lock().unwrap() = Pin::Given(pin);
                self.pin_cv.notify_all();
            }
            "pin_refuse" => {
                *self.pin.lock().unwrap() = Pin::Refused;
                self.pin_cv.notify_all();
            }
            "unpair" => {
                let id = v["id"].as_str().unwrap_or("");
                self.cancel(id);
                self.devices.lock().unwrap().remove(id);
                self.emit_devices();
            }
            "stop" => self.cancel(v["device"].as_str().unwrap_or("")),
            "games" => {
                let list = v["list"].as_array().map(|a| {
                    a.iter()
                        .filter_map(|g| {
                            let id = g["id"].as_u64().filter(|&i| i > APP_MIRROR as u64 && i <= i32::MAX as u64)? as u32;
                            Some((id, g["name"].as_str()?.to_string(), g["art"].as_str().map(std::path::PathBuf::from)))
                        })
                        .collect()
                });
                *self.games.lock().unwrap() = list.unwrap_or_default();
            }
            "display" => {
                let (d, o) = (v["device"].as_str().unwrap_or(""), v["output"].as_str().unwrap_or(""));
                crate::session::display(self.clone(), d, o, v["sink"].as_str());
            }
            c => eprintln!("luneo-stream: unknown command {c:?}"),
        }
    }

    /// Reads luneod's commands until EOF.
    pub fn read_commands(self: &Arc<Self>) {
        let stdin = std::io::stdin();
        for line in stdin.lock().lines() {
            let Ok(line) = line else { break };
            if !line.trim().is_empty() {
                self.command(&line);
            }
        }
    }
}
