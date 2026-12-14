//! Virtual outputs (luneo_wm_v1 v10, A-13): headless outputs nobody sees, for test desktops on a
//! luneo-wm host (a nested luneo-wm guest, later luneod's MCP test monitor), the role Hyprland's
//! `output create headless` plays today.
//!
//! - A virtual output is a wl_output (with xdg_output) and nothing else: it is not in
//!   `Wm::screens`, so no camera looks at it, the pointer never reaches it, it shows no island,
//!   and output events (connectors) don't name it. Its wl_output position lies right of every
//!   real output (`advertise`).
//! - Claims (A-13 review): only processes claimed with claim_process (pid + start time) and their
//!   descendants give windows to a virtual output, matching its app_id (empty: any). app_id alone
//!   never moves a window: the person's own kitty would otherwise vanish there. X windows (all from
//!   xwayland-satellite) are never taken.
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
//! - Claims (A-15): claims of processes that ended are dropped before a new one is counted
//!   (a dead claimed process can't be anyone's ancestor any more: its children were reparented),
//!   and a v12 client gets claim_done for every claim_process.

use std::time::Duration;

use smithay::backend::renderer::element::surface::WaylandSurfaceRenderElement;
use smithay::backend::renderer::element::AsRenderElements;
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::desktop::{LayerSurface, Window, WindowSurfaceType, layer_map_for_output};
use smithay::input::Seat;
use smithay::output::{Mode, Output, PhysicalProperties, Scale, Subpixel};
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel;
use smithay::reexports::wayland_server::DisplayHandle;
use smithay::reexports::wayland_server::backend::{GlobalId, ObjectId};
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Physical, Point, Transform};
use smithay::backend::renderer::utils::with_renderer_surface_state;
use smithay::wayland::compositor::with_states;
use smithay::wayland::shell::wlr_layer::{KeyboardInteractivity, Layer, LayerSurface as WlrLayerSurface};
use smithay::wayland::shell::xdg::XdgToplevelSurfaceData;

use crate::state::Wm;

/// Every virtual output's name starts with this (luneod leaves such outputs alone).
pub const PREFIX: &str = "LUNEO-TEST-";
/// At most this many at a time.
const MAX: usize = 8;
/// Frame ticks of a virtual output (60 Hz).
const FRAME: Duration = Duration::from_micros(16_667);
/// Gap between the real outputs and the virtual ones in the wl_output layout.
const GAP: i32 = 2000;
/// At most this many claimed processes per output.
const MAX_CLAIMS: usize = 16;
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
    pub windows: Vec<Window>,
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
}

#[derive(Default)]
pub struct VOuts {
    pub outs: Vec<VOut>,
    /// Windows of removed virtual outputs, asked to close: never drawn.
    orphans: Vec<Window>,
    /// A frame tick is queued.
    tick: bool,
    /// The test seats, created with luneo-wm before any client connects (see `with_seats`);
    /// empty when seat names can't be read (tseat::names_readable).
    pool: Vec<PoolSeat>,
    /// Clients tagged with a test seat (state::insert_client): a seat is given to a new output
    /// only once none of them is left.
    tagged: Vec<(u64, std::sync::Weak<crate::state::ClientState>)>,
    /// Counts handouts (least recently used seat first).
    handouts: u64,
}

