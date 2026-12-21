//! Virtual outputs (luneo_wm_v1 v10, A-13): headless outputs nobody sees, for test desktops on a
//! luneo-wm host (a nested luneo-wm guest, luneod's MCP test monitor).
//!
//! - A virtual output is a wl_output (with xdg_output) and nothing else: it is not in
//!   `Wm::screens`, so no camera looks at it, the pointer never reaches it, it shows no workspace,
//!   and output events (connectors) don't name it. Its wl_output position lies right of every
//!   real output (`advertise`).
//! - Claims (A-13 review): only processes claimed with claim_process (pid + start time) and their
//!   descendants give windows to a virtual output, matching its app_id (empty: any). app_id alone
//!   never moves a window: the person's own kitty would otherwise vanish there. X windows of the
//!   person's Xwayland stay on the real outputs; each virtual output has an X display of its own
//!   whose windows all go there (B-211 step 4, xwayland.rs, xtest.rs).
//! - Such a toplevel leaves `Wm::wins` at its first commit and lives here: maximized to the
//!   output's size, never focused by the person's seat, in no window event, not in the space.
//!   Commits of its surfaces (popups too) queue one frame tick (`FRAME` later): frame callbacks,
//!   then pending captures; they never repaint the real outputs. Nothing runs while nothing draws.
//! - Input (A-14, tseat.rs): each virtual output has a test seat of its own; its claimed clients
//!   see only that seat, so their popups and grabs stay on it. An orphan's popups are dismissed.
//! - Nothing is rendered except for screen capture (capture.rs asks `elements`).
//! - Removed (request, its client gone): its windows are asked to close and wait in `orphans`
//!   until they do, never drawn anywhere: a test window can't land on the person's screen. Its
//!   global is disabled at once and destroyed `GLOBAL_GRACE` later (as udev's head_removed); its
//!   test seat goes back to the pool.
//! - Layer surfaces (A-15): only the output's creator (luneod: its panel and toasts for tests on
//!   a test monitor) may put layer surfaces on it; every other client's are closed at once. They
//!   live in the output's own layer map (never in `screens`, so the person's seat, focus and
//!   rendering never see them), are drawn in its captures (background and bottom below the
//!   windows, top and overlay above), tick its frame clock like its windows, and take input only
//!   from its test seat (tseat.rs). Without show_test_seats the creator can't see that seat: its
//!   layer surfaces there are shown but get no input.
//! - Claims (A-15, rules in claims.rs): ended ones are dropped before a new one is counted, a
//!   session leader's claim covers its session while it runs and hands it over to plain claims
//!   when it ends (pidfd), the person's processes are refused, and a v12 client gets claim_done
//!   for every claim_process.

use std::time::Duration;

use smithay::backend::renderer::element::surface::WaylandSurfaceRenderElement;
use smithay::backend::renderer::element::AsRenderElements;
use smithay::desktop::{LayerSurface, Window, WindowSurfaceType, layer_map_for_output};
use smithay::input::Seat;
use smithay::output::{Mode, Output, PhysicalProperties, Scale, Subpixel};
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel;
use smithay::reexports::wayland_server::DisplayHandle;
use smithay::reexports::wayland_server::backend::{ClientId, GlobalId, ObjectId};
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Physical, Point, Transform};
use smithay::backend::renderer::utils::with_renderer_surface_state;
use smithay::wayland::compositor::with_states;
use smithay::wayland::shell::wlr_layer::{KeyboardInteractivity, Layer, LayerSurface as WlrLayerSurface};
use smithay::wayland::shell::xdg::{ToplevelSurface, XdgToplevelSurfaceData};

use crate::claims::{self, Claim, proc_stat};
use crate::state::Wm;

/// Every virtual output's name starts with this (luneod leaves such outputs alone).
pub const PREFIX: &str = "LUNEO-TEST-";
/// At most this many at a time.
const MAX: usize = 8;
/// Frame ticks of a virtual output (60 Hz).
const FRAME: Duration = Duration::from_micros(16_667);
/// A virtual output nothing shows (no live view, no capture, no recent input) gets frame
/// callbacks this often (B-211 step 3): its apps draw about once a second instead of 60 times.
const IDLE_FRAME: Duration = Duration::from_secs(1);
/// After input (agent or person) a virtual output keeps the full rate this long: the app's answer
/// is drawn at once, before a screenshot looks.
const INPUT_AWAKE: Duration = Duration::from_secs(2);
/// Gap between the real outputs and the virtual ones in the wl_output layout.
const GAP: i32 = 2000;
/// How long a removed output's global stays (disabled) before it is destroyed.
const GLOBAL_GRACE: Duration = Duration::from_secs(5);

pub struct VOut {
    pub output: Output,
    global: Option<GlobalId>,
    /// The luneo_wm_v1 object that created it.
    owner: ObjectId,
    /// New toplevels of claimed processes with this app_id go here (empty: any app_id).
    app_id: String,
    /// Claimed processes: pid and start time (/proc stat field 22).
    claims: Vec<Claim>,
    /// Processes taken over from session claims whose leader ended (`settle`).
    inherited: Vec<Claim>,
    /// pidfd watches of session claims' leaders: pid, start time, event source.
    watches: Vec<(i32, u64, smithay::reexports::calloop::RegistrationToken)>,
    pub windows: Vec<Window>,
    /// What its creator was told of each window (luneo_wm_v1 test_window, v27), in the order of
    /// `windows`.
    meta: Vec<Meta>,
    /// Its test seat (A-14, tseat.rs; None when seat names can't be read).
    pub seat: Option<smithay::input::Seat<Wm>>,
    /// Its test seat's id (0: none): clients are tagged with it, not with the output's name, so a
    /// later output of the same name is another seat (A-14 review; a seat is handed out again only
    /// when none of its tagged clients is left, `VOuts::take_seat`).
    pub seat_id: u64,
    /// Where its test pointer is (output-local logical px).
    pub pointer: Point<f64, Logical>,
    /// Its layer surfaces that have a buffer, in the order they were mapped (layers.rs).
    pub mapped_layers: Vec<WlSurface>,
    /// Its mapped top/overlay layer surfaces that want the keyboard (tseat::refocus).
    pub focusable_layers: Vec<WlSurface>,
    /// When its clients last got frame callbacks (since luneo-wm's start).
    last_frame: Option<Duration>,
    /// Full rate until then (input, a new capture).
    awake_until: Duration,
}

/// A window of a virtual output as its creator knows it (test_window, B-194).
#[derive(Clone, PartialEq)]
struct Meta {
    id: u32,
    app_id: String,
    title: String,
    pid: i32,
}

/// A window's root surface (xdg toplevel or X window).
pub fn root_of(w: &Window) -> Option<WlSurface> {
    smithay::wayland::seat::WaylandFocus::wl_surface(w).map(|s| s.into_owned())
}

/// A window's app id and title.
fn names(window: &Window) -> (String, String) {
    if window.x11_surface().is_some() {
        return crate::xwm::names(window);
    }
    let Some(t) = window.toplevel() else { return Default::default() };
    with_states(t.wl_surface(), |s| {
        s.data_map.get::<XdgToplevelSurfaceData>().map(|d| {
            let d = d.lock().unwrap();
            (d.app_id.clone().unwrap_or_default(), d.title.clone().unwrap_or_default())
        })
    })
    .unwrap_or_default()
}

/// Tells the output's creator about a window there (test_window + done).
fn send_meta(wm: &Wm, owner: &ObjectId, output: &str, m: &Meta) {
    if let Some(c) = wm.proto.clients.iter().find(|c| c.res.id() == *owner && c.res.version() >= 27) {
        c.res.test_window(m.id, output.to_string(), m.app_id.clone(), m.title.clone(), m.pid);
        c.res.done();
    }
}

