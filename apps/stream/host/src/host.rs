//! The host's shared state, and what it says to and hears from luneod (JSON lines on stdout and stdin: luneod starts it
//! itself, so nobody else can make a display or put input in).
//!
//! To luneod:
//! - `publish {publish}`, `toast {toast}`: docs/apps.md.
//! - `ask {title, label}`: luneod asks the person for a line of text and answers with `answer {text}` (null: refused);
//!   `ask_gone`: no longer needed.
//! - `display {device, name, width, height, fps, mirror}`: a network display for the device, or with `mirror` the monitor
//!   the person works on. Answered by `display {device, output}`, or `stop {device, title, body}` when there is none.
//! - `input {device, kind, …}` (input.rs): what the device's person does.
//! - `run {device, line, id}`: a program for its display; `follow {device, env, app_ids}`: windows of processes with `env`, or
//!   with one of the app ids, go there in fullscreen; luneod says `stop {device}` when the last is gone.
//! - `end {device, quit}`: the stream is over (`quit`: close what `follow` found).
//!
//! From luneod besides the answers: `forget {id}` (a paired device). EOF or SIGTERM ends the host.

use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::ident::{Device, Devices, Ident};
use crate::games::{self, Game};
use crate::pair::Session;
use crate::sound::Sound;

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
    /// Listed after Extend and Mirror.
    games: Mutex<Vec<Game>>,
    pub sound: Sound,
    /// Outputs of the devices that stream.
    shows: Mutex<HashMap<String, String>>,
    /// Why it doesn't work (Setup shows it).
    trouble: Mutex<Option<String>>,
    /// Sound outputs on their way.
    sounds: Mutex<HashMap<String, std::sync::mpsc::Receiver<()>>>,
    out: Mutex<std::io::Stdout>,
}

/// How long a refused or forgotten PIN prompt keeps the device waiting at most.
const PIN_WAIT: Duration = Duration::from_secs(300);

impl Host {
    pub fn new(name: String, ident: Ident, devices: Devices, hevc: bool, sound: Sound) -> Host {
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
            sound,
            shows: Mutex::new(HashMap::new()),
            trouble: Mutex::new(None),
            sounds: Mutex::new(HashMap::new()),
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
        v.extend(self.games.lock().unwrap().iter().map(|g| (g.id, g.name.clone())));
        v
    }

