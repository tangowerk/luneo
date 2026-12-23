//! luneo-lock: the lock screen (ext-session-lock-v1).
//!
//! Started by luneod (or by hand). Locks the session, draws one surface per output (also
//! hotplugged ones) and unlocks on a password accepted by PAM (service `luneo`) or a fingerprint
//! match from fprintd, both active at the same time. Prints `locked` once the compositor
//! confirmed the lock and `unlocked` before exiting 0. If this process dies while locked the
//! session stays locked (the compositor's fail-safe); luneod then starts a new instance, which
//! takes over the lock (`misc:allow_session_lock_restore`).
//!
//! With `--polkit` the same binary is luneo's polkit dialog instead (started by luneod per
//! authentication request, request as one JSON line on stdin): a centred dialog on one output
//! that relays the PAM conversation of polkit's helper (see `helper.rs`) and prints `ok` or
//! `cancelled` before exiting 0 or 1.
//!
//! Options: `--theme NAME`, `--override KEY=VALUE` (theme tokens, repeatable), `--cpu` (force
//! the CPU renderer), `--demo` (overlay layer surfaces instead of a session lock, for testing the
//! UI and PAM without locking), `--snapshot DIR` (render GPU and CPU frames as PAM images),
//! `--saver ACTIVITY,CHAOS,DENSITY,FPS,CLOCK` with `--saver-after S` (screensaver after S seconds
//! without input, B-059; GPU only) and `--saver-now` (show it at once: the idle chain locked while
//! the desktop's screensaver was on).

mod cpu;
mod dialog;
mod fprint;
mod helper;
mod pam;
mod view;

use std::collections::HashMap;
use std::io::Write;
use std::os::fd::AsFd;
use std::time::{Duration, Instant};

use calloop::timer::{TimeoutAction, Timer};
use calloop::{EventLoop, LoopHandle};
use luneo_render::saver;
use luneo_render::theme::{self, FONT_FILES, Theme, ThemeName, Token};
use wayland_client::protocol::wl_callback;
use wayland_protocols::ext::idle_notify::v1::client::{ext_idle_notification_v1, ext_idle_notifier_v1};
use luneo_render::{DRM_FORMAT_ARGB8888, ImagePool, NewBuffer, Present, RenderError, Renderer};
use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState},
    delegate_dispatch2, delegate_registry,
    dispatch2::Dispatch2,
    dmabuf::{DmabufFeedback, DmabufHandler, DmabufState},
    output::{OutputHandler, OutputState},
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    seat::{
        Capability, SeatHandler, SeatState,
        keyboard::{KeyEvent, KeyboardHandler, Keysym, Modifiers, RawModifiers},
    },
    session_lock::{SessionLock, SessionLockHandler, SessionLockState, SessionLockSurface, SessionLockSurfaceConfigure},
    shell::{
        WaylandSurface,
        wlr_layer::{Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface, LayerSurfaceConfigure},
    },
    shm::{Shm, ShmHandler, slot::SlotPool},
    reexports::calloop_wayland_source::WaylandSource,
};
use wayland_client::{
    Connection, Proxy, QueueHandle,
    globals::registry_queue_init,
    protocol::{wl_buffer, wl_keyboard, wl_output, wl_seat, wl_shm, wl_surface},
};
use wayland_protocols::wp::{
    fractional_scale::v1::client::{wp_fractional_scale_manager_v1, wp_fractional_scale_v1},
    linux_dmabuf::zv1::client::{zwp_linux_buffer_params_v1, zwp_linux_dmabuf_feedback_v1},
    linux_drm_syncobj::v1::client::{
        wp_linux_drm_syncobj_manager_v1, wp_linux_drm_syncobj_surface_v1, wp_linux_drm_syncobj_timeline_v1,
    },
    viewporter::client::{wp_viewport, wp_viewporter},
};

use crate::view::{Finger, Model};

type Timeline = wp_linux_drm_syncobj_timeline_v1::WpLinuxDrmSyncobjTimelineV1;

/// How long the wrong-password marking stays.
const SHAKE: Duration = Duration::from_millis(700);
/// Fingerprint worker restarts per lock after reader errors (not after misses).
const FPRINT_RESTARTS: u32 = 10;
/// A password check taking longer than this is abandoned (stuck PAM module), so Enter works again.
const PAM_WATCHDOG: Duration = Duration::from_secs(30);

/// Present while a real lock is up (`$XDG_RUNTIME_DIR/luneo-lock.locked`, our pid inside):
/// luneod restarted meanwhile tells a crash (file left) from an unlock (file removed).
fn marker_path() -> Option<std::path::PathBuf> {
    runtime_path("locked")
}

/// `$XDG_RUNTIME_DIR/<runtime_name>`: in a test guest (which shares the user's runtime dir) the
/// files carry the guest's display, so the user's luneod never adopts a guest's lock.
fn runtime_path(ext: &str) -> Option<std::path::PathBuf> {
    let guest = pam::guest().then(|| std::env::var("WAYLAND_DISPLAY").unwrap_or_default());
    std::env::var_os("XDG_RUNTIME_DIR").map(|d| std::path::PathBuf::from(d).join(runtime_name(ext, guest.as_deref())))
}

fn runtime_name(ext: &str, guest: Option<&str>) -> String {
    match guest {
        None => format!("luneo-lock.{ext}"),
        Some(display) => format!("luneo-lock-guest-{display}.{ext}"),
    }
}

/// Fingerprint misses of the current lock (`$XDG_RUNTIME_DIR/luneo-lock.fpmiss`): a locker that
/// crashed and was restarted by luneod must not grant fresh attempts (B-058). Removed on unlock.
fn misses_path() -> Option<std::path::PathBuf> {
    runtime_path("fpmiss")
}

struct Opts {
    theme: Theme,
    saver: Option<SaverOpts>,
    cpu: bool,
    demo: bool,
    polkit: bool,
    snapshot: Option<std::path::PathBuf>,
}

/// A polkit request as luneod sends it.
#[derive(serde::Deserialize, Default, Clone)]
#[serde(default)]
struct PkRequest {
    cookie: String,
    /// User names allowed to authenticate, preferred first.
    users: Vec<String>,
    message: String,
    action: String,
    program: Option<String>,
    /// Output (connector name) to show the dialog on.
    output: Option<String>,
}

/// Polkit dialog state.
struct Pk {
    req: PkRequest,
    user: usize,
    session: Option<helper::Session>,
    /// Current conversation (events of older ones are dropped).
    seq: u64,
    tx: calloop::channel::Sender<(u64, helper::Event)>,
    model: dialog::Model,
    /// Conversations that ended before asking anything, in a row.
    quick_fails: u32,
    asked: bool,
}

fn parse_args() -> Result<Opts, String> {
    let mut theme_name = ThemeName::Ember;
    let mut overrides = Vec::new();
    let mut o = Opts { theme: *theme::theme(theme_name), saver: None, cpu: false, demo: false, polkit: false, snapshot: None };
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--theme" => {
                let v = args.next().ok_or("--theme needs a name")?;
                theme_name = ThemeName::parse(&v).ok_or_else(|| format!("unknown theme {v}"))?;
            }
            "--override" => {
                let v = args.next().ok_or("--override needs KEY=VALUE")?;
                let (k, val) = v.split_once('=').ok_or("--override needs KEY=VALUE")?;
                overrides.push((k.to_string(), Token::parse(val)));
            }
            "--saver" => {
                let v = args.next().ok_or("--saver needs ACTIVITY,CHAOS,DENSITY,FPS,CLOCK")?;
                let n: Vec<u32> = v.split(',').filter_map(|x| x.trim().parse().ok()).collect();
                let [a, c, d, fps, clock] = n[..] else { return Err(format!("bad --saver {v}")) };
                let pct = |x: u32| x.min(100) as f32 / 100.0;
                let s = o.saver.get_or_insert_with(SaverOpts::default);
                s.params = saver::Params { activity: pct(a), chaos: pct(c), density: pct(d) };
                s.fps = fps.clamp(5, 60);
                s.clock = clock != 0;
            }
            "--saver-after" => {
                let v = args.next().ok_or("--saver-after needs seconds")?;
                o.saver.get_or_insert_with(SaverOpts::default).after_s = v.parse().map_err(|_| format!("bad --saver-after {v}"))?;
            }
            "--saver-now" => o.saver.get_or_insert_with(SaverOpts::default).now = true,
            "--cpu" => o.cpu = true,
            "--demo" => o.demo = true,
            "--polkit" => o.polkit = true,
            "--snapshot" => o.snapshot = Some(args.next().ok_or("--snapshot needs a directory")?.into()),
            "-h" | "--help" => {
                println!(
                    "usage: luneo-lock [--theme ember|lunar|glass|wopr] [--override KEY=VALUE]… [--saver A,C,D,FPS,CLOCK] [--saver-after S] [--saver-now] [--cpu] [--demo] [--polkit] [--snapshot DIR]"
                );
                std::process::exit(0);
            }
            _ => return Err(format!("unknown argument {a}")),
        }
    }
    o.theme = *theme::theme(theme_name);
    for (k, v) in overrides {
        // A bad override must not keep the screen from locking: report and go on.
        if let Err(e) = theme::apply_override(&mut o.theme, &k, &v) {
            eprintln!("luneo-lock: {e}");
        }
    }
    Ok(o)
}