fn send_closed(wm: &Wm, owner: &ObjectId, id: u32) {
    if let Some(c) = wm.proto.clients.iter().find(|c| c.res.id() == *owner && c.res.version() >= 27) {
        c.res.test_window_closed(id);
        c.res.done();
    }
}

/// The window of a virtual output with this id (close_window, B-194).
pub fn window_by_id(wm: &Wm, id: u32) -> Option<Window> {
    wm.vouts.outs.iter().find_map(|v| v.meta.iter().position(|m| m.id == id).map(|p| v.windows[p].clone()))
}

#[derive(Default)]
pub struct VOuts {
    pub outs: Vec<VOut>,
    /// Windows of removed virtual outputs, asked to close: never drawn.
    orphans: Vec<Window>,
    /// A frame tick is queued.
    tick: bool,
    /// A tick for throttled outputs is queued (their next one-second frame).
    slow: bool,
    /// When the last tick ran (since luneo-wm's start): ticks keep a fixed 60 Hz phase, like a
    /// monitor's vblank (B-113).
    last_tick: Option<Duration>,
    /// The test seats, created with luneo-wm before any client connects (see `with_seats`);
    /// empty when seat names can't be read (tseat::names_readable).
    pool: Vec<PoolSeat>,
    /// Clients tagged with a test seat (state::insert_client): a seat is given to a new output
    /// only once none of them is left.
    tagged: Vec<Tagged>,
    /// Counts handouts (least recently used seat first).
    handouts: u64,
}

/// A client tagged with test seat `seat` (its process `pid`).
struct Tagged {
    seat: u64,
    state: std::sync::Weak<crate::state::ClientState>,
    client: smithay::reexports::wayland_server::backend::ClientId,
    pid: i32,
}

/// A removed output's clients still connected this long after (they ignored the close and
/// luneod's SIGTERM/SIGKILL of the programs it started, or left that process group) are
/// disconnected: each held the output's test seat, so the pool ran dry over a day of test
/// monitors and new ones got no input (funsuburbs 2026-12-20, B-211).
const LINGER: Duration = Duration::from_secs(5);

/// A test seat of the pool: id, seat, whether an output has it, when it was last handed out.
struct PoolSeat {
    id: u64,
    seat: smithay::input::Seat<Wm>,
    used: bool,
    last: u64,
    /// The client it was shown to (show_test_seats): its wl_seat stays bound after the output
    /// goes, so while that client lives the seat goes to its own outputs only (A-15 review).
    shown_to: Option<ClientId>,
}

/// Test seats in the pool: two per possible virtual output, so one whose old clients linger
/// leaves room.
const POOL: u64 = 2 * MAX as u64;

impl VOuts {
    /// The pool of test seats (A-14 fix in A-15): every wl_seat global luneo-wm will ever show to
    /// test clients, created now, while no client is connected. The sys backend (libwayland)
    /// announces a global created later to every client without asking `can_view` (wayland-backend
    /// 0.3 registers it as "known" only after wl_global_create, and its filter passes unknown
    /// globals), and then refuses the bind: a client that binds every seat (sctk, GTK) died with
    /// "global wl_seat (N) is unavailable". Globals that exist before a client's registry are
    /// filtered as they should be. The seats get keyboard and pointer only while an output has
    /// them.
    pub fn with_seats(seat_state: &mut smithay::input::SeatState<Wm>, dh: &DisplayHandle, seat0: &Seat<Wm>) -> VOuts {
        let mut v = VOuts::default();
        if crate::tseat::names_readable(seat0) {
            for id in 1..=POOL {
                let seat = seat_state.new_wl_seat(dh, crate::tseat::seat_name_for(id));
                v.pool.push(PoolSeat { id, seat, used: false, last: 0, shown_to: None });
            }
        }
        v
    }

    /// A client tagged with test seat `id` connected.
    pub fn tagged(&mut self, id: u64, state: &std::sync::Arc<crate::state::ClientState>, client: smithay::reexports::wayland_server::backend::ClientId, pid: i32) {
        self.tagged.retain(|t| t.state.strong_count() > 0);
        self.tagged.push(Tagged { seat: id, state: std::sync::Arc::downgrade(state), client, pid });
    }

    /// A free test seat for an output of client `owner` (no output has it, no client tagged with
    /// it is left, not shown to another client that still lives), least recently used.
    fn take_seat(&mut self, owner: Option<&ClientId>, alive: impl Fn(&ClientId) -> bool) -> Option<(u64, Seat<Wm>)> {
        self.tagged.retain(|t| t.state.strong_count() > 0);
        let tagged: Vec<u64> = self.tagged.iter().map(|t| t.seat).collect();
        let blocked = |p: &PoolSeat| p.shown_to.as_ref().is_some_and(|c| Some(c) != owner && alive(c));
        let pool: Vec<(u64, bool, u64)> = self.pool.iter().map(|p| (p.id, p.used || blocked(p), p.last)).collect();
        let id = pick_seat(&pool, &tagged)?;
        let p = self.pool.iter_mut().find(|p| p.id == id)?;
        self.handouts += 1;
        p.used = true;
        p.last = self.handouts;
        Some((p.id, p.seat.clone()))
    }

    fn give_back(&mut self, id: u64) {
        if let Some(p) = self.pool.iter_mut().find(|p| p.id == id) {
            p.used = false;
        }
    }
}

/// The seat to hand out from `pool` (id, used, last handout): not used, no live client tagged
/// with it (`tagged`), the least recently used.
fn pick_seat(pool: &[(u64, bool, u64)], tagged: &[u64]) -> Option<u64> {
    pool.iter().filter(|p| !p.1 && !tagged.contains(&p.0)).min_by_key(|p| p.2).map(|p| p.0)
}

/// Whether a create_virtual_output with these values may go ahead (`taken`: an output of that
/// name exists).
pub fn check(name: &str, width: i32, height: i32, count: usize, taken: bool) -> Result<(), String> {
    if !name.starts_with(PREFIX) || name.len() == PREFIX.len() || name.len() > 64 {
        return Err(format!("name {name:?} must start with {PREFIX} (at most 64 bytes)"));
    }
    // Plain names only (logs, scripts, unit names).
    if !name.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c)) {
        return Err(format!("name {name:?}: only ASCII letters, digits and - _ ."));
    }
    if !(64..=8192).contains(&width) || !(64..=8192).contains(&height) {
        return Err(format!("size {width}x{height} out of 64..8192"));
    }
    if taken {
        return Err(format!("an output {name} exists"));
    }
    if count >= MAX {
        return Err(format!("{MAX} virtual outputs exist already"));
    }
    Ok(())
}

/// The scale a request asks for: 0 or less is 1, kept within 0.25..8.
pub fn scale_of(fixed: f64) -> f64 {
    if fixed <= 0.0 || !fixed.is_finite() { 1.0 } else { fixed.clamp(0.25, 8.0) }
}

