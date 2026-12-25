//! The compositor state and the Wayland protocol handlers it implements.

use std::sync::Arc;
use std::time::Instant;

use smithay::backend::allocator::dmabuf::Dmabuf;
use smithay::backend::renderer::utils::{on_commit_buffer_handler, with_renderer_surface_state};
use smithay::desktop::{
    LayerSurface, PopupKeyboardGrab, PopupKind, PopupManager, PopupPointerGrab, PopupUngrabStrategy, Space, Window,
    WindowSurfaceType, find_popup_root_surface, get_popup_toplevel_coords, layer_map_for_output,
};
use smithay::input::pointer::Focus;
use smithay::input::pointer::CursorImageStatus;
use smithay::input::{Seat, SeatHandler, SeatState};
use smithay::output::Output;
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::reexports::calloop::{LoopHandle, LoopSignal};
use smithay::reexports::wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode as DecoMode;
use smithay::reexports::wayland_server::backend::{ClientData, ClientId, DisconnectReason};
use smithay::reexports::wayland_server::protocol::{wl_buffer, wl_output, wl_seat, wl_surface::WlSurface};
use smithay::reexports::wayland_server::{Client, DisplayHandle, Resource};
use smithay::utils::{Logical, Point, Rectangle, SERIAL_COUNTER, Serial};
use smithay::wayland::buffer::BufferHandler;
use smithay::wayland::compositor::{
    CompositorClientState, CompositorHandler, CompositorState, get_parent, is_sync_subsurface, with_states,
};
use smithay::wayland::dmabuf::{DmabufGlobal, DmabufHandler, DmabufState, ImportNotifier};
use smithay::wayland::fractional_scale::{FractionalScaleHandler, FractionalScaleManagerState};
use smithay::wayland::output::{OutputHandler, OutputManagerState};
use smithay::wayland::selection::data_device::{
    ClientDndGrabHandler, DataDeviceHandler, DataDeviceState, ServerDndGrabHandler, set_data_device_focus,
};
use smithay::wayland::selection::primary_selection::{
    PrimarySelectionHandler, PrimarySelectionState, set_primary_focus,
};
use smithay::wayland::selection::SelectionHandler;
use smithay::wayland::shell::wlr_layer::{
    KeyboardInteractivity, Layer, LayerSurface as WlrLayerSurface, WlrLayerShellHandler, WlrLayerShellState,
};
use smithay::wayland::shell::xdg::decoration::{XdgDecorationHandler, XdgDecorationState};
use smithay::wayland::shell::xdg::dialog::{XdgDialogHandler, XdgDialogState};
use smithay::wayland::shell::xdg::{
    PopupSurface, PositionerState, ToplevelSurface, XdgShellHandler, XdgShellState, XdgToplevelSurfaceData,
};
use smithay::wayland::shm::{ShmHandler, ShmState};
use smithay::wayland::viewporter::ViewporterState;
use smithay::wayland::virtual_keyboard::VirtualKeyboardManagerState;
use smithay::{
    delegate_compositor, delegate_data_device, delegate_dmabuf, delegate_fractional_scale, delegate_layer_shell,
    delegate_output, delegate_primary_selection, delegate_shm, delegate_viewporter,
    delegate_xdg_decoration, delegate_xdg_shell,
};

use crate::backend::Backend;

/// Per-client data every Wayland client carries.
#[derive(Default)]
pub struct ClientState {
    pub compositor_state: CompositorClientState,
    /// The test seat id of the virtual output whose claim covered this client's process when it
    /// connected (A-14): it sees only that seat (tseat::can_view).
    pub vout: std::sync::OnceLock<u64>,
    /// Test seat ids of virtual outputs this client created with show_test_seats on (A-15): it
    /// sees them next to the person's seat (its layer surfaces there take their input).
    pub shown_seats: std::sync::Mutex<Vec<u64>>,
}

impl ClientData for ClientState {
    fn initialized(&self, _client_id: ClientId) {}
    fn disconnected(&self, _client_id: ClientId, _reason: DisconnectReason) {}
}

/// Namespace of luneo's panel (luneod, panel.rs).
const PANEL: &str = "luneo-panel";
/// The longest a clipboard helper's window keeps the keyboard from the panel (it needs milliseconds).
const HELPER_KEEPS: std::time::Duration = std::time::Duration::from_secs(3);

pub struct Wm {
    pub start: Instant,
    pub dh: DisplayHandle,
    pub handle: LoopHandle<'static, Wm>,
    pub signal: LoopSignal,
    pub socket: String,
    pub backend: Option<Backend>,
    /// The DRM/KMS backend (W5), instead of `backend`.
    pub udev: Option<crate::udev::Udev>,

    pub space: Space<Window>,
    pub popups: PopupManager,
    /// The active output (the pointer's): its camera is `camera` (W5: see screens.rs).
    pub output: Option<Output>,
    /// Every output with its parked camera (W5).
    pub screens: Vec<crate::screens::Screen>,
    /// A repaint is scheduled (an idle callback renders once, then sends frame callbacks).
    pub redraw_scheduled: bool,
    /// The way out without luneod (rescue.rs).
    pub rescue: crate::rescue::Rescue,
    /// What the person waits for, always counted (latency.rs, B-197).
    pub lat: crate::latency::Latency,
    pub div: crate::divider::Divider,
    /// Work area at the last arrangement (layer commits re-arrange only when it changed).
    /// Every output's non-exclusive zone at the last arrange (see `zones`).
    pub last_area: Vec<Rectangle<i32, Logical>>,
    /// Mapped top/overlay layer surfaces that want the keyboard (to see new ones appear).
    pub focusable_layers: Vec<WlSurface>,
    /// The window of wl-copy or wl-paste that has the keyboard for a moment (`helper_took`).
    pub helper: Option<u32>,
    /// Layer surfaces that have a buffer (a bufferless commit of one that hasn't asks for a configure).
    pub mapped_layers: Vec<WlSurface>,
    pub cursor: CursorImageStatus,
    /// The client whose surface had the pointer last: a cursor it set ends when the pointer leaves it.
    pub cursor_client: Option<smithay::reexports::wayland_server::backend::ClientId>,
    /// Where the pointer is on the output (the world moves under it in flights).
    pub pointer_screen: Point<f64, Logical>,
    /// When somebody last moved it (not luneo-wm itself, which puts it on a window that gets the focus).
    pub pointer_moved: Option<std::time::Instant>,
    /// Pointer constraints, relative pointer, shortcut inhibitors (A-06).
    pub constraints: crate::constraints::Constraints,

    /// Toplevel windows, oldest first.
    pub wins: Vec<crate::world::Win>,
    next_win: u32,
    /// Focused window ids, latest last.
    pub history: Vec<u32>,
    pub focused: Option<u32>,
    /// The apps and every monitor's view of them (B-199, stage.rs).
    pub stage: crate::stage::Stage,
    /// The view the active output shows.
    pub ws_now: Option<u32>,
    /// The monitor keys and new windows act on (SPEC 2026-12-15): the focused window's, or the
    /// one clicked or switched to last (`screens::key_of`).
    pub active_key: String,
    /// What luneod heard last of the views (proto.rs `ws_sig`).
    pub ws_sig: Vec<crate::proto::WsSig>,
    /// The app list (order, shown where) at the last relayout.
    pub apps_sig: Vec<(u32, Option<u32>)>,
    /// The app list changed: luneod hears it (apps event).
    pub apps_dirty: bool,
    /// The pairs side by side at the last relayout, each in id order.
    pub pairs: Vec<[u32; 2]>,
    pub camera: crate::camera::Camera,
    /// A timer for the next flight frame is pending.
    pub anim_timer: bool,
    /// When luneo-wm last told a client a binding was pressed (the bind's round trip, proto.rs).
    pub bind_sent: Option<std::time::Instant>,
    /// When the current flight frame was due (the beat of the next one).
    pub frame_start: Option<std::time::Instant>,
    /// luneo_wm_v1 clients and what changed since the last batch they got.
    pub proto: crate::proto::Proto,
    pub windows_dirty: std::collections::BTreeSet<u32>,
    /// The modifiers held as bind's mods (luneod was told, v23 mods_held).
    pub mods_held: u32,
    pub places_dirty: std::collections::BTreeSet<u32>,
    pub closed: Vec<u32>,
    pub ws_dirty: bool,
    pub focus_dirty: bool,
    pub camera_dirty: bool,
    /// Keys whose press went to a binding: their release must not reach a window either.
    pub suppressed: Vec<u32>,
    /// A window moved or resized with the pointer (W4, grab.rs).
    pub drag: Option<crate::grab::WinDrag>,
    /// The window a drag holds: relayout leaves it where the pointer puts it.
    pub held: Option<u32>,
    /// Modifiers held for pointer bindings by a test (luneo_wm_v1.test_mods).
    pub test_mods: u32,
    /// Live pictures of test monitors under luneod's layer surfaces (live.rs, v31).
    pub live: crate::live::Live,
    /// Screen capture sessions and toplevel handles (W7).
    pub capture: crate::capture::Capture,