/// Where a surface's pixels come from.
enum Shell {
    Lock(SessionLockSurface),
    Layer(LayerSurface),
}

impl Shell {
    fn wl_surface(&self) -> &wl_surface::WlSurface {
        match self {
            Shell::Lock(s) => s.wl_surface(),
            Shell::Layer(l) => l.wl_surface(),
        }
    }
}

struct Surf {
    output: wl_output::WlOutput,
    shell: Shell,
    viewport: Option<wp_viewport::WpViewport>,
    frac: Option<wp_fractional_scale_v1::WpFractionalScaleV1>,
    sync: Option<wp_linux_drm_syncobj_surface_v1::WpLinuxDrmSyncobjSurfaceV1>,
    scale120: Option<u32>,
    logical: (u32, u32),
    configured: bool,
    pool: ImagePool,
    /// Timeline None: implicit-sync fallback (`--demo` in a nested compositor).
    buffers: HashMap<u64, (wl_buffer::WlBuffer, Option<Timeline>)>,
    /// CPU path: shm pool and the buffer on screen.
    shm_pool: Option<SlotPool>,
    shm_buf: Option<smithay_client_toolkit::shm::slot::Buffer>,
    /// Screensaver network of this output and its pacing.
    sim: Option<saver::Saver>,
    frame_pending: bool,
    frame_seen: Instant,
    last_paint: Option<Instant>,
}

impl Drop for Surf {
    fn drop(&mut self) {
        for (b, t) in self.buffers.values() {
            b.destroy();
            if let Some(t) = t {
                t.destroy();
            }
        }
        if let Some(s) = self.sync.take() {
            s.destroy();
        }
        if let Some(v) = self.viewport.take() {
            v.destroy();
        }
        if let Some(f) = self.frac.take() {
            f.destroy();
        }
    }
}

enum Draw {
    Gpu(Box<Renderer>),
    Cpu(Box<cpu::Cpu>),
}

struct App {
    conn: Connection,
    qh: QueueHandle<App>,
    handle: LoopHandle<'static, App>,
    registry_state: RegistryState,
    output_state: OutputState,
    seat_state: SeatState,
    compositor: CompositorState,
    shm: Option<Shm>,
    lock_state: SessionLockState,
    layer_shell: Option<LayerShell>,
    frac_mgr: Option<wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1>,
    viewporter: Option<wp_viewporter::WpViewporter>,
    dmabuf: DmabufState,
    syncobj: Option<wp_linux_drm_syncobj_manager_v1::WpLinuxDrmSyncobjManagerV1>,
    feedback: Option<DmabufFeedback>,
    draw: Option<Draw>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    mods: Modifiers,

    opts: Opts,
    user: String,
    lock: Option<SessionLock>,
    locked: bool,
    surfs: Vec<Surf>,
    model: Model,
    password: pam::Secret,
    fprint_tx: Option<calloop::channel::Sender<fprint::Event>>,
    fprint_restarts: u32,
    /// Fingerprint misses during this lock (kept across worker restarts).
    fprint_misses: u32,
    /// Authenticated before the compositor confirmed the lock: unlock once it does.
    unlock_pending: bool,
    /// Running password check (generation), for the watchdog.
    check_gen: u64,
    shake_timer: Option<calloop::RegistrationToken>,
    pk: Option<Pk>,
    idle_notifier: Option<ext_idle_notifier_v1::ExtIdleNotifierV1>,
    idle_note: Option<ext_idle_notification_v1::ExtIdleNotificationV1>,
    /// Screensaver on (GPU only).
    saver_on: bool,
    saver_timer: Option<calloop::RegistrationToken>,
    exit: Option<i32>,
}

fn main() {
    let opts = match parse_args() {
        Ok(o) => o,
        Err(e) => {
            eprintln!("luneo-lock: {e}");
            std::process::exit(2);
        }
    };
    // No core dumps and no ptrace by other processes of this user: the password is in memory.
    // Demo mode (no lock) stays dumpable so it can be measured (/proc/<pid>/smaps_rollup).
    // The lock screen goes non-dumpable in `run`, once its globals are bound (luneo-wm checks
    // /proc/<pid>/exe then, which a non-dumpable process hides); the polkit dialog at once.
    if !opts.demo && opts.polkit {
        // SAFETY: plain prctl.
        unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) };
    }

    let fake = pam::fake_password().is_some();
    if fake && !opts.polkit {
        eprintln!("luneo-lock: test guest: the password is checked against LUNEO_LOCK_FAKE_PASSWORD, not PAM");
    }
    if !fake && !opts.polkit && opts.snapshot.is_none() && !std::path::Path::new(pam::SERVICE_FILE).exists() {
        eprintln!(
            "luneo-lock: {} is missing; install it with `sudo install -m644 pam/luneo /etc/pam.d/luneo` (refusing to lock without it)",
            pam::SERVICE_FILE
        );
        std::process::exit(2);
    }
    let Some(user) = pam::user_name() else {
        eprintln!("luneo-lock: cannot determine the user name");
        std::process::exit(2);
    };
    match run(opts, user) {
        Ok(code) => std::process::exit(code),
        Err(e) => {
            eprintln!("luneo-lock: {e}");
            std::process::exit(1);
        }
    }
}

fn say(line: &str) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}

