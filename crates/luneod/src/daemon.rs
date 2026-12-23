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
use crate::ipc::{self, Ipc};
use crate::items::Items;
use crate::journal::{self, Journal};
use crate::psi::Psi;
use crate::sysbus::Sysbus;
use crate::{actions, audio, backlight, psi, status, sysbus, ui};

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
    /// luneo-wm (B-133): luneod's side of luneo_wm_v1.
    pub wm: crate::wmc::State,
    pub audio: Option<Audio>,
    pub backlight: Option<Backlight>,
    pub items: Items,
    pub sysbus: Option<Sysbus>,
    pub psi: Option<Psi>,
    pub builtin: status::Builtin,
    pub ai: crate::ai::Ai,
    pub notify: Option<crate::notify::Notify>,
    pub lock: crate::lock::Lock,
    pub idle: crate::idle::Idle,
    pub outpower: crate::outpower::State,
    pub polkit: Option<crate::polkit::Polkit>,
    pub bluetooth: Option<crate::bluetooth::Bluetooth>,
    pub network: Option<crate::network::Network>,
    /// Tailscale on/off (local API).
    pub tailscale: crate::tailscale::State,
    pub media: Option<crate::media::Media>,
    /// Visualizer in the panel's player line.
    pub viz: crate::viz::State,
    pub system: crate::system::State,
    pub apptheme: crate::apptheme::State,
    /// W8: what the last start took over from `[hypr]` into luneo-wm's sections.
    pub wmconf: crate::wmmigrate::State,
    /// Lid state (M12f).
    /// The lid on luneo-wm (b-06).
    pub lid: crate::lid::State,
    /// Claude Code sessions (M11d).
    pub agents: crate::agents::State,
    /// Power profile per power source (B-052).
    pub power: crate::power::State,
    /// Game mode (W10b).
    pub games: crate::games::State,
    pub guide: crate::guide::State,
    /// Background apps with a tray icon.
    pub tray: crate::tray::State,
    /// Crash watch (B-051).
    pub crash: crate::crash::State,
    /// Wired network health (adapter reset).
    pub wired: crate::wired::State,
    /// Removable drives (B-045).
    pub drives: crate::drives::State,
    pub quit: crate::quit::State,
    /// Battery charge limit (B-025).
    pub charge: crate::charge::State,
    /// Fingerprints (B-025).
    pub fingerprint: crate::fingerprint::State,
    /// Dictation (B-061).
    pub dictate: crate::dictate::State,
    /// Curated state and its events (state/1, luneodeck H001).
    pub state: crate::state::Sync,
    /// A voice message being recorded in a chat.
    /// WhatsApp (B-116).
    pub whatsapp: crate::whatsapp::State,
    pub optional: crate::optional::State,
    /// Moonlight host (B-183).
    pub stream: crate::stream::State,
    /// Control from the phone through the own chat (M17c).
    pub chatctl: crate::chatctl::Ctl,
    /// System updates (B-124).
    pub updates: crate::updates::State,
    /// Printers through CUPS (B-125).
    pub printers: crate::printers::State,
}

