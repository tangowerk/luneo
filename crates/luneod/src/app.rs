//! Wayland side of luneod: globals, the shared renderer, input, and the surface lifecycle.
//!
//! Every surface is a layer surface with a [`Role`], presenting the renderer's dmabufs with
//! explicit sync. A hidden surface keeps its layer surface and images (null buffer attached:
//! unmapped, no commits while idle) and is torn down only after [`FREE_AFTER`] without use.
//! What a role paints and when lives in `osd` (here) and `ui` (panel, toast, marker, corners).

use std::collections::HashMap;
use std::os::fd::AsFd;
use std::time::{Duration, Instant};

use calloop::{LoopHandle, RegistrationToken};
use luneo_render::{Canvas, DRM_FORMAT_ARGB8888, ImagePool, NewBuffer, Renderer};
use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState, Region},
    delegate_dispatch2, delegate_registry,
    dispatch2::Dispatch2,
    dmabuf::{DmabufFeedback, DmabufHandler, DmabufState},
    output::{OutputHandler, OutputState},
    reexports::calloop::{
        EventLoop,
        timer::{TimeoutAction, Timer},
    },
    reexports::calloop_wayland_source::WaylandSource,
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    seat::{
        Capability, SeatHandler, SeatState,
        keyboard::{KeyEvent, KeyboardHandler, Keysym, Modifiers, RawModifiers},
        pointer::{PointerEvent, PointerEventKind, PointerHandler, cursor_shape::CursorShapeManager},
    },
    shell::{
        WaylandSurface,
        wlr_layer::{Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface, LayerSurfaceConfigure},
        xdg::{
            XdgShell,
            window::{Window, WindowConfigure, WindowDecorations, WindowHandler},
        },
    },
};
use wayland_client::{
    Connection, Proxy, QueueHandle,
    globals::registry_queue_init,
    protocol::{wl_buffer, wl_keyboard, wl_output, wl_pointer, wl_seat, wl_surface},
};
use wayland_protocols::wp::{
    cursor_shape::v1::client::wp_cursor_shape_device_v1::{self, WpCursorShapeDeviceV1},
    fractional_scale::v1::client::{wp_fractional_scale_manager_v1, wp_fractional_scale_v1},
    linux_dmabuf::zv1::client::{zwp_linux_buffer_params_v1, zwp_linux_dmabuf_feedback_v1},
    linux_drm_syncobj::v1::client::{
        wp_linux_drm_syncobj_manager_v1, wp_linux_drm_syncobj_surface_v1, wp_linux_drm_syncobj_timeline_v1,
    },
    viewporter::client::{wp_viewport, wp_viewporter},
};
use wayland_protocols::ext::idle_notify::v1::client::{ext_idle_notification_v1, ext_idle_notifier_v1};

use crate::daemon::Core;
use crate::osd::{self, OsdState, Phase};
use crate::panel::Hits;
use crate::theme::{FONT_FILES, Theme};
use crate::ui::{self, Ui};

/// A hidden surface gives its images and layer surface back after this long.
pub const FREE_AFTER: Duration = Duration::from_secs(60);
/// Longest wait for the preferred scale before drawing at the last known one.
const SCALE_WAIT: Duration = Duration::from_millis(50);

type Timeline = wp_linux_drm_syncobj_timeline_v1::WpLinuxDrmSyncobjTimelineV1;

/// What a surface is for.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub enum Role {
    Osd,
    /// Full-output surface under the card: dims the desktop, a click on it closes the card.
    Catcher,
    Toast,
    /// The panel card (search, dashboard, modes) on the focused monitor (M11a).
    Card,
    /// Desktop background of an output.
    Background(String),
    /// Capture selection overlay of an output (M8e).
    Capture(String),
    /// Countdown pill of a delayed capture.
    CapturePill,
    /// Pill naming the agents with desktop control, one per output (M8f).
    AgentPill(String),
    /// Short ring at an agent's click.
    AgentRing,
    /// The agent's name beside the pointer while it works (show_pointer).
    AgentTag,
    /// Recording pill (time, pause, stop) on an output (M8g).
    RecPill(String),
    /// Webcam placeholder box of a paused recording (M8i).
    CamBubble(String),
    /// Preview window of an agent's test monitor (M9d): an xdg toplevel, not a layer surface.
    Preview(String),
    /// Picture-in-picture of an agent's test monitor (crate::pip; a layer surface, not an app).
    Pip(String),
    /// Picture-in-picture of an app (window id; crate::pip).
    AppPip(u32),
    /// Where a dragged PiP would go, over an output.
    PipDrop(String),
    /// "Keep this display setting?" dialog on an output (M12c).
    Keep(String),
    /// Bluetooth pairing dialog on an output (M11c).
    BtPrompt(String),
    /// The approval popup on an output (B-215).
    Approve(String),
    /// A browser app's address popup on an output (Ctrl+L / Ctrl+T, crate::browser::addr).
    BrowserAddr(String),
    /// The transparent surface under it: a click beside the popup closes it.
    AddrCatcher(String),
    /// The clipboard card's editor on an output (B-218, crate::clipedit).
    ClipEdit(String),
    /// Hot corner of an output (B-098): 0 top-left, 1 top-right, 2 bottom-left, 3 bottom-right.
    Corner(String, u8),
    /// Screensaver of an output (B-059).
    Saver(String),
    /// A surface luneo-wm places in the world (W3, crate::worldsurf).
    World(String),
    /// luneo's file chooser on an output, over the asking window (B-173, crate::filechooser).
    FileChooser(String),
    /// A note being written, on an output (crate::appinfo::note).
    NoteEdit(String),
    /// The frame's app list on the left of an output (B-199, crate::frame).
    FrameList(String),
    /// A luneo app (B-199 2b, crate::pages): one panel page (Setup, Audio …) as an xdg toplevel.
    Page(String),
    /// A dual view's ratio at its divider while it changes, on an output (B-199 3, crate::dualview).
    DualTag(String),
    /// The drop zone of an app dragged from the frame's list, over an output's app area.
    DualDrop(String),
    /// A still start page on an output without apps that the card isn't on (crate::card::shadow).
    StartShadow(String),
}

/// The shell role object of a surface.
enum Shell {
    Layer(LayerSurface),
    Window(Window),
    World(crate::worldsurf::Shell),
}

impl Shell {
    fn wl_surface(&self) -> &wl_surface::WlSurface {
        match self {
            Shell::Layer(l) => l.wl_surface(),
            Shell::Window(w) => w.wl_surface(),
            Shell::World(w) => &w.surface,
        }
    }

    fn commit(&self) {
        self.wl_surface().commit();
    }

    fn layer(&self) -> Option<&LayerSurface> {
        match self {
            Shell::Layer(l) => Some(l),
            Shell::Window(_) | Shell::World(_) => None,
        }
    }
}

/// Layer surface parameters.
#[derive(Clone, PartialEq, Debug)]
pub struct Spec {
    pub layer: Layer,
    pub anchor: Anchor,
    /// Logical size; 0 stretches along an anchored axis.
    pub size: (u32, u32),
    /// top, right, bottom, left
    pub margin: [i32; 4],
    pub keyboard: KeyboardInteractivity,
    /// Takes pointer input (else clicks pass through).
    pub input: bool,
    pub namespace: &'static str,
    /// Output by name (None: compositor's choice).
    pub output: Option<String>,
    /// Single-colour surface: a 1×1 buffer stretched by the viewport (paint fills that pixel).
    pub tiny: bool,
}

/// One layer surface with its images.
struct Surf {
    role: Role,
    spec: Spec,
    shell: Shell,
    viewport: Option<wp_viewport::WpViewport>,
    frac: Option<wp_fractional_scale_v1::WpFractionalScaleV1>,
    /// None without drm-syncobj (nested compositors): implicit-sync fallback.
    sync: Option<wp_linux_drm_syncobj_surface_v1::WpLinuxDrmSyncobjSurfaceV1>,
    /// Preferred scale ×120 once the compositor told us.
    scale120: Option<u32>,
    logical: (u32, u32),
    configured: bool,
    mapped: bool,
    /// Should be visible (drawn on configure).
    want: bool,
    pool: ImagePool,
    buffers: HashMap<u64, (wl_buffer::WlBuffer, Option<Timeline>)>,
    /// Click regions of the last frame (logical, surface-local).
    hits: Hits,
    /// Input region set by `set_input_rects` (None: the spec's whole or empty region).
    input_rects: Option<Vec<[i32; 4]>>,
    free_timer: Option<RegistrationToken>,
    scale_timer: Option<RegistrationToken>,
    /// Buffer resolution against the output's (world surfaces: soft glows and nebulae draw
    /// smaller and the compositor scales them up).
    res: f32,
    /// The committed frame's fingerprint (content, sizes, scale): an equal frame isn't committed.
    last_fp: u64,
    /// A frame callback waits for the next commit (`request_frame`): that commit must happen.
    frame_wanted: bool,
    /// The last commit isn't on screen yet (its frame callback hasn't come): when, for the
    /// fallback timer.
    in_flight: Option<Instant>,
    /// A paint came while a commit was in flight: it runs with that commit's frame callback.
    deferred: bool,
    /// Exclusive zone of a layer surface (-1: ignores the others' zones, the default).
    exclusive: i32,
}

impl Surf {
    fn drop_buffers(&mut self, ids: Vec<u64>) {
        for id in ids {
            if let Some((b, t)) = self.buffers.remove(&id) {
                b.destroy();
                if let Some(t) = t {
                    t.destroy();
                }
            }
        }
    }
}