fn run(opts: Opts, user: String) -> Result<i32, String> {
    let req = if opts.polkit && opts.snapshot.is_none() && !opts.demo {
        let mut line = String::new();
        std::io::stdin().read_line(&mut line).map_err(|e| format!("request: {e}"))?;
        let r: PkRequest = serde_json::from_str(&line).map_err(|e| format!("request: {e}"))?;
        if r.cookie.is_empty() || r.users.is_empty() {
            return Err("request without cookie or users".into());
        }
        Some(r)
    } else {
        None
    };
    let conn = Connection::connect_to_env().map_err(|e| format!("no Wayland display: {e}"))?;
    let (globals, event_queue) = registry_queue_init::<App>(&conn).map_err(|e| e.to_string())?;
    let qh = event_queue.handle();
    let mut event_loop: EventLoop<App> = EventLoop::try_new().map_err(|e| e.to_string())?;
    let handle = event_loop.handle();
    WaylandSource::new(conn.clone(), event_queue).insert(handle.clone()).map_err(|e| e.to_string())?;

    let (time, date, _) = view::now();
    let demo = opts.demo || opts.polkit;
    let mut app = App {
        conn: conn.clone(),
        qh: qh.clone(),
        handle: handle.clone(),
        registry_state: RegistryState::new(&globals),
        output_state: OutputState::new(&globals, &qh),
        seat_state: SeatState::new(&globals, &qh),
        compositor: CompositorState::bind(&globals, &qh).map_err(|_| "compositor lacks wl_compositor")?,
        shm: Shm::bind(&globals, &qh).ok(),
        lock_state: SessionLockState::new(&globals, &qh),
        layer_shell: if demo && opts.snapshot.is_none() {
            Some(LayerShell::bind(&globals, &qh).map_err(|_| "compositor lacks wlr-layer-shell")?)
        } else {
            None
        },
        frac_mgr: globals.bind(&qh, 1..=1, GlobalData).ok(),
        viewporter: globals.bind(&qh, 1..=1, GlobalData).ok(),
        dmabuf: DmabufState::new(&globals, &qh),
        syncobj: globals.bind(&qh, 1..=1, GlobalData).ok(),
        feedback: None,
        draw: None,
        keyboard: None,
        mods: Modifiers::default(),
        opts,
        user,
        lock: None,
        locked: false,
        surfs: Vec::new(),
        model: Model {
            time,
            date,
            dots: 0,
            checking: false,
            error: None,
            finger: Finger::Unknown,
            battery_low: view::battery_low(),
            shake: false,
        },
        password: pam::Secret::new(),
        fprint_tx: None,
        fprint_restarts: 0,
        fprint_misses: 0,
        unlock_pending: false,
        check_gen: 0,
        shake_timer: None,
        pk: None,
        idle_notifier: globals.bind(&qh, 1..=1, GlobalData).ok(),
        idle_note: None,
        saver_on: false,
        saver_timer: None,
        exit: None,
    };

    if app.opts.polkit {
        let (tx, rx) = calloop::channel::channel::<(u64, helper::Event)>();
        handle
            .insert_source(rx, |ev, _, app: &mut App| {
                if let calloop::channel::Event::Msg((seq, e)) = ev {
                    app.pk_event(seq, e);
                }
            })
            .map_err(|e| e.to_string())?;
        let req = req.unwrap_or_else(|| PkRequest {
            users: vec![app.user.clone(), "root".into()],
            message: "Authentication is needed to run `/usr/bin/true' as the super user".into(),
            action: "org.freedesktop.policykit.exec".into(),
            program: Some("pkexec true".into()),
            cookie: "demo".into(),
            ..Default::default()
        });
        let model = dialog::Model {
            message: req.message.clone(),
            action: req.action.clone(),
            program: req.program.clone(),
            user: req.users[0].clone(),
            users: req.users.len(),
            ..Default::default()
        };
        app.pk = Some(Pk { req, user: 0, session: None, seq: 0, tx, model, quick_fails: 0, asked: false });
    }

    if !app.opts.demo && !app.opts.polkit {
        // The binds are through (luneo-wm's privileged-client check reads /proc/<pid>/exe):
        // non-dumpable from here on, before any password is typed.
        let _ = conn.roundtrip();
        // SAFETY: plain prctl.
        unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) };
    }
    if !app.opts.demo && !app.opts.polkit && app.opts.snapshot.is_none() {
        // Lock first: the compositor blanks the outputs at once; drawing follows.
        let lock = app.lock_state.lock(&qh).map_err(|_| "compositor lacks ext-session-lock-v1")?;
        app.lock = Some(lock);
    }
    app.init_draw(&mut event_loop);

    if let Some(dir) = app.opts.snapshot.clone() {
        return app.snapshot(&dir).map(|_| 0);
    }

    // Outputs known by now (registry roundtrip in init_draw); later ones come via new_output.
    if app.opts.polkit {
        // Output names (to pick the requested one) come with the outputs' info events.
        let t = Instant::now();
        while t.elapsed() < Duration::from_millis(300)
            && app.output_state.outputs().any(|o| app.output_state.info(&o).and_then(|i| i.name).is_none())
        {
            event_loop.dispatch(Some(Duration::from_millis(20)), &mut app).map_err(|e| e.to_string())?;
        }
    }
    let outputs: Vec<_> = app.output_state.outputs().collect();
    for o in outputs {
        app.add_output(o);
    }
    if app.opts.polkit {
        if app.surfs.is_empty() {
            return Err("no output to show the dialog on".into());
        }
        app.pk_start();
    } else {
        if app.opts.demo {
            app.on_locked();
        }
        app.schedule_clock();
        if app.opts.saver.as_ref().is_some_and(|s| s.now) {
            app.saver_show();
        }
    }

    while app.exit.is_none() {
        event_loop.dispatch(None, &mut app).map_err(|e| e.to_string())?;
    }
    Ok(app.exit.unwrap_or(1))
}

impl App {
    /// Vulkan renderer on the compositor's device, else (or with --cpu) the CPU path.
    fn init_draw(&mut self, event_loop: &mut EventLoop<'static, App>) {
        if !self.opts.cpu {
            match self.init_gpu(event_loop) {
                Ok(r) => {
                    self.draw = Some(Draw::Gpu(Box::new(r)));
                    return;
                }
                Err(e) => eprintln!("luneo-lock: GPU renderer unavailable ({e}); drawing on the CPU"),
            }
        }
        if self.opts.snapshot.is_none() && self.shm.is_none() {
            eprintln!("luneo-lock: compositor lacks wl_shm; surfaces stay blank");
        }
        self.draw = Some(Draw::Cpu(Box::new(cpu::Cpu::new(FONT_FILES))));
    }

    fn init_gpu(&mut self, event_loop: &mut EventLoop<'static, App>) -> Result<Renderer, String> {
        let feedback = self.dmabuf.get_default_feedback(&self.qh).is_ok();
        let t = Instant::now();
        while feedback && self.feedback.is_none() && t.elapsed() < Duration::from_secs(2) {
            event_loop.dispatch(Some(Duration::from_millis(50)), self).map_err(|e| e.to_string())?;
        }
        let (dev, mods) = match self.feedback.take() {
            Some(fb) => {
                let dev = fb.main_device();
                let table = fb.format_table();
                let mut mods: Vec<u64> = fb
                    .tranches()
                    .iter()
                    .filter(|t| t.device == dev)
                    .flat_map(|t| t.formats.iter())
                    .filter_map(|&i| table.get(i as usize))
                    .filter(|f| f.format == DRM_FORMAT_ARGB8888)
                    .map(|f| f.modifier)
                    .collect();
                mods.sort_unstable();
                mods.dedup();
                (Some(dev), mods)
            }
            None => (None, Vec::new()),
        };
        let r = Renderer::new(dev, &mods, FONT_FILES)?;
        match r.path().present {
            // The real lock insists on explicit sync for dmabufs; the demo may fall back (nested
            // compositors).
            Present::Dmabuf if self.syncobj.is_none() && self.opts.snapshot.is_none() && !self.opts.demo => {
                return Err("no wp_linux_drm_syncobj_manager_v1".into());
            }
            Present::Shm if self.shm.is_none() && self.opts.snapshot.is_none() => return Err("no wl_shm".into()),
            // shm buffers can't carry syncobj points: they come back by wl_buffer.release.
            Present::Shm => self.syncobj = None,
            Present::Dmabuf => {}
        }
        let sync = match (r.path().present, self.syncobj.is_some()) {
            (Present::Shm, _) => "copy per frame",
            (_, true) => "explicit sync",
            (_, false) => "implicit sync",
        };
        eprintln!("luneo-lock: render path: {}, {sync}", r.path());
        Ok(r)
    }

