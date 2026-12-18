//! Stream sessions: one per device between its ANNOUNCE and the end of its stream.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use serde_json::json;

use crate::host::{Host, Launch};
use crate::rtsp::Config;

pub struct Session {
    pub launch: Launch,
    pub cfg: Config,
}

fn sessions() -> &'static Mutex<HashMap<String, Session>> {
    static S: OnceLock<Mutex<HashMap<String, Session>>> = OnceLock::new();
    S.get_or_init(Default::default)
}

/// A device's ANNOUNCE: its stream starts (luneod makes the display it shows).
pub fn start(host: &Host, launch: Launch, cfg: Config) {
    let device = launch.device.clone();
    host.set_running(&device, Some(launch.app));
    host.emit(json!({
        "event": "launch", "device": device, "name": launch.device_name, "app": launch.app,
        "width": cfg.width, "height": cfg.height, "fps": cfg.fps,
    }));
    sessions().lock().unwrap().insert(device, Session { launch, cfg });
}

/// The device's stream ends.
pub fn stop(device: &str) {
    sessions().lock().unwrap().remove(device);
}