    pub compositor_state: CompositorState,
    pub xdg_shell_state: XdgShellState,
    #[allow(dead_code)] // owns the global
    pub xdg_decoration_state: XdgDecorationState,
    #[allow(dead_code)] // owns the global
    pub xdg_dialog_state: XdgDialogState,
    pub layer_shell_state: WlrLayerShellState,
    pub shm_state: ShmState,
    pub dmabuf_state: DmabufState,
    pub dmabuf_global: Option<DmabufGlobal>,
    /// Explicit sync (syncobj.rs), on DRM when the device supports it.
    pub syncobj: Option<smithay::wayland::drm_syncobj::DrmSyncobjState>,
    #[allow(dead_code)] // owns the global
    pub output_manager_state: OutputManagerState,
    pub seat_state: SeatState<Wm>,
    pub data_device_state: DataDeviceState,
    pub primary_selection_state: PrimarySelectionState,
    #[allow(dead_code)] // owns the global
    pub viewporter_state: ViewporterState,
    #[allow(dead_code)] // owns the global
    pub fractional_scale_state: FractionalScaleManagerState,
    #[allow(dead_code)] // owns the global
    pub virtual_keyboard_state: VirtualKeyboardManagerState,
    pub seat: Seat<Wm>,
    /// ext-session-lock (W6, lock.rs).
    pub lock: crate::lock::Lock,
    /// ext-idle-notify and idle-inhibit (W6, idle.rs).
    pub idle: crate::idle::Idle,
    /// XWayland, started on demand (W10a, xwayland.rs).
    pub xwayland: crate::xwayland::Xwayland,
    /// The virtual outputs' X displays (B-211 step 4, xwayland.rs, xtest.rs).
    pub xtests: Vec<crate::xwayland::Xwayland>,
    /// The X window manager's own state (W10a, xwm.rs).
    pub xw: crate::xwm::Xw,
    pub xwayland_shell_state: smithay::wayland::xwayland_shell::XWaylandShellState,
    /// An empty xwayland_shell state without a global: each X server run gets a copy of its own
    /// (xwayland.rs `Xwayland::shell`, xwm.rs `xwayland_shell_state`).
    pub xshell_blank: smithay::wayland::xwayland_shell::XWaylandShellState,
    /// The X window manager Smithay asked for last (xwm.rs `xwm_state`): its server's shell state
    /// answers the next serial lookup.
    pub xshell_cur: Option<smithay::xwayland::xwm::XwmId>,
    /// Colour matrices (nightlight) and output power (W6, ctm.rs, power.rs).
    pub ctm: crate::ctm::Ctm,
    pub power: crate::power::Power,
    /// Virtual keyboards and the keymaps they gave to clients (A-04, vkbd.rs).
    pub vkbd: crate::vkbd::Vkbds,
    /// luneo.toml's luneo-wm sections (W8, config.rs).
    pub conf: crate::config::Config,
    /// Rounded corners, dimming, fades (W8, look.rs).
    pub look: crate::look::Look,
    /// xdg-activation tokens (A-07, activation.rs).
    pub activation: smithay::wayland::xdg_activation::XdgActivationState,
    /// xdg-foreign exports: which window a portal's parent_window names (B-173, foreign.rs).
    pub foreign: crate::foreign::Foreign,
    /// Protocols games use (W10b, games.rs).
    #[allow(dead_code)] // owns the globals
    pub games: crate::games::Games,
    /// The last time a person moved the keyboard to another client, and to which (activation.rs).
    pub user_focus: Option<(Serial, Option<smithay::reexports::wayland_server::backend::ClientId>)>,
    /// Keys of pressed bindings flagged release: (keycode, client, binding id, input device id);
    /// their release sends bind_released (v5, hold-to-talk).
    pub held_binds: Vec<crate::input::Held>,
    /// A binding on the Super key itself waits for Super to go up alone (B-199 S2): its key code,
    /// client, binding id and when it went down; any other key, button or wheel drops it.
    pub super_tap: Option<(u32, usize, u32, std::time::Instant)>,
    /// Super+wheel: the scroll not yet worth a step to the next / previous app.
    pub super_wheel: f64,
    /// A running capture_next_key (v8, A-11, keycap.rs).
    pub keycap: Option<crate::keycap::Capture>,
    /// Desktop zoom (set_zoom v9, A-12, zoom.rs).
    pub zoom: crate::zoom::Zoom,
    /// Virtual outputs for test desktops (luneo_wm_v1 v10, A-13).
    pub vouts: crate::vout::VOuts,
    pub netouts: crate::netout::NetOuts,
    /// Receivers of luneo-beam (B-198).
    pub beams: crate::beam::Beams,
    /// Touch points that are down (touch.rs).
    pub touch: crate::touch::Touch,
    /// A focus_window_quiet runs (A-10): no flight to a window an output shows already.

    /// wp_presentation, tearing control, cursor shape (A-10).
    #[allow(dead_code)] // owns the globals
    pub present: crate::present::Present,
    /// Nested: frames submitted so far (wp_presentation's sequence there).
    pub present_seq: u64,
    /// Connected outputs for luneo_wm_v1 v6 and disable_output (A-08, outputs.rs).
    pub outputs: crate::outputs::Outputs,
}