/// create_virtual_output from `owner` (luneod, or any client in a debug test guest).
pub fn create(
    wm: &mut Wm,
    res: &crate::proto::server::luneo_wm_v1::LuneoWmV1,
    name: &str,
    width: i32,
    height: i32,
    scale: f64,
    app_id: &str,
) {
    let owner = res.id();
    let taken = wm.screens.iter().any(|s| s.output.name() == name)
        || wm.outputs.known.iter().any(|k| k.name == name)
        || wm.vouts.outs.iter().any(|v| v.output.name() == name);
    if let Err(e) = check(name, width, height, wm.vouts.outs.len(), taken) {
        eprintln!("luneo-wm: create_virtual_output: {e}; ignored");
        return;
    }
    let scale = scale_of(scale);
    let output = Output::new(
        name.into(),
        PhysicalProperties { size: (0, 0).into(), subpixel: Subpixel::Unknown, make: "luneo".into(), model: "virtual".into() },
    );
    let mode = Mode { size: (width, height).into(), refresh: 60_000 };
    output.change_current_state(Some(mode), Some(Transform::Normal), Some(Scale::Fractional(scale)), None);
    output.set_preferred(mode);
    let global = Some(output.create_global::<Wm>(&wm.dh));
    let owner_client = res.client().map(|c| c.id());
    let dh = wm.dh.clone();
    let taken_seat = wm.vouts.take_seat(owner_client.as_ref(), |c| dh.backend_handle().get_client_data(c.clone()).is_ok());
    if taken_seat.is_none() {
        eprintln!("luneo-wm: virtual output {name}: no free test seat (no input there)");
    }
    let seat_id = taken_seat.as_ref().map(|t| t.0);
    // show_test_seats (A-15): its client may see the seat too. The global exists already (pool),
    // so only a registry the client makes from now on lists it.
    let show = seat_id.is_some() && wm.proto.clients.iter().any(|c| c.res == *res && c.show_seats);
    if show
        && let Some(id) = seat_id
        && let Some(c) = res.client()
        && let Some(data) = c.get_data::<crate::state::ClientState>()
    {
        data.shown_seats.lock().unwrap().push(id);
        if let Some(p) = wm.vouts.pool.iter_mut().find(|p| p.id == id) {
            p.shown_to = owner_client.clone();
        }
    }
    let seat = taken_seat.map(|(_, mut seat)| {
        crate::input::add_keyboard(&mut seat, &wm.conf.cur.input);
        seat.add_pointer();
        seat
    });
    eprintln!("luneo-wm: virtual output {name} {width}x{height} at scale {scale} (windows: app_id {app_id:?})");
    wm.vouts.outs.push(VOut {
        output,
        global,
        owner,
        app_id: app_id.to_string(),
        claims: Vec::new(),
        inherited: Vec::new(),
        watches: Vec::new(),
        windows: Vec::new(),
        meta: Vec::new(),
        seat,
        seat_id: seat_id.unwrap_or(0),
        pointer: Point::default(),
        mapped_layers: Vec::new(),
        focusable_layers: Vec::new(),
        last_frame: None,
        awake_until: Duration::ZERO,
    });
    crate::screens::advertise(wm);
    if show && res.version() >= 12 && let Some(id) = seat_id {
        res.test_seat(name.to_string(), crate::tseat::seat_name_for(id));
    }
    // An X display of its own (B-211 step 4): X programs started there show there.
    if let Some(display) = crate::xwayland::for_vout(wm, name, seat_id.unwrap_or(0))
        && res.version() >= 34
    {
        res.test_display(name.to_string(), display);
    }
}

/// remove_virtual_output: only its creator may.
pub fn remove(wm: &mut Wm, owner: &ObjectId, name: &str) {
    match wm.vouts.outs.iter().position(|v| v.output.name() == name) {
        Some(i) if wm.vouts.outs[i].owner == *owner => drop_at(wm, i),
        Some(_) => eprintln!("luneo-wm: remove_virtual_output {name}: another client's; ignored"),
        None => eprintln!("luneo-wm: remove_virtual_output: no virtual output {name:?}"),
    }
}

/// claim_process: windows of `pid` and its descendants go to virtual output `name` (its creator's).
/// `client_pid`: the claiming client's process. False when refused (claim_done, v12).
pub fn claim_process(wm: &mut Wm, owner: &ObjectId, client_pid: i32, name: &str, pid: i32) -> bool {
    let Some(i) = wm.vouts.outs.iter().position(|v| v.output.name() == name && v.owner == *owner) else {
        eprintln!("luneo-wm: claim_process: no virtual output {name:?} of this client; ignored");
        return false;
    };
    // Never the person's programs (review): luneo-wm, the client, their ancestors and session leaders.
    if let Some(why) = claims::refusal(pid, client_pid, std::process::id() as i32, &proc_stat) {
        eprintln!("luneo-wm: claim_process {name}: process {pid} is {why}; refused");
        return false;
    }
    let Some(st) = proc_stat(pid) else { return false };
    // A session leader (a program started with setsid) takes its session along while it runs: what
    // it forks into the background stays claimed (taken over when it ends, `settle`).
    let session = st.sid == pid;
    let claim = Claim { pid, start: st.start, session };
    let known = wm.vouts.outs[i].claims.iter().any(|c| c.pid == pid && c.start == st.start && c.session);
    if claims::add(&mut wm.vouts.outs[i].claims, claim, proc_stat).is_err() {
        eprintln!("luneo-wm: claim_process {name}: {} live claims already; ignored", claims::MAX_CLAIMS);
        return false;
    }
    let what = if session { "its session" } else { "its children" };
    eprintln!("luneo-wm: virtual output {name} takes windows of process {pid} and {what}");
    if session && !known {
        watch_leader(wm, i, claim);
    }
    true
}

/// A pidfd for a session claim's leader: when it ends, its session's processes become plain
/// claims (`settle`). Without pidfd the claim is settled at the next window or client instead.
fn watch_leader(wm: &mut Wm, i: usize, c: Claim) {
    use smithay::reexports::calloop::generic::Generic;
    use smithay::reexports::calloop::{Interest, Mode, PostAction};
    use std::os::fd::FromRawFd;
    // SAFETY: pidfd_open returns a new fd or -1.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, c.pid, 0) } as i32;
    if fd < 0 {
        return;
    }
    // SAFETY: a fresh fd, owned from here.
    let fd = unsafe { std::os::fd::OwnedFd::from_raw_fd(fd) };
    let output = wm.vouts.outs[i].output.clone();
    let token = wm.handle.insert_source(Generic::new(fd, Interest::READ, Mode::Level), move |_, _, wm: &mut Wm| {
        if let Some(i) = wm.vouts.outs.iter().position(|v| v.output == output) {
            wm.vouts.outs[i].watches.retain(|w| (w.0, w.1) != (c.pid, c.start));
            settle(wm, i, c);
        }
        Ok(PostAction::Remove)
    });
    if let Ok(t) = token {
        wm.vouts.outs[i].watches.push((c.pid, c.start, t));
    }
}

/// A session claim whose leader ended: the processes of its session (started since) become plain
/// claims of their own, so its background children stay claimed, and the session number, free
/// for reuse once empty, no longer counts.
fn settle(wm: &mut Wm, i: usize, c: Claim) {
    let v = &mut wm.vouts.outs[i];
    v.claims.retain(|x| (x.pid, x.start) != (c.pid, c.start));
    if let Some(p) = v.watches.iter().position(|w| (w.0, w.1) == (c.pid, c.start)) {
        let (_, _, t) = v.watches.remove(p);
        wm.handle.remove(t);
    }
    let v = &mut wm.vouts.outs[i];
    v.inherited.retain(|x| claims::alive(x, &proc_stat));
    let mut n = 0;
    for m in claims::members(c.pid, c.start) {
        if v.inherited.len() >= claims::MAX_INHERITED {
            eprintln!("luneo-wm: virtual output {}: {} inherited claims; the rest of session {} is dropped", v.output.name(), claims::MAX_INHERITED, c.pid);
            break;
        }
        if !v.inherited.contains(&m) {
            v.inherited.push(m);
            n += 1;
        }
    }
    eprintln!("luneo-wm: virtual output {}: session {} ended its leader; {n} of its processes stay claimed", v.output.name(), c.pid);
}