/// A test seat of the pool: id, seat, whether an output has it, when it was last handed out.
struct PoolSeat {
    id: u64,
    seat: smithay::input::Seat<Wm>,
    used: bool,
    last: u64,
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
                v.pool.push(PoolSeat { id, seat, used: false, last: 0 });
            }
        }
        v
    }

    /// A client tagged with test seat `id` connected.
    pub fn tagged(&mut self, id: u64, client: &std::sync::Arc<crate::state::ClientState>) {
        self.tagged.retain(|(_, w)| w.strong_count() > 0);
        self.tagged.push((id, std::sync::Arc::downgrade(client)));
    }

    /// A free test seat (no output has it, no client tagged with it is left), least recently used.
    fn take_seat(&mut self) -> Option<(u64, Seat<Wm>)> {
        self.tagged.retain(|(_, w)| w.strong_count() > 0);
        let tagged: Vec<u64> = self.tagged.iter().map(|t| t.0).collect();
        let pool: Vec<(u64, bool, u64)> = self.pool.iter().map(|p| (p.id, p.used, p.last)).collect();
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
    let taken_seat = wm.vouts.take_seat();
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
        windows: Vec::new(),
        seat,
        seat_id: seat_id.unwrap_or(0),
        pointer: Point::default(),
        mapped_layers: Vec::new(),
        focusable_layers: Vec::new(),
    });
    crate::screens::advertise(wm);
    if show && res.version() >= 12 && let Some(id) = seat_id {
        res.test_seat(name.to_string(), crate::tseat::seat_name_for(id));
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
    let Some(v) = wm.vouts.outs.iter_mut().find(|v| v.output.name() == name && v.owner == *owner) else {
        eprintln!("luneo-wm: claim_process: no virtual output {name:?} of this client; ignored");
        return false;
    };
    // Not init, not luneo-wm itself (every program it starts would follow).
    let usable = pid > 1 && pid as u32 != std::process::id();
    let Some(st) = usable.then(|| proc_stat(pid)).flatten() else {
        eprintln!("luneo-wm: claim_process {name}: no process {pid} to claim; ignored");
        return false;
    };
    // A session leader (a program started with setsid) takes its whole session along: what it
    // forks into the background (reparented to init before its window comes) stays claimed. Never
    // the claiming client's own session (luneod's would take every program it starts).
    let session = st.sid == pid && pid != client_pid;
    let claim = Claim { pid, start: st.start, session };
    match add_claim(&mut v.claims, claim, |p| proc_stat(p).map(|s| s.start), session_has_members) {
        Ok(()) => {
            let what = if session { "its session" } else { "its children" };
            eprintln!("luneo-wm: virtual output {name} takes windows of process {pid} and {what}");
            true
        }
        Err(()) => {
            eprintln!("luneo-wm: claim_process {name}: {MAX_CLAIMS} live claims already; ignored");
            false
        }
    }
}

/// A claimed process (A-13 review, A-15).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Claim {
    pub pid: i32,
    /// Its start time (/proc stat field 22): a pid reused later is another process.
    pub start: u64,
    /// It led its own session when claimed: every process of that session started since counts.
    pub session: bool,
}

/// Adds a claim after dropping those that can't match any more: the process ended (`start_of`
/// gives a running process's start time; another one: the pid was reused) and, for a session
/// claim, no process is left in its session (`session_alive`). Err past MAX_CLAIMS.
fn add_claim(
    claims: &mut Vec<Claim>,
    claim: Claim,
    start_of: impl Fn(i32) -> Option<u64>,
    session_alive: impl Fn(i32) -> bool,
) -> Result<(), ()> {
    claims.retain(|c| start_of(c.pid) == Some(c.start) || c.session && session_alive(c.pid));
    if let Some(c) = claims.iter_mut().find(|c| c.pid == claim.pid && c.start == claim.start) {
        c.session |= claim.session;
        return Ok(());
    }
    if claims.len() >= MAX_CLAIMS {
        return Err(());
    }
    claims.push(claim);
    Ok(())
}

/// What luneo-wm reads from /proc/<pid>/stat.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stat {
    pub ppid: i32,
    pub sid: i32,
    pub start: u64,
}

/// Parent pid, session id and start time from a /proc/<pid>/stat line (the name may hold
/// spaces and parens).
pub fn parse_stat(stat: &str) -> Option<Stat> {
    let rest = &stat[stat.rfind(')')? + 1..];
    let f: Vec<&str> = rest.split_whitespace().collect();
    // f[0] is field 3 (state): ppid is field 4, session field 6, starttime field 22.
    Some(Stat { ppid: f.get(1)?.parse().ok()?, sid: f.get(3)?.parse().ok()?, start: f.get(19)?.parse().ok()? })
}

fn proc_stat(pid: i32) -> Option<Stat> {
    parse_stat(&std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?)
}

/// Whether any process is in session `sid` (a /proc scan: only when a claim is added).
fn session_has_members(sid: i32) -> bool {
    let Ok(dir) = std::fs::read_dir("/proc") else { return false };
    dir.flatten()
        .filter_map(|e| e.file_name().to_str().and_then(|n| n.parse::<i32>().ok()))
        .any(|p| proc_stat(p).is_some_and(|s| s.sid == sid))
}