    fn add_output(&mut self, output: wl_output::WlOutput) {
        if self.surfs.iter().any(|s| s.output == output) {
            return;
        }
        if let Some(pk) = &self.pk {
            // One dialog: on the requested output, else the first one.
            if !self.surfs.is_empty() {
                return;
            }
            let name = self.output_state.info(&output).and_then(|i| i.name);
            let wanted = pk.req.output.as_ref().filter(|w| self.output_state.outputs().any(|o| {
                self.output_state.info(&o).and_then(|i| i.name).as_ref() == Some(*w)
            }));
            if wanted.is_some() && name.as_ref() != wanted {
                return;
            }
        }
        let qh = &self.qh;
        let surface = self.compositor.create_surface(qh);
        let frac = self.frac_mgr.as_ref().map(|m| m.get_fractional_scale(&surface, qh, GlobalData));
        let viewport = self.viewporter.as_ref().map(|v| v.get_viewport(&surface, qh, GlobalData));
        let gpu = matches!(self.draw, Some(Draw::Gpu(_)));
        let sync = if gpu { self.syncobj.as_ref().map(|m| m.get_surface(&surface, qh, GlobalData)) } else { None };
        let shell = if let Some(lock) = &self.lock {
            Shell::Lock(lock.create_lock_surface(surface, &output, qh))
        } else if let Some(ls) = &self.layer_shell {
            let ns = if self.pk.is_some() { "luneo-polkit" } else { "luneo-lock-demo" };
            let l = ls.create_layer_surface(qh, surface, Layer::Overlay, Some(ns), Some(&output));
            l.set_anchor(Anchor::all());
            l.set_exclusive_zone(-1);
            l.set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
            l.commit();
            Shell::Layer(l)
        } else {
            return;
        };
        self.surfs.push(Surf {
            output,
            shell,
            viewport,
            frac,
            sync,
            scale120: None,
            logical: (0, 0),
            configured: false,
            pool: ImagePool::default(),
            buffers: HashMap::new(),
            shm_pool: None,
            shm_buf: None,
            sim: None,
            frame_pending: false,
            frame_seen: Instant::now(),
            last_paint: None,
        });
    }

    fn surf_of(&self, surface: &wl_surface::WlSurface) -> Option<usize> {
        self.surfs.iter().position(|s| s.shell.wl_surface() == surface)
    }

    fn redraw_all(&mut self) {
        for i in 0..self.surfs.len() {
            self.present(i);
        }
    }

    fn present(&mut self, i: usize) {
        let s = &self.surfs[i];
        if !s.configured || s.logical.0 == 0 || s.logical.1 == 0 {
            return;
        }
        let scale120 = s.scale120.unwrap_or(120);
        let scale = scale120 as f64 / 120.0;
        let (lw, lh) = s.logical;
        let (w, h) = ((lw as f64 * scale).round() as u32, (lh as f64 * scale).round() as u32);
        let theme = self.opts.theme;
        let model = self.model.clone();
        let (time, date) = (model.time.clone(), model.date.clone());
        let pk_model = self.pk.as_ref().map(|p| p.model.clone());
        let paint = move |p: &mut dyn view::Paint, lw: f32, lh: f32| match &pk_model {
            Some(m) => dialog::paint(p, &theme, m, lw, lh),
            None => view::paint(p, &theme, &model, lw, lh),
        };
        // Screensaver: step this output's network (a new one for a new size).
        let sim = match (&self.opts.saver, self.saver_on) {
            (Some(o), true) => {
                let s = &mut self.surfs[i];
                let (fw, fh) = (lw as f32, lh as f32);
                if s.sim.as_ref().is_none_or(|x| x.size() != (fw, fh)) {
                    s.sim = Some(saver::Saver::new(&theme, fw, fh, o.params, seed()));
                }
                let dt = s.last_paint.map_or(33.0, |t| t.elapsed().as_secs_f32() * 1000.0);
                s.last_paint = Some(Instant::now());
                let mut sim = s.sim.take().expect("sim");
                sim.step(dt);
                Some((sim, o.clock))
            }
            _ => None,
        };
        match self.draw.as_mut() {
            Some(Draw::Gpu(r)) => {
                {
                    r.set_square(theme.radius == 0.0);
                    let mut c = r.canvas(scale as f32);
                    let (fw, fh) = (w as f32 / scale as f32, h as f32 / scale as f32);
                    match &sim {
                        Some((sim, clock)) => {
                            let col = saver::Colors::of(&theme);
                            sim.draw(&mut c, &col);
                            if *clock {
                                saver::clock(&mut c, fw, fh, &time, &date, &col);
                            }
                        }
                        None => paint(&mut c, fw, fh),
                    }
                }
                if let Some((sim, _)) = sim {
                    self.surfs[i].sim = Some(sim);
                }
                let s = &mut self.surfs[i];
                let frame = match r.try_render(&mut s.pool, w, h) {
                    Ok(f) => f,
                    Err(RenderError::Lost) => {
                        self.gpu_lost();
                        return;
                    }
                    Err(e) => {
                        // Nothing submitted: the next frame, release or redraw tries again.
                        eprintln!("luneo-lock: frame skipped ({e})");
                        s.frame_pending = false;
                        return;
                    }
                };
                let _ = r.take_missing();
                for id in s.pool.take_freed() {
                    if let Some((b, t)) = s.buffers.remove(&id) {
                        b.destroy();
                        if let Some(t) = t {
                            t.destroy();
                        }
                    }
                }
                if let Some(new) = frame.new {
                    let entry = match &new.buf {
                        NewBuffer::Dmabuf { modifier, planes, timeline } => {
                            let Ok(params) = self.dmabuf.create_params(&self.qh) else { return };
                            for (plane, (fd, offset, stride)) in planes.iter().enumerate() {
                                params.add(fd.as_fd(), plane as u32, *offset, *stride, *modifier);
                            }
                            let (buffer, _) = params.create_immed(
                                new.w as i32,
                                new.h as i32,
                                DRM_FORMAT_ARGB8888,
                                zwp_linux_buffer_params_v1::Flags::empty(),
                                &self.qh,
                            );
                            (buffer, self.syncobj.as_ref().map(|m| m.import_timeline(timeline.as_fd(), &self.qh, GlobalData)))
                        }
                        NewBuffer::Shm { fd, stride, size } => {
                            let Some(shm) = &self.shm else { return };
                            let pool = shm.wl_shm().create_pool(fd.as_fd(), *size as i32, &self.qh, GlobalData);
                            let fmt = wl_shm::Format::Argb8888;
                            let buffer = pool.create_buffer(0, new.w as i32, new.h as i32, *stride as i32, fmt, &self.qh, ShmRelease);
                            pool.destroy();
                            (buffer, None)
                        }
                    };
                    s.buffers.insert(frame.id, entry);
                }
                let (buffer, timeline) = &s.buffers[&frame.id];
                let surface = s.shell.wl_surface();
                match &s.viewport {
                    Some(v) => v.set_destination(lw as i32, lh as i32),
                    None => surface.set_buffer_scale(scale.ceil() as i32),
                }
                if self.saver_on {
                    surface.frame(&self.qh, FrameData(surface.clone()));
                    s.frame_pending = true;
                }
                match (&s.sync, timeline) {
                    (Some(sync), Some(timeline)) => {
                        sync.set_acquire_point(timeline, (frame.acquire >> 32) as u32, frame.acquire as u32);
                        sync.set_release_point(timeline, (frame.release >> 32) as u32, frame.release as u32);
                    }
                    // Implicit sync: the frame must be drawn before the commit.
                    _ => {
                        r.wait_drawn(&s.pool, frame.id, frame.acquire, Duration::from_secs(1));
                    }
                }
                surface.attach(Some(buffer), 0, 0);
                surface.damage_buffer(0, 0, w as i32, h as i32);
                surface.commit();
            }
            Some(Draw::Cpu(c)) => {
                let Some(shm) = &self.shm else { return };
                let s = &mut self.surfs[i];
                let stride = w as i32 * 4;
                if s.shm_pool.is_none() {
                    match SlotPool::new((stride * h as i32) as usize * 2, shm) {
                        Ok(p) => s.shm_pool = Some(p),
                        Err(e) => {
                            eprintln!("luneo-lock: shm pool: {e}");
                            return;
                        }
                    }
                }
                let pool = s.shm_pool.as_mut().expect("pool");
                let Ok((buffer, canvas)) = pool.create_buffer(w as i32, h as i32, stride, wl_shm::Format::Xrgb8888) else {
                    return;
                };
                c.paint(w, h, scale as f32, canvas, |p, lw, lh| paint(p, lw, lh));
                let surface = s.shell.wl_surface();
                match &s.viewport {
                    Some(v) => v.set_destination(lw as i32, lh as i32),
                    None => surface.set_buffer_scale(scale.ceil() as i32),
                }
                if buffer.attach_to(surface).is_err() {
                    return;
                }
                surface.damage_buffer(0, 0, w as i32, h as i32);
                surface.commit();
                s.shm_buf = Some(buffer); // the previous one is released with it
            }
            None => {}
        }
    }