/// Before claims are matched: session claims whose leader ended are settled (their pidfd may not
/// have been read yet), and ended plain claims dropped.
fn settle_ended(wm: &mut Wm) {
    for i in 0..wm.vouts.outs.len() {
        let ended: Vec<Claim> =
            wm.vouts.outs[i].claims.iter().filter(|c| c.session && !claims::alive(c, &proc_stat)).copied().collect();
        for c in ended {
            settle(wm, i, c);
        }
        let v = &mut wm.vouts.outs[i];
        v.claims.retain(|c| claims::alive(c, &proc_stat));
        v.inherited.retain(|c| claims::alive(c, &proc_stat));
    }
}

impl VOut {
    fn any_claim(&self) -> bool {
        !self.claims.is_empty() || !self.inherited.is_empty()
    }

    /// Whether `pid` is claimed by this output (its claims and those taken over from sessions).
    fn covers(&self, pid: i32) -> bool {
        let all: Vec<Claim> = self.claims.iter().chain(&self.inherited).copied().collect();
        claims::covers(pid, &all, proc_stat)
    }
}

/// The virtual output (with a test seat) that claims a new client's process, if any: the client
/// then sees only that output's seat (tseat::can_view).
pub fn claimed_by(wm: &mut Wm, pid: i32) -> Option<(u64, String)> {
    if pid <= 0 || wm.vouts.outs.iter().all(|v| !v.any_claim()) {
        return None;
    }
    settle_ended(wm);
    // Xwayland (luneo-wm's child, so claimed when luneo-wm itself runs on a virtual output)
    // serves every X window: it keeps the person's seat (A-14 review).
    if crate::xwayland::server_pid(wm) == Some(pid) {
        return None;
    }
    let v = wm.vouts.outs.iter().find(|v| v.seat.is_some() && v.covers(pid))?;
    Some((v.seat_id, v.output.name()))
}

/// The client (its luneo_wm_v1) went away: its virtual outputs go with it.
/// Removed at the next idle moment: this runs inside the client's destruction, where a focus
/// change (keyboard leave, pointer leave) to its own layer surfaces would name objects of a
/// client the backend no longer knows (wayland-backend panics: A-15 guest check).
pub fn client_gone(wm: &mut Wm, owner: &ObjectId) {
    let owner = owner.clone();
    wm.handle.insert_idle(move |wm| {
        while let Some(i) = wm.vouts.outs.iter().position(|v| v.owner == owner) {
            drop_at(wm, i);
        }
    });
}

fn drop_at(wm: &mut Wm, i: usize) {
    let mut v = wm.vouts.outs.remove(i);
    eprintln!("luneo-wm: virtual output {} removed ({} window(s) asked to close)", v.output.name(), v.windows.len());
    for m in v.meta.drain(..) {
        send_closed(wm, &v.owner, m.id);
    }
    for w in v.windows.drain(..) {
        if let Some(t) = w.toplevel() {
            v.output.leave(t.wl_surface());
            t.send_close();
        }
        // X windows go with the output's X server (below), never anywhere else.
        if w.x11_surface().is_none() {
            wm.vouts.orphans.push(w);
        }
    }
    crate::xwayland::vout_gone(wm, &v.output.name());
    for (_, _, t) in v.watches.drain(..) {
        wm.handle.remove(t);
    }
    // Its layer surfaces (luneod's) are closed; luneod makes new ones where it wants them.
    let layers: Vec<LayerSurface> = layer_map_for_output(&v.output).layers().cloned().collect();
    for l in layers {
        layer_map_for_output(&v.output).unmap_layer(&l);
        l.layer_surface().send_close();
    }
    // Its creator no longer gets its seat shown in new registries.
    if let Some(c) = wm.proto.clients.iter().find(|c| c.res.id() == v.owner).and_then(|c| c.res.client())
        && let Some(data) = c.get_data::<crate::state::ClientState>()
    {
        data.shown_seats.lock().unwrap().retain(|id| *id != v.seat_id);
    }
    if let Some(mut seat) = v.seat.take() {
        crate::tseat::release(wm, &seat);
        // Keyboard (its keymap file) and pointer go; the seat and its global stay in the pool
        // (`VOuts::with_seats`), free again once no client of this output is left.
        seat.remove_keyboard();
        seat.remove_pointer();
        wm.vouts.give_back(v.seat_id);
        let (id, name) = (v.seat_id, v.output.name());
        let _ = wm.handle.insert_source(Timer::from_duration(LINGER), move |_, _, wm: &mut Wm| {
            disconnect_lingering(wm, id, &name);
            TimeoutAction::Drop
        });
    }
    // Disabled now, destroyed a little later: clients bound to it see it go first.
    if let Some(g) = v.global.take() {
        wm.dh.disable_global::<Wm>(g.clone());
        let dh = wm.dh.clone();
        let _ = wm.handle.insert_source(Timer::from_duration(GLOBAL_GRACE), move |_, _, _| {
            dh.remove_global::<Wm>(g.clone());
            TimeoutAction::Drop
        });
    }
}

/// Disconnects the clients still tagged with test seat `id` once its output `name` is gone (and
/// no output has the seat again: a tagged seat isn't handed out).
fn disconnect_lingering(wm: &mut Wm, id: u64, name: &str) {
    if wm.vouts.pool.iter().any(|p| p.id == id && p.used) {
        return;
    }
    wm.vouts.tagged.retain(|t| t.state.strong_count() > 0);
    let gone: Vec<(smithay::reexports::wayland_server::backend::ClientId, i32)> =
        wm.vouts.tagged.iter().filter(|t| t.seat == id).map(|t| (t.client.clone(), t.pid)).collect();
    for (client, pid) in gone {
        let comm = std::fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default();
        eprintln!("luneo-wm: virtual output {name} is gone: disconnecting its client of process {pid} ({}) that kept its test seat", comm.trim());
        wm.dh.backend_handle().kill_client(client, smithay::reexports::wayland_server::backend::DisconnectReason::ConnectionClosed);
    }
    wm.vouts.tagged.retain(|t| t.seat != id);
}

/// A new toplevel's first commit (still in `wins`, not placed): when its process is claimed by a
/// virtual output (and the app_id matches) it moves there and gets its configure. True when taken.
pub fn claim(wm: &mut Wm, window: &Window) -> bool {
    if wm.vouts.outs.iter().all(|v| !v.any_claim()) && wm.xtests.is_empty() {
        return false;
    }
    settle_ended(wm);
    let Some(pos) = wm.wins.iter().position(|w| &w.window == window && !w.placed) else { return false };
    if let Some(x) = window.x11_surface() {
        return claim_x(wm, pos, x.clone());
    }
    let client_pid = wm.wins[pos].client_pid;
    if client_pid <= 0 {
        return false;
    }
    let Some(toplevel) = window.toplevel().cloned() else { return false };
    let app_id = with_states(toplevel.wl_surface(), |s| {
        s.data_map.get::<XdgToplevelSurfaceData>().and_then(|d| d.lock().unwrap().app_id.clone())
    })
    .unwrap_or_default();
    let Some(i) = wm.vouts.outs.iter().position(|v| {
        v.any_claim() && (v.app_id.is_empty() || v.app_id == app_id) && v.covers(client_pid)
    }) else {
        return false;
    };
    let win = wm.wins.remove(pos);
    wm.space.unmap_elem(&win.window);
    let output = wm.vouts.outs[i].output.clone();
    eprintln!("luneo-wm: window {} ({app_id:?}) goes to virtual output {}", win.id, output.name());
    let (w, h) = crate::screens::size_of(&output);
    // A fullscreen request made before it came here (games, players at their start) stands.
    let full = win.fullscreen || win.want_fullscreen || toplevel.with_pending_state(|s| s.states.contains(xdg_toplevel::State::Fullscreen));
    set_states(&toplevel, (w, h), full);
    toplevel.send_configure();
    output.enter(toplevel.wl_surface());
    let (app_id, title) = names(&win.window);
    let m = Meta { id: win.id, app_id, title, pid: client_pid };
    wm.vouts.outs[i].windows.push(win.window);
    wm.vouts.outs[i].meta.push(m.clone());
    send_meta(wm, &wm.vouts.outs[i].owner, &output.name(), &m);
    wm.send_scale(toplevel.wl_surface());
    crate::tseat::refocus(wm, i);
    true
}