/// Makes `cfg` the running config.
pub fn apply_config(app: &mut App, cfg: Config, text: String) {
    if let Ok(t) = cfg.theme() {
        app.theme_id = cfg.theme.name.clone();
        app.set_theme(t);
    }
    app.linger = std::time::Duration::from_millis(cfg.osd.timeout_ms as u64);
    if app.images.theme_override != cfg.theme.icon_theme {
        app.images.theme_override = cfg.theme.icon_theme.clone();
        app.refresh_icon_theme();
    }
    crate::spawn::set_terminal(&cfg.desktop.terminal);
    let old = std::mem::replace(&mut app.core.config, cfg);
    crate::wmc::config_changed(app);
    let (a, b) = (&old.desktop, &app.core.config.desktop);
    if (&a.pip_corner, a.pip_width) != (&b.pip_corner, b.pip_width) {
        crate::pip::forget(app);
    }
    if old.desktop.browser_apps != app.core.config.desktop.browser_apps {
        crate::browser::tell_active(app);
    }
    if old.desktop.warm_browser != app.core.config.desktop.warm_browser {
        crate::browser::warm::config_changed(app);
    }
    if old.desktop.fast_links != app.core.config.desktop.fast_links {
        crate::browser::links::sync(app);
    }
    if old.agents.preview != app.core.config.agents.preview {
        crate::pip::test_sync(app);
    }
    if old.whatsapp.enabled != app.core.config.whatsapp.enabled {
        crate::whatsapp::sync(app);
    }
    if old.app != app.core.config.app || old.beam.is_empty() != app.core.config.beam.is_empty() {
        crate::optional::sync(app);
    }
    if old.stream.enabled != app.core.config.stream.enabled {
        crate::stream::sync(app);
    }
    {
        let (a, b) = (&old.dictation, &app.core.config.dictation);
        if (a.enabled, a.warm, &a.endpoint, &a.model) != (b.enabled, b.warm, &b.endpoint, &b.model) {
            crate::dictate::warm(app);
        }
    }
    if old.theme.name != app.core.config.theme.name {
        watch_theme(app);
    }
    let p = (&old.panel, &app.core.config.panel);
    if (p.0.psi_cpu_pct != p.1.psi_cpu_pct || p.0.psi_memory_pct != p.1.psi_memory_pct)
        && app.core.psi.is_some() {
            psi::start(app);
        }
    if old.notify.enabled != app.core.config.notify.enabled && app.core.ipc.is_some() {
        if app.core.config.notify.enabled { crate::notify::start(app) } else { crate::notify::stop(app) }
    }
    if old.notify.dnd != app.core.config.notify.dnd && app.core.ipc.is_some() {
        app.items_changed(None);
        crate::state::touch(app);
    }
    if old.polkit != app.core.config.polkit && app.core.ipc.is_some() {
        if app.core.config.polkit.enabled { crate::polkit::start(app) } else { crate::polkit::stop(app) }
    }
    if old.idle != app.core.config.idle && app.core.ipc.is_some() {
        crate::lock::config_changed(app);
        crate::idle::config_changed(app);
    }
    if old.panel != app.core.config.panel {

        status::sys_changed(app);
    }
    if old.display != app.core.config.display && app.core.ipc.is_some() {
        crate::system::nightlight_sync(app);
    }
    crate::background::sync(app);
    crate::corners::sync(app);
    crate::frame::sync(app);
    if app.core.ipc.is_some() {
        crate::apptheme::sync(app);
        crate::browser::theme::sync(app);
    }
    let hypr_changed = old.hypr != app.core.config.hypr || old.bind != app.core.config.bind;
    if old.panel.visualizer != app.core.config.panel.visualizer {
        crate::viz::sync(app);
    }
    if old.power != app.core.config.power {
        crate::power::config_changed(app);
    }
    if old.games != app.core.config.games {
        crate::games::config_changed(app);
    }
    app.core.config_text = text;
    let focus_changed = old.focus.gray != app.core.config.focus.gray
        || old.focus.dark != app.core.config.focus.dark
        || old.theme.name != app.core.config.theme.name;
    if (hypr_changed || focus_changed) && app.core.ipc.is_some() {
        crate::setup_keys::config_changed(app);
        crate::setup::lists_config_changed(app);
    }
    if old.ai != app.core.config.ai {
        crate::ai::claude::ensure_spare(app);
    }
    app.core.config_error = None;
    let c = json!(app.core.config);
    ipc::broadcast(app, "config", c);
    // A shown Setup (panel or luneo app) reads its values from the config: a change from
    // elsewhere (`luneo set`, MCP, an edited file) shows at once. Unchanged frames are skipped.
    if app.core.ipc.is_some() {
        crate::card::refresh(app);
    }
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
        // No CREATE: a file created by an editor is still empty then; CLOSE_WRITE / MOVED_TO follow with the content.
        .add(&dir, WatchMask::CLOSE_WRITE | WatchMask::MOVED_TO | WatchMask::DELETE)
        .map_err(|e| format!("inotify {}: {e}", dir.display()))?;
    THEME_WATCH.with(|t| t.borrow_mut().watches = Some(ino.watches()));
    watch_theme(app);
    let mut buf = vec![0u8; 4096];
    app.handle()
        .insert_source(Generic::new(ino, Interest::READ, Mode::Level), move |_, ino, app: &mut App| {
            // SAFETY: reading events does not move or close the fd calloop watches.
            let ino = unsafe { ino.get_mut() };
            let (mut hit, mut theme) = (false, false);
            let theme_wd = THEME_WATCH.with(|t| t.borrow().wd.clone());
            while let Ok(events) = ino.read_events(&mut buf) {
                let mut any = false;
                for e in events {
                    any = true;
                    if Some(&e.wd) == theme_wd.as_ref() {
                        theme |= e.name.is_some_and(|n| n == "theme.toml");
                    } else {
                        hit |= e.name.map(|n| n.to_os_string()) == name;
                    }
                }
                if !any {
                    break;
                }
            }
            if hit {
                let _ = reload_config(app);
            }
            if theme && !hit {
                theme_file_changed(app);
            }
            Ok(PostAction::Continue)
        })
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// The folder of the active user theme, watched for theme.toml edits (B-026).
#[derive(Default)]
struct ThemeWatch {
    watches: Option<inotify::Watches>,
    wd: Option<inotify::WatchDescriptor>,
    dir: Option<std::path::PathBuf>,
}

thread_local! {
    static THEME_WATCH: std::cell::RefCell<ThemeWatch> = Default::default();
}

/// Points the theme watch at the active theme's folder under ~/.config/luneo/themes (if any).
fn watch_theme(app: &App) {
    let dir = crate::themes::roots().into_iter().next().map(|r| r.join(&app.core.config.theme.name)).filter(|d| d.is_dir());
    THEME_WATCH.with(|t| {
        let mut t = t.borrow_mut();
        if t.dir == dir {
            return;
        }
        let Some(mut w) = t.watches.clone() else { return };
        if let Some(wd) = t.wd.take() {
            let _ = w.remove(wd);
        }
        t.wd = dir.as_ref().and_then(|d| w.add(d, WatchMask::CLOSE_WRITE | WatchMask::MOVED_TO | WatchMask::CREATE).ok());
        t.dir = dir;
    });
}

/// The active theme's theme.toml changed: apply it again (UI, apps, background).
fn theme_file_changed(app: &mut App) {
    if let Err(e) = crate::themes::load(&app.core.config.theme.name).and_then(|d| d.build()) {
        eprintln!("luneod: theme.toml not applied: {e}");
        return;
    }
    eprintln!("luneod: theme {} changed, applying", app.core.config.theme.name);
    let (cfg, text) = (app.core.config.clone(), app.core.config_text.clone());
    apply_config(app, cfg, text);
}

pub fn introspect(app: &App) -> Json {
    let c = &app.core;
    let mut v = json!({
        "version": env!("CARGO_PKG_VERSION"),
        "pid": std::process::id(),
        "config": {
            "path": c.config_path.clone().unwrap_or_else(config::path),
            "effective": c.config,
            "error": c.config_error,
            "dead": config::dead_keys(&c.config_text).into_iter().map(|(k, why)| json!({ "key": k, "why": why })).collect::<Vec<_>>(),
        },
        "surfaces": [{
            "name": "osd",
            "visible": app.osd_visible(),
            "output": app.osd_output(),
            "state": app.osd_state.map(|s| json!({ "kind": format!("{:?}", s.kind).to_lowercase(), "value": s.value, "muted": s.muted })),
        }],
        "ui": ui::state(app),
        "agents": crate::agents::state(app),
        "power": crate::power::state(app),
        "games": crate::games::state(app),
        "crash": crate::crash::state(app),
        "wired": crate::wired::state(app),
        "charge": crate::charge::state(app),
        "fingerprint": crate::fingerprint::state(app),
        "drives": crate::drives::state(app),
        "corners": crate::corners::state(app),
        "focus": crate::focusfx::state(app),
        "music": crate::music::state(app),
        "items": c.items.all(),
        "system": c.sysbus.as_ref().map(|s| &s.state),
        "load_triggers": c.psi.is_some(),
        "theme": app.theme.name.as_str(),
        "images": app.images_state(),
        "background": crate::background::state(app),
        "clipboard": crate::clipboard::state(app),
        "capture": crate::capture::state(app),
        "audio": c.audio.as_ref().map(|a| a.state()),
        "brightness": c.backlight.as_ref().map(|b| b.state()),
        "journal": { "entries": c.journal.len(), "undo": c.journal.last().map(|e| &e.inverse) },
        "ai": crate::ai::state(app),
        "notify": crate::notify::state(app),
        "lock": crate::lock::state(app),
        "idle": crate::idle::state(app),
        "polkit": crate::polkit::state(app),
        "bluetooth": crate::bluetooth::state(app),
        "network": crate::network::state(app),
        "tailscale": crate::tailscale::state(app),
        "media": crate::media::state(app),
        "display": crate::system::state(app),
        "apptheme": crate::apptheme::state(app),
        "setup": crate::setup::state(app),
        "actions": actions::list(),
    });
    v["digest"] = crate::notify::digest::state(app);
    v["notes"] = crate::appinfo::notes::state(app);
    v["frame"] = crate::frame::state(app);
    v["tray"] = crate::tray::state(app);
    v["pip"] = crate::pip::state(app);
    v["file_chooser"] = crate::filechooser::state(app);
    v["wm"] = crate::wmc::state(app);
    v["lid"] = crate::lid::state(app);
    v["wm"]["outputs"] = crate::wmout::state(app);
    // The modifiers held on the person's keyboard (v23 mods_held; bind's mods: 1 shift, 4 ctrl, 8 alt, 64 super).
    v["wm"]["mods"] = serde_json::json!(app.core.wm.mods);
    v["wmconf"] = app.core.wmconf.json();
    v["files"] = crate::files::state(app);
    v["state_events"] = crate::state::introspect(app);
    v["viz"] = crate::viz::state(app);
    v["render"] = app.render_path().into();
    v["dictation"] = crate::dictate::state_json(app);
    v["whatsapp"] = crate::whatsapp::state(app);
    v["stream"] = crate::stream::state(app);
    v["updates"] = crate::updates::state(app);
    v["printers"] = crate::printers::state(app);
    v
}

/// luneod main: everything on one calloop loop.
pub fn run() -> Result<(), String> {
    // Large buffers (decoded images, ~20 MB per wallpaper) always get their own mapping and go
    // back to the system when freed. glibc would otherwise raise the threshold after the first
    // such free and keep later ones in a thread arena that malloc_trim can't shrink.
    // SAFETY: plain allocator tuning before any allocation-heavy work.
    unsafe { libc::mallopt(libc::M_MMAP_THRESHOLD, 1 << 20) };
    // First: blocks the signals in this thread, so every thread started later (Vulkan,
    // PipeWire) inherits the mask and the signals reach the loop instead of killing us.
    let signals = Signals::new(&[Signal::SIGTERM, Signal::SIGINT, Signal::SIGUSR1]).map_err(|e| e.to_string())?;
    let path = config::path();
    // W8: [hypr] → luneo-wm's own sections, before the file is read for good.
    let wmconf = crate::wmmigrate::run(&path);
    crate::optional::migrate(&path);
    // R1: [island] → [workspace].
    crate::wsmigrate::run(&path);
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
    app.core.wmconf = wmconf;
    apply_config(&mut app, cfg, text);
    app.core.config_error = error;
    app.core.journal = Journal::open(journal::default_path()).unwrap_or_else(|e| {
        eprintln!("luneod: journal: {e}; undo history is not kept");
        Journal::default()
    });

    let sock = ipc::bind(&mut app)?;
    crate::wmc::start(&mut app)?;
    crate::lid::start_test(&mut app);
    crate::capture::portal::start(&mut app);
    crate::apptheme::sync(&mut app);
    crate::browser::setup(&mut app);
    crate::browser::warm::start(&mut app);
    crate::wmfds::start(&mut app);
    crate::browser::links::sync(&mut app);
    crate::a11y::enable_bridge(&mut app);
    if let Err(e) = watch_config(&mut app) {
        eprintln!("luneod: config not watched: {e}");
    }
    crate::agents::start(&mut app);
    crate::crash::start(&mut app);
    crate::tray::start(&mut app);
    crate::setup_system::welcome(&mut app);
    crate::updates::start(&mut app);
    crate::drives::start(&mut app);
    audio::start(&mut app);
    backlight::start(&mut app);
    sysbus::start(&mut app);
    crate::power::sync(&mut app);
    psi::start(&mut app);
    crate::notify::start(&mut app);
    crate::lock::start(&mut app);
    crate::idle::start(&mut app);
    crate::polkit::start(&mut app);
    crate::bluetooth::start(&mut app);
    crate::network::start(&mut app);
    crate::wired::check(&mut app);
    crate::music::restore(&mut app);
    crate::media::start(&mut app);
    crate::system::start(&mut app);
    crate::dictate::warm(&mut app);
    crate::whatsapp::start(&mut app);
    crate::optional::start(&mut app);
    crate::stream::start(&mut app);
    crate::capture::agent::clean();
    crate::capture::convert::sweep();
    private_cache();
    crate::ai::claude::ensure_spare(&mut app);
    crate::capture::testmon::clean(&mut app);
    status::sys_changed(&mut app);

    app.handle()
        .insert_source(signals, |ev, _, app: &mut App| match ev.signal() {
            Signal::SIGUSR1 => println!("{}", app.metrics_json()),
            _ => {
                crate::updates::exiting();
                app.exit = true;
            }
        })
        .map_err(|e| e.to_string())?;

    eprintln!("luneod: listening on {}", sock.display());
    while !app.exit {
        event_loop.dispatch(None, &mut app).map_err(|e| e.to_string())?;
    }
    crate::updates::exiting();
    crate::capture::convert::shutdown(&mut app);
    eprintln!("luneod: exiting");
    Ok(())
}

/// luneo's cache (voice recordings, chat media, covers) is the user's alone: 0700.
fn private_cache() {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    let base = std::env::var_os("XDG_CACHE_HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".cache"));
    let dir = base.join("luneo");
    let _ = std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir);
    let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
}