impl Wm {
    pub fn new(dh: DisplayHandle, handle: LoopHandle<'static, Wm>, signal: LoopSignal, socket: String) -> Wm {
        let mut seat_state = SeatState::new();
        let mut seat = seat_state.new_wl_seat(&dh, "seat0");
        let conf = crate::config::Config::load();
        crate::input::add_keyboard(&mut seat, &conf.cur.input);
        seat.add_pointer();
        seat.add_touch();
        // Test seats exist before any client connects (vout.rs `with_seats`).
        let vouts = crate::vout::VOuts::with_seats(&mut seat_state, &dh, &seat);
        Wm {
            start: Instant::now(),
            handle: handle.clone(),
            signal,
            socket,
            backend: None,
            udev: None,
            space: Space::default(),
            popups: PopupManager::default(),
            output: None,
            screens: Vec::new(),
            redraw_scheduled: false,
            rescue: Default::default(),
            lat: Default::default(),
            div: Default::default(),
            last_area: Vec::new(),
            focusable_layers: Vec::new(),
            helper: None,
            mapped_layers: Vec::new(),
            cursor: CursorImageStatus::default_named(),
            cursor_client: None,
            pointer_screen: Point::default(),
            pointer_moved: None,
            constraints: crate::constraints::Constraints::new(&dh),
            wins: Vec::new(),
            next_win: 0,
            history: Vec::new(),
            focused: None,
            stage: Default::default(),
            ws_now: None,
            active_key: String::new(),
            ws_sig: Vec::new(),
            apps_sig: Vec::new(),
            apps_dirty: false,
            pairs: Vec::new(),
            camera: crate::camera::Camera::new(),
            anim_timer: false,
            bind_sent: None,
            frame_start: None,
            proto: crate::proto::Proto::new::<Wm>(&dh),
            windows_dirty: Default::default(),
            mods_held: 0,
            places_dirty: Default::default(),
            closed: Vec::new(),
            ws_dirty: false,
            focus_dirty: false,
            camera_dirty: false,
            suppressed: Vec::new(),
            held_binds: Vec::new(),
            super_tap: None,
            super_wheel: 0.0,
            keycap: None,
            zoom: Default::default(),
            vouts,
            netouts: Default::default(),
            beams: Default::default(),
            touch: Default::default(),
            drag: None,
            held: None,
            test_mods: 0,
            live: Default::default(),
            capture: Default::default(),
            compositor_state: CompositorState::new::<Wm>(&dh),
            xdg_shell_state: XdgShellState::new::<Wm>(&dh),
            xdg_decoration_state: XdgDecorationState::new::<Wm>(&dh),
            xdg_dialog_state: XdgDialogState::new::<Wm>(&dh),
            layer_shell_state: WlrLayerShellState::new::<Wm>(&dh),
            shm_state: ShmState::new::<Wm>(&dh, vec![]),
            dmabuf_state: DmabufState::new(),
            dmabuf_global: None,
            syncobj: None,
            output_manager_state: OutputManagerState::new_with_xdg_output::<Wm>(&dh),
            seat_state,
            data_device_state: DataDeviceState::new::<Wm>(&dh),
            primary_selection_state: PrimarySelectionState::new::<Wm>(&dh),
            viewporter_state: ViewporterState::new::<Wm>(&dh),
            fractional_scale_state: FractionalScaleManagerState::new::<Wm>(&dh),
            // Only luneod may type as the user (W5, privileged.rs).
            virtual_keyboard_state: VirtualKeyboardManagerState::new::<Wm, _>(&dh, crate::privileged::virtual_keyboard(&dh)),
            seat,
            lock: crate::lock::Lock::new(&dh),
            idle: crate::idle::Idle::new(&dh, handle.clone()),
            xwayland: Default::default(),
            xtests: Vec::new(),
            xw: Default::default(),
            xwayland_shell_state: smithay::wayland::xwayland_shell::XWaylandShellState::new::<Wm>(&dh),
            xshell_blank: {
                // Made before any client connects, its global gone at once (only its empty map is used).
                let s = smithay::wayland::xwayland_shell::XWaylandShellState::new::<Wm>(&dh);
                dh.remove_global::<Wm>(s.global());
                s
            },
            xshell_cur: None,
            ctm: crate::ctm::Ctm::new(&dh),
            power: crate::power::Power::new(&dh),
            vkbd: Default::default(),
            conf,
            look: Default::default(),
            activation: smithay::wayland::xdg_activation::XdgActivationState::new::<Wm>(&dh),
            foreign: crate::foreign::Foreign::new(&dh),
            games: crate::games::Games::new(&dh),
            user_focus: None,
            present: crate::present::Present::new(&dh),
            present_seq: 0,
            outputs: Default::default(),
            dh,
        }
    }

    /// Asks for one repaint at the next quiet moment of the event loop.
    #[track_caller]
    pub fn schedule_redraw(&mut self) {
        if crate::audit::on() {
            crate::audit::asked(std::panic::Location::caller());
        }
        if self.redraw_scheduled {
            return;
        }
        self.redraw_scheduled = true;
        self.handle.insert_idle(|wm| {
            wm.redraw_scheduled = false;
            if crate::audit::on() {
                crate::audit::begin();
            }
            crate::backend::render(wm);
            if crate::audit::on() {
                crate::audit::end(wm);
            }
            crate::capture::rendered(wm);
        });
    }

    /// The window whose surface tree holds `surface` (toplevel, subsurface).
    pub fn window_for_surface(&self, surface: &WlSurface) -> Option<Window> {
        let mut root = surface.clone();
        while let Some(parent) = get_parent(&root) {
            root = parent;
        }
        // From `wins`, not the space: a hidden window isn't mapped (B-199).
        self.wins.iter().find(|w| w.surface().as_ref() == Some(&root)).map(|w| w.window.clone())
    }

    /// Every output's non-exclusive zone, in screen order: window sizes follow the smallest
    /// (`sizing_zone`), where parked outputs sit in the world follows each of them.
    pub fn zones(&self) -> Vec<Rectangle<i32, Logical>> {
        self.screens.iter().map(|s| layer_map_for_output(&s.output).non_exclusive_zone()).collect()
    }

    /// Windows moved when the work area changed (W1 name, kept for the layer code).
    pub fn arrange(&mut self) {
        self.last_area = self.zones();
        self.relayout();
    }

    /// A layer surface (the palette, the panel) or the lock has the keyboard now.
    pub fn keyboard_on_layer(&self) -> bool {
        let Some(k) = self.seat.get_keyboard() else { return false };
        let Some(s) = k.current_focus() else { return false };
        crate::screens::layer_output(self, &s).is_some() || self.lock.is_lock_surface(&s)
    }

    /// The focused window becomes `window` (activation, stacking, camera, luneod's focus) while
    /// the keyboard stays where it is (a layer surface has it, A-10).
    pub fn focus_window_keep_keyboard(&mut self, window: Option<Window>) {
        if let Some(w) = &window {
            self.space.raise_element(w, true);
        }
        for w in self.space.elements() {
            if w.set_activated(window.as_ref() == Some(w)) {
                crate::xwm::send_pending(w);
            }
        }
        let id = window.as_ref().and_then(|w| self.win_by_window(w)).map(|w| w.id);
        self.window_focused(id);
        self.restack();
        self.schedule_redraw();
    }

    /// Gives `window` the keyboard (and marks it activated), raising it.
    pub fn focus_window(&mut self, window: Option<Window>, serial: Serial) {
        // A hidden app comes back first (onto the active monitor; focus_window is a valid activation).
        if let Some(id) = window.as_ref().and_then(|w| self.win_by_window(w)).filter(|w| w.hidden && w.placed).map(|w| w.id) {
            self.set_minimized(id, 0);
        }
        if let Some(w) = &window {
            self.space.raise_element(w, true);
        }
        for w in self.space.elements() {
            let active = window.as_ref() == Some(w);
            if w.set_activated(active) {
                crate::xwm::send_pending(w);
            }
        }
        let id = window.as_ref().and_then(|w| self.win_by_window(w)).map(|w| w.id);
        let surface = id.and_then(|id| self.win(id)).and_then(|w| w.surface());
        if self.lock.locked {
            // The window is the one to come back to; the keyboard stays with the lock.
            crate::lock::focus(self);
        } else {
            let keyboard = self.seat.get_keyboard().expect("seat keyboard");
            keyboard.set_focus(self, surface, serial);
        }
        self.window_focused(id);
        // Floating windows stay above the tiled windows, a fullscreen one above all when focused.
        self.restack();
        self.schedule_redraw();
    }

    /// Gives the keyboard to a layer surface that asked for it (the panel, a palette).
    pub fn focus_layer(&mut self, surface: &WlSurface, serial: Serial) {
        if self.lock.locked {
            return crate::lock::focus(self);
        }
        let keyboard = self.seat.get_keyboard().expect("seat keyboard");
        keyboard.set_focus(self, Some(surface.clone()), serial);
    }
}

impl BufferHandler for Wm {
    fn buffer_destroyed(&mut self, _buffer: &wl_buffer::WlBuffer) {}
}