/// An X window of a virtual output's own X server (`wins[pos]`, not placed): it goes there (the
/// person's X windows stay on the real outputs).
fn claim_x(wm: &mut Wm, pos: usize, x: smithay::xwayland::X11Surface) -> bool {
    let Some(name) = x.xwm_id().and_then(|id| crate::xwayland::vout_of(wm, id)) else { return false };
    let Some(i) = wm.vouts.outs.iter().position(|v| v.output.name() == name) else { return false };
    let win = wm.wins.remove(pos);
    wm.space.unmap_elem(&win.window);
    let output = wm.vouts.outs[i].output.clone();
    let full = win.fullscreen || win.want_fullscreen || x.is_fullscreen();
    eprintln!("luneo-wm: X window {} ({:?}) goes to virtual output {name}", win.id, x.class());
    x_place(&output, &x, full);
    if let Some(s) = x.wl_surface() {
        output.enter(&s);
        wm.send_scale(&s);
    }
    let (app_id, title) = names(&win.window);
    let pid = win.pid;
    let m = Meta { id: win.id, app_id, title, pid };
    wm.vouts.outs[i].windows.push(win.window);
    wm.vouts.outs[i].meta.push(m.clone());
    send_meta(wm, &wm.vouts.outs[i].owner, &name, &m);
    crate::tseat::refocus(wm, i);
    crate::xwayland::idle(wm, &Some(name), false);
    // Frame callbacks from here on: Xwayland may wait for one since a commit made before.
    tick_soon(wm);
    true
}

/// An X window fills its virtual output (at the output's place in X's root window).
fn x_place(output: &Output, x: &smithay::xwayland::X11Surface, full: bool) {
    let (w, h) = crate::screens::size_of(output);
    let _ = x.set_fullscreen(full);
    let _ = x.set_maximized(!full);
    let _ = x.configure(smithay::utils::Rectangle::new(output.current_location(), (w, h).into()));
}

/// (Un)fullscreen request of a virtual output's X window: granted at its size. False: not one.
pub fn x_fullscreen(wm: &mut Wm, x: &smithay::xwayland::X11Surface, on: bool) -> bool {
    let Some(v) = wm.vouts.outs.iter().find(|v| v.windows.iter().any(|w| w.x11_surface() == Some(x))) else {
        return false;
    };
    x_place(&v.output, x, on);
    true
}

/// A virtual output's X window places itself again: it keeps filling the output.
pub fn x_keep(wm: &Wm, x: &smithay::xwayland::X11Surface) -> bool {
    let Some(v) = wm.vouts.outs.iter().find(|v| v.windows.iter().any(|w| w.x11_surface() == Some(x))) else {
        return false;
    };
    x_place(&v.output, x, x.is_fullscreen());
    true
}

/// A virtual output's X window changed its title or class: its creator hears it.
pub fn renamed(wm: &mut Wm, x: &smithay::xwayland::X11Surface) {
    if let Some(root) = x.wl_surface() {
        committed(wm, &root);
    }
}

/// A virtual output's X window went (unmapped or destroyed). True when it was one.
pub fn x_closed(wm: &mut Wm, x: &smithay::xwayland::X11Surface) -> bool {
    for i in 0..wm.vouts.outs.len() {
        if let Some(p) = wm.vouts.outs[i].windows.iter().position(|w| w.x11_surface() == Some(x)) {
            wm.vouts.outs[i].windows.remove(p);
            if p < wm.vouts.outs[i].meta.len() {
                let m = wm.vouts.outs[i].meta.remove(p);
                send_closed(wm, &wm.vouts.outs[i].owner, m.id);
            }
            crate::tseat::refocus(wm, i);
            return true;
        }
    }
    false
}

/// The virtual output a window or layer surface (or a popup of one) lives on.
pub fn output_of_surface(wm: &Wm, surface: &WlSurface) -> Option<Output> {
    let root = tree_root(wm, surface);
    wm.vouts
        .outs
        .iter()
        .find(|v| v.windows.iter().any(|w| root_of(w).as_ref() == Some(&root)))
        .map(|v| v.output.clone())
        .or_else(|| layer_index(wm, &root).map(|i| wm.vouts.outs[i].output.clone()))
}

/// The virtual output (index) whose layer map holds layer surface `surface`.
pub fn layer_index(wm: &Wm, surface: &WlSurface) -> Option<usize> {
    wm.vouts.outs.iter().position(|v| {
        layer_map_for_output(&v.output).layer_for_surface(surface, WindowSurfaceType::TOPLEVEL).is_some()
    })
}

/// Where layer surface `root` of a virtual output sits there (output-local logical px).
pub fn layer_loc(wm: &Wm, root: &WlSurface) -> Option<Point<i32, Logical>> {
    let i = layer_index(wm, root)?;
    let map = layer_map_for_output(&wm.vouts.outs[i].output);
    let l = map.layer_for_surface(root, WindowSurfaceType::TOPLEVEL)?;
    map.layer_geometry(l).map(|g| g.loc)
}

/// A new layer surface asking for `output`: when it is a virtual output, it is mapped there if
/// its client created the output, else closed. False when `output` is no virtual output.
pub fn new_layer(wm: &mut Wm, output: &Output, surface: WlrLayerSurface, namespace: String) -> bool {
    let Some(i) = wm.vouts.outs.iter().position(|v| &v.output == output) else { return false };
    let owner = wm.proto.clients.iter().find(|c| c.res.id() == wm.vouts.outs[i].owner).and_then(|c| c.res.client());
    if owner.is_none() || owner != surface.wl_surface().client() {
        eprintln!("luneo-wm: layer surface {namespace:?} on virtual output {}: not its creator's; closed", output.name());
        surface.send_close();
        return true;
    }
    let wl = surface.wl_surface().clone();
    if let Err(e) = layer_map_for_output(output).map_layer(&LayerSurface::new(surface, namespace)) {
        eprintln!("luneo-wm: layer surface refused: {e}");
        return true;
    }
    wm.send_scale(&wl);
    true
}

fn has_buffer(surface: &WlSurface) -> bool {
    with_renderer_surface_state(surface, |s| s.buffer().is_some()).unwrap_or(false)
}

/// A commit of one of a virtual output's layer surfaces: its configure, the map order, the test
/// keyboard, a frame tick. False when it is none of theirs.
pub fn layer_commit(wm: &mut Wm, surface: &WlSurface) -> bool {
    let Some(i) = layer_index(wm, surface) else { return false };
    {
        let output = wm.vouts.outs[i].output.clone();
        let mut map = layer_map_for_output(&output);
        let Some(layer) = map.layer_for_surface(surface, WindowSurfaceType::TOPLEVEL).cloned() else { return false };
        let initial_sent = with_states(surface, |states| {
            states
                .data_map
                .get::<smithay::wayland::shell::wlr_layer::LayerSurfaceData>()
                .map(|d| d.lock().unwrap().initial_configure_sent)
        }) == Some(true);
        map.arrange();
        let mapped = &mut wm.vouts.outs[i].mapped_layers;
        // As state.rs layer_commit: a bufferless commit asks for a configure (first, or after a
        // null buffer unmapped it).
        if has_buffer(surface) {
            if !mapped.contains(surface) {
                mapped.push(surface.clone());
            }
        } else {
            if !initial_sent || !mapped.contains(surface) {
                layer.layer_surface().send_configure();
            }
            mapped.retain(|s| s != surface);
        }
    }
    crate::tseat::refocus(wm, i);
    tick_soon(wm);
    true
}