impl Drop for Surf {
    fn drop(&mut self) {
        // Extension objects first, then the layer surface (and its wl_surface) with the fields.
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

#[derive(Default, Debug)]
pub struct Metrics {
    pub commits: u64,
    pub paints: u64,
    pub paint_us_total: u64,
    pub paint_us_max: u64,
    /// Of paint_us_total: building the canvas (layout, text), before the GPU work.
    pub build_us_total: u64,
    pub first_frame_ms: Option<f64>,
    pub last_show_ms: Option<f64>,
    pub shows: u64,
    pub frees: u64,
    /// Paints equal to the frame shown, not committed (B-195).
    pub same_skipped: u64,
    /// Paints put off until the frame callback of the commit before (Take 9 #65).
    pub deferred: u64,
}

/// Pointer position over one of our surfaces.
#[derive(Clone, Debug)]
pub struct PointerAt {
    pub role: Role,
    pub x: f64,
    pub y: f64,
}

/// Pointer and keyboard events for `ui`.
#[derive(Clone, Debug)]
pub enum Input {
    Enter(Role),
    Leave(Role),
    /// Pointer moved over a surface (surface-local).
    Motion(Role, f32, f32),
    /// Left button pressed at a surface-local point.
    Click(Role, f32, f32),
    /// Right button pressed at a surface-local point.
    RightClick(Role, f32, f32),
    /// Left button released (surface-local).
    Release(Role, f32, f32),
    /// Vertical scroll in surface pixels (positive: down).
    Scroll(Role, f32),
    /// Key pressed or repeated (while a surface has keyboard focus).
    Key(KeyIn),
    /// Keyboard focus lost.
    KeyboardLeave,
}

/// A key press with the text it produces and the modifiers held.
#[derive(Clone, Debug)]
pub struct KeyIn {
    pub sym: Keysym,
    pub text: Option<String>,
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    /// Super held (only setup's key recording looks at it).
    pub logo: bool,
    /// Raw evdev code (0: synthetic).
    pub code: u32,
}

/// Images arriving within this time share one repaint.
const IMAGE_BATCH: Duration = Duration::from_millis(30);

pub struct App {
    conn: Connection,
    qh: QueueHandle<App>,
    handle: LoopHandle<'static, App>,
    registry_state: RegistryState,
    output_state: OutputState,
    seat_state: SeatState,
    compositor: CompositorState,
    layer_shell: LayerShell,
    /// For the test monitors' preview windows (M9d).
    xdg_shell: Option<XdgShell>,
    frac_mgr: Option<wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1>,
    viewporter: Option<wp_viewporter::WpViewporter>,
    cursor_shape: Option<CursorShapeManager>,
    dmabuf: DmabufState,
    /// None in nested compositors: frames then wait for the GPU
    /// before the commit and images come back by wl_buffer.release (test setups, slower).
    syncobj: Option<wp_linux_drm_syncobj_manager_v1::WpLinuxDrmSyncobjManagerV1>,
    feedback: Option<DmabufFeedback>,
    /// wl_shm output path of the renderer (B-134).
    shm: Option<wayland_client::protocol::wl_shm::WlShm>,
    renderer: Option<Renderer>,
    pointer: Option<(wl_pointer::WlPointer, Option<WpCursorShapeDeviceV1>)>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    idle_notifier: Option<ext_idle_notifier_v1::ExtIdleNotifierV1>,
    seat: Option<wl_seat::WlSeat>,
    pub pointer_at: Option<PointerAt>,
    /// Serial of the last pointer enter (cursor shape requests) and whether the hand is shown.
    pointer_serial: u32,
    cursor_hand: bool,
    pub(crate) mods: Modifiers,
    /// The luneod surface a luneo-wm test seat's keyboard is on (capture::testseat), apart from
    /// the person's `kb_role`.
    pub test_kb_role: Option<Role>,
    /// The luneo surface that has the keyboard (None: a window or nothing).
    pub kb_role: Option<Role>,
    /// The seat's keymap as text (setup's key recording and key labels compile it on demand).
    pub keymap: Option<String>,
    pub theme: Theme,
    /// How long the OSD stays after the last change.
    pub linger: Duration,
    /// Focused output by name: where the OSD, marker and panel go (None: compositor's choice).
    pub output: Option<String>,
    /// Remembered scale per output name, so a new surface draws at the right scale at once.
    scales: HashMap<String, u32>,
    /// When set, the OSD stays until hidden explicitly (measurements).
    pub hold: bool,

    surfs: Vec<Surf>,
    pub osd_state: Option<OsdState>,
    osd_phase: Phase,
    /// Text of a text OSD (audio output name).
    pub osd_text: String,
    osd_requested: Option<Instant>,
    linger_timer: Option<RegistrationToken>,
    anim: Option<RegistrationToken>,

    pub ui: Ui,
    pub metrics: Metrics,
    start: Instant,
    pub exit: bool,
    /// Daemon state (config, journal, IPC, sources); empty in the demo.
    pub core: Core,
    /// Image sources and their loading state.
    pub images: crate::images::Images,
    images_dirty: bool,
    /// Pending heap trim after large images were uploaded.
    trim_timer: Option<RegistrationToken>,
    pub bg: crate::background::Bg,
    pub clip: crate::clipboard::Clip,
    pub dnd: crate::dnd::Dnd,
    /// Serial of the last left-button press (starts drags).
    pub press_serial: u32,
    pub cap: crate::capture::Cap,
    /// Name of the theme shown (config's, or the one the palette previews).
    pub theme_id: String,
}

/// Connects to Wayland, binds the globals, creates the renderer. Errors are fatal for luneod.
pub fn connect(theme: Theme) -> Result<(App, EventLoop<'static, App>), String> {
    let start = Instant::now();
    let conn = Connection::connect_to_env().map_err(|e| format!("no Wayland display: {e}"))?;
    let (globals, event_queue) = registry_queue_init::<App>(&conn).map_err(|e| e.to_string())?;
    let qh = event_queue.handle();
    let event_loop: EventLoop<App> = EventLoop::try_new().map_err(|e| e.to_string())?;
    let handle = event_loop.handle();
    WaylandSource::new(conn.clone(), event_queue)
        .insert(handle.clone())
        .map_err(|e| e.to_string())?;

    let mut app = App {
        conn: conn.clone(),
        qh: qh.clone(),
        handle,
        registry_state: RegistryState::new(&globals),
        output_state: OutputState::new(&globals, &qh),
        seat_state: SeatState::new(&globals, &qh),
        compositor: CompositorState::bind(&globals, &qh).map_err(|_| "compositor lacks wl_compositor")?,
        layer_shell: LayerShell::bind(&globals, &qh).map_err(|_| "compositor lacks wlr-layer-shell")?,
        xdg_shell: XdgShell::bind(&globals, &qh).ok(),
        frac_mgr: globals.bind(&qh, 1..=1, GlobalData).ok(),
        viewporter: globals.bind(&qh, 1..=1, GlobalData).ok(),
        cursor_shape: CursorShapeManager::bind(&globals, &qh).ok(),
        dmabuf: DmabufState::new(&globals, &qh),
        syncobj: globals.bind(&qh, 1..=1, GlobalData).inspect_err(|_| eprintln!("luneod: no drm-syncobj: implicit-sync fallback")).ok(),
        feedback: None,
        shm: globals.bind(&qh, 1..=1, GlobalData).ok(),
        renderer: None,
        pointer: None,
        keyboard: None,
        idle_notifier: globals.bind(&qh, 1..=2, GlobalData).ok(),
        seat: None,
        pointer_at: None,
        pointer_serial: 0,
        cursor_hand: false,
        mods: Modifiers::default(),
        test_kb_role: None,
        kb_role: None,
        keymap: None,
        theme,
        linger: osd::LINGER,
        output: None,
        scales: HashMap::new(),
        hold: false,
        surfs: Vec::new(),
        osd_state: None,
        osd_phase: Phase::Hidden,
        osd_text: String::new(),
        osd_requested: None,
        linger_timer: None,
        anim: None,
        ui: Ui::default(),
        metrics: Metrics::default(),
        start,
        exit: false,
        core: Core::default(),
        images: Default::default(),
        images_dirty: false,
        trim_timer: None,
        bg: Default::default(),
        dnd: crate::dnd::Dnd::new(globals.bind(&qh, 3..=3, GlobalData).ok()),
        press_serial: 0,
        clip: crate::clipboard::Clip::new(globals.bind(&qh, 1..=1, GlobalData).ok(), globals.bind(&qh, 1..=1, GlobalData).ok()),
        cap: crate::capture::Cap::new(
            crate::capture::wl::Wl::new(
                globals.bind(&qh, 1..=1, GlobalData).ok(),
                globals.bind(&qh, 1..=1, GlobalData).ok(),
                globals.bind(&qh, 1..=1, GlobalData).ok(),
                globals.bind(&qh, 1..=1, GlobalData).ok(),
            ),
            crate::capture::control::Control::new(
                globals.bind(&qh, 1..=2, GlobalData).ok(),
                globals.bind(&qh, 1..=1, GlobalData).ok(),
            ),
        ),
        theme_id: "ember".into(),
    };
    let mut event_loop = event_loop;
    app.init_renderer(&mut event_loop)?;
    Ok((app, event_loop))
}

impl App {
    /// Waits for the default dmabuf feedback, then creates the renderer on the compositor's device
    /// (or, without dmabuf, on any device with wl_shm output, B-134).
    fn init_renderer(&mut self, event_loop: &mut EventLoop<'static, App>) -> Result<(), String> {
        let (dev, mods) = match self.dmabuf.get_default_feedback(&self.qh) {
            Ok(_) => {
                let t = Instant::now();
                while self.feedback.is_none() && t.elapsed() < Duration::from_secs(2) {
                    event_loop.dispatch(Some(Duration::from_millis(50)), self).map_err(|e| e.to_string())?;
                }
                match self.feedback.take() {
                    Some(fb) => crate::shmbuf::argb_modifiers(&fb),
                    None => (None, Vec::new()),
                }
            }
            Err(_) => (None, Vec::new()),
        };
        let r = Renderer::new(dev, &mods, FONT_FILES)?;
        if r.path().present == luneo_render::Present::Shm {
            if self.shm.is_none() {
                return Err("the compositor offers neither usable dmabufs nor wl_shm".into());
            }
            // Explicit sync only applies to dmabufs: shm buffers come back by wl_buffer.release.
            self.syncobj = None;
        }
        let sync = match (r.path().present, self.syncobj.is_some()) {
            (luneo_render::Present::Shm, _) => "copy per frame",
            (_, true) => "explicit sync",
            (_, false) => "implicit sync",
        };
        eprintln!("luneod: render path: {}, {sync}", r.path());
        self.renderer = Some(r);
        Ok(())
    }

    /// The renderer's path for introspection and `luneo doctor` (None before it exists).
    pub fn render_path(&self) -> Option<serde_json::Value> {
        let r = self.renderer.as_ref()?;
        let p = r.path();
        Some(serde_json::json!({
            "present": p.present.as_str(),
            "device": p.device,
            "software": p.software,
            "sync": self.syncobj.is_some(),
            "reason": p.reason,
        }))
    }

    /// Handle of the event loop (cloned, so callers keep no borrow of the app).
    pub fn handle(&self) -> LoopHandle<'static, App> {
        self.handle.clone()
    }

    // -----------------------------------------------------------------------------------------
    // Generic surfaces

    fn idx(&self, role: &Role) -> Option<usize> {
        self.surfs.iter().position(|s| &s.role == role)
    }

    /// The wl_surface of a role's surface (luneo-wm requests about it: live views).
    pub fn wl_surface(&self, role: &Role) -> Option<wl_surface::WlSurface> {
        self.idx(role).map(|i| self.surfs[i].shell.wl_surface().clone())
    }

    pub fn has_surface(&self, role: &Role) -> bool {
        self.idx(role).is_some()
    }

    /// The renderer exists (surfaces created before it would lack their syncobj surface).
    pub fn ready(&self) -> bool {
        self.renderer.is_some()
    }

    /// Names of the Wayland outputs.
    pub fn output_names(&self) -> Vec<String> {
        self.output_state.outputs().filter_map(|o| self.output_state.info(&o)?.name).collect()
    }

    /// Each wl_output's name with its logical position and size (xdg-output), once known.
    pub fn output_layout(&self) -> Vec<(String, (i32, i32), (i32, i32))> {
        self.output_state
            .outputs()
            .filter_map(|o| {
                let info = self.output_state.info(&o)?;
                Some((info.name?, info.logical_position?, info.logical_size?))
            })
            .collect()
    }

    /// Every wl_output's info (name, make, model, modes, xdg-output position and size).
    pub fn output_infos(&self) -> Vec<smithay_client_toolkit::output::OutputInfo> {
        self.output_state.outputs().filter_map(|o| self.output_state.info(&o)).collect()
    }

    /// Outputs the user looks at: without an agent's virtual test monitor (luneo draws nothing
    /// there).
    pub fn user_output_names(&self) -> Vec<String> {
        let mut v = self.output_names();
        v.retain(|n| !crate::capture::testmon::is_test(n));
        v
    }

    /// Physical pixel size a configured surface draws at (None before configure / scale).
    pub fn surface_px(&self, role: &Role) -> Option<(u32, u32)> {
        let s = &self.surfs[self.idx(role)?];
        let scale120 = s.scale120.or(self.frac_mgr.is_none().then_some(120))?;
        if !s.configured || s.logical.0 == 0 || s.logical.1 == 0 {
            return None;
        }
        let scale = scale120 as f64 / 120.0;
        Some(((s.logical.0 as f64 * scale).round() as u32, (s.logical.1 as f64 * scale).round() as u32))
    }

    pub fn has_image(&self, key: luneo_render::ImageKey) -> bool {
        self.renderer.as_ref().is_some_and(|r| r.has_image(key))
    }

    /// Puts raw premultiplied RGBA pixels into the renderer under `key`.
    pub fn put_image(&mut self, key: luneo_render::ImageKey, px: Vec<u8>) {
        if let Some(r) = self.renderer.as_mut() {
            r.put_image(key, px);
        }
    }

    pub fn pin_image(&mut self, key: luneo_render::ImageKey) {
        if let Some(r) = self.renderer.as_mut() {
            r.pin_image(key, true);
        }
    }

    pub fn drop_image(&mut self, key: luneo_render::ImageKey) {
        if let Some(r) = self.renderer.as_mut() {
            r.drop_image(key);
        }
    }

    /// Marks the whole surface opaque (or not): the compositor may then skip what lies under it.
    /// Takes effect with the surface's next commit.
    pub fn set_opaque(&self, role: &Role, opaque: bool) {
        let Some(i) = self.idx(role) else { return };
        let surface = self.surfs[i].shell.wl_surface();
        if !opaque {
            surface.set_opaque_region(None);
            return;
        }
        if let Ok(region) = Region::new(&self.compositor) {
            region.add(0, 0, i32::MAX / 2, i32::MAX / 2);
            surface.set_opaque_region(Some(region.wl_region()));
        }
    }

    pub fn is_mapped(&self, role: &Role) -> bool {
        self.idx(role).is_some_and(|i| self.surfs[i].mapped)
    }

    /// Roles of all existing surfaces.
    pub fn roles(&self) -> Vec<Role> {
        self.surfs.iter().map(|s| s.role.clone()).collect()
    }

    /// Output of a surface (None: none or compositor's choice).
    pub fn surface_output(&self, role: &Role) -> Option<&str> {
        self.idx(role).and_then(|i| self.surfs[i].spec.output.as_deref())
    }

    /// Asks for a frame event with the surface's next commit (animation pacing).
    pub fn request_frame(&mut self, role: &Role) {
        if let Some(i) = self.idx(role) {
            self.surfs[i].shell.wl_surface().frame(&self.qh, FrameData(role.clone()));
            self.surfs[i].frame_wanted = true;
        }
    }

    /// A world surface's role object (W3).
    pub fn world_shell(&self, role: &Role) -> Option<&crate::worldsurf::Shell> {
        match &self.surfs[self.idx(role)?].shell {
            Shell::World(w) => Some(w),
            _ => None,
        }
    }

    /// Draws a surface's buffer at `res` times the output's resolution (takes effect with its
    /// next frame).
    pub fn set_resolution(&mut self, role: &Role, res: f32) {
        if let Some(i) = self.idx(role) {
            self.surfs[i].res = res.clamp(0.05, 1.0);
        }
    }

    /// Configured logical size of a surface (None before its configure).
    pub fn surface_logical(&self, role: &Role) -> Option<(u32, u32)> {
        let s = &self.surfs[self.idx(role)?];
        (s.configured && s.logical.0 > 0 && s.logical.1 > 0).then_some(s.logical)
    }

    /// Current spec of a surface.
    pub fn surface_spec(&self, role: &Role) -> Option<&Spec> {
        self.idx(role).map(|i| &self.surfs[i].spec)
    }

    /// Runs input handling with the journal origin of the agent whose input it most likely is.
    fn as_input_origin(&mut self, f: impl FnOnce(&mut App)) {
        let who = if self.core.journal.origin().is_none() { crate::capture::control::input_origin(self) } else { None };
        if who.is_none() {
            return f(self);
        }
        self.core.journal.set_origin(who);
        f(self);
        self.core.journal.set_origin(None);
    }

    /// Is a surface on screen (mapped with a frame and still wanted)?
    pub fn surface_shown(&self, role: &Role) -> bool {
        self.idx(role).is_some_and(|i| self.surfs[i].mapped && self.surfs[i].want)
    }

    /// Hit regions of the last frame of a surface.
    /// Takes pointer input only inside `rects` (logical, surface-local); clicks elsewhere pass
    /// through. Commits only when the region changed.
    pub fn set_input_rects(&mut self, role: &Role, rects: &[[f32; 4]]) {
        let Some(i) = self.idx(role) else { return };
        let r: Vec<[i32; 4]> =
            rects.iter().map(|q| [q[0].floor() as i32, q[1].floor() as i32, q[2].ceil() as i32, q[3].ceil() as i32]).collect();
        if self.surfs[i].input_rects.as_ref() == Some(&r) {
            return;
        }
        let Ok(region) = Region::new(&self.compositor) else { return };
        for q in &r {
            region.add(q[0], q[1], q[2], q[3]);
        }
        let s = &mut self.surfs[i];
        s.shell.wl_surface().set_input_region(Some(region.wl_region()));
        if s.mapped {
            s.shell.commit();
        }
        s.input_rects = Some(r);
    }

    pub fn hits(&self, role: &Role) -> Option<&Hits> {
        self.idx(role).map(|i| &self.surfs[i].hits)
    }

    /// Global logical origin of a surface (output position plus its place on the output).
    pub fn surface_global(&self, role: &Role) -> Option<(f64, f64)> {
        if let Role::Page(_) = role {
            // A toplevel lies where luneo-wm placed its window.
            return crate::pages::origin(self, role);
        }
        let s = &self.surfs[self.idx(role)?];
        let (x, y) = self.surface_origin(s)?;
        let name = s.spec.output.as_deref()?;
        let o = crate::capture::outputs(self).into_iter().find(|o| o.name == name)?;
        Some((o.x + x, o.y + y))
    }

    /// Logical size of a surface.
    pub fn surface_size(&self, role: &Role) -> Option<(u32, u32)> {
        self.idx(role).map(|i| self.surfs[i].logical)
    }

    /// Output-local origin of a surface (logical). Surfaces ignore other layers' exclusive zones
    /// (`set_exclusive_zone(-1)`) except the frame's (B-199): one with a zone of its own lies in
    /// what the earlier ones left (the compositor arranges them in creation order).
    fn surface_origin(&self, s: &Surf) -> Option<(f64, f64)> {
        let (ow, oh) = self.output_size(s.spec.output.as_deref())?;
        let (mut zx, mut zy, mut zw, mut zh) = (0.0, 0.0, ow as f64, oh as f64);
        if s.exclusive >= 0 {
            for e in self.surfs.iter().take_while(|e| !std::ptr::eq(*e, s)) {
                if e.exclusive <= 0 || e.spec.output != s.spec.output || !e.mapped {
                    continue;
                }
                let (n, a) = (e.exclusive as f64, e.spec.anchor);
                // Anchored to one edge only along an axis: the zone comes off that edge.
                let (h, v) = (a.contains(Anchor::LEFT) != a.contains(Anchor::RIGHT), a.contains(Anchor::TOP) != a.contains(Anchor::BOTTOM));
                if v && !h {
                    if a.contains(Anchor::TOP) {
                        zy += n;
                    }
                    zh -= n;
                } else if h {
                    if a.contains(Anchor::LEFT) {
                        zx += n;
                    }
                    zw -= n;
                }
            }
        }
        let (w, h) = (s.logical.0 as f64, s.logical.1 as f64);
        let [t, r, b, l] = s.spec.margin.map(f64::from);
        let a = s.spec.anchor;
        let x = if a.contains(Anchor::LEFT) {
            zx + l
        } else if a.contains(Anchor::RIGHT) {
            zx + zw - w - r
        } else {
            zx + (zw - w) / 2.0
        };
        let y = if a.contains(Anchor::TOP) {
            zy + t
        } else if a.contains(Anchor::BOTTOM) {
            zy + zh - h - b
        } else {
            zy + (zh - h) / 2.0
        };
        Some((x, y))
    }

    /// What the frame's exclusive zones (B-199) take off an output: (width, height) in logical px.
    pub fn frame_zone(&self, output: Option<&str>) -> (f32, f32) {
        let Some(output) = output else { return (0.0, 0.0) };
        let (mut w, mut h) = (0.0, 0.0);
        for e in self.surfs.iter().filter(|e| e.exclusive > 0 && e.mapped && e.spec.output.as_deref() == Some(output)) {
            let a = e.spec.anchor;
            if a.contains(Anchor::LEFT) != a.contains(Anchor::RIGHT) {
                w += e.exclusive as f32;
            } else if a.contains(Anchor::TOP) != a.contains(Anchor::BOTTOM) {
                h += e.exclusive as f32;
            }
        }
        (w, h)
    }

    /// Gives a layer surface an exclusive zone (B-199 frame: the windows keep out of it).
    pub fn set_exclusive_zone(&mut self, role: &Role, zone: i32) {
        let Some(i) = self.idx(role) else { return };
        let s = &mut self.surfs[i];
        if s.exclusive == zone {
            return;
        }
        s.exclusive = zone;
        if let Some(l) = s.shell.layer() {
            l.set_exclusive_zone(zone);
            if s.mapped {
                s.shell.commit();
            }
        }
    }

    /// Re-targets a pointer position that lies outside its surface. Hyprland keeps pointer
    /// focus on a layer surface with exclusive keyboard focus (panel in keyboard mode, palette),
    /// so clicks on the column, on other luneo surfaces or beside the panel all arrive there
    /// with coordinates outside it. Returns the luneo surface under the point (the catcher,
    /// which covers the output, last), or the input unchanged.
    fn route_pointer(&self, role: Role, x: f64, y: f64) -> (Role, f64, f64) {
        // The capture overlay maps positions across outputs itself; the webcam box is dragged.
        if matches!(role, Role::Capture(_) | Role::CamBubble(_)) {
            return (role, x, y);
        }
        let Some(src) = self.idx(&role).map(|i| &self.surfs[i]) else { return (role, x, y) };
        let inside = |s: &Surf, x: f64, y: f64| (0.0..s.logical.0 as f64).contains(&x) && (0.0..s.logical.1 as f64).contains(&y);
        if inside(src, x, y) {
            return (role, x, y);
        }
        let Some((ox, oy)) = self.surface_origin(src) else { return (role, x, y) };
        let (gx, gy) = (ox + x, oy + y);
        let mut cands: Vec<&Surf> = self
            .surfs
            .iter()
            .filter(|s| s.mapped && s.spec.input && s.spec.output == src.spec.output && s.role != role)
            .collect();
        // Later surfaces stack above earlier ones on the same layer; the catcher goes last.
        cands.reverse();
        cands.sort_by_key(|s| (s.role == Role::Catcher, s.spec.layer != Layer::Overlay));
        cands
            .into_iter()
            .find_map(|s| {
                let (sx, sy) = self.surface_origin(s)?;
                inside(s, gx - sx, gy - sy).then(|| (s.role.clone(), gx - sx, gy - sy))
            })
            .unwrap_or((role, x, y))
    }

    /// The wl_output of an output by name.
    /// Sets the title of a toplevel surface (preview windows).
    pub fn set_title(&self, role: &Role, title: &str) {
        if let Some(i) = self.idx(role)
            && let Shell::Window(w) = &self.surfs[i].shell
        {
            w.set_title(title);
        }
    }

    pub fn output_by_name(&self, name: &str) -> Option<wl_output::WlOutput> {
        self.output_state.outputs().find(|o| self.output_state.info(o).and_then(|i| i.name).as_deref() == Some(name))
    }

    /// Binds ext-foreign-toplevel-list (None: the compositor has none).
    pub fn bind_toplevel_list(
        &self,
    ) -> Option<wayland_protocols::ext::foreign_toplevel_list::v1::client::ext_foreign_toplevel_list_v1::ExtForeignToplevelListV1> {
        self.registry_state.bind_one(&self.qh, 1..=1, GlobalData).ok()
    }

    /// The compositor offers a global with this interface name.
    pub fn has_global(&self, interface: &str) -> bool {
        self.registry_state.globals().any(|g| g.interface == interface)
    }

    /// Binds luneo-wm's private interface (B-133).
    pub fn bind_wm(&self) -> Result<crate::wmc::Wm, String> {
        self.registry_state.bind_one(&self.qh, crate::wmc::VERSION..=crate::wmc::VERSION, GlobalData).map_err(|e| e.to_string())
    }

    /// Binds the CTM control (hyprland-ctm-control-v1, served by luneo-wm; nightlight, B-083).
    pub fn bind_ctm(&self) -> Result<crate::ctm::Manager, String> {
        self.registry_state.bind_one(&self.qh, 1..=2, GlobalData).map_err(|e| e.to_string())
    }

    /// Sends queued requests now (luneo-wm's expect_locker must arrive before the locker asks).
    pub fn flush_wayland(&self) {
        if let Err(e) = self.conn.flush() {
            eprintln!("luneod: wayland flush: {e}");
        }
    }

    /// Binds a global by its interface (luneo-wm's output power, W6).
    pub fn bind_global<I>(&self, versions: std::ops::RangeInclusive<u32>) -> Result<I, String>
    where
        I: wayland_client::Proxy + 'static,
        GlobalData: Dispatch2<I, App>,
    {
        self.registry_state.bind_one(&self.qh, versions, GlobalData).map_err(|e| e.to_string())
    }

    /// Every output currently known.
    pub fn all_outputs(&self) -> Vec<wl_output::WlOutput> {
        self.output_state.outputs().collect()
    }

    /// Asks the compositor for a callback once it has handled everything sent so far.
    pub fn sync_display<U>(&self, data: U)
    where
        U: Dispatch2<wayland_client::protocol::wl_callback::WlCallback, App> + Send + Sync + 'static,
    {
        self.conn.display().sync(&self.qh, data);
    }

    /// Logical size of an output by name.
    pub fn output_size(&self, name: Option<&str>) -> Option<(f32, f32)> {
        self.output_state.outputs().find_map(|o| {
            let info = self.output_state.info(&o)?;
            if name.is_some() && info.name.as_deref() != name {
                return None;
            }
            info.logical_size.map(|(w, h)| (w as f32, h as f32))
        })
    }

    /// Refresh rate in Hz of an output's current wl_output mode (None: unknown, or 0 on virtual outputs).
    pub fn output_refresh_hz(&self, name: &str) -> Option<f64> {
        self.output_state.outputs().find_map(|o| {
            let info = self.output_state.info(&o)?;
            if info.name.as_deref() != Some(name) {
                return None;
            }
            info.modes.iter().find(|m| m.current).map(|m| m.refresh_rate as f64 / 1000.0)
        })
    }

    /// An output's scale when known: its current mode's width against its xdg-output logical
    /// width (rounded to 1/120 as wp_fractional_scale does), else the fractional scale our
    /// surfaces got there (None: unknown; the wl_output's integer scale is no answer on a
    /// fractional output). The output's own numbers come first: on luneo-wm a surface's preferred
    /// scale can be another output's (world surfaces show on several; 2026-12-14 the MCP tools
    /// saw DP-2 at 1.5 and eDP-1 at 1, and clicks missed).
    pub fn known_output_scale(&self, name: &str) -> Option<f32> {
        let xdg = self.output_state.outputs().find_map(|o| {
            let info = self.output_state.info(&o).filter(|i| i.name.as_deref() == Some(name))?;
            let mode = info.modes.iter().find(|m| m.current)?;
            let (lw, _) = info.logical_size?;
            let rotated = matches!(info.transform, wl_output::Transform::_90 | wl_output::Transform::_270 | wl_output::Transform::Flipped90 | wl_output::Transform::Flipped270);
            let w = if rotated { mode.dimensions.1 } else { mode.dimensions.0 };
            (lw > 0 && w > 0).then(|| (w as f32 / lw as f32 * 120.0).round() / 120.0)
        });
        xdg.or_else(|| self.scales.get(name).map(|s| *s as f32 / 120.0))
    }

    /// An output's scale, 1.0 if unknown (see `known_output_scale`).
    pub fn output_scale(&self, name: Option<&str>) -> f32 {
        name.and_then(|n| self.known_output_scale(n)).unwrap_or(1.0)
    }

    /// Makes `role` wanted with `spec`: creates the surface, or updates it (an output or layer
    /// change recreates it). The surface draws on its next configure.
    pub fn place(&mut self, role: Role, spec: Spec) {
        if let Some(i) = self.idx(&role) {
            let s = &self.surfs[i];
            if s.spec.output != spec.output || s.spec.layer != spec.layer || s.spec.tiny != spec.tiny || s.spec.input != spec.input {
                self.destroy(&role);
            } else {
                if let Some(t) = self.surfs[i].free_timer.take() {
                    self.handle.remove(t);
                }
                let s = &mut self.surfs[i];
                s.want = true;
                if matches!(s.shell, Shell::World(_)) {
                    s.logical = spec.size;
                    s.spec = spec;
                    return;
                }
                let changed = s.spec != spec;
                if changed {
                    if let Some(l) = s.shell.layer() {
                        l.set_anchor(spec.anchor);
                        l.set_size(spec.size.0, spec.size.1);
                        let [t, r, b, l2] = spec.margin;
                        l.set_margin(t, r, b, l2);
                        l.set_keyboard_interactivity(spec.keyboard);
                    }
                    s.spec = spec;
                }
                if !s.mapped {
                    // Unmapped: a commit without buffer asks for a new configure.
                    s.configured = false;
                    s.shell.commit();
                } else if changed && s.shell.layer().is_some() {
                    s.shell.commit(); // the configure redraws if the size changed
                }
                return;
            }
        }
        self.create(role, spec);
    }

    fn create(&mut self, role: Role, spec: Spec) {
        let qh = &self.qh;
        let output = spec.output.as_ref().and_then(|name| {
            self.output_state
                .outputs()
                .find(|o| self.output_state.info(o).and_then(|i| i.name).as_deref() == Some(name.as_str()))
        });
        let surface = self.compositor.create_surface(qh);
        if !spec.input
            && let Ok(region) = Region::new(&self.compositor)
        {
            surface.set_input_region(Some(region.wl_region()));
        }
        let frac = self.frac_mgr.as_ref().map(|m| m.get_fractional_scale(&surface, qh, GlobalData));
        let viewport = self.viewporter.as_ref().map(|v| v.get_viewport(&surface, qh, GlobalData));
        let sync = self.syncobj.as_ref().map(|m| m.get_surface(&surface, qh, GlobalData));
        let shell = if matches!(role, Role::World(_)) {
            let Some(w) = crate::worldsurf::shell(self, surface, qh) else { return };
            Shell::World(w)
        } else if matches!(role, Role::Preview(_) | Role::Page(_)) {
            let Some(xdg) = self.xdg_shell.as_ref() else {
                eprintln!("luneod: no xdg-shell for {role:?}");
                return;
            };
            let w = xdg.create_window(surface, WindowDecorations::RequestServer, qh);
            w.set_app_id(spec.namespace);
            w.set_title(spec.namespace);
            w.set_min_size(Some((160, 90)));
            w.commit();
            Shell::Window(w)
        } else {
            let layer = self.layer_shell.create_layer_surface(qh, surface, spec.layer, Some(spec.namespace), output.as_ref());
            layer.set_keyboard_interactivity(spec.keyboard);
            layer.set_anchor(spec.anchor);
            layer.set_size(spec.size.0, spec.size.1);
            let [t, r, b, l] = spec.margin;
            layer.set_margin(t, r, b, l);
            layer.set_exclusive_zone(-1);
            layer.commit();
            Shell::Layer(layer)
        };
        let spec = Spec { output: output.is_some().then(|| spec.output.clone()).flatten(), ..spec };
        // A toplevel has no output before it maps: start with the focused one's scale.
        let toplevel = matches!(role, Role::Preview(_) | Role::Page(_));
        let scale120 = spec.output.as_ref().or(if toplevel { self.output.as_ref() } else { None }).and_then(|n| self.scales.get(n).copied());
        // Without a focused output (or its scale) a toplevel starts at 1: it never paints its first
        // frame otherwise (the preferred scale comes only once it is mapped).
        let scale120 = scale120.or(toplevel.then_some(120));
        self.surfs.push(Surf {
            role,
            spec,
            shell,
            viewport,
            frac,
            sync,
            scale120,
            logical: (0, 0),
            configured: false,
            mapped: false,
            want: true,
            pool: ImagePool::default(),
            buffers: HashMap::new(),
            hits: Hits::default(),
            input_rects: None,
            free_timer: None,
            scale_timer: None,
            res: 1.0,
            last_fp: 0,
            frame_wanted: false,
            in_flight: None,
            deferred: false,
            exclusive: -1,
        });
        if let Some(s) = self.surfs.last_mut().filter(|s| matches!(s.shell, Shell::World(_))) {
            // A world surface has no configure: its size is the client's.
            s.configured = true;
            s.logical = s.spec.size;
        }
    }

    /// Paints and commits one frame of `role` (if configured). Returns whether it drew.
    pub fn present(&mut self, role: &Role, paint: impl FnOnce(&App, &mut Canvas, f32, f32) -> Hits) -> bool {
        self.present_with(role, None, paint)
    }

    /// As [`App::present`], starting from `kept` content (drawn again without layout); false
    /// without drawing when it no longer fits (scale changed, an image trimmed).
    pub fn present_with(
        &mut self,
        role: &Role,
        kept: Option<(&luneo_render::Kept, &[&luneo_render::Kept])>,
        paint: impl FnOnce(&App, &mut Canvas, f32, f32) -> Hits,
    ) -> bool {
        let Some(i) = self.idx(role) else { return false };
        let s = &self.surfs[i];
        if !s.configured || s.logical.0 == 0 || s.logical.1 == 0 {
            return false;
        }
        let Some(scale120) = s.scale120.or(self.frac_mgr.is_none().then_some(120)) else {
            self.wait_scale(i);
            return false;
        };
        // A commit is still on its way to the screen: this picture follows with its frame callback
        // (at most DEFER_MAX later). Painting now would find both images held by the compositor and
        // wait up to 100 ms for one: a burst of keys cost ~120 ms each (demo Take 9 #65).
        if !s.frame_wanted
            && matches!(s.shell, Shell::Layer(_) | Shell::Window(_))
            && let Some(at) = s.in_flight
            && at.elapsed() < DEFER_MAX
        {
            if !self.surfs[i].deferred {
                self.surfs[i].deferred = true;
                let role = self.surfs[i].role.clone();
                let left = DEFER_MAX.saturating_sub(at.elapsed());
                let _ = self.handle.insert_source(Timer::from_duration(left), move |_, _, app: &mut App| {
                    app.shown(&role);
                    TimeoutAction::Drop
                });
            }
            self.metrics.deferred += 1;
            return false;
        }
        let s = &self.surfs[i];
        let scale = scale120 as f64 / 120.0 * s.res as f64;
        let (lw, lh) = s.logical;
        let tiny = s.spec.tiny && s.viewport.is_some();
        let (w, h) = if tiny { (1, 1) } else { ((lw as f64 * scale).round() as u32, (lh as f64 * scale).round() as u32) };

        let t0 = Instant::now();
        let mut r = self.renderer.take().expect("renderer");
        let hits = {
            let c = match kept {
                Some((k, tails)) => r.canvas_from(k, tails, scale as f32),
                None => Some(r.canvas(scale as f32)),
            };
            let Some(mut c) = c else {
                self.renderer = Some(r);
                return false;
            };
            paint(self, &mut c, w as f32 / scale as f32, h as f32 / scale as f32)
        };
        let built = t0.elapsed().as_micros() as u64;
        let s = &mut self.surfs[i];
        // The same picture as the one shown (an event that changed nothing visible): no render, no
        // commit (frame audit B-195). Not while a frame callback waits for a commit, nor for world
        // surfaces (their place rides on the commit). Windows (luneo apps) skip too: a new size
        // changes the fingerprint, a configure without one commits nothing anyway, title and app
        // id aren't double-buffered; stress test B-210 found a shown Setup page rendering ~6 ms on
        // every notification, unchanged.
        let fp = {
            let mut f = r.content_hash();
            for v in [w as u64, h as u64, lw as u64, lh as u64, scale.to_bits()] {
                f = (f.rotate_left(5) ^ v).wrapping_mul(0x517c_c1b7_2722_0a95);
            }
            f
        };
        let same = fp == s.last_fp && s.mapped;
        if crate::audit::on() {
            crate::audit::paint(&s.role, same);
        }
        if same && !s.frame_wanted && matches!(s.shell, Shell::Layer(_) | Shell::Window(_)) {
            let missing = r.take_missing();
            self.renderer = Some(r);
            if !missing.is_empty() {
                self.request_images(missing);
            }
            self.surfs[i].hits = hits;
            self.metrics.same_skipped += 1;
            return true;
        }
        let frame = r.try_render_now(&mut s.pool, w, h);
        let missing = r.take_missing();
        self.renderer = Some(r);
        let frame = match frame {
            Ok(f) => f,
            // Every image is still held by the compositor: draw this surface again a moment later.
            Err(luneo_render::RenderError::Busy) => {
                let role = self.surfs[i].role.clone();
                let _ = self.handle.insert_source(Timer::from_duration(Duration::from_millis(16)), move |_, _, app: &mut App| {
                    app.redraw(&role);
                    TimeoutAction::Drop
                });
                return false;
            }
            Err(luneo_render::RenderError::Failed(e)) => {
                eprintln!("luneod: frame skipped: {e}");
                return false;
            }
            // Recreating the device would mean rebuilding every surface's buffers: a clean exit lets
            // systemd start a fresh luneod (as the panic did, without a core dump).
            Err(luneo_render::RenderError::Lost) => {
                eprintln!("luneod: Vulkan device lost, restarting");
                std::process::exit(70);
            }
        };
        if !missing.is_empty() {
            self.request_images(missing);
        }
        let s = &mut self.surfs[i];
        let us = t0.elapsed().as_micros() as u64;
        if crate::audit::on() {
            eprintln!("luneod: audit present {:?} {w}x{h} build {built} us, total {us} us", s.role);
        }
        let freed = s.pool.take_freed();
        s.drop_buffers(freed);
        s.hits = hits;
        self.metrics.paints += 1;
        self.metrics.paint_us_total += us;
        self.metrics.build_us_total += built;
        self.metrics.paint_us_max = self.metrics.paint_us_max.max(us);

        if let Some(new) = frame.new {
            let (buffer, timeline) = match &new.buf {
                NewBuffer::Dmabuf { modifier, planes, timeline } => {
                    let params = self.dmabuf.create_params(&self.qh).expect("dmabuf params");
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
                NewBuffer::Shm { .. } => (crate::shmbuf::create(self.shm.as_ref().expect("wl_shm"), &new, &self.qh), None),
            };
            s.buffers.insert(frame.id, (buffer, timeline));
        }
        let (buffer, timeline) = &s.buffers[&frame.id];
        let surface = s.shell.wl_surface();
        match &s.viewport {
            Some(v) => v.set_destination(lw as i32, lh as i32),
            None => surface.set_buffer_scale(scale.ceil() as i32),
        }
        match (&s.sync, timeline) {
            (Some(sync), Some(timeline)) => {
                sync.set_acquire_point(timeline, (frame.acquire >> 32) as u32, frame.acquire as u32);
                sync.set_release_point(timeline, (frame.release >> 32) as u32, frame.release as u32);
            }
            _ => {
                if let Some(r) = &self.renderer {
                    r.wait_drawn(&s.pool, frame.id, frame.acquire, Duration::from_secs(1));
                }
            }
        }
        surface.attach(Some(buffer), 0, 0);
        surface.damage_buffer(0, 0, w as i32, h as i32);
        if matches!(s.shell, Shell::Layer(_) | Shell::Window(_)) {
            surface.frame(&self.qh, ShownData(s.role.clone()));
            s.in_flight = Some(Instant::now());
        }
        surface.commit();
        s.mapped = true;
        s.last_fp = fp;
        s.frame_wanted = false;
        self.metrics.commits += 1;
        if self.metrics.first_frame_ms.is_none() {
            self.metrics.first_frame_ms = Some(self.start.elapsed().as_secs_f64() * 1000.0);
        }
        true
    }

    /// Hands images the renderer lacks to the image worker (started on first use).
    pub fn request_images(&mut self, mut missing: Vec<luneo_render::ImageKey>) {
        // Live pictures of test monitors come from their streams, not the image worker.
        missing.retain(|k| !crate::agents::thumb::serve(self, *k));
        if missing.is_empty() {
            return;
        }
        if self.images.request(missing.clone()) {
            let (tx, rx) = calloop::channel::channel::<crate::images::Done>();
            let ok = self
                .handle
                .insert_source(rx, |ev, _, app: &mut App| {
                    if let calloop::channel::Event::Msg(d) = ev {
                        app.image_done(d);
                    }
                })
                .is_ok();
            if ok && let Err(e) = self.images.start(tx) {
                eprintln!("luneod: image worker: {e}");
                return;
            }
            self.images.request(missing);
        }
    }

    /// A decoded image arrived: upload it and repaint the surfaces that show images, at most
    /// once per [`IMAGE_BATCH`] (frames closer than ~16 ms wait for the compositor's release).
    fn image_done(&mut self, d: crate::images::Done) {
        let key = d.key;
        let px = self.images.done(d);
        let Some(r) = self.renderer.as_mut() else { return };
        let ok = px.is_some();
        let big = px.as_ref().is_some_and(|p| p.len() >= 1 << 20);
        if let Some(px) = px {
            r.put_image(key, px);
        }
        if big {
            self.trim_later();
        }
        crate::ui::toast_image_done(self);
        if !ok {
            return;
        }
        let Some(r) = self.renderer.as_mut() else { return };
        r.trim_images(crate::images::BUDGET, 4);
        if !self.images_dirty {
            self.images_dirty = true;
            let t = self.handle.insert_source(Timer::from_duration(IMAGE_BATCH), |_, _, app: &mut App| {
                app.images_dirty = false;
                for role in [Role::Card, Role::Toast] {
                    if app.is_mapped(&role) {
                        app.redraw(&role);
                    }
                }
                crate::pages::refresh_all(app);
                crate::filechooser::image_done(app);
                crate::frame::images_loaded(app);
                crate::browser::addr::images_loaded(app);
                TimeoutAction::Drop
            });
            if t.is_err() {
                self.images_dirty = false;
            }
        }
    }

    /// Gives freed heap back a little after large pixel buffers went to the GPU: they were
    /// allocated in the image worker's arena and are freed here, after its own trim ran.
    fn trim_later(&mut self) {
        if let Some(t) = self.trim_timer.take() {
            self.handle.remove(t);
        }
        self.trim_timer = self
            .handle
            .insert_source(Timer::from_duration(Duration::from_secs(1)), |_, _, app: &mut App| {
                app.trim_timer = None;
                // SAFETY: malloc_trim only releases free heap memory (all arenas).
                unsafe { libc::malloc_trim(0) };
                TimeoutAction::Drop
            })
            .ok();
    }

    /// Image cache state for introspection.
    pub fn images_state(&self) -> serde_json::Value {
        let st = self.renderer.as_ref().map(|r| r.stats());
        serde_json::json!({
            "icon_theme": self.images.theme(),
            "held": st.map_or(0, |s| s.images),
            "raw": self.renderer.as_ref().map_or(0, |r| r.image_keys().iter().filter(|k| crate::images::is_raw(k.0)).count()),
            "bytes": st.map_or(0, |s| s.image_bytes),
            "failed": self.images.failed_count(),
            "pending": self.images.pending_count(),
        })
    }

    /// Frees raw notification images whose notification is gone.
    pub fn gc_raw_images(&mut self) {
        let mut keep: std::collections::HashSet<u64> =
            self.core.items.all().iter().filter_map(|i| i.notif.as_ref()?.image.map(|m| m.key)).collect();
        keep.extend(self.ui.ov.snap_keys());
        self.images.retain_raw(|k| keep.contains(&k));
        if let Some(r) = self.renderer.as_mut() {
            for k in r.image_keys() {
                if crate::images::is_raw(k.0) && !keep.contains(&k.0) {
                    r.drop_image(k);
                }
            }
        }
    }

    /// The icon theme may have changed (palette open, theme switch): drop themed icons.
    pub fn refresh_icon_theme(&mut self) {
        if !self.images.refresh_theme() {
            return;
        }
        self.drop_icons();
    }

    /// Drops every loaded icon so it is loaded again (icon theme or symbolic colour changed).
    fn drop_icons(&mut self) {
        self.images.theme_changed();
        if let Some(r) = self.renderer.as_mut() {
            for k in r.image_keys() {
                if self.images.is_icon(k.0) {
                    r.drop_image(k);
                }
            }
        }
    }

    /// Waits briefly for the preferred scale instead of drawing twice.
    fn wait_scale(&mut self, i: usize) {
        if self.surfs[i].scale_timer.is_some() {
            return;
        }
        let role = self.surfs[i].role.clone();
        self.surfs[i].scale_timer = self
            .handle
            .insert_source(Timer::from_duration(SCALE_WAIT), move |_, _, app: &mut App| {
                if let Some(i) = app.idx(&role) {
                    let s = &mut app.surfs[i];
                    s.scale_timer = None;
                    if s.scale120.is_none() {
                        s.scale120 = Some(120);
                        app.redraw(&role);
                    }
                }
                TimeoutAction::Drop
            })
            .ok();
    }

    /// Hides a surface with a null buffer and schedules freeing its resources.
    pub fn unmap(&mut self, role: &Role) {
        let Some(i) = self.idx(role) else { return };
        let s = &mut self.surfs[i];
        s.want = false;
        if s.mapped {
            let surface = s.shell.wl_surface();
            surface.attach(None, 0, 0);
            surface.commit();
            self.metrics.commits += 1;
            s.mapped = false;
        }
        s.configured = false;
        if let Some(t) = s.free_timer.take() {
            self.handle.remove(t);
        }
        let r = role.clone();
        let t = self
            .handle
            .insert_source(Timer::from_duration(FREE_AFTER), move |_, _, app: &mut App| {
                if let Some(i) = app.idx(&r) {
                    app.surfs[i].free_timer = None;
                    if !app.surfs[i].want {
                        app.destroy(&r);
                    }
                }
                TimeoutAction::Drop
            })
            .ok();
        self.surfs[i].free_timer = t;
    }

    /// Destroys a surface and its images; the Vulkan context stays.
    pub fn destroy(&mut self, role: &Role) {
        let Some(i) = self.idx(role) else { return };
        let mut s = self.surfs.swap_remove(i);
        for t in [s.free_timer.take(), s.scale_timer.take()].into_iter().flatten() {
            self.handle.remove(t);
        }
        if let Some(r) = self.renderer.as_mut() {
            r.release(&mut s.pool, Duration::from_millis(50));
        }
        let freed = s.pool.take_freed();
        s.drop_buffers(freed);
        self.metrics.frees += 1;
        if self.pointer_at.as_ref().is_some_and(|p| &p.role == role) {
            self.pointer_at = None;
        }
    }

    /// Repaints a configured, wanted surface (configure, scale change, theme).
    /// The surface's last commit is on screen (or the wait ran out): a deferred paint runs now.
    fn shown(&mut self, role: &Role) {
        let Some(i) = self.idx(role) else { return };
        let s = &mut self.surfs[i];
        s.in_flight = None;
        if std::mem::take(&mut s.deferred) {
            self.redraw(role);
        }
    }

    fn redraw(&mut self, role: &Role) {
        match role {
            Role::Osd => self.draw_osd(),
            Role::Background(_) => crate::background::redraw(self, role),
            Role::Capture(_) | Role::CapturePill | Role::RecPill(_) | Role::CamBubble(_) => {
                crate::capture::redraw(self, role)
            }
            Role::AgentPill(_) | Role::AgentRing | Role::AgentTag => crate::capture::control::redraw(self, role),
            Role::Preview(_) => crate::capture::preview::redraw(self, role),
            Role::Pip(_) => crate::pip::redraw(self, role),
            Role::Keep(_) => crate::monitors::draw_keep(self, role),
            Role::BtPrompt(_) => crate::bluetooth::draw_prompt(self, role),
            Role::Approve(_) => crate::approve::draw(self, role),
            Role::BrowserAddr(_) | Role::AddrCatcher(_) => crate::browser::addr::draw(self, role),
            _ => ui::redraw(self, role),
        }
    }

    // -----------------------------------------------------------------------------------------
    // OSD

    pub fn osd_visible(&self) -> bool {
        !matches!(self.osd_phase, Phase::Hidden | Phase::Leaving(_))
    }

    fn osd_spec(&self) -> Spec {
        let g = osd::geometry(&self.theme, self.osd_state.map_or(osd::OsdKind::Volume, |s| s.kind));
        Spec {
            layer: Layer::Overlay,
            anchor: Anchor::BOTTOM,
            size: (g.w, g.h),
            margin: [0, 0, g.margin_bottom, 0],
            keyboard: KeyboardInteractivity::None,
            input: false,
            namespace: "luneo-osd",
            output: self.output.clone(),
            tiny: false,
        }
    }

    /// Shows (or updates) the OSD and restarts its linger time.
    pub fn show_osd(&mut self, st: OsdState) {
        crate::ipc::broadcast(
            self,
            "osd",
            serde_json::json!({ "kind": format!("{:?}", st.kind).to_lowercase(), "value": st.value, "muted": st.muted }),
        );
        let was_visible = self.osd_visible();
        let kind_changed = self.osd_state.is_some_and(|o| o.kind != st.kind);
        self.osd_state = Some(st);
        if !self.hold {
            if let Some(t) = self.linger_timer.take() {
                self.handle.remove(t);
            }
            self.linger_timer = self
                .handle
                .insert_source(Timer::from_duration(self.linger), |_, _, app: &mut App| {
                    app.linger_timer = None;
                    app.hide_osd();
                    TimeoutAction::Drop
                })
                .ok();
        }
        if was_visible && kind_changed && self.surface_spec(&Role::Osd) != Some(&self.osd_spec()) {
            // Media ↔ level: another size; the configure redraws.
            let spec = self.osd_spec();
            self.place(Role::Osd, spec);
            return;
        }
        if was_visible {
            if matches!(self.osd_phase, Phase::Shown | Phase::Entering(_)) {
                self.draw_osd();
            }
            return;
        }
        self.metrics.shows += 1;
        self.osd_requested = Some(Instant::now());
        self.cancel_anim();
        let spec = self.osd_spec();
        let leaving_here = self.is_mapped(&Role::Osd) && self.surface_output(&Role::Osd) == spec.output.as_deref();
        self.place(Role::Osd, spec);
        if leaving_here {
            // Was leaving: enter again from the current frame.
            self.osd_phase = Phase::Entering(self.anim_start());
            self.draw_osd();
        } else {
            self.osd_phase = Phase::Pending;
        }
    }

    /// Animations start one frame in, so their first repaint already shows a change.
    pub fn anim_start(&self) -> Instant {
        Instant::now() - osd::frame_interval(&self.theme)
    }

    pub fn hide_osd(&mut self) {
        if let Some(t) = self.linger_timer.take() {
            self.handle.remove(t);
        }
        if !self.osd_visible() {
            return;
        }
        if matches!(self.osd_phase, Phase::Pending) || !self.is_mapped(&Role::Osd) {
            self.osd_phase = Phase::Hidden;
            self.unmap(&Role::Osd);
            return;
        }
        self.osd_phase = Phase::Leaving(self.anim_start());
        self.draw_osd();
    }

    /// Switches the theme; visible surfaces are resized and redrawn.
    pub fn set_theme(&mut self, theme: Theme) {
        self.theme = theme;
        // Symbolic icons follow the surface's brightness (light themes, B-022).
        let s = self.theme.surface;
        let light = 0.2126 * s.0 as f32 + 0.7152 * s.1 as f32 + 0.0722 * s.2 as f32 > 128.0;
        let sym = if light { crate::images::SYMBOLIC_DARK } else { crate::images::SYMBOLIC_LIGHT };
        if self.images.symbolic != sym {
            let first = self.images.symbolic.is_empty();
            self.images.symbolic = sym;
            if !first {
                self.drop_icons();
            }
        }
        if self.has_surface(&Role::Osd) {
            let spec = self.osd_spec();
            let mapped = self.is_mapped(&Role::Osd);
            let want = self.osd_visible();
            if let Some(i) = self.idx(&Role::Osd) {
                let same = self.surfs[i].spec == spec;
                if want {
                    self.place(Role::Osd, spec);
                    if same && mapped {
                        self.draw_osd();
                    }
                } else {
                    self.surfs[i].spec = spec.clone();
                    if let Some(l) = self.surfs[i].shell.layer() {
                        l.set_size(spec.size.0, spec.size.1);
                        let [t, r, b, l2] = spec.margin;
                        l.set_margin(t, r, b, l2);
                    }
                }
            }
        }
        ui::theme_changed(self);
    }

    /// Output the OSD surface lives on (None: none or compositor's choice).
    pub fn osd_output(&self) -> Option<&str> {
        self.surface_output(&Role::Osd)
    }

    /// Paints and commits the OSD for the current phase; keeps the animation timer running.
    fn draw_osd(&mut self) {
        let Some(st) = self.osd_state else { return };
        if !self.osd_visible() && !matches!(self.osd_phase, Phase::Leaving(_)) {
            return;
        }
        let now = Instant::now();
        let phase = if matches!(self.osd_phase, Phase::Pending) {
            Phase::Entering(now - osd::frame_interval(&self.theme))
        } else {
            self.osd_phase
        };
        let t = self.theme;
        let vis = osd::progress(&t, phase, now);
        let media = if st.kind == osd::OsdKind::Media { crate::media::view(self) } else { None };
        let app_text = self.osd_text.clone();
        let drawn = self.present(&Role::Osd, |_, c, _, h| {
            osd::paint(c, &t, &st, vis, h, media.as_ref(), &app_text);
            Hits::default()
        });
        if !drawn {
            return;
        }
        self.osd_phase = phase;
        if let Some(t) = self.osd_requested.take() {
            self.metrics.last_show_ms = Some(t.elapsed().as_secs_f64() * 1000.0);
        }
        // Animation: next repaint, or settle.
        if osd::settled(&t, self.osd_phase, now) {
            self.cancel_anim();
            match self.osd_phase {
                Phase::Entering(_) => self.osd_phase = Phase::Shown,
                Phase::Leaving(_) => {
                    self.osd_phase = Phase::Hidden;
                    self.unmap(&Role::Osd);
                }
                _ => {}
            }
        } else if self.anim.is_none() {
            self.anim = self
                .handle
                .insert_source(Timer::from_duration(osd::frame_interval(&t)), |_, _, app: &mut App| {
                    app.anim = None;
                    app.draw_osd();
                    TimeoutAction::Drop
                })
                .ok();
        }
    }

    fn cancel_anim(&mut self) {
        if let Some(t) = self.anim.take() {
            self.handle.remove(t);
        }
    }

    /// Renders the fully visible OSD offscreen: (w, h, premultiplied RGBA).
    pub fn snapshot_osd(&mut self, st: OsdState, scale: f32) -> Result<(u32, u32, Vec<u8>), String> {
        let g = osd::geometry(&self.theme, st.kind);
        let (w, h) = ((g.w as f32 * scale).round() as u32, (g.h as f32 * scale).round() as u32);
        let media = crate::media::view(self);
        let r = self.renderer.as_mut().expect("renderer");
        let mut c = r.canvas(scale);
        osd::paint(&mut c, &self.theme, &st, 1.0, h as f32 / scale, media.as_ref(), &self.osd_text);
        Ok((w, h, r.snapshot(w, h)?))
    }

    /// Renders anything offscreen at `scale`: (w, h, premultiplied RGBA). `w`, `h` logical.
    pub fn snapshot_with(&mut self, w: f32, h: f32, scale: f32, paint: impl FnOnce(&App, &mut Canvas)) -> Result<(u32, u32, Vec<u8>), String> {
        let (pw, ph) = ((w * scale).round() as u32, (h * scale).round() as u32);
        let mut r = self.renderer.take().expect("renderer");
        {
            let mut c = r.canvas(scale);
            paint(self, &mut c);
        }
        let px = r.snapshot(pw, ph);
        let missing = r.take_missing();
        self.renderer = Some(r);
        if !missing.is_empty() {
            self.request_images(missing);
        }
        Ok((pw, ph, px?))
    }

    /// Runs `f` on a throwaway canvas (for measuring layouts before sizing a surface).
    pub fn measure<R>(&mut self, scale: f32, f: impl FnOnce(&App, &mut Canvas) -> R) -> R {
        let mut r = self.renderer.take().expect("renderer");
        let out = {
            let mut c = r.canvas(scale);
            f(self, &mut c)
        };
        let missing = r.take_missing();
        self.renderer = Some(r);
        if !missing.is_empty() {
            self.request_images(missing);
        }
        out
    }

    /// Destroys the hidden OSD surface and its images.
    pub fn free_osd(&mut self) {
        if !self.osd_visible() {
            self.destroy(&Role::Osd);
        }
    }

    /// Whether the compositor sent something luneod hasn't read yet.
    /// The compositor's pid (the peer of the Wayland socket).
    pub fn compositor_pid(&self) -> Option<i32> {
        use std::os::fd::AsRawFd;
        crate::ipc::cred_pid(self.conn.backend().poll_fd().as_raw_fd())
    }

    fn wayland_unread(&self) -> bool {
        use std::os::fd::AsRawFd;
        let fd = self.conn.backend().poll_fd().as_raw_fd();
        let mut p = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
        // SAFETY: one valid pollfd, zero timeout.
        unsafe { libc::poll(&mut p, 1, 0) > 0 && p.revents & libc::POLLIN != 0 }
    }

    pub fn metrics_json(&self) -> String {
        let m = &self.metrics;
        let avg = m.paint_us_total.checked_div(m.paints).unwrap_or(0);
        let opt = |v: Option<f64>| v.map_or("null".into(), |v| format!("{v:.2}"));
        let st = self.renderer.as_ref().map(|r| r.stats());
        format!(
            "{{\"variant\":\"luneod\",\"theme\":\"{:?}\",\"visible\":{},\"surfaces\":{},\"mapped\":{},\"commits\":{},\"paints\":{},\"paint_avg_us\":{avg},\"build_avg_us\":{},\"paint_max_us\":{},\"first_frame_ms\":{},\"last_show_ms\":{},\"shows\":{},\"frees\":{},\"atlas_glyphs\":{},\"atlas_bytes\":{},\"vector_bytes\":{},\"gpu_text_bytes\":{},\"images\":{},\"image_bytes\":{},\"images_failed\":{}}}",
            self.theme.name,
            self.osd_visible(),
            self.surfs.len(),
            self.surfs.iter().filter(|s| s.mapped).count(),
            m.commits,
            m.paints,
            m.build_us_total.checked_div(m.paints).unwrap_or(0),
            m.paint_us_max,
            opt(m.first_frame_ms),
            opt(m.last_show_ms),
            m.shows,
            m.frees,
            st.map_or(0, |s| s.atlas_glyphs),
            st.map_or(0, |s| s.atlas_bytes),
            st.map_or(0, |s| s.vector_bytes),
            st.map_or(0, |s| s.gpu_text_bytes),
            st.map_or(0, |s| s.images),
            st.map_or(0, |s| s.image_bytes),
            self.images.failed_count(),
        )
    }

    fn on_scale(&mut self, frac: &wp_fractional_scale_v1::WpFractionalScaleV1, scale120: u32) {
        let Some(i) = self.surfs.iter().position(|s| s.frac.as_ref().map(|f| f.id()) == Some(frac.id())) else { return };
        // A world surface (luneo-wm) can show on several outputs at once: its preferred scale is
        // the largest of them, not its output's (a card mirrored onto eDP-1 at 1.5 made DP-2 1.5).
        let world = matches!(self.surfs[i].shell, Shell::World(_));
        if let Some(name) = self.surfs[i].spec.output.clone().filter(|_| !world) {
            self.scales.insert(name, scale120);
        }
        let s = &mut self.surfs[i];
        if s.scale120 == Some(scale120) {
            return;
        }
        s.scale120 = Some(scale120);
        if let Some(t) = s.scale_timer.take() {
            self.handle.remove(t);
        }
        let s = &self.surfs[i];
        if s.configured && s.want {
            let role = s.role.clone();
            self.redraw(&role);
        }
    }

    // Kept for ui: items changed (with the id of a new item to toast) / system status changed.
    pub fn items_changed(&mut self, toast: Option<&str>) {
        ui::items_changed(self, toast);
    }

    pub fn status_changed(&mut self) {
        ui::status_changed(self);
    }

    fn key_in(&self, e: KeyEvent) -> KeyIn {
        KeyIn { sym: e.keysym, text: e.utf8, ctrl: self.mods.ctrl, shift: self.mods.shift, alt: self.mods.alt, logo: self.mods.logo, code: e.raw_code }
    }

    /// An idle notification after `ms` without input on our seat (None: no idle-notify global).
    pub fn idle_notification(&self, ms: u64, which: crate::idle::Which) -> Option<ext_idle_notification_v1::ExtIdleNotificationV1> {
        let (n, seat) = (self.idle_notifier.as_ref()?, self.seat.as_ref()?);
        Some(n.get_idle_notification(ms.min(u32::MAX as u64) as u32, seat, &self.qh, IdleData(which)))
    }

    /// An idle notification counting input only (ext-idle-notify v2, else plain), for agent control.
    pub fn input_idle_notification<U>(&self, ms: u32, data: U) -> Option<ext_idle_notification_v1::ExtIdleNotificationV1>
    where
        U: Dispatch2<ext_idle_notification_v1::ExtIdleNotificationV1, App> + Send + Sync + 'static,
    {
        let (n, seat) = (self.idle_notifier.as_ref()?, self.seat.as_ref()?);
        Some(if n.version() >= 2 {
            n.get_input_idle_notification(ms, seat, &self.qh, data)
        } else {
            n.get_idle_notification(ms, seat, &self.qh, data)
        })
    }

    pub fn seat(&self) -> Option<&wl_seat::WlSeat> {
        self.seat.as_ref()
    }

    pub fn display(&self) -> wayland_client::protocol::wl_display::WlDisplay {
        self.conn.display()
    }

    pub fn qh(&self) -> QueueHandle<App> {
        self.qh.clone()
    }

    pub(crate) fn role_of(&self, surface: &wl_surface::WlSurface) -> Option<Role> {
        self.surfs.iter().find(|s| s.shell.wl_surface() == surface).map(|s| s.role.clone())
    }

    /// The card's surface (drags start from it).
    pub(crate) fn card_surface(&self) -> Option<wl_surface::WlSurface> {
        let host = crate::pages::host(self);
        self.surfs.iter().find(|s| s.role == host).map(|s| s.shell.wl_surface().clone())
    }
}

/// User data for the extra protocol objects.
pub struct GlobalData;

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

/// How long a paint waits for the frame callback of the commit before it (compositors may never
/// send one for a hidden surface).
const DEFER_MAX: Duration = Duration::from_millis(50);

/// User data of the frame callback every layer/window commit asks for: the commit is on screen.
pub struct ShownData(Role);

impl Dispatch2<wayland_client::protocol::wl_callback::WlCallback, App> for ShownData {
    fn event(
        &self,
        app: &mut App,
        _: &wayland_client::protocol::wl_callback::WlCallback,
        event: wayland_client::protocol::wl_callback::Event,
        _: &Connection,
        _: &QueueHandle<App>,
    ) {
        if let wayland_client::protocol::wl_callback::Event::Done { .. } = event {
            app.shown(&self.0);
        }
    }
}

/// User data of a frame callback (`request_frame`): the surface it paces.
pub struct FrameData(Role);

impl Dispatch2<wayland_client::protocol::wl_callback::WlCallback, App> for FrameData {
    fn event(
        &self,
        app: &mut App,
        _: &wayland_client::protocol::wl_callback::WlCallback,
        event: wayland_client::protocol::wl_callback::Event,
        _: &Connection,
        _: &QueueHandle<App>,
    ) {
        if let wayland_client::protocol::wl_callback::Event::Done { .. } = event {
            match &self.0 {
                Role::Saver(name) => crate::saver::frame_done(app, name),
                Role::Card => crate::viz::frame_done(app),
                _ => {}
            }
        }
    }
}

/// User data of an idle notification: which timeout it watches.
pub struct IdleData(crate::idle::Which);

impl Dispatch2<ext_idle_notification_v1::ExtIdleNotificationV1, App> for IdleData {
    fn event(
        &self,
        app: &mut App,
        _: &ext_idle_notification_v1::ExtIdleNotificationV1,
        event: ext_idle_notification_v1::Event,
        _: &Connection,
        _: &QueueHandle<App>,
    ) {
        match event {
            ext_idle_notification_v1::Event::Idled => crate::idle::event(app, self.0, true),
            ext_idle_notification_v1::Event::Resumed => crate::idle::event(app, self.0, false),
            _ => {}
        }
    }
}

impl KeyboardHandler for App {
    // Only the person's keyboard (`self.keyboard`) drives luneo's UI. A luneo-wm test seat's
    // keyboard (capture::testseat) reaches luneod only for its surfaces on that test output, and
    // there are none that take keys yet: its focus is tracked apart (`test_kb_role`) and its keys
    // are dropped, so they never land in the person's panel, palette or focus (B-12 review).
    fn enter(&mut self, _: &Connection, _: &QueueHandle<Self>, kb: &wl_keyboard::WlKeyboard, s: &wl_surface::WlSurface, _: u32, _: &[u32], _: &[Keysym]) {
        if !self.persons_keyboard(kb) {
            self.test_kb_role = self.role_of(s);
            return;
        }
        self.kb_role = self.role_of(s);
    }
    fn leave(&mut self, _: &Connection, _: &QueueHandle<Self>, kb: &wl_keyboard::WlKeyboard, s: &wl_surface::WlSurface, _: u32) {
        if !self.persons_keyboard(kb) {
            if self.role_of(s) == self.test_kb_role {
                self.test_kb_role = None;
            }
            return;
        }
        if self.role_of(s) == self.kb_role {
            self.kb_role = None;
        }
        ui::input(self, Input::KeyboardLeave);
    }
    fn press_key(&mut self, _: &Connection, _: &QueueHandle<Self>, kb: &wl_keyboard::WlKeyboard, _: u32, e: KeyEvent) {
        if !self.persons_keyboard(kb) {
            return;
        }
        if let Some(Role::Preview(n)) = self.kb_role.clone() {
            return crate::capture::preview::key(self, &n, e.raw_code, true);
        }
        let k = self.key_in(e);
        self.as_input_origin(|app| ui::input(app, Input::Key(k)));
    }
    fn repeat_key(&mut self, _: &Connection, _: &QueueHandle<Self>, kb: &wl_keyboard::WlKeyboard, _: u32, e: KeyEvent) {
        if !self.persons_keyboard(kb) {
            return;
        }
        // The test monitor's own seat repeats a held key itself.
        if matches!(self.kb_role, Some(Role::Preview(_))) {
            return;
        }
        let k = self.key_in(e);
        ui::input(self, Input::Key(k));
    }
    fn release_key(&mut self, _: &Connection, _: &QueueHandle<Self>, kb: &wl_keyboard::WlKeyboard, _: u32, e: KeyEvent) {
        if !self.persons_keyboard(kb) {
            return;
        }
        match self.kb_role.clone() {
            Some(Role::Preview(n)) => crate::capture::preview::key(self, &n, e.raw_code, false),
            // A held yes on the approval popup ends with the key (B-215).
            Some(Role::Approve(_)) => crate::approve::key_up(self, e.keysym),
            _ => {}
        }
    }
    fn update_modifiers(&mut self, _: &Connection, _: &QueueHandle<Self>, kb: &wl_keyboard::WlKeyboard, _: u32, m: Modifiers, raw: RawModifiers, layout: u32) {
        if self.persons_keyboard(kb) {
            self.mods = m;
            if let Some(Role::Preview(n)) = self.kb_role.clone() {
                crate::capture::preview::mods(self, &n, (raw.depressed, raw.latched, raw.locked, layout));
            }
        }
    }
    fn update_keymap(&mut self, _: &Connection, _: &QueueHandle<Self>, kb: &wl_keyboard::WlKeyboard, keymap: smithay_client_toolkit::seat::keyboard::Keymap<'_>) {
        if self.persons_keyboard(kb) {
            self.keymap = Some(keymap.as_string());
        }
    }
}

impl App {
    /// The keyboard of the person's seat (not a luneo-wm test seat's).
    fn persons_keyboard(&self, kb: &wl_keyboard::WlKeyboard) -> bool {
        self.keyboard.as_ref() == Some(kb)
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
        eprintln!("luneod: dmabuf import failed");
    }
    // Image reuse is driven by the release timeline point; without drm-syncobj by this event.
    fn released(&mut self, _: &Connection, _: &QueueHandle<Self>, buffer: &wl_buffer::WlBuffer) {
        if self.syncobj.is_some() {
            return;
        }
        self.buffer_released(buffer);
    }
}

impl App {
    /// The compositor let go of `buffer` (implicit sync or wl_shm): its image may be drawn again.
    pub(crate) fn buffer_released(&self, buffer: &wl_buffer::WlBuffer) {
        let Some(r) = &self.renderer else { return };
        for s in &self.surfs {
            if let Some((&id, _)) = s.buffers.iter().find(|(_, (b, _))| b == buffer) {
                r.buffer_released(&s.pool, id);
                return;
            }
        }
    }
}

impl CompositorHandler for App {
    fn scale_factor_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, surface: &wl_surface::WlSurface, factor: i32) {
        // Integer fallback only when fractional-scale-v1 is missing.
        if self.frac_mgr.is_none()
            && let Some(i) = self.surfs.iter().position(|s| s.shell.wl_surface() == surface)
        {
            self.surfs[i].scale120 = Some(factor as u32 * 120);
            let role = self.surfs[i].role.clone();
            if self.surfs[i].configured && self.surfs[i].want {
                self.redraw(&role);
            }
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
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {
        crate::background::sync(self);
        crate::corners::sync(self);
        crate::frame::sync(self);
        crate::system::outputs_changed(self);
        if crate::wmc::bound(self) {
            crate::monitors::changed(self);
        }
    }
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {
        // luneo-wm moves outputs on a config reload ([[output]] position): corners follow.
        if crate::wmc::bound(self) {
            crate::corners::sync(self);
            crate::frame::sync(self);
            crate::monitors::changed(self);
        }
    }
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, o: wl_output::WlOutput) {
        // A test monitor luneo-wm removed: its agent input and seat go at once (sctk still knows
        // the output's name here; it forgets it right after).
        if crate::wmc::bound(self)
            && let Some(name) = self.output_state.info(&o).and_then(|i| i.name).filter(|n| crate::capture::testmon::is_test(n))
        {
            crate::capture::control::forget_test_output(self, &name);
            crate::capture::testseat::forget(self, &name);
        }
        crate::background::sync(self);
        crate::corners::sync(self);
        crate::frame::sync(self);
        if crate::wmc::bound(self) {
            crate::monitors::changed(self);
        }
    }
}

impl SeatHandler for App {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat_state
    }
    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, seat: wl_seat::WlSeat) {
        if self.seat.is_none() {
            self.seat = Some(seat);
            crate::idle::seat_ready(self);
            crate::clipboard::seat_ready(self);
            crate::dnd::seat_ready(self);
        }
    }
    fn new_capability(&mut self, _: &Connection, qh: &QueueHandle<Self>, seat: wl_seat::WlSeat, cap: Capability) {
        // Only the person's seat (a test seat of luneo-wm never comes here, see capture::testseat;
        // a second seat of any kind doesn't replace the first one's devices).
        if crate::capture::testseat::is_test_seat(&seat) || self.seat.as_ref().is_some_and(|s| s != &seat) {
            return;
        }
        // Seats bound at startup never pass through new_seat.
        if self.seat.is_none() {
            self.seat = Some(seat.clone());
            crate::idle::seat_ready(self);
            crate::clipboard::seat_ready(self);
            crate::dnd::seat_ready(self);
        }
        if cap == Capability::Pointer && self.pointer.is_none()
            && let Ok(p) = self.seat_state.get_pointer(qh, &seat) {
                let shape = self.cursor_shape.as_ref().map(|m| m.get_shape_device(&p, qh));
                self.pointer = Some((p, shape));
            }
        if cap == Capability::Keyboard && self.keyboard.is_none() {
            // Key repeat is the client's job on Wayland: sctk runs a timer on our loop while a
            // key is held (rate and delay from the compositor).
            let repeat = Box::new(|app: &mut App, _: &wl_keyboard::WlKeyboard, e: KeyEvent| {
                // After a slow frame the repeat timer can fire before the key's release, which
                // still waits unread on the socket: that gave stray letters while typing. Skip the
                // tick then (a key really held repeats on the next one).
                if app.wayland_unread() {
                    return;
                }
                let k = app.key_in(e);
                ui::input(app, Input::Key(k));
            });
            match self.seat_state.get_keyboard_with_repeat(qh, &seat, None, self.handle.clone(), repeat) {
                Ok(k) => self.keyboard = Some(k),
                Err(e) => eprintln!("luneod: keyboard: {e}"),
            }
        }
    }
    fn remove_capability(&mut self, _: &Connection, _: &QueueHandle<Self>, seat: wl_seat::WlSeat, cap: Capability) {
        // Another seat losing a capability is no change of ours (B-12: a test seat's went away and
        // released the person's pointer and keyboard).
        if self.seat.as_ref() != Some(&seat) {
            return;
        }
        if cap == Capability::Pointer
            && let Some((p, shape)) = self.pointer.take()
        {
            if let Some(s) = shape {
                s.destroy();
            }
            p.release();
        }
        if cap == Capability::Keyboard
            && let Some(k) = self.keyboard.take()
        {
            k.release();
        }
    }
    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl App {
    /// The hand cursor over something clickable, the arrow elsewhere (luneo's own surfaces).
    pub fn set_hand(&mut self, hand: bool) {
        if self.cursor_hand == hand {
            return;
        }
        self.cursor_hand = hand;
        if let Some((_, Some(shape))) = &self.pointer {
            let s = if hand { wp_cursor_shape_device_v1::Shape::Pointer } else { wp_cursor_shape_device_v1::Shape::Default };
            shape.set_shape(self.pointer_serial, s);
        }
    }
}

impl PointerHandler for App {
    fn pointer_frame(&mut self, _: &Connection, _: &QueueHandle<Self>, ptr: &wl_pointer::WlPointer, events: &[PointerEvent]) {
        // A luneo-wm test seat's pointer (capture::testseat) on luneod's surfaces of its output:
        // same input, but the cursor and serials stay the person's seat's.
        let ours = self.pointer.as_ref().is_some_and(|(p, _)| p == ptr);
        if !ours {
            return self.test_pointer_frame(events);
        }
        for e in events {
            let Some(role) = self.role_of(&e.surface) else { continue };
            // A lane's mirror forwards the person's pointer to its test monitor (B-196).
            if let Role::Preview(n) = &role
                && !matches!(e.kind, PointerEventKind::Enter { .. } | PointerEventKind::Leave { .. })
            {
                let n = n.clone();
                crate::capture::preview::pointer(self, &n, e);
                continue;
            }
            let (x, y) = e.position;
            // Motion, clicks and scrolls outside the focused surface (see route_pointer).
            let (role, x, y) = match e.kind {
                PointerEventKind::Motion { .. } | PointerEventKind::Press { .. } | PointerEventKind::Axis { .. } => {
                    self.route_pointer(role, x, y)
                }
                _ => (role, x, y),
            };
            match e.kind {
                PointerEventKind::Enter { serial } => {
                    // The screensaver shows no pointer (Take 9 #47: it stood still over the picture).
                    if let (Role::Saver(_), Some((p, _))) = (&role, &self.pointer) {
                        p.set_cursor(serial, None, 0, 0);
                    } else if let Some((_, Some(shape))) = &self.pointer {
                        let s = if matches!(role, Role::Capture(_)) {
                            wp_cursor_shape_device_v1::Shape::Crosshair
                        } else {
                            wp_cursor_shape_device_v1::Shape::Default
                        };
                        shape.set_shape(serial, s);
                    }
                    self.pointer_serial = serial;
                    self.cursor_hand = false;
                    self.pointer_at = Some(PointerAt { role: role.clone(), x, y });
                    ui::input(self, Input::Enter(role.clone()));
                    ui::input(self, Input::Motion(role, x as f32, y as f32));
                }
                PointerEventKind::Leave { .. } => {
                    if self.pointer_at.as_ref().is_some_and(|p| p.role == role) {
                        self.pointer_at = None;
                    }
                    ui::input(self, Input::Leave(role));
                }
                PointerEventKind::Motion { .. } => {
                    self.pointer_at = Some(PointerAt { role: role.clone(), x, y });
                    // A held volume bar follows the motion: the agent's drag changes it.
                    self.as_input_origin(|app| ui::input(app, Input::Motion(role, x as f32, y as f32)));
                }
                // BTN_LEFT
                PointerEventKind::Press { button: 0x110, serial, .. } => {
                    self.press_serial = serial;
                    self.as_input_origin(|app| ui::input(app, Input::Click(role, x as f32, y as f32)))
                }
                // BTN_RIGHT
                PointerEventKind::Press { button: 0x111, .. } => {
                    self.as_input_origin(|app| ui::input(app, Input::RightClick(role, x as f32, y as f32)))
                }
                PointerEventKind::Release { button: 0x110, .. } => {
                    self.as_input_origin(|app| ui::input(app, Input::Release(role, x as f32, y as f32)))
                }
                // Wheels in notches (15 px each, whatever the scroll factor), touchpads in px.
                PointerEventKind::Axis { vertical, .. } if vertical.value120 != 0 || vertical.discrete != 0 || vertical.absolute != 0.0 => {
                    let dy = match (vertical.value120, vertical.discrete) {
                        (v, _) if v != 0 => v as f32 / 120.0 * 15.0,
                        (_, d) if d != 0 => d as f32 * 15.0,
                        _ => vertical.absolute as f32,
                    };
                    ui::input(self, Input::Scroll(role, dy))
                }
                _ => {}
            }
        }
    }
}

impl App {
    /// A luneo-wm test seat's pointer: input for the luneod surface it is on (luneo-wm sends it only
    /// for surfaces on that test output), never re-targeted to the person's focused surface and
    /// never touching their pointer state, cursor or serials.
    fn test_pointer_frame(&mut self, events: &[PointerEvent]) {
        for e in events {
            let Some(role) = self.role_of(&e.surface) else { continue };
            let (x, y) = (e.position.0 as f32, e.position.1 as f32);
            let input = match e.kind {
                PointerEventKind::Enter { .. } => {
                    ui::input(self, Input::Enter(role.clone()));
                    Input::Motion(role, x, y)
                }
                PointerEventKind::Leave { .. } => Input::Leave(role),
                PointerEventKind::Motion { .. } => Input::Motion(role, x, y),
                PointerEventKind::Press { button: 0x110, .. } => Input::Click(role, x, y),
                PointerEventKind::Press { button: 0x111, .. } => Input::RightClick(role, x, y),
                PointerEventKind::Release { button: 0x110, .. } => Input::Release(role, x, y),
                _ => continue,
            };
            self.as_input_origin(|app| ui::input(app, input));
        }
    }
}

impl LayerShellHandler for App {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, layer: &LayerSurface) {
        // The compositor removed it (e.g. its output is gone): forget it, recreate on next show.
        let Some(role) = self.surfs.iter().find(|s| s.shell.layer() == Some(layer)).map(|s| s.role.clone()) else { return };
        if role == Role::Osd {
            self.osd_phase = Phase::Hidden;
            self.cancel_anim();
        }
        self.destroy(&role);
        ui::closed(self, &role);
    }