impl CompositorHandler for Wm {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.compositor_state
    }

    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        if let Some(x) = client.get_data::<smithay::xwayland::XWaylandClientData>() {
            return &x.compositor_state;
        }
        &client.get_data::<ClientState>().expect("client state").compositor_state
    }

    fn new_surface(&mut self, surface: &WlSurface) {
        crate::syncobj::new_surface(surface);
        crate::games::new_surface(surface);
    }

    fn commit(&mut self, surface: &WlSurface) {
        on_commit_buffer_handler::<Self>(surface);
        let mut root = surface.clone();
        while let Some(parent) = get_parent(&root) {
            root = parent;
        }
        // A popup's window (A-14: popups of a virtual output's windows).
        let root = crate::vout::tree_root(self, &root);
        if !is_sync_subsurface(surface) {
            // Minimized windows commit too (A-10): `wins`, not the space.
            if let Some(w) = self.wins.iter().find(|w| w.surface().as_ref() == Some(&root)) {
                w.window.on_commit();
            } else if let Some(w) = self.xw.ors.iter().find(|w| w.x11_surface().and_then(|x| x.wl_surface()).as_ref() == Some(&root)) {
                w.on_commit();
            } else {
                crate::vout::committed(self, &root);
            }
        }
        if self.lock.is_lock_surface(surface) {
            // Its first buffer: the pointer over it gets to it.
            crate::lock::committed(self);
        }
        self.toplevel_commit(surface);
        crate::games::surface_committed(self, surface);
        // An input its client waited to answer (latency.rs, B-197).
        let wins = &self.wins;
        self.lat.committed(surface, || wins.iter().find(|w| w.surface().as_ref() == Some(&root)).map(|w| w.app_id.clone()).unwrap_or_default());
        if *surface == root {
            crate::games::committed(self, &root);
        }
        crate::grab::commit(self, surface);
        self.layer_commit(surface);
        self.popups.commit(surface);
        if let Some(popup) = self.popups.find_popup(surface) {
            if let PopupKind::Xdg(xdg) = &popup {
                if !xdg.is_initial_configure_sent() {
                    let _ = xdg.send_configure();
                }
            }
        }
        // A window of a virtual output (A-13) repaints no real output (also its first commit, when
        // it just went there).
        if !crate::vout::owns(self, &root) || crate::live::shows_root(self, &root) {
            self.schedule_redraw();
        }
        crate::beam::committed(self, &root);
    }
}

impl Wm {
    /// A new toplevel's first commit gets its initial configure.
    fn toplevel_commit(&mut self, surface: &WlSurface) {
        let Some(window) = self.wins.iter().find(|w| w.surface().as_ref() == Some(surface)).map(|w| w.window.clone())
        else {
            return;
        };
        // Placed at its first commit (whatever configures went out before: a client that asks to
        // be maximized before it commits already got one).
        // A virtual output takes windows with its app_id before anything else (A-13).
        if self.win_by_window(&window).is_some_and(|w| !w.placed) && crate::vout::claim(self, &window) {
            return;
        }
        if let Some(id) = self.win_by_window(&window).filter(|w| !w.placed).map(|w| w.id) {
            self.first_place(id);
        }
        let initial_sent = with_states(surface, |states| {
            states.data_map.get::<XdgToplevelSurfaceData>().map(|d| d.lock().unwrap().initial_configure_sent)
        });
        if initial_sent == Some(false) {
            if let Some(t) = window.toplevel() {
                t.send_configure();
            }
        }
        // A new size (after a resize, floating, fullscreen): luneod hears the window's place again.
        let size = window.geometry().size;
        // Its new size is there: a held change may show now (world.rs `Held`).
        self.held_commit(&window);
        if let Some(w) = self.wins.iter_mut().find(|w| w.window == window && w.placed && w.size != (size.w, size.h)) {
            w.size = (size.w, size.h);
            let id = w.id;
            // A dialog centred over its parent: its own size is known now.
            let recentre = w.centred;
            let app = w.parent.is_none();
            self.places_dirty.insert(id);
            if recentre && app && size.w > 0 && size.h > 0 {
                self.centre_app(id);
            }
            if recentre {
                self.relayout();
            }
            crate::proto::changed(self);
        }
    }

    /// A new toplevel's placement, its focus and its initial configure (unless one went out).
    pub fn first_place(&mut self, id: u32) {
        let Some(window) = self.win(id).filter(|w| !w.placed).map(|w| w.window.clone()) else { return };
        self.place_new(id);
        if crate::world::clipboard_helper(&crate::xwm::names(&window).0) {
            self.helper_took(id);
        }
        // Not one that opened minimized.
        if self.win(id).is_some_and(|w| !w.hidden) {
            self.focus_window(Some(window.clone()), SERIAL_COUNTER.next_serial());
        }
        let Some(toplevel) = window.toplevel().cloned() else { return };
        // A floating window picks its size itself: at most what there is (os-tester 0.8.0 E1).
        if self.win(id).is_some_and(|w| w.floating) {
            let room = crate::screens::room(self);
            toplevel.with_pending_state(|s| s.bounds = room);
        }
        let initial_sent = with_states(toplevel.wl_surface(), |states| {
            states.data_map.get::<XdgToplevelSurfaceData>().map(|d| d.lock().unwrap().initial_configure_sent)
        });
        if initial_sent == Some(false) {
            toplevel.send_configure();
        }
    }

    /// wl-copy's window `id` takes the keyboard: it keeps it until it closes, `HELPER_KEEPS` at most. The panel's next
    /// frame would take it back, and a selection that arrives after that is dropped without a word: the copy is lost.
    fn helper_took(&mut self, id: u32) {
        self.helper = Some(id);
        let _ = self.handle.insert_source(Timer::from_duration(HELPER_KEEPS), move |_, _, wm: &mut Wm| {
            wm.helper_done(id);
            TimeoutAction::Drop
        });
    }

    fn helper_done(&mut self, id: u32) {
        if self.helper == Some(id) {
            self.helper = None;
            self.layer_focus();
        }
    }

    /// Layer surfaces: initial configure, re-arrangement when their size or zone changes.
    fn layer_commit(&mut self, surface: &WlSurface) {
        // A virtual output's (A-15): its own map, test seat and frame clock.
        if crate::vout::layer_commit(self, surface) {
            return;
        }
        let Some(output) = crate::screens::layer_output(self, surface) else { return };
        let mut map = layer_map_for_output(&output);
        let Some(layer) = map.layer_for_surface(surface, WindowSurfaceType::TOPLEVEL).cloned() else { return };
        let initial_sent = with_states(surface, |states| {
            states
                .data_map
                .get::<smithay::wayland::shell::wlr_layer::LayerSurfaceData>()
                .map(|d| d.lock().unwrap().initial_configure_sent)
        }) == Some(true);
        map.arrange();
        // A commit without a buffer asks for a configure: the first one, and after the client
        // unmapped the surface with a null buffer (it starts over as after get_layer_surface;
        // luneod reuses its panel surface that way).
        let has_buffer = with_renderer_surface_state(surface, |s| s.buffer().is_some()).unwrap_or(false);
        if has_buffer {
            if !self.mapped_layers.contains(surface) {
                self.mapped_layers.push(surface.clone());
            }
        } else if !initial_sent || !self.mapped_layers.contains(surface) {
            layer.layer_surface().send_configure();
        }
        if !has_buffer {
            self.mapped_layers.retain(|s| s != surface);
        }
        drop(map);
        // Windows move only when an exclusive zone changed (on any output), not on every panel
        // frame.
        if self.zones() != self.last_area {
            self.arrange();
        }
        self.layer_focus();
    }

    /// Keyboard focus for layer surfaces, as wlroots compositors do it: a top/overlay surface
    /// that wants the keyboard (exclusive or on demand) gets it when it appears; an exclusive one
    /// keeps it; when the focused one goes away or stops wanting it, the active window gets it back.
    pub fn layer_focus(&mut self) {
        if self.lock.locked {
            // The lock keeps the keyboard; unlocking runs this again.
            return;
        }
        if self.helper.is_some() && self.helper == self.focused {
            // Runs again when it is done (helper_done).
            return;
        }
        let Some(output) = self.output.clone() else { return };
        // Every output's layers (the active one's first): a panel may sit on another output.
        let outputs: Vec<Output> = std::iter::once(output.clone())
            .chain(self.screens.iter().map(|s| s.output.clone()).filter(|o| *o != output))
            .collect();
        let wanting: Vec<(WlSurface, KeyboardInteractivity, bool)> = {
            // Overlay before top, newest first within a layer.
            let mut v = Vec::new();
            for output in &outputs {
                let map = layer_map_for_output(output);
                for layer in [Layer::Overlay, Layer::Top] {
                    for l in crate::layers::stack(&map, layer, &self.mapped_layers).iter().rev() {
                        let k = l.cached_state().keyboard_interactivity;
                        let mapped = with_renderer_surface_state(l.wl_surface(), |s| s.buffer().is_some()).unwrap_or(false);
                        if mapped && k != KeyboardInteractivity::None {
                            v.push((l.wl_surface().clone(), k, self.layer_holds(l, output)));
                        }
                    }
                }
            }
            v
        };
        let keyboard = self.seat.get_keyboard().expect("seat keyboard");
        let focus = keyboard.current_focus();
        let exclusive = wanting.iter().find(|(_, _, holds)| *holds).map(|(s, ..)| s.clone());
        let new = wanting.iter().find(|(s, ..)| !self.focusable_layers.contains(s)).map(|(s, ..)| s.clone());
        let focus_is_layer = focus.as_ref().is_some_and(|f| crate::screens::layer_output(self, f).is_some());
        let focus_still_wants = focus.as_ref().is_some_and(|f| wanting.iter().any(|(s, ..)| s == f));
        self.focusable_layers = wanting.into_iter().map(|(s, ..)| s).collect();
        let serial = SERIAL_COUNTER.next_serial();
        if let Some(s) = exclusive.or(new) {
            if focus.as_ref() != Some(&s) {
                self.focus_layer(&s, serial);
            }
        } else if focus_is_layer && !focus_still_wants {
            let back = self.active_window();
            self.focus_window(back, serial);
        }
    }