/// One of a virtual output's layer surfaces went away. False when it is none of theirs.
pub fn layer_destroyed(wm: &mut Wm, surface: &WlrLayerSurface) -> bool {
    let wl = surface.wl_surface();
    let Some(i) = layer_index(wm, wl) else { return false };
    {
        let mut map = layer_map_for_output(&wm.vouts.outs[i].output);
        let found = map.layers().find(|l| l.layer_surface() == surface).cloned();
        if let Some(l) = found {
            map.unmap_layer(&l);
        }
    }
    let v = &mut wm.vouts.outs[i];
    v.mapped_layers.retain(|s| s != wl);
    v.focusable_layers.retain(|s| s != wl);
    // Later, as in client_gone: this may run inside its client's destruction.
    let output = v.output.clone();
    wm.handle.insert_idle(move |wm| {
        if let Some(i) = wm.vouts.outs.iter().position(|v| v.output == output) {
            crate::tseat::refocus(wm, i);
        }
    });
    tick_soon(wm);
    true
}

/// Mapped layer surfaces of output `i` on `layer`, back to front (layers.rs order).
pub fn layers_on(wm: &Wm, i: usize, layer: Layer) -> Vec<LayerSurface> {
    let v = &wm.vouts.outs[i];
    let map = layer_map_for_output(&v.output);
    crate::layers::stack(&map, layer, &v.mapped_layers).into_iter().filter(|l| has_buffer(l.wl_surface())).collect()
}

/// Output `i`'s mapped top/overlay layer surfaces that want the keyboard, first choice first
/// (overlay before top, the one mapped last first), and whether that first one is exclusive.
pub fn layers_wanting_keyboard(wm: &Wm, i: usize) -> Vec<(WlSurface, bool)> {
    let mut out = Vec::new();
    for layer in [Layer::Overlay, Layer::Top] {
        for l in layers_on(wm, i, layer).iter().rev() {
            match l.cached_state().keyboard_interactivity {
                KeyboardInteractivity::None => {}
                k => out.push((l.wl_surface().clone(), k == KeyboardInteractivity::Exclusive)),
            }
        }
    }
    out
}

/// The surface under `p` (output-local logical px) among output `i`'s layer surfaces on
/// `layers`, front to back, and its origin there.
pub fn layer_surface_under(
    wm: &Wm,
    i: usize,
    layers: &[Layer],
    p: Point<f64, Logical>,
) -> Option<(WlSurface, Point<f64, Logical>, WlSurface)> {
    let v = &wm.vouts.outs[i];
    let map = layer_map_for_output(&v.output);
    for &layer in layers {
        let Some(l) = crate::layers::under(&map, layer, p, &v.mapped_layers) else { continue };
        if !has_buffer(l.wl_surface()) {
            continue;
        }
        let Some(geo) = map.layer_geometry(&l) else { continue };
        if let Some((s, at)) = l.surface_under(p - geo.loc.to_f64(), WindowSurfaceType::ALL) {
            return Some((s, (at + geo.loc).to_f64(), l.wl_surface().clone()));
        }
    }
    None
}

/// A popup's toplevel surface (through nested popups); any other surface itself.
pub fn tree_root(wm: &Wm, surface: &WlSurface) -> WlSurface {
    wm.popups
        .find_popup(surface)
        .and_then(|p| smithay::desktop::find_popup_root_surface(&p).ok())
        .unwrap_or_else(|| surface.clone())
}

/// Whether a root surface is an orphan (a window of a removed virtual output).
pub fn orphaned(wm: &Wm, root: &WlSurface) -> bool {
    wm.vouts.orphans.iter().any(|w| root_of(w).as_ref() == Some(root))
}

/// A commit of a root surface that isn't in `wins`: one of ours gets `on_commit` and a frame
/// tick soon (an orphan only `on_commit`).
pub fn committed(wm: &mut Wm, root: &WlSurface) {
    let is = |w: &Window| root_of(w).as_ref() == Some(root);
    let at = wm.vouts.outs.iter().enumerate().find_map(|(i, v)| v.windows.iter().position(is).map(|p| (i, p)));
    if let Some((i, p)) = at {
        let v = &mut wm.vouts.outs[i];
        v.windows[p].on_commit();
        // A new title or app id: its creator hears it.
        let (app_id, title) = names(&v.windows[p]);
        let changed = v.meta.get_mut(p).filter(|m| m.app_id != app_id || m.title != title).map(|m| {
            m.app_id = app_id;
            m.title = title;
            m.clone()
        });
        if let Some(m) = changed {
            let (owner, name) = (v.owner.clone(), v.output.name());
            send_meta(wm, &owner, &name, &m);
        }
        tick_soon(wm);
    } else if let Some(w) = wm.vouts.orphans.iter().find(|w| is(w)) {
        w.on_commit();
    } else if layer_index(wm, root).is_some() {
        // A subsurface or popup of one of its layer surfaces (A-15 review): its frame clock too.
        tick_soon(wm);
    } else if let Some(w) = wm.xtests.iter().flat_map(|x| x.ors.iter()).find(|w| is(w)) {
        // A menu or tooltip of a virtual output's X window.
        w.on_commit();
        tick_soon(wm);
    }
}

/// Whether a root surface is a window or layer surface of a virtual output (or an orphan of a
/// removed one).
pub fn owns(wm: &Wm, root: &WlSurface) -> bool {
    let is = |w: &Window| root_of(w).as_ref() == Some(root);
    wm.vouts.outs.iter().flat_map(|v| v.windows.iter()).chain(wm.vouts.orphans.iter()).any(is)
        || layer_index(wm, root).is_some()
        || wm.xtests.iter().flat_map(|x| x.ors.iter()).any(is)
}

/// A toplevel went away: true when it was one of ours (or an orphan).
pub fn destroyed(wm: &mut Wm, surface: &smithay::wayland::shell::xdg::ToplevelSurface) -> bool {
    let is = |w: &Window| w.toplevel() == Some(surface);
    for i in 0..wm.vouts.outs.len() {
        if let Some(p) = wm.vouts.outs[i].windows.iter().position(is) {
            wm.vouts.outs[i].windows.remove(p);
            if p < wm.vouts.outs[i].meta.len() {
                let m = wm.vouts.outs[i].meta.remove(p);
                send_closed(wm, &wm.vouts.outs[i].owner, m.id);
            }
            crate::tseat::refocus(wm, i);
            return true;
        }
    }
    let before = wm.vouts.orphans.len();
    wm.vouts.orphans.retain(|w| !is(w));
    before != wm.vouts.orphans.len()
}

/// How long until the next tick: the next 60 Hz boundary after `last`, so a client's own drawing
/// time doesn't add to the frame period (it did, B-113: 16.7 ms after each commit gave 35–60 Hz).
fn next_tick_in(last: Option<Duration>, now: Duration) -> Duration {
    match last {
        Some(last) if now >= last => {
            let since = (now - last).as_micros() % FRAME.as_micros();
            FRAME - Duration::from_micros(since as u64)
        }
        _ => FRAME,
    }
}

