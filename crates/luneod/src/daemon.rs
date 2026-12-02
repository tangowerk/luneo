//! Daemon state and wiring: config (load, watch, apply), introspection, startup.

use std::path::PathBuf;

use calloop::generic::Generic;
use calloop::signals::{Signal, Signals};
use calloop::{Interest, Mode, PostAction};
use inotify::{Inotify, WatchMask};
use serde_json::{Value as Json, json};

use crate::app::{self, App};
use crate::audio::Audio;
use crate::backlight::Backlight;
use crate::config::{self, Config};
use crate::hypr::Hypr;
use crate::ipc::{self, Ipc};
use crate::journal::{self, Journal};
use crate::{actions, audio, backlight, hypr};

/// Everything besides the Wayland side. Empty (all off) in the OSD demo.
#[derive(Default)]
pub struct Core {
    pub config: Config,
    pub config_path: Option<PathBuf>,
    /// Text of the config that is in effect (to skip reloads of an unchanged file).
    pub config_text: String,
    /// Why the file on disk is not in effect, if it isn't.
    pub config_error: Option<String>,
    pub journal: Journal,
    pub ipc: Option<Ipc>,
    pub hypr: Option<Hypr>,
    pub audio: Option<Audio>,
    pub backlight: Option<Backlight>,
}

/// Makes `cfg` the running config.
pub fn apply_config(app: &mut App, cfg: Config, text: String) {
    if let Ok(t) = cfg.theme() {
        app.set_theme(t);
    }
    app.linger = std::time::Duration::from_millis(cfg.osd.timeout_ms as u64);
    app.core.config = cfg;
    app.core.config_text = text;
    app.core.config_error = None;
    let c = json!(app.core.config);
    ipc::broadcast(app, "config", c);
}

/// Re-reads the config file. Ok(true): applied; Ok(false): unchanged; Err: kept the old one.
pub fn reload_config(app: &mut App) -> Result<bool, String> {
    let path = app.core.config_path.clone().unwrap_or_else(config::path);
    let res = config::read(&path).and_then(|text| {
        if text == app.core.config_text && app.core.config_error.is_none() {
            return Ok(None);
        }
        Config::parse(&text).map(|c| Some((c, text)))
    });
    match res {
        Ok(None) => Ok(false),
        Ok(Some((cfg, text))) => {
            apply_config(app, cfg, text);
            eprintln!("luneod: config reloaded");
            Ok(true)
        }
        Err(e) => {
            let msg = format!("{}: {e}", path.display());
            eprintln!("luneod: config not applied, keeping the previous one: {msg}");
            app.core.config_error = Some(msg.clone());
            ipc::broadcast(app, "config.error", json!({ "error": msg }));
            Err(msg)
        }
    }
}

/// Watches the config directory (editors replace files, so the directory, not the file).
fn watch_config(app: &mut App) -> Result<(), String> {
    let path = app.core.config_path.clone().unwrap_or_else(config::path);
    let dir = path.parent().ok_or("config path has no directory")?.to_path_buf();
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let name = path.file_name().map(|n| n.to_os_string());
    let ino = Inotify::init().map_err(|e| format!("inotify: {e}"))?;
    ino.watches()
        .add(&dir, WatchMask::CLOSE_WRITE | WatchMask::MOVED_TO | WatchMask::DELETE | WatchMask::CREATE)
        .map_err(|e| format!("inotify {}: {e}", dir.display()))?;
    let mut buf = vec![0u8; 4096];
    app.handle()
        .insert_source(Generic::new(ino, Interest::READ, Mode::Level), move |_, ino, app: &mut App| {
            // SAFETY: reading events does not move or close the fd calloop watches.
            let ino = unsafe { ino.get_mut() };
            let mut hit = false;
            while let Ok(events) = ino.read_events(&mut buf) {
                let mut any = false;
                for e in events {
                    any = true;
                    hit |= e.name.map(|n| n.to_os_string()) == name;
                }
                if !any {
                    break;
                }
            }
            if hit {
                let _ = reload_config(app);
            }
            Ok(PostAction::Continue)
        })
        .map_err(|e| e.to_string())?;
    Ok(())
}

pub fn introspect(app: &App) -> Json {
    let c = &app.core;
    json!({
        "version": env!("CARGO_PKG_VERSION"),
        "pid": std::process::id(),
        "config": {
            "path": c.config_path.clone().unwrap_or_else(config::path),
            "effective": c.config,
            "error": c.config_error,
        },
        "surfaces": [{
            "name": "osd",
            "visible": app.osd_visible(),
            "output": app.osd_output(),
            "state": app.osd_state.map(|s| json!({ "kind": format!("{:?}", s.kind).to_lowercase(), "value": s.value, "muted": s.muted })),
        }],
        "theme": app.theme.name.as_str(),
        "hyprland": c.hypr.as_ref().map(|h| json!({ "connected": h.connected, "model": h.model })),
        "audio": c.audio.as_ref().map(|a| a.state()),
        "brightness": c.backlight.as_ref().map(|b| b.state()),
        "journal": { "entries": c.journal.len(), "undo": c.journal.last().map(|e| &e.inverse) },
        "actions": actions::list(),
    })
}

/// luneod main: everything on one calloop loop.
pub fn run() -> Result<(), String> {
    let path = config::path();
    let text = config::read(&path)?;
    let (cfg, text, error) = match Config::parse(&text) {
        Ok(c) => (c, text, None),
        Err(e) => {
            let msg = format!("{}: {e}", path.display());
            eprintln!("luneod: config invalid, using defaults: {msg}");
            (Config::default(), String::new(), Some(msg))
        }
    };
    let theme = cfg.theme()?;
    let (mut app, mut event_loop) = app::connect(theme)?;
    app.core.config_path = Some(path);
    apply_config(&mut app, cfg, text);
    app.core.config_error = error;
    app.core.journal = Journal::open(journal::default_path()).unwrap_or_else(|e| {
        eprintln!("luneod: journal: {e}; undo history is not kept");
        Journal::default()
    });

    let sock = ipc::bind(&mut app)?;
    if let Err(e) = watch_config(&mut app) {
        eprintln!("luneod: config not watched: {e}");
    }
    hypr::start(&mut app);
    audio::start(&mut app);
    backlight::start(&mut app);

    let signals = Signals::new(&[Signal::SIGTERM, Signal::SIGINT, Signal::SIGUSR1]).map_err(|e| e.to_string())?;
    app.handle()
        .insert_source(signals, |ev, _, app: &mut App| match ev.signal() {
            Signal::SIGUSR1 => println!("{}", app.metrics_json()),
            _ => app.exit = true,
        })
        .map_err(|e| e.to_string())?;

    eprintln!("luneod: listening on {}", sock.display());
    while !app.exit {
        event_loop.dispatch(None, &mut app).map_err(|e| e.to_string())?;
    }
    eprintln!("luneod: exiting");
    Ok(())
}