    /// The window that gets the keyboard back (a layer or the lock let it go): the focused one,
    /// else the latest the active monitor shows. Never a hidden one: giving the keyboard back
    /// must not change what a monitor shows (an empty view stays empty).
    pub fn active_window(&self) -> Option<Window> {
        let seen = |id: &u32| self.win(*id).is_some_and(|w| !w.hidden && w.placed);
        let here = |id: &u32| self.ws_now.is_some() && self.view_of_win(*id) == self.ws_now;
        self.focused
            .filter(seen)
            .or_else(|| self.history.iter().rev().copied().find(|id| here(id) && seen(id)))
            .and_then(|id| self.win(id))
            .map(|w| w.window.clone())
    }

    /// Whether `l` keeps the keyboard whatever is clicked. luneo's panel does so only while its monitor is the active
    /// one: on another one the keyboard follows the mouse, and the panel gets it back with the pointer.
    fn layer_holds(&self, l: &smithay::desktop::LayerSurface, output: &Output) -> bool {
        l.cached_state().keyboard_interactivity == KeyboardInteractivity::Exclusive
            && (l.namespace() != PANEL || crate::screens::key_of(output) == self.active_key)
    }

    /// luneo's panel when it is open: its surface and monitor.
    pub fn panel(&self) -> Option<(WlSurface, Output)> {
        self.screens.iter().find_map(|s| {
            let map = layer_map_for_output(&s.output);
            let l = map.layers_on(Layer::Overlay).find(|l| {
                l.namespace() == PANEL
                    && l.cached_state().keyboard_interactivity == KeyboardInteractivity::Exclusive
                    && with_renderer_surface_state(l.wl_surface(), |s| s.buffer().is_some()).unwrap_or(false)
            })?;
            Some((l.wl_surface().clone(), s.output.clone()))
        })
    }

    /// An exclusive top/overlay layer holds the keyboard: clicks on windows must not take it.
    pub fn exclusive_layer(&self) -> bool {
        // On any output: layer_focus gives an exclusive one the keyboard wherever it sits, so a
        // click on another output must not take it away.
        self.screens.iter().any(|s| {
            let map = layer_map_for_output(&s.output);
            [Layer::Overlay, Layer::Top].into_iter().any(|layer| {
                map.layers_on(layer).any(|l| {
                    self.layer_holds(l, &s.output)
                        && with_renderer_surface_state(l.wl_surface(), |s| s.buffer().is_some()).unwrap_or(false)
                })
            })
        })
    }
}

impl XdgShellHandler for Wm {
    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.xdg_shell_state
    }

    fn new_toplevel(&mut self, surface: ToplevelSurface) {
        // Placed at its first commit, once app id, parent and size limits are known.
        let pid = self
            .dh
            .get_client(surface.wl_surface().id())
            .ok()
            .and_then(|c| c.get_credentials(&self.dh).ok())
            .map_or(0, |c| c.pid);
        self.add_window(Window::new_wayland_window(surface), pid, pid);
    }

    fn toplevel_destroyed(&mut self, surface: ToplevelSurface) {
        if crate::vout::destroyed(self, &surface) {
            return;
        }
        let Some(pos) = self.wins.iter().position(|w| w.window.toplevel() == Some(&surface)) else { return };
        self.remove_window(pos);
    }

    fn title_changed(&mut self, surface: ToplevelSurface) {
        self.names_changed(&surface);
    }

    fn app_id_changed(&mut self, surface: ToplevelSurface) {
        self.names_changed(&surface);
    }

    fn new_popup(&mut self, surface: PopupSurface, positioner: PositionerState) {
        surface.with_pending_state(|s| s.geometry = positioner.get_geometry());
        self.unconstrain_popup(&surface);
        let minimized = self.popup_of_minimized(&surface);
        let _ = self.popups.track_popup(PopupKind::Xdg(surface.clone()));
        // A popup of a virtual output's window is on that output (A-14).
        if let Some(output) = crate::vout::output_of_surface(self, surface.wl_surface()) {
            output.enter(surface.wl_surface());
            self.send_scale(surface.wl_surface());
        }
        if minimized {
            // A menu of a window nobody sees: dismissed at once (A-10).
            surface.send_popup_done();
        }
    }

    fn reposition_request(&mut self, surface: PopupSurface, positioner: PositionerState, token: u32) {
        surface.with_pending_state(|s| {
            s.geometry = positioner.get_geometry();
            s.positioner = positioner;
        });
        self.unconstrain_popup(&surface);
        surface.send_repositioned(token);
    }

    /// A menu takes keyboard and pointer until it closes (a click outside dismisses it).
    fn grab(&mut self, surface: PopupSurface, seat: wl_seat::WlSeat, serial: Serial) {
        if self.lock.locked {
            // Nothing takes the input from the lock (a menu opened behind it is dismissed).
            surface.send_popup_done();
            return;
        }
        if self.popup_of_minimized(&surface) {
            // Nor a menu of a minimized window (A-10).
            surface.send_popup_done();
            return;
        }
        let Some(seat) = Seat::<Wm>::from_resource(&seat) else { return };
        // A virtual output's window grabs only its own test seat: a client that still holds the
        // person's seat (connected before its claim) gets no grab there (A-14 review).
        if let Ok(root) = find_popup_root_surface(&PopupKind::Xdg(surface.clone()))
            && crate::vout::owns(self, &root)
            && !crate::tseat::is_test(self, &seat)
        {
            surface.send_popup_done();
            return;
        }
        let kind = PopupKind::Xdg(surface);
        let Ok(root) = find_popup_root_surface(&kind) else { return };
        let Ok(mut grab) = self.popups.grab_popup(root, kind, &seat, serial) else { return };
        if let Some(keyboard) = seat.get_keyboard() {
            if keyboard.is_grabbed()
                && !(keyboard.has_grab(serial) || keyboard.has_grab(grab.previous_serial().unwrap_or(serial)))
            {
                grab.ungrab(PopupUngrabStrategy::All);
                return;
            }
            keyboard.set_focus(self, grab.current_grab(), serial);
            keyboard.set_grab(self, PopupKeyboardGrab::new(&grab), serial);
        }
        if let Some(pointer) = seat.get_pointer() {
            if pointer.is_grabbed()
                && !(pointer.has_grab(serial) || pointer.has_grab(grab.previous_serial().unwrap_or_else(|| grab.serial())))
            {
                grab.ungrab(PopupUngrabStrategy::All);
                return;
            }
            pointer.set_grab(self, PopupPointerGrab::new(&grab), serial, Focus::Keep);
        }
    }

    // A tiled window fills its workspace's tiling area (A-07). Either way the answer carries the state, never before the window's first
    // commit (the initial configure comes then).
    fn maximize_request(&mut self, surface: ToplevelSurface) {
        let id = self.wins.iter().find(|w| w.window.toplevel() == Some(&surface)).map(|w| w.id);
        let changed = id.is_some_and(|id| self.wish_maximized(id));
        if !changed && surface.is_initial_configure_sent() {
            surface.send_configure();
        }
    }

    fn unmaximize_request(&mut self, surface: ToplevelSurface) {
        let id = self.wins.iter().find(|w| w.window.toplevel() == Some(&surface)).map(|w| w.id);
        let changed = id.is_some_and(|id| self.set_maximized(id, 0));
        if !changed && surface.is_initial_configure_sent() {
            surface.send_configure();
        }
    }

    /// The client minimizes itself: its app is hidden (B-199; the list and Super+1–9 bring it
    /// back, with or without luneod).
    fn minimize_request(&mut self, surface: ToplevelSurface) {
        let Some(id) = self.wins.iter().find(|w| w.window.toplevel() == Some(&surface)).map(|w| w.id) else { return };
        self.set_minimized(id, 1);
    }

    /// Fullscreen on the output its workspace lies on, or pseudo fullscreen (pseudofs.rs).
    fn fullscreen_request(&mut self, surface: ToplevelSurface, _output: Option<wl_output::WlOutput>) {
        if crate::vout::fullscreen(self, &surface, true) {
            return;
        }
        let Some(id) = self.wins.iter().find(|w| w.window.toplevel() == Some(&surface)).map(|w| w.id) else { return };
        let was = self.win(id).is_some_and(|w| w.fullscreen || w.pseudo_fs);
        self.app_fullscreen(id, true);
        // Already fullscreen (or not placed yet with the configure sent): answer with the state.
        if was && surface.is_initial_configure_sent() {
            surface.send_configure();
        }
    }

    fn unfullscreen_request(&mut self, surface: ToplevelSurface) {
        if crate::vout::fullscreen(self, &surface, false) {
            return;
        }
        let Some(id) = self.wins.iter().find(|w| w.window.toplevel() == Some(&surface)).map(|w| w.id) else { return };
        let was = self.win(id).is_some_and(|w| w.fullscreen || w.want_fullscreen || w.pseudo_fs);
        self.app_fullscreen(id, false);
        if !was && surface.is_initial_configure_sent() {
            surface.send_configure();
        }
    }

    /// A client-side drag (title bar): floating windows move with the pointer.
    fn move_request(&mut self, surface: ToplevelSurface, _seat: wl_seat::WlSeat, serial: Serial) {
        if !self.button_held_for(&surface, serial) {
            return;
        }
        let Some(id) = self.wins.iter().find(|w| w.window.toplevel() == Some(&surface)).map(|w| w.id) else { return };
        crate::grab::start(self, id, crate::grab::Kind::Move, None);
    }

    fn resize_request(
        &mut self,
        surface: ToplevelSurface,
        _seat: wl_seat::WlSeat,
        serial: Serial,
        edges: smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::ResizeEdge,
    ) {
        if !self.button_held_for(&surface, serial) {
            return;
        }
        let Some(id) = self.wins.iter().find(|w| w.window.toplevel() == Some(&surface)).map(|w| w.id) else { return };
        crate::grab::start(self, id, crate::grab::Kind::Resize, Some(crate::grab::edges_of(edges)));
    }
}