fn tick_soon(wm: &mut Wm) {
    if wm.vouts.tick {
        return;
    }
    wm.vouts.tick = true;
    let delay = next_tick_in(wm.vouts.last_tick, wm.start.elapsed());
    let r = wm.handle.insert_source(Timer::from_duration(delay), |_, _, wm| {
        wm.vouts.tick = false;
        let now = wm.start.elapsed();
        wm.vouts.last_tick = Some(now);
        let mut released = crate::games::Released::new(FRAME);
        let watched: Vec<bool> = wm.vouts.outs.iter().map(|v| watched(wm, v, now)).collect();
        // Menus and tooltips of their X windows (xtest.rs).
        let ors: Vec<Vec<Window>> = wm.vouts.outs.iter().map(|v| crate::xtest::ors(wm, &v.output.name())).collect();
        let mut next_slow: Option<Duration> = None;
        for ((v, watched), ors) in wm.vouts.outs.iter_mut().zip(watched).zip(ors) {
            if let Some(wait) = idle_wait(watched, v.last_frame, now) {
                next_slow = Some(next_slow.map_or(wait, |n| n.min(wait)));
                continue;
            }
            v.last_frame = Some(now);
            let o = &v.output;
            for w in v.windows.iter().chain(&ors) {
                w.send_frame(o, now, None, |_, _| Some(o.clone()));
                if let Some(s) = smithay::wayland::seat::WaylandFocus::wl_surface(w) {
                    released.tree(&s, now, true);
                }
            }
            for l in layer_map_for_output(o).layers() {
                l.send_frame(o, now, None, |_, _| Some(o.clone()));
                released.tree(l.wl_surface(), now, true);
            }
        }
        released.flush(wm);
        // Captures waiting for a change of a virtual output get it now.
        crate::capture::rendered(wm);
        if let Some(wait) = next_slow {
            slow_tick(wm, wait);
        }
        TimeoutAction::Drop
    });
    if r.is_err() {
        wm.vouts.tick = false;
    }
}

/// Whether something looks at virtual output `v` now: a live view (PiP, mirror, Agents app), a
/// capture (screenshots, recordings, streams) or recent input.
fn watched(wm: &Wm, v: &VOut, now: Duration) -> bool {
    now < v.awake_until || crate::live::shows(wm, &v.output) || crate::capture::watches(wm, &v.output.name())
}

/// None: an output gets its frame callbacks now; else how long until its next one-second frame.
fn idle_wait(watched: bool, last: Option<Duration>, now: Duration) -> Option<Duration> {
    match last {
        Some(last) if !watched && now < last + IDLE_FRAME => Some(last + IDLE_FRAME - now),
        _ => None,
    }
}

/// Queues the tick for throttled outputs in `wait` (one at a time; a watched output's commits
/// tick sooner anyway).
fn slow_tick(wm: &mut Wm, wait: Duration) {
    if wm.vouts.slow {
        return;
    }
    wm.vouts.slow = true;
    let r = wm.handle.insert_source(Timer::from_duration(wait), |_, _, wm: &mut Wm| {
        wm.vouts.slow = false;
        tick_soon(wm);
        TimeoutAction::Drop
    });
    if r.is_err() {
        wm.vouts.slow = false;
    }
}

/// Whether virtual output `name` draws at its idle rate now (nothing watched it for a while).
pub fn throttled(wm: &Wm, name: &str) -> bool {
    let now = wm.start.elapsed();
    wm.vouts.outs.iter().find(|v| v.output.name() == name).is_some_and(|v| !watched(wm, v, now) && v.last_frame.is_some_and(|l| now > l + 2 * FRAME))
}

/// Something started to look at virtual outputs (a live view shown, a capture): throttled ones
/// get a frame at once.
pub fn kick(wm: &mut Wm) {
    if !wm.vouts.outs.is_empty() {
        tick_soon(wm);
    }
}

/// Input reached virtual output `name`: full rate for a moment, so its app answers at once.
pub fn woken(wm: &mut Wm, name: &str) {
    let until = wm.start.elapsed() + INPUT_AWAKE;
    let Some(v) = wm.vouts.outs.iter_mut().find(|v| v.output.name() == name) else { return };
    let was = v.awake_until;
    v.awake_until = until;
    if was < wm.start.elapsed() {
        tick_soon(wm);
    }
}

/// A virtual output's window fills it: maximized and tiled, or fullscreen on request.
fn set_states(toplevel: &ToplevelSurface, (w, h): (i32, i32), full: bool) {
    const TILED: [xdg_toplevel::State; 4] = [
        xdg_toplevel::State::TiledLeft,
        xdg_toplevel::State::TiledRight,
        xdg_toplevel::State::TiledTop,
        xdg_toplevel::State::TiledBottom,
    ];
    toplevel.with_pending_state(|s| {
        s.size = Some((w, h).into());
        if full {
            s.states.set(xdg_toplevel::State::Fullscreen);
            s.states.unset(xdg_toplevel::State::Maximized);
            for st in TILED {
                s.states.unset(st);
            }
        } else {
            s.states.unset(xdg_toplevel::State::Fullscreen);
            s.states.set(xdg_toplevel::State::Maximized);
            for st in TILED {
                s.states.set(st);
            }
        }
    });
}

/// (Un)fullscreen request of a virtual output's window (B-211 step 4): granted at the output's
/// size. False: no window of a virtual output.
pub fn fullscreen(wm: &mut Wm, surface: &ToplevelSurface, on: bool) -> bool {
    let Some(v) = wm.vouts.outs.iter().find(|v| v.windows.iter().any(|w| w.toplevel() == Some(surface))) else { return false };
    let output = v.output.clone();
    set_states(surface, crate::screens::size_of(&output), on);
    if surface.is_initial_configure_sent() {
        surface.send_configure();
    }
    true
}

/// The root surfaces of the virtual outputs' windows.
pub fn window_surfaces(wm: &Wm) -> Vec<WlSurface> {
    wm.vouts.outs.iter().flat_map(|v| v.windows.iter()).filter_map(smithay::wayland::seat::WaylandFocus::wl_surface).map(|s| s.into_owned()).collect()
}

/// The virtual output of that name.
pub fn by_name(wm: &Wm, name: &str) -> Option<Output> {
    wm.vouts.outs.iter().find(|v| v.output.name() == name).map(|v| v.output.clone())
}

/// What a capture of virtual output `output` shows, front to back, in physical px of the output.
pub fn elements<R: crate::gfx::Gfx>(wm: &Wm, renderer: &mut R, output: &Output) -> Vec<crate::udev::DrmElement<R>> {
    surface_elements(wm, renderer, output)
        .into_iter()
        .map(|e| crate::udev::DrmElement::from(crate::backend::MapElement::from(e)))
        .collect()
}