    /// The Vulkan device is gone: keep the lock drawn, on the CPU from now on (no screensaver).
    fn gpu_lost(&mut self) {
        eprintln!("luneo-lock: GPU device lost; drawing on the CPU");
        if let Some(t) = self.saver_timer.take() {
            self.handle.remove(t);
        }
        self.saver_on = false;
        for s in &mut self.surfs {
            for (_, (b, t)) in s.buffers.drain() {
                b.destroy();
                if let Some(t) = t {
                    t.destroy();
                }
            }
            // shm buffers carry no timeline points.
            if let Some(sync) = s.sync.take() {
                sync.destroy();
            }
            // The images belong to the lost device: leave them to the process exit.
            std::mem::forget(std::mem::take(&mut s.pool));
            s.sim = None;
            s.frame_pending = false;
        }
        self.draw = Some(Draw::Cpu(Box::new(cpu::Cpu::new(FONT_FILES))));
        self.redraw_all();
    }

    /// Screensaver on (idle on the lock screen, or `--saver-now`); GPU renderer only.
    fn saver_show(&mut self) {
        if self.saver_on || self.opts.saver.is_none() || self.pk.is_some() || !matches!(self.draw, Some(Draw::Gpu(_))) {
            return;
        }
        self.saver_on = true;
        for s in &mut self.surfs {
            s.frame_pending = false;
            s.last_paint = None;
        }
        self.saver_timer_start();
    }

    /// Back to the lock view (input); the networks go (fresh ones next time).
    fn saver_hide(&mut self) {
        if !self.saver_on {
            return;
        }
        self.saver_on = false;
        if let Some(t) = self.saver_timer.take() {
            self.handle.remove(t);
        }
        for s in &mut self.surfs {
            s.sim = None;
        }
        // Fresh time for the clock.
        let (time, date, _) = view::now();
        self.model.time = time;
        self.model.date = date;
        self.redraw_all();
    }

    /// Paces the screensaver: an output paints when the compositor took its previous frame; with
    /// all outputs off (no frame events for a second) the timer stops until the next frame event.
    fn saver_timer_start(&mut self) {
        if self.saver_timer.is_some() {
            return;
        }
        let fps = self.opts.saver.as_ref().map_or(30, |s| s.fps);
        let every = Duration::from_micros(1_000_000 / fps as u64);
        self.saver_timer = self
            .handle
            .insert_source(Timer::from_duration(Duration::ZERO), move |_, _, app: &mut App| {
                if !app.saver_on {
                    app.saver_timer = None;
                    return TimeoutAction::Drop;
                }
                let mut alive = false;
                for i in 0..app.surfs.len() {
                    if !app.surfs[i].frame_pending {
                        app.present(i);
                    }
                    let s = &app.surfs[i];
                    alive |= !s.frame_pending || s.frame_seen.elapsed() < Duration::from_secs(1);
                }
                if !alive {
                    app.saver_timer = None;
                    return TimeoutAction::Drop;
                }
                TimeoutAction::ToDuration(every)
            })
            .ok();
    }

    /// The compositor confirmed the lock (or demo mode started).
    fn on_locked(&mut self) {
        if self.locked {
            return;
        }
        self.locked = true;
        if self.lock.is_some()
            && let Some(p) = marker_path()
        {
            let _ = std::fs::write(p, std::process::id().to_string());
            let earlier = misses_path().and_then(|p| std::fs::read_to_string(p).ok());
            if let Some(n) = earlier.and_then(|t| t.trim().parse::<u32>().ok()) {
                self.fprint_misses = n.min(fprint::MAX_NO_MATCH);
                eprintln!("luneo-lock: continuing a lock with {n} fingerprint misses");
            }
        }
        say("locked");
        if self.unlock_pending {
            self.unlock();
            return;
        }
        self.start_fprint();
    }

    fn start_fprint(&mut self) {
        if pam::guest() {
            // A test guest never claims the user's fingerprint reader.
            return;
        }
        let (tx, rx) = calloop::channel::channel::<fprint::Event>();
        let ok = self
            .handle
            .insert_source(rx, |ev, _, app: &mut App| {
                if let calloop::channel::Event::Msg(e) = ev {
                    app.fprint_event(e);
                }
            })
            .is_ok();
        if ok {
            fprint::start(tx.clone(), self.fprint_misses);
            self.fprint_tx = Some(tx);
        }
    }

    fn fprint_event(&mut self, e: fprint::Event) {
        match e {
            fprint::Event::Ready => self.model.finger = Finger::Ready,
            fprint::Event::NoMatch(n) => {
                self.fprint_misses = n;
                if self.lock.is_some()
                    && let Some(p) = misses_path()
                {
                    let _ = std::fs::write(p, n.to_string());
                }
                self.model.finger = Finger::Note(format!("Not recognised ({n} of {})", fprint::MAX_NO_MATCH))
            }
            fprint::Event::Retry(why) => self.model.finger = Finger::Note(format!("Scan again: {why}")),
            fprint::Event::Match => {
                self.unlock();
                return;
            }
            fprint::Event::Off(why) => {
                let retry = !matches!(
                    why.as_str(),
                    "too many attempts" | "no enrolled fingers" | "no fingerprint reader" | "fprintd not installed"
                );
                if why == "too many attempts"
                    && self.lock.is_some()
                    && let Some(p) = misses_path()
                {
                    self.fprint_misses = fprint::MAX_NO_MATCH;
                    let _ = std::fs::write(p, fprint::MAX_NO_MATCH.to_string());
                }
                self.model.finger = if why == "too many attempts" {
                    Finger::Note("Fingerprint off: too many attempts. Use your password".into())
                } else {
                    Finger::Off
                };
                if retry && self.fprint_restarts < FPRINT_RESTARTS {
                    // Reader errors (e.g. after resume): try again a little later.
                    self.fprint_restarts += 1;
                    let _ = self.handle.insert_source(Timer::from_duration(Duration::from_secs(3)), |_, _, app: &mut App| {
                        if app.exit.is_none() {
                            app.start_fprint();
                        }
                        TimeoutAction::Drop
                    });
                } else if retry {
                    eprintln!("luneo-lock: fingerprint: {why}");
                }
            }
        }
        self.redraw_all();
    }

    fn unlock(&mut self) {
        if self.exit.is_some() {
            return;
        }
        if !self.locked {
            // Unlocking before `locked` would leave the compositor with an abandoned lock.
            self.unlock_pending = true;
            return;
        }
        if let Some(lock) = &self.lock {
            lock.unlock();
        }
        // Surfaces go after the unlock request (protocol order: unlock_and_destroy first).
        self.surfs.clear();
        let _ = self.conn.roundtrip();
        if self.lock.is_some()
            && let Some(p) = marker_path()
        {
            let _ = std::fs::remove_file(p);
            let _ = misses_path().map(std::fs::remove_file);
        }
        say("unlocked");
        self.exit = Some(0);
    }

    fn submit(&mut self) {
        if self.model.checking || self.password.is_empty() {
            return;
        }
        let pw = self.password.take();
        self.model.dots = 0;
        self.model.checking = true;
        self.model.error = None;
        let user = self.user.clone();
        self.check_gen += 1;
        let gen_now = self.check_gen;
        let (tx, rx) = calloop::channel::channel::<pam::Outcome>();
        let r = self.handle.insert_source(rx, move |ev, _, app: &mut App| {
            // A result of an abandoned (watchdog) check is still a valid authentication.
            if let calloop::channel::Event::Msg(o) = ev {
                app.auth_done(o, gen_now);
            }
        });
        let _ = self.handle.insert_source(Timer::from_duration(PAM_WATCHDOG), move |_, _, app: &mut App| {
            if app.model.checking && app.check_gen == gen_now {
                eprintln!("luneo-lock: password check hangs; allowing a new attempt");
                app.model.checking = false;
                app.model.error = Some("The password check did not answer. Try again".into());
                app.redraw_all();
            }
            TimeoutAction::Drop
        });
        if r.is_err() {
            self.model.checking = false;
            return;
        }
        let spawned = std::thread::Builder::new().name("pam".into()).spawn(move || {
            let out = pam::authenticate(&user, &pw);
            drop(pw);
            let _ = tx.send(out);
        });
        if spawned.is_err() {
            self.model.checking = false;
            self.model.error = Some("cannot start the password check".into());
        }
        self.redraw_all();
    }