impl Wm {
    /// A window of either kind joins (placed at its first buffer).
    pub fn add_window(&mut self, window: Window, pid: i32, client_pid: i32) {
        self.next_win += 1;
        self.wins.push(crate::world::Win {
            id: self.next_win,
            window: window.clone(),
            placed: false,
            floating: false,
            float_at: Point::default(),
            float_size: None,
            fullscreen: false,
            want_fullscreen: false,
            pseudo_fs: false,
            own: None,
            draws: None,
            fs_shape: None,
            band: smithay::backend::renderer::element::Id::new(),
            maximized: false,
            urgent: false,
            hidden: false,
            parent: None,
            parent_at: None,
            centred: false,
            fs_at: None,
            before_fs: None,
            held: None,
            size: (0, 0),
            app_id: String::new(),
            title: String::new(),
            pid,
            client_pid,
            ruled: Default::default(),
            placed_at: None,
            dimmed: false,
            modal: false,
            game: false,
        });
        self.space.map_element(window, (-100_000, -100_000), false);
    }

    /// A window of either kind went (closed, unmapped, its client gone).
    pub fn remove_window(&mut self, pos: usize) {
        // Its last picture fades out where it was (W8).
        let window = self.wins[pos].window.clone();
        crate::look::closing(self, &window);
        let w = self.wins.remove(pos);
        crate::look::closed(self, w.id);
        if self.held == Some(w.id) || self.drag.as_ref().is_some_and(|d| d.win == w.id) {
            self.drag = None;
            self.held = None;
        }
        self.space.unmap_elem(&w.window);
        let ws = self.stage.remove(w.id).or_else(|| w.parent.and_then(|p| self.view_of_win(p)));
        self.ws_dirty = true;
        self.apps_dirty = true;
        // Its dialogs stay as floating apps of their own.
        let orphans: Vec<u32> = self.wins.iter().filter(|o| o.parent == Some(w.id)).map(|o| o.id).collect();
        for o in orphans {
            if let Some(d) = self.wins.iter_mut().find(|d| d.id == o) {
                d.parent = None;
                d.centred = false;
                d.parent_at = None;
            }
            let home = self.active_key.clone();
            self.stage.add(o, "", &home);
            let at = self.win(o).map(|d| d.float_at).unwrap_or_default();
            if let Some(v) = ws.or_else(|| self.active_ws()) {
                self.stage.show(o, v, false);
                self.stage.float(o, (at.x as f64, at.y as f64));
            }
        }
        self.history.retain(|h| *h != w.id);
        self.closed.push(w.id);
        self.windows_dirty.remove(&w.id);
        self.places_dirty.remove(&w.id);
        let was_focused = self.focused == Some(w.id);
        if was_focused {
            self.focused = None;
        }
        self.relayout();
        if was_focused {
            // A dialog gives the keyboard back to its parent, an app to its view's front app.
            let next = w.parent.filter(|p| self.win(*p).is_some_and(|p| !p.hidden)).or_else(|| {
                ws.and_then(|v| self.stage.view(v)).and_then(|v| v.front(&self.stage.apps)).or_else(|| self.next_focus(ws))
            });
            let next = next.and_then(|id| self.win(id)).map(|w| w.window.clone());
            self.focus_window(next, SERIAL_COUNTER.next_serial());
        }
        // The pointer finds what lies under it now: the closed window's cursor shape ends there,
        // not at the next move.
        if self.drag.is_none() {
            let time = self.start.elapsed().as_millis() as u32;
            crate::input::pointer_to(self, self.pointer_screen, time);
        }
        self.helper_done(w.id);
        crate::proto::changed(self);
    }

    /// Whether a popup belongs to a minimized window (its root surface is one).
    /// Also a window of a virtual output (A-13 review): its menus could take the person's keyboard
    /// and pointer, so they are dismissed like a minimized window's.
    fn popup_of_minimized(&self, popup: &PopupSurface) -> bool {
        let Ok(root) = find_popup_root_surface(&PopupKind::Xdg(popup.clone())) else { return false };
        // A virtual output's windows keep their popups (A-14), its orphans don't.
        self.wins.iter().any(|w| w.hidden && w.surface().as_ref() == Some(&root)) || crate::vout::orphaned(self, &root)
    }

    /// A client's move/resize request names the press of a button still held on its window (a
    /// window-menu "Move" sent with a key serial is refused: nothing would end it).
    fn button_held_for(&self, surface: &ToplevelSurface, serial: Serial) -> bool {
        let Some(pointer) = self.seat.get_pointer() else { return false };
        if !pointer.has_grab(serial) {
            return false;
        }
        pointer.grab_start_data().and_then(|d| d.focus).is_some_and(|(s, _)| {
            s.id().same_client_as(&surface.wl_surface().id())
        })
    }

    /// A window's title or app id changed: luneod hears it (placed windows only).
    fn names_changed(&mut self, surface: &ToplevelSurface) {
        let Some(id) = self.wins.iter().find(|w| w.window.toplevel() == Some(surface)).map(|w| w.id) else { return };
        let Some((app_id, title)) = self.win(id).map(|w| crate::xwm::names(&w.window)) else { return };
        self.set_names(id, app_id, title);
    }