/// The surfaces virtual output `output` shows, front to back, in physical px of the output (its
/// captures, live views: live.rs).
pub fn surface_elements<R: crate::gfx::Gfx>(wm: &Wm, renderer: &mut R, output: &Output) -> Vec<WaylandSurfaceRenderElement<R>> {
    let Some(i) = wm.vouts.outs.iter().position(|v| &v.output == output) else { return Vec::new() };
    let v = &wm.vouts.outs[i];
    let scale = output.current_scale().fractional_scale();
    let mut out = Vec::new();
    let layer_elements = |renderer: &mut R, out: &mut Vec<WaylandSurfaceRenderElement<R>>, which: &[Layer]| {
        for &layer in which {
            let ls = layers_on(wm, i, layer);
            let map = layer_map_for_output(output);
            for l in ls.iter().rev() {
                let Some(geo) = map.layer_geometry(l) else { continue };
                let at = geo.loc.to_physical_precise_round(scale);
                out.extend(l.render_elements::<WaylandSurfaceRenderElement<R>>(renderer, at, scale.into(), 1.0));
            }
        }
    };
    layer_elements(renderer, &mut out, &[Layer::Overlay, Layer::Top]);
    // Menus and tooltips of its X windows: at their place in X's root window.
    let origin = output.current_location();
    for w in crate::xtest::ors(wm, &output.name()).iter().rev() {
        let Some(x) = w.x11_surface() else { continue };
        let at: Point<i32, Physical> = (x.geometry().loc - origin).to_f64().to_physical(scale).to_i32_round();
        out.extend(w.render_elements::<WaylandSurfaceRenderElement<R>>(renderer, at, scale.into(), 1.0));
    }
    for w in v.windows.iter().rev() {
        let at: Point<i32, Physical> =
            (Point::<f64, Logical>::default() - w.geometry().loc.to_f64()).to_physical(scale).to_i32_round();
        out.extend(w.render_elements::<WaylandSurfaceRenderElement<R>>(renderer, at, scale.into(), 1.0));
    }
    layer_elements(renderer, &mut out, &[Layer::Bottom, Layer::Background]);
    out
}

/// wl_output/xdg_output positions: side by side, `GAP` right of `right` (the real outputs' end).
pub fn advertise(wm: &Wm, right: i32) {
    let mut x = right + GAP;
    for v in &wm.vouts.outs {
        let loc = Point::from((x, 0));
        if v.output.current_location() != loc {
            v.output.change_current_state(None, None, None, Some(loc));
        }
        x += crate::screens::size_of(&v.output).0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_outputs_wait_a_second() {
        let s = Duration::from_millis;
        assert_eq!(idle_wait(false, None, s(5)), None);
        assert_eq!(idle_wait(true, Some(s(1000)), s(1010)), None);
        assert_eq!(idle_wait(false, Some(s(1000)), s(1400)), Some(s(600)));
        assert_eq!(idle_wait(false, Some(s(1000)), s(2000)), None);
    }

    #[test]
    fn ticks_keep_their_phase() {
        let ms = |m: f64| Duration::from_micros((m * 1000.0) as u64);
        // No tick yet: one frame.
        assert_eq!(next_tick_in(None, ms(5.0)), FRAME);
        // A client that commits 10 ms after the tick still gets the next one 16.667 ms after it.
        assert_eq!(next_tick_in(Some(ms(100.0)), ms(110.0)), FRAME - ms(10.0));
        // Late (two frames idle and a bit): the next boundary on the same grid.
        let d = next_tick_in(Some(ms(100.0)), ms(100.0) + FRAME * 2 + ms(3.0));
        assert_eq!(d, FRAME - ms(3.0));
        assert!(next_tick_in(Some(ms(100.0)), ms(100.0)) == FRAME);
    }

    #[test]
    fn create_rules() {
        assert!(check("LUNEO-TEST-wm-a", 1600, 900, 0, false).is_ok());
        assert!(check("DP-2", 1600, 900, 0, false).is_err());
        assert!(check("LUNEO-TEST-", 1600, 900, 0, false).is_err());
        assert!(check("LUNEO-TEST-a b", 1600, 900, 0, false).is_err());
        assert!(check(&format!("LUNEO-TEST-{}", "x".repeat(60)), 1600, 900, 0, false).is_err());
        assert!(check("LUNEO-TEST-x", 63, 900, 0, false).is_err());
        assert!(check("LUNEO-TEST-x", 1600, 8193, 0, false).is_err());
        assert!(check("LUNEO-TEST-x", 1600, 900, 0, true).is_err());
        assert!(check("LUNEO-TEST-x", 1600, 900, MAX, false).is_err());
    }

    #[test]
    fn seats_are_handed_out_only_when_free() {
        // 1 used, 2 free but a client of its old output lives, 3 and 4 free (4 used longer ago).
        let pool = [(1, true, 4), (2, false, 1), (3, false, 3), (4, false, 2)];
        assert_eq!(pick_seat(&pool, &[2]), Some(4));
        assert_eq!(pick_seat(&pool, &[2, 4]), Some(3));
        assert_eq!(pick_seat(&pool, &[]), Some(2));
        assert_eq!(pick_seat(&pool, &[2, 3, 4]), None);
    }

    /// Why the test seats are made at start (`VOuts::with_seats`): with the sys backend a
    /// filtered global made while a client is connected is announced to it anyway (and its bind
    /// refused), one made before is hidden. If the late case stops leaking, wayland-backend fixed
    /// it and seats could be made per output again.
    #[test]
    fn filtered_globals_hide_only_when_made_before_the_client() {
        use std::sync::Arc;
        use wayland_client::protocol::wl_registry;
        use smithay::reexports::wayland_server::protocol::wl_seat::WlSeat as SSeat;
        use smithay::reexports::wayland_server::{self as ws, Display};

        struct S;
        struct C;
        impl ws::backend::ClientData for C {}
        impl ws::GlobalDispatch<SSeat, ()> for S {
            fn bind(_: &mut S, _: &ws::DisplayHandle, _: &ws::Client, r: ws::New<SSeat>, _: &(), i: &mut ws::DataInit<'_, S>) {
                i.init(r, ());
            }
            fn can_view(_: ws::Client, _: &()) -> bool {
                false
            }
        }
        impl ws::Dispatch<SSeat, ()> for S {
            fn request(_: &mut S, _: &ws::Client, _: &SSeat, _: <SSeat as ws::Resource>::Request, _: &(), _: &ws::DisplayHandle, _: &mut ws::DataInit<'_, S>) {}
        }
        #[derive(Default)]
        struct Cl(Vec<String>);
        impl wayland_client::Dispatch<wl_registry::WlRegistry, ()> for Cl {
            fn event(c: &mut Cl, _: &wl_registry::WlRegistry, e: wl_registry::Event, _: &(), _: &wayland_client::Connection, _: &wayland_client::QueueHandle<Cl>) {
                if let wl_registry::Event::Global { interface, .. } = e {
                    c.0.push(interface);
                }
            }
        }

        let mut display: Display<S> = Display::new().unwrap();
        let dh = display.handle();
        dh.create_global::<S, SSeat, ()>(9, ());
        let (a, b) = std::os::unix::net::UnixStream::pair().unwrap();
        dh.clone().insert_client(a, Arc::new(C)).unwrap();
        let conn = wayland_client::Connection::from_socket(b).unwrap();
        let mut q = conn.new_event_queue();
        conn.display().get_registry(&q.handle(), ());
        let mut cl = Cl::default();
        let mut pump = |display: &mut Display<S>, cl: &mut Cl| {
            for _ in 0..4 {
                conn.flush().unwrap();
                display.dispatch_clients(&mut S).unwrap();
                display.flush_clients().unwrap();
                if let Some(g) = conn.prepare_read() {
                    let _ = g.read();
                }
                q.dispatch_pending(cl).unwrap();
            }
        };
        pump(&mut display, &mut cl);
        assert!(!cl.0.iter().any(|i| i == "wl_seat"), "a seat made before the client must stay hidden");
        dh.create_global::<S, SSeat, ()>(9, ());
        pump(&mut display, &mut cl);
        assert!(
            cl.0.iter().any(|i| i == "wl_seat"),
            "wayland-backend no longer announces late filtered globals: VOuts::with_seats may go"
        );
    }

    #[test]
    fn scales() {
        assert_eq!(scale_of(0.0), 1.0);
        assert_eq!(scale_of(-2.0), 1.0);
        assert_eq!(scale_of(f64::NAN), 1.0);
        assert_eq!(scale_of(1.5), 1.5);
        assert_eq!(scale_of(100.0), 8.0);
    }
}