    fn auth_done(&mut self, o: pam::Outcome, gen_of: u64) {
        if o.ok {
            self.model.checking = false;
            self.unlock();
            return;
        }
        if gen_of != self.check_gen {
            return; // an abandoned check failed: a newer one may be running
        }
        self.model.checking = false;
        self.model.error = Some(if o.messages.is_empty() { "Wrong password".into() } else { o.messages.join(" ") });
        self.shake();
        self.redraw_all();
    }

    fn key(&mut self, e: &KeyEvent) {
        if self.pk.is_some() {
            self.pk_key(e);
            return;
        }
        // A key ends the screensaver; typed characters already count for the password.
        self.saver_hide();
        let before = (self.model.dots, self.model.error.is_some());
        match e.keysym {
            Keysym::Return | Keysym::KP_Enter => {
                self.submit();
                return;
            }
            Keysym::BackSpace if self.mods.ctrl => self.password.clear(),
            Keysym::BackSpace => self.password.pop(),
            Keysym::Escape => {
                self.password.clear();
                self.model.error = None;
            }
            Keysym::u | Keysym::U if self.mods.ctrl => self.password.clear(),
            _ => {
                if self.mods.ctrl || self.mods.alt || self.mods.logo {
                    return;
                }
                if let Some(t) = &e.utf8
                    && !t.chars().any(char::is_control)
                    && !t.is_empty()
                {
                    self.password.push_str(t);
                    if !self.model.checking {
                        self.model.error = None;
                    }
                }
            }
        }
        self.model.dots = self.password.chars();
        if (self.model.dots, self.model.error.is_some()) != before {
            self.redraw_all();
        }
    }

    /// Repaints at the next full minute (clock, battery).
    fn schedule_clock(&mut self) {
        let (_, _, sec) = view::now();
        let wait = Duration::from_secs(60 - sec.min(59) as u64);
        let _ = self.handle.insert_source(Timer::from_duration(wait), |_, _, app: &mut App| {
            let (time, date, _) = view::now();
            app.model.time = time;
            app.model.date = date;
            app.model.battery_low = view::battery_low();
            app.redraw_all();
            app.schedule_clock();
            TimeoutAction::Drop
        });
    }

    /// Writes GPU (if available) and CPU renders of a sample state into `dir`.
    fn snapshot(&mut self, dir: &std::path::Path) -> Result<(), String> {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        let theme = self.opts.theme;
        let name = theme.name.as_str();
        let (lw, lh, scale) = (1280.0_f32, 800.0_f32, 1.25_f32);
        let (w, h) = ((lw * scale) as u32, (lh * scale) as u32);
        let states = [
            ("idle", Model { dots: 0, finger: Finger::Ready, ..self.model.clone() }),
            ("typing", Model { dots: 9, finger: Finger::Ready, battery_low: Some(12), ..self.model.clone() }),
            (
                "error",
                Model {
                    dots: 0,
                    error: Some("The account is locked due to 10 failed logins. (2 minutes left to unlock)".into()),
                    finger: Finger::Ready,
                    ..self.model.clone()
                },
            ),
        ];
        let save = |file: String, px: &[u8]| -> Result<(), String> {
            let mut data = format!("P7\nWIDTH {w}\nHEIGHT {h}\nDEPTH 4\nMAXVAL 255\nTUPLTYPE RGB_ALPHA\nENDHDR\n").into_bytes();
            data.extend_from_slice(px);
            std::fs::write(dir.join(&file), data).map_err(|e| e.to_string())?;
            println!("{}", dir.join(file).display());
            Ok(())
        };
        let pk_states: Vec<(&str, dialog::Model)> = match &self.pk {
            Some(pk) => {
                let base = pk.model.clone();
                vec![
                    ("finger", dialog::Model { info: Some("Place your finger on the fingerprint reader".into()), ..base.clone() }),
                    ("password", dialog::Model { prompt: Some("Password: ".into()), dots: 7, ..base.clone() }),
                    (
                        "error",
                        dialog::Model {
                            prompt: Some("Password: ".into()),
                            error: Some("Wrong password".into()),
                            shake: true,
                            ..base.clone()
                        },
                    ),
                ]
            }
            None => Vec::new(),
        };
        let all: Vec<(String, Box<dyn Fn(&mut dyn view::Paint, f32, f32)>)> = if self.pk.is_some() {
            pk_states
                .into_iter()
                .map(|(l, m)| {
                    let f: Box<dyn Fn(&mut dyn view::Paint, f32, f32)> =
                        Box::new(move |p, lw, lh| dialog::paint(p, &theme, &m, lw, lh));
                    (format!("polkit-{name}-{l}"), f)
                })
                .collect()
        } else {
            states
                .iter()
                .cloned()
                .map(|(l, m)| {
                    let f: Box<dyn Fn(&mut dyn view::Paint, f32, f32)> =
                        Box::new(move |p, lw, lh| view::paint(p, &theme, &m, lw, lh));
                    (format!("lock-{name}-{l}"), f)
                })
                .collect()
        };
        for (label, paint) in &all {
            if let Some(Draw::Gpu(r)) = self.draw.as_mut() {
                {
                    r.set_square(theme.radius == 0.0);
                    let mut c = r.canvas(scale);
                    paint(&mut c, lw, lh);
                }
                let px = r.snapshot(w, h)?;
                save(format!("{label}-gpu.pam"), &px)?;
            }
            let mut cpu = cpu::Cpu::new(FONT_FILES);
            let mut bgrx = vec![0u8; (w * h * 4) as usize];
            cpu.paint(w, h, scale, &mut bgrx, |p, lw, lh| paint(p, lw, lh));
            for px in bgrx.chunks_exact_mut(4) {
                px.swap(0, 2);
            }
            save(format!("{label}-cpu.pam"), &bgrx)?;
        }
        Ok(())
    }

    fn on_scale(&mut self, frac: &wp_fractional_scale_v1::WpFractionalScaleV1, scale120: u32) {
        let Some(i) = self.surfs.iter().position(|s| s.frac.as_ref().map(|f| f.id()) == Some(frac.id())) else { return };
        if self.surfs[i].scale120 == Some(scale120) {
            return;
        }
        self.surfs[i].scale120 = Some(scale120);
        // The scale changes the buffer size: the CPU pool is sized anew.
        self.surfs[i].shm_pool = None;
        self.present(i);
    }

    fn configured(&mut self, i: usize, size: (u32, u32)) {
        let s = &mut self.surfs[i];
        if s.configured && s.logical == size {
            return;
        }
        if s.logical != size {
            s.shm_pool = None;
        }
        s.logical = size;
        s.configured = true;
        self.present(i);
    }
}

/// Retries of a conversation that ends before PAM asked anything (helper or reader trouble).
const PK_QUICK_FAILS: u32 = 2;
/// Longest answer polkit's helper reads in one piece (fgets into 512 bytes incl. the newline).
const PK_MAX_ANSWER: usize = 510;

impl App {
    /// Starts a (new) conversation with polkit's helper for the selected user.
    fn pk_start(&mut self) {
        let Some(pk) = &mut self.pk else { return };
        pk.session = None; // ends the previous conversation
        pk.seq += 1;
        pk.asked = false;
        pk.model.prompt = None;
        pk.model.info = None;
        pk.model.checking = false;
        let user = pk.req.users[pk.user].clone();
        pk.model.user = user.clone();
        // A fake helper only in demo mode (never for real requests).
        let fake = if self.opts.demo { std::env::var("LUNEO_POLKIT_HELPER_SOCKET").ok() } else { None };
        match helper::start(&user, &pk.req.cookie, pk.seq, pk.tx.clone(), fake.as_deref()) {
            Ok(s) => pk.session = Some(s),
            Err(e) => {
                eprintln!("luneo-polkit: {e}");
                pk.model.error = Some(format!("Cannot start the authentication: {e}"));
            }
        }
        self.redraw_all();
    }