    /// Window `id` is called this now (either kind).
    pub fn set_names(&mut self, id: u32, app_id: String, title: String) {
        let Some(w) = self.wins.iter_mut().find(|w| w.id == id) else { return };
        if w.app_id == app_id && w.title == title {
            return;
        }
        w.app_id = app_id;
        w.title = title;
        if w.placed {
            self.windows_dirty.insert(id);
            crate::proto::changed(self);
            // A title set right after mapping: the window rules look again.
            self.rules_late(id);
        }
    }

    /// Keeps a popup inside the output (flipped/slid by its positioner rules).
    fn unconstrain_popup(&self, popup: &PopupSurface) {
        let Ok(root) = find_popup_root_surface(&PopupKind::Xdg(popup.clone())) else { return };
        // A virtual output's window (A-14): its geometry starts at the output's top-left.
        if let Some(output) = crate::vout::output_of_surface(self, &root) {
            let (w, h) = crate::screens::size_of(&output);
            let mut target = Rectangle::<i32, Logical>::from_size((w, h).into());
            // A layer surface's popup (A-15): relative to where the layer surface sits.
            target.loc -= crate::vout::layer_loc(self, &root).unwrap_or_default();
            target.loc -= get_popup_toplevel_coords(&PopupKind::Xdg(popup.clone()));
            popup.with_pending_state(|s| s.geometry = s.positioner.get_unconstrained_geometry(target));
            return;
        }
        let Some(window) = self.window_for_surface(&root) else {
            // A layer surface's popup: constrain to the output the layer sits on.
            let Some(output) = crate::screens::layer_output(self, &root) else { return };
            let output = &output;
            let map = layer_map_for_output(output);
            let Some(layer) = map.layer_for_surface(&root, WindowSurfaceType::TOPLEVEL) else { return };
            let Some(geo) = map.layer_geometry(layer) else { return };
            let out = self.space.output_geometry(output).unwrap_or_default();
            let mut target = out;
            target.loc -= geo.loc;
            target.loc -= get_popup_toplevel_coords(&PopupKind::Xdg(popup.clone()));
            popup.with_pending_state(|s| s.geometry = s.positioner.get_unconstrained_geometry(target));
            return;
        };
        // The output that shows the window (a parked one too), else the active one.
        let Some(output) = crate::screens::showing_output(self, &window) else { return };
        let out = self.space.output_geometry(&output).unwrap_or_default();
        let win_loc = self.space.element_location(&window).unwrap_or_default();
        let mut target = out;
        target.loc -= win_loc + window.geometry().loc;
        target.loc -= get_popup_toplevel_coords(&PopupKind::Xdg(popup.clone()));
        popup.with_pending_state(|s| s.geometry = s.positioner.get_unconstrained_geometry(target));
    }
}

impl XdgDecorationHandler for Wm {
    fn new_decoration(&mut self, toplevel: ToplevelSurface) {
        // luneo draws no title bars: windows go without decorations of their own either.
        toplevel.with_pending_state(|s| s.decoration_mode = Some(DecoMode::ServerSide));
    }
    fn request_mode(&mut self, toplevel: ToplevelSurface, _mode: DecoMode) {
        toplevel.with_pending_state(|s| s.decoration_mode = Some(DecoMode::ServerSide));
        if toplevel.is_initial_configure_sent() {
            toplevel.send_pending_configure();
        }
    }
    fn unset_mode(&mut self, toplevel: ToplevelSurface) {
        self.request_mode(toplevel, DecoMode::ServerSide);
    }
}

/// xdg-dialog-v1: a modal dialog darkens the window it belongs to (`[look]` dim_modal, look.rs).
impl XdgDialogHandler for Wm {
    fn modal_changed(&mut self, toplevel: ToplevelSurface, is_modal: bool) {
        if let Some(w) = self.wins.iter_mut().find(|w| w.window.toplevel() == Some(&toplevel)) {
            w.modal = is_modal;
            if crate::backend::debug() {
                eprintln!("luneo-wm: window {} modal {is_modal}", w.id);
            }
        }
        self.schedule_redraw();
    }
}

impl WlrLayerShellHandler for Wm {
    fn shell_state(&mut self) -> &mut WlrLayerShellState {
        &mut self.layer_shell_state
    }

    fn new_layer_surface(
        &mut self,
        surface: WlrLayerSurface,
        output: Option<wl_output::WlOutput>,
        _layer: Layer,
        namespace: String,
    ) {
        // The output the client asked for, else the active one. One that is gone (a client that
        // reacts to `closed` before it sees the global go) is refused: closed again, at once.
        let asked = output.as_ref().and_then(Output::from_resource);
        // A virtual output takes its creator's layer surfaces only (A-15).
        if let Some(o) = &asked
            && crate::vout::new_layer(self, o, surface.clone(), namespace.clone())
        {
            return;
        }
        if let Some(o) = &asked
            && !self.screens.iter().any(|s| &s.output == o)
        {
            surface.send_close();
            return;
        }
        let Some(output) = asked.or_else(|| self.output.clone()) else {
            surface.send_close();
            return;
        };
        let mut map = layer_map_for_output(&output);
        if let Err(e) = map.map_layer(&LayerSurface::new(surface, namespace)) {
            eprintln!("luneo-wm: layer surface refused: {e}");
        }
    }

    fn new_popup(&mut self, _parent: WlrLayerSurface, popup: PopupSurface) {
        self.unconstrain_popup(&popup);
    }

    fn layer_destroyed(&mut self, surface: WlrLayerSurface) {
        if crate::vout::layer_destroyed(self, &surface) {
            return;
        }
        if let Some(output) = crate::screens::layer_output(self, surface.wl_surface()) {
            let mut map = layer_map_for_output(&output);
            let found = map.layers().find(|l| l.layer_surface() == &surface).cloned();
            if let Some(layer) = found {
                map.unmap_layer(&layer);
            }
        }
        self.focusable_layers.retain(|s| s != surface.wl_surface());
        self.mapped_layers.retain(|s| s != surface.wl_surface());
        // Focus and arrangement at the next idle moment (A-15 review): this runs inside the
        // client's destruction when luneod dies, and a keyboard leave naming its surface there
        // made wayland-backend panic (seen with virtual outputs, vout.rs client_gone).
        let gone = surface.wl_surface().clone();
        self.handle.insert_idle(move |wm| {
            let keyboard = wm.seat.get_keyboard().expect("seat keyboard");
            if keyboard.current_focus().is_none_or(|f| f == gone || !smithay::reexports::wayland_server::Resource::is_alive(&f)) {
                let back = wm.active_window();
                wm.focus_window(back, SERIAL_COUNTER.next_serial());
            }
            wm.arrange();
            wm.layer_focus();
        });
    }
}

impl ShmHandler for Wm {
    fn shm_state(&self) -> &ShmState {
        &self.shm_state
    }
}

impl DmabufHandler for Wm {
    fn dmabuf_state(&mut self) -> &mut DmabufState {
        &mut self.dmabuf_state
    }

    fn dmabuf_imported(&mut self, _global: &DmabufGlobal, dmabuf: Dmabuf, notifier: ImportNotifier) {
        let ok = crate::backend::renderer(self).is_some_and(|mut r| r.import_dmabuf_ok(&dmabuf));
        if ok {
            // The buffer lives on our render GPU: without its node the scanout exporter refuses every client
            // buffer (no direct scanout of fullscreen windows; smithay leaves the node unset on import).
            if let Some(node) = self.udev.as_ref().and_then(|u| u.render_node()) {
                dmabuf.set_node(node);
            }
            let _ = notifier.successful::<Wm>();
        } else {
            notifier.failed();
        }
    }
}

impl SeatHandler for Wm {
    type KeyboardFocus = WlSurface;
    type PointerFocus = WlSurface;
    type TouchFocus = WlSurface;

    fn seat_state(&mut self) -> &mut SeatState<Wm> {
        &mut self.seat_state
    }