    fn configure(&mut self, _: &Connection, _: &QueueHandle<Self>, layer: &LayerSurface, cfg: LayerSurfaceConfigure, _: u32) {
        let Some(i) = self.surfs.iter().position(|s| s.shell.layer() == Some(layer)) else { return };
        let s = &mut self.surfs[i];
        let size = (cfg.new_size.0, cfg.new_size.1);
        if s.configured && s.logical == size && s.mapped {
            return; // nothing changed: no repaint, no commit
        }
        s.logical = size;
        s.configured = true;
        if s.want {
            let role = s.role.clone();
            self.redraw(&role);
        }
    }
}

impl WindowHandler for App {
    fn request_close(&mut self, _: &Connection, _: &QueueHandle<Self>, window: &Window) {
        let Some(role) = self.surfs.iter().find(|s| matches!(&s.shell, Shell::Window(w) if w == window)).map(|s| s.role.clone()) else {
            return;
        };
        self.destroy(&role);
        ui::closed(self, &role);
    }

    fn configure(&mut self, _: &Connection, _: &QueueHandle<Self>, window: &Window, cfg: WindowConfigure, _: u32) {
        let Some(i) = self.surfs.iter().position(|s| matches!(&s.shell, Shell::Window(w) if w == window)) else { return };
        let s = &mut self.surfs[i];
        let size = (
            cfg.new_size.0.map_or(s.spec.size.0, |v| v.get()),
            cfg.new_size.1.map_or(s.spec.size.1, |v| v.get()),
        );
        if s.configured && s.logical == size && s.mapped {
            return;
        }
        s.logical = size;
        s.configured = true;
        if s.want {
            let role = s.role.clone();
            self.redraw(&role);
        }
    }
}

impl ProvidesRegistryState for App {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    registry_handlers![OutputState, SeatState];
}

delegate_registry!(App);
delegate_dispatch2!(App);