    fn pk_event(&mut self, seq: u64, e: helper::Event) {
        let Some(pk) = &mut self.pk else { return };
        if seq != pk.seq || self.exit.is_some() {
            return;
        }
        match e {
            helper::Event::Prompt { text, .. } => {
                pk.asked = true;
                pk.quick_fails = 0;
                pk.model.prompt = Some(text);
                pk.model.info = None;
                pk.model.checking = false;
                if pk.model.queued && !self.password.is_empty() {
                    self.pk_submit();
                    return;
                }
                pk.model.queued = false;
            }
            helper::Event::Info(t) => pk.model.info = Some(t),
            helper::Event::Error(t) => pk.model.error = Some(t),
            helper::Event::Done(true) => {
                self.pk_finish(true);
                return;
            }
            helper::Event::Done(false) => {
                let tried = pk.model.checking;
                pk.model.checking = false;
                if tried {
                    if pk.model.error.is_none() {
                        pk.model.error = Some("Wrong password".into());
                    }
                    self.shake();
                } else if !pk.asked {
                    pk.quick_fails += 1;
                    if pk.quick_fails > PK_QUICK_FAILS {
                        // Don't spin: stay with the message until Esc or Tab.
                        pk.session = None;
                        pk.model.prompt = None;
                        if pk.model.error.is_none() {
                            pk.model.error = Some("Authentication failed. Esc cancels".into());
                        }
                        self.redraw_all();
                        return;
                    }
                }
                self.pk_start();
                return;
            }
        }
        self.redraw_all();
    }

    /// Sends the typed answer to the waiting prompt.
    fn pk_submit(&mut self) {
        let Some(pk) = &mut self.pk else { return };
        let Some(s) = &mut pk.session else { return };
        let r = s.respond(&self.password);
        self.password.clear();
        pk.model.dots = 0;
        pk.model.queued = false;
        pk.model.prompt = None;
        pk.model.error = None;
        match r {
            Ok(()) => pk.model.checking = true,
            Err(e) => {
                eprintln!("luneo-polkit: helper write: {e}");
                pk.model.error = Some("The authentication helper went away".into());
            }
        }
        self.redraw_all();
    }

    fn pk_key(&mut self, e: &KeyEvent) {
        let Some(pk) = &mut self.pk else { return };
        match e.keysym {
            Keysym::Escape => {
                self.pk_finish(false);
                return;
            }
            Keysym::Return | Keysym::KP_Enter => {
                if self.password.is_empty() || pk.model.checking {
                    return;
                }
                if pk.model.prompt.is_some() {
                    self.pk_submit();
                } else {
                    pk.model.queued = true;
                    self.redraw_all();
                }
                return;
            }
            // Not while checking: the helper already has the password (it may still succeed).
            Keysym::Tab | Keysym::ISO_Left_Tab if pk.req.users.len() > 1 && !pk.model.checking => {
                let n = pk.req.users.len();
                pk.user = if self.mods.shift { (pk.user + n - 1) % n } else { (pk.user + 1) % n };
                pk.model.error = None;
                pk.model.queued = false;
                pk.quick_fails = 0;
                self.password.clear();
                pk.model.dots = 0;
                self.pk_start();
                return;
            }
            Keysym::BackSpace if self.mods.ctrl => self.password.clear(),
            Keysym::BackSpace => self.password.pop(),
            Keysym::u | Keysym::U if self.mods.ctrl => self.password.clear(),
            _ => {
                if self.mods.ctrl || self.mods.alt || self.mods.logo || pk.model.checking {
                    return;
                }
                match &e.utf8 {
                    // polkit's helper reads answers with fgets into PAM_MAX_RESP_SIZE (512).
                    Some(t)
                        if !t.is_empty()
                            && !t.chars().any(char::is_control)
                            && self.password.bytes().len() + t.len() <= PK_MAX_ANSWER =>
                    {
                        self.password.push_str(t);
                        pk.model.error = None;
                    }
                    _ => return,
                }
            }
        }
        let Some(pk) = &mut self.pk else { return };
        pk.model.dots = self.password.chars();
        self.redraw_all();
    }

    fn pk_finish(&mut self, ok: bool) {
        if self.exit.is_some() {
            return;
        }
        if let Some(pk) = &mut self.pk {
            pk.session = None;
        }
        self.password.clear();
        self.surfs.clear();
        let _ = self.conn.roundtrip();
        say(if ok { "ok" } else { "cancelled" });
        self.exit = Some(if ok { 0 } else { 1 });
    }

    /// Marks the field as wrong for a moment.
    fn shake(&mut self) {
        if let Some(pk) = &mut self.pk {
            pk.model.shake = true;
        }
        self.model.shake = true;
        if let Some(t) = self.shake_timer.take() {
            self.handle.remove(t);
        }
        self.shake_timer = self
            .handle
            .insert_source(Timer::from_duration(SHAKE), |_, _, app: &mut App| {
                app.shake_timer = None;
                app.model.shake = false;
                if let Some(pk) = &mut app.pk {
                    pk.model.shake = false;
                }
                app.redraw_all();
                TimeoutAction::Drop
            })
            .ok();
    }
}

/// Screensaver on the lock screen (from luneod's `[screensaver]` and idle times).
struct SaverOpts {
    params: saver::Params,
    fps: u32,
    clock: bool,
    /// Seconds without input before it shows (0: only with `--saver-now`).
    after_s: u32,
    now: bool,
}

impl Default for SaverOpts {
    fn default() -> Self {
        SaverOpts { params: saver::Params::default(), fps: 30, clock: true, after_s: 0, now: false }
    }
}

fn seed() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(1, |d| d.as_nanos() as u64)
}

/// User data of the screensaver's idle notification.
struct SaverIdle;

impl Dispatch2<ext_idle_notification_v1::ExtIdleNotificationV1, App> for SaverIdle {
    fn event(
        &self,
        app: &mut App,
        _: &ext_idle_notification_v1::ExtIdleNotificationV1,
        event: ext_idle_notification_v1::Event,
        _: &Connection,
        _: &QueueHandle<App>,
    ) {
        match event {
            ext_idle_notification_v1::Event::Idled => app.saver_show(),
            ext_idle_notification_v1::Event::Resumed => app.saver_hide(),
            _ => {}
        }
    }
}

/// User data of a frame callback: the surface it paces.
struct FrameData(wl_surface::WlSurface);

impl Dispatch2<wl_callback::WlCallback, App> for FrameData {
    fn event(&self, app: &mut App, _: &wl_callback::WlCallback, event: wl_callback::Event, _: &Connection, _: &QueueHandle<App>) {
        if let wl_callback::Event::Done { .. } = event
            && let Some(i) = app.surf_of(&self.0)
        {
            app.surfs[i].frame_pending = false;
            app.surfs[i].frame_seen = Instant::now();
            if app.saver_on {
                app.saver_timer_start();
            }
        }
    }
}

/// User data for the extra protocol objects.
struct GlobalData;

macro_rules! ignore_events {
    ($($t:ty),* $(,)?) => {$(
        impl Dispatch2<$t, App> for GlobalData {
            fn event(&self, _: &mut App, _: &$t, _: <$t as Proxy>::Event, _: &Connection, _: &QueueHandle<App>) {}
        }
    )*};
}

ignore_events!(
    ext_idle_notifier_v1::ExtIdleNotifierV1,
    wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1,
    wp_viewporter::WpViewporter,
    wp_viewport::WpViewport,
    wp_linux_drm_syncobj_manager_v1::WpLinuxDrmSyncobjManagerV1,
    wp_linux_drm_syncobj_surface_v1::WpLinuxDrmSyncobjSurfaceV1,
    wp_linux_drm_syncobj_timeline_v1::WpLinuxDrmSyncobjTimelineV1,
    wayland_client::protocol::wl_shm_pool::WlShmPool,
);