    fn focus_changed(&mut self, seat: &Seat<Self>, focused: Option<&WlSurface>) {
        let client = focused.and_then(|s| self.dh.get_client(s.id()).ok());
        crate::vkbd::focus_changed(self, client.as_ref());
        set_data_device_focus(&self.dh, seat, client.clone());
        set_primary_focus(&self.dh, seat, client);
        // Constraints and inhibitors follow the person's keyboard only (A-14).
        if !crate::tseat::is_test(self, seat) {
            crate::constraints::focus_changed(self, focused);
            crate::xwm::focus_changed(self, focused);
        } else {
            crate::xtest::focus_changed(self, seat, focused);
        }
    }

    fn cursor_image(&mut self, seat: &Seat<Self>, image: CursorImageStatus) {
        // A test seat's cursor is drawn nowhere (A-14).
        if crate::tseat::is_test(self, seat) {
            return;
        }
        if !crate::lock::cursor_allowed(self, &image) {
            return;
        }
        self.cursor = image;
        crate::backend::apply_cursor(self);
    }
}

impl SelectionHandler for Wm {
    type SelectionUserData = ();

    /// A Wayland client set a selection: X clients see it (W10a).
    fn new_selection(
        &mut self,
        ty: smithay::wayland::selection::SelectionTarget,
        source: Option<smithay::wayland::selection::SelectionSource>,
        _seat: Seat<Self>,
    ) {
        if crate::xwm::xdebug() {
            eprintln!("luneo-wm: Wayland sets the {ty:?} selection: {:?}", source.as_ref().map(|s| s.mime_types()));
        }
        if let Some(xwm) = self.xwayland.xwm.as_mut() {
            if let Err(e) = xwm.new_selection(ty, source.map(|s| s.mime_types())) {
                eprintln!("luneo-wm: selection to X: {e}");
            }
        }
    }

    /// A Wayland client reads a selection an X client set.
    fn send_selection(
        &mut self,
        ty: smithay::wayland::selection::SelectionTarget,
        mime_type: String,
        fd: std::os::fd::OwnedFd,
        _seat: Seat<Self>,
        _user_data: &(),
    ) {
        if let Some(xwm) = self.xwayland.xwm.as_mut() {
            if let Err(e) = xwm.send_selection(ty, mime_type, fd, self.handle.clone()) {
                eprintln!("luneo-wm: selection from X: {e}");
            }
        }
    }
}

impl DataDeviceHandler for Wm {
    fn data_device_state(&self) -> &DataDeviceState {
        &self.data_device_state
    }
}

impl ClientDndGrabHandler for Wm {}
impl ServerDndGrabHandler for Wm {}

impl PrimarySelectionHandler for Wm {
    fn primary_selection_state(&self) -> &PrimarySelectionState {
        &self.primary_selection_state
    }
}

impl OutputHandler for Wm {}

impl FractionalScaleHandler for Wm {
    fn new_fractional_scale(&mut self, surface: WlSurface) {
        self.send_scale(&surface);
    }
}

impl Wm {
    /// Tells a surface the output's scale (fractional and integer preferred scale): clients such
    /// as luneod size their buffers only once they know it.
    pub fn send_scale(&self, surface: &WlSurface) {
        let output = crate::vout::output_of_surface(self, surface).or_else(|| crate::screens::output_for_surface(self, surface));
        let Some(output) = output else { return };
        let scale = output.current_scale();
        with_states(surface, |states| {
            smithay::wayland::fractional_scale::with_fractional_scale(states, |fs| {
                fs.set_preferred_scale(scale.fractional_scale())
            });
            smithay::wayland::compositor::send_surface_state(
                surface,
                states,
                scale.integer_scale(),
                smithay::utils::Transform::Normal,
            );
        });
    }

    /// After a scale change: every window and layer surface hears the new scale.
    pub fn send_scale_all(&self) {
        let mut surfaces: Vec<WlSurface> =
            self.wins.iter().filter_map(|w| w.surface()).collect();
        for s in &self.screens {
            surfaces.extend(layer_map_for_output(&s.output).layers().map(|l| l.wl_surface().clone()));
        }
        for s in &surfaces {
            self.send_scale(s);
        }
    }
}

delegate_compositor!(Wm);
delegate_xdg_shell!(Wm);
delegate_xdg_decoration!(Wm);
smithay::delegate_xdg_dialog!(Wm);
delegate_layer_shell!(Wm);
delegate_shm!(Wm);
delegate_dmabuf!(Wm);
// delegate_seat! without its GlobalDispatch: who sees which seat (A-14, tseat::can_view).
use smithay::reexports::wayland_server::{DataInit, GlobalDispatch, New};

impl GlobalDispatch<wl_seat::WlSeat, smithay::wayland::seat::SeatGlobalData<Wm>> for Wm {
    fn bind(
        wm: &mut Wm,
        dh: &DisplayHandle,
        client: &Client,
        resource: New<wl_seat::WlSeat>,
        data: &smithay::wayland::seat::SeatGlobalData<Wm>,
        init: &mut DataInit<'_, Wm>,
    ) {
        <SeatState<Wm> as GlobalDispatch<wl_seat::WlSeat, smithay::wayland::seat::SeatGlobalData<Wm>, Wm>>::bind(
            wm, dh, client, resource, data, init,
        )
    }

    fn can_view(client: Client, data: &smithay::wayland::seat::SeatGlobalData<Wm>) -> bool {
        crate::tseat::can_view(&client, data)
    }
}
smithay::reexports::wayland_server::delegate_dispatch!(Wm: [
    wl_seat::WlSeat: smithay::wayland::seat::SeatUserData<Wm>
] => SeatState<Wm>);
smithay::reexports::wayland_server::delegate_dispatch!(Wm: [
    smithay::reexports::wayland_server::protocol::wl_pointer::WlPointer: smithay::wayland::seat::PointerUserData<Wm>
] => SeatState<Wm>);
smithay::reexports::wayland_server::delegate_dispatch!(Wm: [
    smithay::reexports::wayland_server::protocol::wl_keyboard::WlKeyboard: smithay::wayland::seat::KeyboardUserData<Wm>
] => SeatState<Wm>);
smithay::reexports::wayland_server::delegate_dispatch!(Wm: [
    smithay::reexports::wayland_server::protocol::wl_touch::WlTouch: smithay::wayland::seat::TouchUserData<Wm>
] => SeatState<Wm>);
delegate_data_device!(Wm);
delegate_primary_selection!(Wm);
delegate_output!(Wm);
delegate_viewporter!(Wm);
delegate_fractional_scale!(Wm);
// The virtual keyboard's dispatch: vkbd.rs (drops input while locked, keymap per wl_keyboard).


/// Spawns a client of this compositor (`sh -c LINE`) with its Wayland display (a leftover
/// HYPRLAND_INSTANCE_SIGNATURE of an older session is dropped).
pub fn spawn(socket: &str, line: &str) {
    let mut cmd = std::process::Command::new("sh");
    cmd.arg("-c").arg(line).env("WAYLAND_DISPLAY", socket).env("LUNEO_WM", "1");
    cmd.env_remove("HYPRLAND_INSTANCE_SIGNATURE").env_remove("DISPLAY");
    if let Some(d) = crate::xwayland::display() {
        cmd.env("DISPLAY", d);
    }
    unblock_signals(&mut cmd);
    if let Err(e) = cmd.spawn() {
        eprintln!("luneo-wm: cannot start {line:?}: {e}");
    }
}

/// Children start with no blocked signals (luneo-wm blocks SIGTERM/SIGINT/SIGHUP for its loop).
pub fn unblock_signals(cmd: &mut std::process::Command) {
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
}

/// Inserts a freshly accepted client (tagged with the virtual output that claims its process).
pub fn insert_client(wm: &mut Wm, stream: std::os::unix::net::UnixStream) {
    let data = Arc::new(ClientState::default());
    match wm.dh.insert_client(stream, data.clone()) {
        Ok(client) => {
            let pid = client.get_credentials(&wm.dh).map(|c| c.pid).unwrap_or(0);
            if let Some((id, name)) = crate::vout::claimed_by(wm, pid) {
                eprintln!("luneo-wm: client of process {pid} sees only the test seat of {name}");
                let _ = data.vout.set(id);
                wm.vouts.tagged(id, &data, client.id(), pid);
            }
        }
        Err(e) => eprintln!("luneo-wm: client refused: {e}"),
    }
}