/// Whether `pid` is claimed: one of `claims` or a descendant of one (parent chain, at most 64
/// steps), or in the session of a session claim and started after its leader.
pub fn descends(pid: i32, claims: &[Claim], stat: impl Fn(i32) -> Option<Stat>) -> bool {
    if pid <= 1 {
        return false;
    }
    let Some(me) = stat(pid) else { return false };
    if claims.iter().any(|c| c.session && c.pid == me.sid && me.start >= c.start) {
        return true;
    }
    let mut p = pid;
    for _ in 0..64 {
        if p <= 1 {
            return false;
        }
        let Some(s) = stat(p) else { return false };
        if claims.iter().any(|c| c.pid == p && c.start == s.start) {
            return true;
        }
        p = s.ppid;
    }
    false
}

/// The virtual output (with a test seat) that claims a new client's process, if any: the client
/// then sees only that output's seat (tseat::can_view).
pub fn claimed_by(wm: &Wm, pid: i32) -> Option<(u64, String)> {
    if pid <= 0 || wm.vouts.outs.iter().all(|v| v.claims.is_empty()) {
        return None;
    }
    // xwayland-satellite (luneo-wm's child, so claimed when luneo-wm itself runs on a virtual
    // output) serves every X window: it keeps the person's seat (A-14 review).
    if crate::xwayland::satellite_pid(&wm.xwayland).is_some_and(|s| s as i32 == pid) {
        return None;
    }
    let v = wm.vouts.outs.iter().find(|v| v.seat.is_some() && descends(pid, &v.claims, proc_stat))?;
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
    for w in v.windows.drain(..) {
        if let Some(t) = w.toplevel() {
            v.output.leave(t.wl_surface());
            t.send_close();
        }
        wm.vouts.orphans.push(w);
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

/// A new toplevel's first commit (still in `wins`, not placed): when its process is claimed by a
/// virtual output (and the app_id matches) it moves there and gets its configure. True when taken.
pub fn claim(wm: &mut Wm, window: &Window) -> bool {
    if wm.vouts.outs.iter().all(|v| v.claims.is_empty()) {
        return false;
    }
    let Some(pos) = wm.wins.iter().position(|w| &w.window == window && !w.placed) else { return false };
    let client_pid = wm.wins[pos].client_pid;
    // X windows all come from xwayland-satellite (luneo-wm's child): never claimed.
    if client_pid <= 0 || crate::xwayland::satellite_pid(&wm.xwayland).is_some_and(|s| s as i32 == client_pid) {
        return false;
    }
    let Some(toplevel) = window.toplevel().cloned() else { return false };
    let app_id = with_states(toplevel.wl_surface(), |s| {
        s.data_map.get::<XdgToplevelSurfaceData>().and_then(|d| d.lock().unwrap().app_id.clone())
    })
    .unwrap_or_default();
    let Some(i) = wm.vouts.outs.iter().position(|v| {
        !v.claims.is_empty() && (v.app_id.is_empty() || v.app_id == app_id) && descends(client_pid, &v.claims, proc_stat)
    }) else {
        return false;
    };
    let win = wm.wins.remove(pos);
    wm.space.unmap_elem(&win.window);
    let output = wm.vouts.outs[i].output.clone();
    eprintln!("luneo-wm: window {} ({app_id:?}) goes to virtual output {}", win.id, output.name());
    let (w, h) = crate::screens::size_of(&output);
    toplevel.with_pending_state(|s| {
        s.size = Some((w, h).into());
        s.states.set(xdg_toplevel::State::Maximized);
        for st in [
            xdg_toplevel::State::TiledLeft,
            xdg_toplevel::State::TiledRight,
            xdg_toplevel::State::TiledTop,
            xdg_toplevel::State::TiledBottom,
        ] {
            s.states.set(st);
        }
    });
    toplevel.send_configure();
    output.enter(toplevel.wl_surface());
    wm.vouts.outs[i].windows.push(win.window);
    wm.send_scale(toplevel.wl_surface());
    crate::tseat::refocus(wm, i);
    true
}

/// The virtual output a window or layer surface (or a popup of one) lives on.
pub fn output_of_surface(wm: &Wm, surface: &WlSurface) -> Option<Output> {
    let root = tree_root(wm, surface);
    wm.vouts
        .outs
        .iter()
        .find(|v| v.windows.iter().any(|w| w.toplevel().is_some_and(|t| *t.wl_surface() == root)))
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
    wm.vouts.orphans.iter().any(|w| w.toplevel().is_some_and(|t| t.wl_surface() == root))
}

/// A commit of a root surface that isn't in `wins`: one of ours gets `on_commit` and a frame
/// tick soon (an orphan only `on_commit`).
pub fn committed(wm: &mut Wm, root: &WlSurface) {
    let is = |w: &Window| w.toplevel().is_some_and(|t| t.wl_surface() == root);
    if let Some(w) = wm.vouts.outs.iter().flat_map(|v| v.windows.iter()).find(|w| is(w)) {
        w.on_commit();
        tick_soon(wm);
    } else if let Some(w) = wm.vouts.orphans.iter().find(|w| is(w)) {
        w.on_commit();
    }
}

/// Whether a root surface is a window or layer surface of a virtual output (or an orphan of a
/// removed one).
pub fn owns(wm: &Wm, root: &WlSurface) -> bool {
    let is = |w: &Window| w.toplevel().is_some_and(|t| t.wl_surface() == root);
    wm.vouts.outs.iter().flat_map(|v| v.windows.iter()).chain(wm.vouts.orphans.iter()).any(is)
        || layer_index(wm, root).is_some()
}

/// A toplevel went away: true when it was one of ours (or an orphan).
pub fn destroyed(wm: &mut Wm, surface: &smithay::wayland::shell::xdg::ToplevelSurface) -> bool {
    let is = |w: &Window| w.toplevel() == Some(surface);
    for i in 0..wm.vouts.outs.len() {
        if let Some(p) = wm.vouts.outs[i].windows.iter().position(is) {
            wm.vouts.outs[i].windows.remove(p);
            crate::tseat::refocus(wm, i);
            return true;
        }
    }
    let before = wm.vouts.orphans.len();
    wm.vouts.orphans.retain(|w| !is(w));
    before != wm.vouts.orphans.len()
}

fn tick_soon(wm: &mut Wm) {
    if wm.vouts.tick {
        return;
    }
    wm.vouts.tick = true;
    let r = wm.handle.insert_source(Timer::from_duration(FRAME), |_, _, wm| {
        wm.vouts.tick = false;
        let now = wm.start.elapsed();
        for v in &wm.vouts.outs {
            let o = &v.output;
            for w in &v.windows {
                w.send_frame(o, now, None, |_, _| Some(o.clone()));
            }
            for l in layer_map_for_output(o).layers() {
                l.send_frame(o, now, None, |_, _| Some(o.clone()));
            }
        }
        // Captures waiting for a change of a virtual output get it now.
        crate::capture::rendered(wm);
        TimeoutAction::Drop
    });
    if r.is_err() {
        wm.vouts.tick = false;
    }
}

/// The virtual output of that name.
pub fn by_name(wm: &Wm, name: &str) -> Option<Output> {
    wm.vouts.outs.iter().find(|v| v.output.name() == name).map(|v| v.output.clone())
}

/// What a capture of virtual output `output` shows, front to back, in physical px of the output.
pub fn elements(wm: &Wm, renderer: &mut GlesRenderer, output: &Output) -> Vec<crate::udev::DrmElement> {
    let Some(i) = wm.vouts.outs.iter().position(|v| &v.output == output) else { return Vec::new() };
    let v = &wm.vouts.outs[i];
    let scale = output.current_scale().fractional_scale();
    let mut out = Vec::new();
    let layer_elements = |renderer: &mut GlesRenderer, out: &mut Vec<crate::udev::DrmElement>, which: &[Layer]| {
        for &layer in which {
            let ls = layers_on(wm, i, layer);
            let map = layer_map_for_output(output);
            for l in ls.iter().rev() {
                let Some(geo) = map.layer_geometry(l) else { continue };
                let at = geo.loc.to_physical_precise_round(scale);
                out.extend(
                    l.render_elements::<WaylandSurfaceRenderElement<GlesRenderer>>(renderer, at, scale.into(), 1.0)
                        .into_iter()
                        .map(|e| crate::udev::DrmElement::from(crate::backend::MapElement::from(e))),
                );
            }
        }
    };
    layer_elements(renderer, &mut out, &[Layer::Overlay, Layer::Top]);
    for w in v.windows.iter().rev() {
        let at: Point<i32, Physical> =
            (Point::<f64, Logical>::default() - w.geometry().loc.to_f64()).to_physical(scale).to_i32_round();
        out.extend(
            w.render_elements::<WaylandSurfaceRenderElement<GlesRenderer>>(renderer, at, scale.into(), 1.0)
                .into_iter()
                .map(|e| crate::udev::DrmElement::from(crate::backend::MapElement::from(e))),
        );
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
    fn stat_lines() {
        let line = "1234 (we ird) name) S 77 1234 1200 0 -1 4194560 100 0 0 0 1 2 0 0 20 0 1 0 98765 1000 10";
        assert_eq!(parse_stat(line), Some(Stat { ppid: 77, sid: 1200, start: 98765 }));
        assert_eq!(parse_stat("garbage"), None);
    }

    fn st(ppid: i32, sid: i32, start: u64) -> Option<Stat> {
        Some(Stat { ppid, sid, start })
    }

    #[test]
    fn claims_reach_descendants_only() {
        // 10 (start 5) → 20 → 30; 40 is elsewhere (parent 1). All in session 3.
        let tree = |p: i32| match p {
            10 => st(1, 3, 5),
            20 => st(10, 3, 6),
            30 => st(20, 3, 7),
            40 => st(1, 3, 8),
            _ => None,
        };
        let claims = [Claim { pid: 10, start: 5, session: false }];
        assert!(descends(10, &claims, tree));
        assert!(descends(30, &claims, tree));
        assert!(!descends(40, &claims, tree));
        // pid 10 reused by another process (other start time): not claimed.
        assert!(!descends(30, &[Claim { pid: 10, start: 4, session: false }], tree));
        assert!(!descends(1, &claims, tree));
    }

    /// A program that forks into the background: its leader exits, the child is reparented to
    /// init before its window comes. A session claim still covers it (A-15).
    #[test]
    fn session_claims_cover_reparented_children() {
        // Leader 10 (session 10, start 5) is gone; 20 (start 6) now has parent 1, session 10.
        // 30 is another session's; 40 in session 10 but older than the claim (can't happen for a
        // real session, a reused number would): not claimed.
        let tree = |p: i32| match p {
            20 => st(1, 10, 6),
            30 => st(1, 7, 9),
            40 => st(1, 10, 2),
            _ => None,
        };
        let session = [Claim { pid: 10, start: 5, session: true }];
        assert!(descends(20, &session, tree));
        assert!(!descends(30, &session, tree));
        assert!(!descends(40, &session, tree));
        // The same without the session: the background child escapes.
        assert!(!descends(20, &[Claim { pid: 10, start: 5, session: false }], tree));
    }

    /// Claims of ended processes make room; a pid reused by another process isn't the claim; a
    /// session claim stays while its session has processes.
    #[test]
    fn dead_claims_are_dropped() {
        let c = |pid, session| Claim { pid, start: 1, session };
        let mut claims = Vec::new();
        // 16 programs, all running.
        for p in 0..MAX_CLAIMS as i32 {
            assert!(add_claim(&mut claims, c(100 + p, false), |_| Some(1), |_| false).is_ok());
        }
        assert_eq!(claims.len(), MAX_CLAIMS);
        // While they run, a 17th is refused.
        assert!(add_claim(&mut claims, c(500, false), |_| Some(1), |_| false).is_err());
        // All ended (pid 100 now another process, start 9): room again.
        assert!(add_claim(&mut claims, c(500, false), |p| (p == 100).then_some(9), |_| false).is_ok());
        assert_eq!(claims, [c(500, false)]);
        // The same claim again: still one.
        assert!(add_claim(&mut claims, c(500, false), |_| Some(1), |_| false).is_ok());
        assert_eq!(claims.len(), 1);
        // A session claim whose leader ended stays while its session has processes.
        let mut claims = vec![c(600, true)];
        assert!(add_claim(&mut claims, c(700, false), |p| (p == 700).then_some(1), |s| s == 600).is_ok());
        assert_eq!(claims, [c(600, true), c(700, false)]);
        assert!(add_claim(&mut claims, c(800, false), |p| (p == 800).then_some(1), |_| false).is_ok());
        assert_eq!(claims, [c(800, false)]);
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