impl Dispatch2<wp_fractional_scale_v1::WpFractionalScaleV1, App> for GlobalData {
    fn event(
        &self,
        app: &mut App,
        frac: &wp_fractional_scale_v1::WpFractionalScaleV1,
        event: wp_fractional_scale_v1::Event,
        _: &Connection,
        _: &QueueHandle<App>,
    ) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event {
            app.on_scale(frac, scale);
        }
    }
}

impl SessionLockHandler for App {
    fn locked(&mut self, _: &Connection, _: &QueueHandle<Self>, _: SessionLock) {
        self.on_locked();
    }

    fn finished(&mut self, _: &Connection, _: &QueueHandle<Self>, _: SessionLock) {
        // Refused (another locker holds the session) or ended by the compositor.
        if self.locked {
            eprintln!("luneo-lock: the compositor ended the lock");
        } else {
            eprintln!("luneo-lock: the compositor refused the lock (another lock screen active?)");
        }
        self.lock = None;
        self.surfs.clear();
        self.exit = Some(3);
    }

    fn configure(&mut self, _: &Connection, _: &QueueHandle<Self>, surface: SessionLockSurface, cfg: SessionLockSurfaceConfigure, _: u32) {
        if let Some(i) = self.surf_of(surface.wl_surface()) {
            self.configured(i, cfg.new_size);
        }
    }
}

impl LayerShellHandler for App {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, layer: &LayerSurface) {
        self.surfs.retain(|s| !matches!(&s.shell, Shell::Layer(l) if l == layer));
        if self.pk.is_some() && self.surfs.is_empty() {
            self.pk_finish(false);
        }
    }

    fn configure(&mut self, _: &Connection, _: &QueueHandle<Self>, layer: &LayerSurface, cfg: LayerSurfaceConfigure, _: u32) {
        if let Some(i) = self.surf_of(layer.wl_surface()) {
            self.configured(i, cfg.new_size);
        }
    }
}

impl KeyboardHandler for App {
    fn enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: &wl_surface::WlSurface, _: u32, _: &[u32], _: &[Keysym]) {}
    fn leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: &wl_surface::WlSurface, _: u32) {}
    fn press_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, mut e: KeyEvent) {
        self.key(&e);
        // The typed text is part of the password: overwrite it before its memory is freed.
        if let Some(t) = e.utf8.take() {
            pam::wipe_string(t);
        }
    }
    // No key repeat: waking a blanked display can stall the compositor so long that a held key
    // would flood the field (Omarchy's lock has the same rule). Ctrl+Backspace / Esc clear.
    fn repeat_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, _: KeyEvent) {}
    fn release_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, _: KeyEvent) {}
    fn update_modifiers(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, m: Modifiers, _: RawModifiers, _: u32) {
        self.mods = m;
    }
}

impl DmabufHandler for App {
    fn dmabuf_state(&mut self) -> &mut DmabufState {
        &mut self.dmabuf
    }
    fn dmabuf_feedback(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        proxy: &zwp_linux_dmabuf_feedback_v1::ZwpLinuxDmabufFeedbackV1,
        feedback: DmabufFeedback,
    ) {
        self.feedback = Some(feedback);
        proxy.destroy();
    }
    fn created(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &zwp_linux_buffer_params_v1::ZwpLinuxBufferParamsV1, _: wl_buffer::WlBuffer) {}
    fn failed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &zwp_linux_buffer_params_v1::ZwpLinuxBufferParamsV1) {
        eprintln!("luneo-lock: dmabuf import failed");
    }
    // Without drm-syncobj (demo in a nested compositor) image reuse follows this event.
    fn released(&mut self, _: &Connection, _: &QueueHandle<Self>, buffer: &wl_buffer::WlBuffer) {
        if self.syncobj.is_some() {
            return;
        }
        self.buffer_released(buffer);
    }
}

/// User data of wl_shm buffers of the GPU renderer: their release frees the image.
struct ShmRelease;

impl Dispatch2<wl_buffer::WlBuffer, App> for ShmRelease {
    fn event(&self, app: &mut App, buffer: &wl_buffer::WlBuffer, event: wl_buffer::Event, _: &Connection, _: &QueueHandle<App>) {
        if let wl_buffer::Event::Release = event {
            app.buffer_released(buffer);
        }
    }
}

impl App {
    /// The compositor let go of `buffer` (implicit sync or wl_shm): its image may be drawn again.
    fn buffer_released(&self, buffer: &wl_buffer::WlBuffer) {
        let Some(Draw::Gpu(r)) = &self.draw else { return };
        for s in &self.surfs {
            if let Some((&id, _)) = s.buffers.iter().find(|(_, (b, _))| b == buffer) {
                r.buffer_released(&s.pool, id);
                return;
            }
        }
    }
}

impl ShmHandler for App {
    fn shm_state(&mut self) -> &mut Shm {
        self.shm.as_mut().expect("shm bound")
    }
}

impl CompositorHandler for App {
    fn scale_factor_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, surface: &wl_surface::WlSurface, factor: i32) {
        if self.frac_mgr.is_none()
            && let Some(i) = self.surf_of(surface)
        {
            self.surfs[i].scale120 = Some(factor as u32 * 120);
            self.surfs[i].shm_pool = None;
            self.present(i);
        }
    }
    fn transform_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: wl_output::Transform) {}
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {}
    fn surface_enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
    fn surface_leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
}

impl OutputHandler for App {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, output: wl_output::WlOutput) {
        // Hotplug while locked: the new output gets its lock surface at once.
        // Only once the renderer is chosen (outputs also arrive while we wait for the dmabuf
        // feedback; run() adds those afterwards).
        if self.exit.is_none() && self.draw.is_some() && (self.lock.is_some() || self.layer_shell.is_some()) {
            self.add_output(output);
        }
    }
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, output: wl_output::WlOutput) {
        self.surfs.retain(|s| s.output != output);
        if self.pk.is_some() && self.surfs.is_empty() {
            // The dialog's output went away: move to another one.
            let outputs: Vec<_> = self.output_state.outputs().filter(|o| *o != output).collect();
            if let Some(pk) = &mut self.pk {
                pk.req.output = None;
            }
            for o in outputs {
                self.add_output(o);
            }
            if self.surfs.is_empty() {
                self.pk_finish(false);
            }
        }
    }
}

impl SeatHandler for App {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat_state
    }
    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
    fn new_capability(&mut self, _: &Connection, qh: &QueueHandle<Self>, seat: wl_seat::WlSeat, cap: Capability) {
        if cap == Capability::Keyboard && self.keyboard.is_none() {
            match self.seat_state.get_keyboard(qh, &seat, None) {
                Ok(k) => self.keyboard = Some(k),
                Err(e) => eprintln!("luneo-lock: keyboard: {e}"),
            }
        }
        if self.idle_note.is_none()
            && self.pk.is_none()
            && let (Some(n), Some(s)) = (&self.idle_notifier, &self.opts.saver)
            && s.after_s > 0
        {
            self.idle_note = Some(n.get_idle_notification(s.after_s.saturating_mul(1000), &seat, qh, SaverIdle));
        }
    }
    fn remove_capability(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat, cap: Capability) {
        if cap == Capability::Keyboard
            && let Some(k) = self.keyboard.take()
        {
            k.release();
        }
    }
    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl ProvidesRegistryState for App {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    registry_handlers![OutputState, SeatState];
}

delegate_registry!(App);
delegate_dispatch2!(App);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guest_files_never_share_the_users_names() {
        assert_eq!(runtime_name("locked", None), "luneo-lock.locked");
        assert_eq!(runtime_name("fpmiss", None), "luneo-lock.fpmiss");
        for ext in ["locked", "fpmiss"] {
            for d in ["wayland-1", "wayland-9", ""] {
                let g = runtime_name(ext, Some(d));
                assert_ne!(g, runtime_name(ext, None));
                assert!(g.starts_with("luneo-lock-guest-"), "{g}");
            }
        }
    }
}