    /// The box art of app `id` (PNG bytes).
    pub fn art(&self, id: u32) -> Option<Vec<u8>> {
        let path = self.games.lock().unwrap().iter().find(|g| g.id == id)?.art.clone()?;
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
        self.emit(json!({
            "event": "ask", "label": format!("PIN shown on {device}: "),
            "title": format!("{device} wants to show this desktop: type the PIN it shows, Enter pairs, Esc refuses"),
        }));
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
            self.pair_failed(device, "refused");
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
                self.toast(&format!("{} is paired", d.name), "It can show this desktop through Moonlight now.");
                self.publish();
                Ok(())
            }
            Err(e) => {
                self.pair_failed(&s.device, &e);
                Err(e)
            }
        }
    }

    /// /unpair over HTTP: only a pairing in progress ends (paired devices stay).
    pub fn pair_abort(&self) {
        if let Some(s) = self.pairing.lock().unwrap().take() {
            self.pair_failed(&s.device, "cancelled on the device");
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
            self.shows.lock().unwrap().remove(device);
            // luneod first: with a game its windows close before the display goes.
            self.emit(json!({"event": "end", "device": device, "quit": quit}));
            self.sound.remove(device);
            self.publish();
        }
    }

    /// A notification.
    pub fn toast(&self, title: &str, body: &str) {
        self.emit(json!({"event": "toast", "toast": {"tag": title, "title": title, "body": body, "icon": "video-display"}}));
    }

    fn pair_failed(&self, device: &str, why: &str) {
        self.emit(json!({"event": "ask_gone"}));
        self.toast(&format!("Pairing with {device} failed"), why);
    }

    pub fn failed(&self, why: &str) {
        *self.trouble.lock().unwrap() = Some(why.into());
        self.publish();
    }

    /// Setup → Features: how it is, the address, the paired devices.
    pub fn publish(&self) {
        let trouble = self.trouble.lock().unwrap().clone();
        let shows = self.shows.lock().unwrap().clone();
        let devices = self.devices.lock().unwrap().list.clone();
        let names: Vec<&str> = devices.iter().filter(|d| shows.contains_key(&d.id)).map(|d| &*d.name).collect();
        let status = match (&trouble, devices.len(), names.is_empty()) {
            (Some(t), ..) => t.clone(),
            (_, _, false) => format!("{} {} this desktop", names.join(", "), if names.len() == 1 { "shows" } else { "show" }),
            (_, 0, _) => "ready, no device paired yet".into(),
            (_, 1, _) => "ready, 1 device paired".into(),
            (_, n, _) => format!("ready, {n} devices paired"),
        };
        let at = crate::net::addresses().join(" · ");
        let mut rows = vec![json!({
            "label": "Address", "value": if at.is_empty() { "no network".into() } else { at },
            "about": "in Moonlight: add this address as a host (or wait until it shows up); the panel then asks for the PIN",
        })];
        rows.extend(devices.iter().map(|d| {
            json!({
                "label": d.name, "value": shows.get(&d.id).map_or("paired".into(), |o| format!("shows {o}")),
                "about": "enter forgets it", "action": "forget", "params": {"id": d.id}, "confirm": "enter again: it has to pair with a PIN again",
            })
        }));
        self.emit(json!({"event": "publish", "publish": {"status": status, "warn": trouble.is_some(), "rows": rows}}));
    }

    /// Reads the installed games again.
    pub fn load_games(&self) {
        // One at a time: they write the same pictures.
        static ONE: Mutex<()> = Mutex::new(());
        let _one = ONE.lock().unwrap();
        let v = games::list();
        *self.games.lock().unwrap() = v;
    }

    /// A device starts streaming: luneod makes its display, meanwhile comes its sound output.
    pub fn show(self: &Arc<Self>, l: &Launch, (width, height, fps): (u32, u32, u32)) {
        let there = self.sound.add(&l.device, &l.device_name);
        self.sounds.lock().unwrap().insert(l.device.clone(), there);
        self.emit(json!({
            "event": "display", "device": l.device, "name": l.device_name, "width": width, "height": height, "fps": fps, "mirror": l.app == APP_MIRROR,
        }));
    }

    /// The display is there: sound, picture and the game.
    fn shown(self: &Arc<Self>, device: &str, output: &str) {
        let there = self.sounds.lock().unwrap().remove(device);
        let Some(app) = self.running_app(device) else { return };
        self.shows.lock().unwrap().insert(device.into(), output.into());
        self.publish();
        let (host, device, output) = (self.clone(), device.to_string(), output.to_string());
        let _ = std::thread::Builder::new().name("show".into()).spawn(move || {
            let sink = there.is_some_and(|t| t.recv_timeout(Duration::from_secs(2)).is_ok()).then(|| crate::sound::node(&device));
            if sink.is_some() {
                host.sound.take(&device);
            } else {
                eprintln!("luneo-stream: no sound output for {device}");
            }
            crate::session::display(host.clone(), &device, &output, sink.as_deref());
            if app < games::DESKTOP_BASE {
                return;
            }
            // Installed since, or gone since the device read the list.
            host.load_games();
            let game = host.games.lock().unwrap().iter().find(|g| g.id == app).cloned();
            let Some(g) = game else {
                host.toast("The game didn't start", "It isn't installed any more.");
                return host.cancel(&device);
            };
            eprintln!("luneo-stream: {device} starts {}", g.name);
            let (follow, run) = games::start(&g, &device);
            host.emit(follow);
            host.emit(run);
        });
    }

    pub fn command(self: &Arc<Self>, line: &str) {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            eprintln!("luneo-stream: not a command: {line}");
            return;
        };
        match v["cmd"].as_str().unwrap_or("") {
            "answer" => {
                let pin: String = v["text"].as_str().unwrap_or("").chars().filter(char::is_ascii_digit).collect();
                *self.pin.lock().unwrap() = if pin.is_empty() { Pin::Refused } else { Pin::Given(pin) };
                self.pin_cv.notify_all();
            }
            "forget" => {
                let id = v["id"].as_str().unwrap_or("");
                self.cancel(id);
                self.devices.lock().unwrap().remove(id);
                self.publish();
            }
            "stop" => {
                if let Some(t) = v["title"].as_str() {
                    self.toast(t, v["body"].as_str().unwrap_or(""));
                }
                self.cancel(v["device"].as_str().unwrap_or(""));
            }
            "display" => self.shown(v["device"].as_str().unwrap_or(""), v["output"].as_str().unwrap_or("")),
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
