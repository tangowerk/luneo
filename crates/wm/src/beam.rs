//! luneo-beam (B-198): a TV set as a screen, driven by a receiver in the network that shows exactly the pixels it gets.
//! `[[beam]]` in luneo.toml names it; its network display (netout.rs) exists while the receiver answers.
//!
//! - The receiver's vsync is the clock, not a timer here. A thread per receiver hears its reports, and `Pacer` says
//!   when a frame must begin to be there just before the next vsync: as late as possible, for little input lag.
//! - Then the screen's windows get their frame callbacks. A fullscreen window (a game) answers with a commit, which is
//!   drawn and sent at once; otherwise what there is goes out at the tick. Nothing changed: nothing is sent.
//! - The receiver's report names the picture it shows: then the windows drawn in it hear when they were presented.
//! - Encoding and sending are another thread's work. Lost packets aren't sent again; a report of missing lines makes the
//!   next tick send the whole picture.

use std::collections::VecDeque;
use std::net::{SocketAddr, ToSocketAddrs, UdpSocket};
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use luneo_wmconf::{BeamGeometry, Flicker};

use luneo_beam_proto::{BlockInfo, Encoding, MAX_PACKET, Mode, PORT, Pacer, Packet, PixelFormat, RESERVE_US, SetMode, Vsync, fragments};
use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::element::Id;
use smithay::backend::renderer::gles::{GlesRenderer, GlesTexture};
use smithay::backend::renderer::{Bind, Blit, ExportMem, Offscreen, TextureFilter};
use smithay::desktop::utils::OutputPresentationFeedback;
use smithay::output::Output;
use smithay::reexports::calloop::RegistrationToken;
use smithay::reexports::calloop::channel::{Event, Sender, channel};
use smithay::reexports::wayland_protocols::wp::presentation_time::server::wp_presentation_feedback::Kind;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Clock, Monotonic, Physical, Rectangle, Size, Time, Transform};
use smithay::wayland::presentation::Refresh;

use crate::state::Wm;

/// Lines per block, as large as LZ4 likes and as small as a lost packet should cost.
const LINES: usize = 16;
/// The receiver is gone after this long without a report.
const GONE: Duration = Duration::from_secs(2);
/// How often the mode is asked for: also keeps the display ours while nothing changes.
const ASK: Duration = Duration::from_millis(300);
/// A receiver that stayed silent this long is off: asked and looked for more rarely, so an idle session
/// doesn't wake 50 times a second for a TV that is switched off.
const OFF: Duration = Duration::from_secs(5);
const ASK_OFF: Duration = Duration::from_secs(2);
const WAIT_OFF_US: u64 = 500_000;
/// Over a fullscreen window the pointer is only drawn this long after it was moved: nobody at the TV set moves it out of the way.
const POINTER_REST: Duration = Duration::from_secs(2);

/// Pictures on their way at most; normally one or two.
const UNSEEN: usize = 16;

#[derive(Default)]
pub struct Beams {
    list: Vec<Beam>,
}

struct Beam {
    conf: luneo_wmconf::Beam,
    link: Arc<Link>,
    source: RegistrationToken,
    frames: mpsc::Sender<Frame>,
    screen: Option<Screen>,
}

/// The network display while the receiver answers.
struct Screen {
    output: Output,
    /// What the windows are drawn in; made to fit the picture's area when that differs.
    size: Size<i32, Physical>,
    raster: (usize, usize),
    damage: Option<OutputDamageTracker>,
    texture: Option<GlesTexture>,
    /// In the size of the area, and that size.
    fitted: Option<(Size<i32, Physical>, GlesTexture)>,
    fs_bg: Id,
    /// Callbacks went out after this vsync, the game's frame isn't there yet.
    waiting: Option<Tick>,
    /// Since when a fullscreen window covers it.
    game: Option<Instant>,
    /// The windows drawn in pictures on their way, by `Frame::id`: they hear when the receiver shows them.
    unseen: VecDeque<(u64, OutputPresentationFeedback)>,
    drawn: u64,
}

/// What the threads share.
pub struct Link {
    pub stop: AtomicBool,
    /// The receiver answers.
    pub up: AtomicBool,
    /// The sample it plays, and when it said so.
    pub played: Mutex<Option<(u32, Instant)>>,
    mode: Mutex<Mode>,
    /// The frame begun after this vsync was sent; the application had it ready this many us after its start.
    sent: Mutex<Option<(u32, u32)>>,
    stats: Mutex<Stats>,
    /// Pictures sent and not shown yet: the number the receiver knows, `Frame::id`.
    on_way: Mutex<VecDeque<(u32, u64)>>,
}

#[derive(Clone, Copy)]
struct Tick {
    seq: u32,
    at: Instant,
}

struct Frame {
    id: u64,
    tick: Tick,
    /// From the tick until the application was ready, us.
    app: u32,
    /// RGBA, without padding.
    pixels: Vec<u8>,
    width: usize,
    height: usize,
    /// The whole picture of the mode, and how this one lies in it.
    raster: (usize, usize),
    geometry: BeamGeometry,
    flicker: Flicker,
}

enum Msg {
    /// The receiver answers, in this mode.
    Up(Mode),
    Tick(Tick),
    /// Lines got lost: send everything again.
    Again,
    /// Picture `id` (and what the ones before it had) is on the screen since `at`.
    Shown { id: u64, at: Duration, period: Duration, seq: u32 },
    Down,
}

/// Times in us, printed with LUNEO_BEAM_STATS=1 every five seconds.
#[derive(Default)]
struct Stats {
    /// From the tick to the game's frame, drawing and reading back, encoding and sending.
    app: Vec<u32>,
    draw: Vec<u32>,
    send: Vec<u32>,
    /// By the receiver: before the vsync.
    ready: Vec<u32>,
    late: u32,
    missing: u32,
    lost: u32,
    /// Samples the receiver missed; its count at the last report with sound.
    samples: u32,
    counted: Option<u32>,
    /// The middle of the picture was bright, and that changed with the frame just sent.
    bright: bool,
    flip: bool,
}

fn stats_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LUNEO_BEAM_STATS").is_some_and(|v| v != "0"))
}

/// The mode a `[[beam]]` asks for, with the picture moved.
fn mode_of(b: &luneo_wmconf::Beam) -> Result<Mode, String> {
    let mode = Mode::from_name(&b.mode).ok_or_else(|| {
        format!("no mode {:?}, there are {}", b.mode, Mode::PRESETS.map(|(name, _)| name).join(", "))
    })?;
    match (mode, b.shift) {
        (_, [0, 0]) => Ok(mode),
        (Mode::Scart(s), [x, y]) => s.shifted(x, y).map(Mode::Scart).ok_or_else(|| format!("no room to shift the picture by {x}, {y}")),
        _ => Err("only modes over SCART can be shifted".into()),
    }
}

/// What the config says about the picture in the mode it asks for.
fn geometry_of(b: &luneo_wmconf::Beam) -> BeamGeometry {
    b.geometry.get(&b.mode).copied().unwrap_or_default()
}

pub fn is_screen(wm: &Wm, output: &Output) -> bool {
    wm.beams.list.iter().any(|b| b.screen.as_ref().is_some_and(|s| &s.output == output))
}

/// Every width in logical pixels a TV set's screen can have, for its place in the layout; the other outputs: none.
pub fn widths(wm: &Wm, output: &Output) -> Vec<i32> {
    let Some(b) = wm.beams.list.iter().find(|b| b.screen.as_ref().is_some_and(|s| &s.output == output)) else { return Vec::new() };
    let scale = output.current_scale().fractional_scale();
    let areas = b.conf.geometry.values().map(|g| g.area[2] as usize).filter(|w| *w > 0);
    let modes = Mode::PRESETS.iter().map(|(_, m)| m).filter(|m| m.is_scart()).map(|m| m.width());
    let render = Some(b.conf.render[0] as usize).filter(|w| *w > 0);
    // A game's own size isn't among the presets.
    let now = Mode::from_name(&b.conf.mode).map(|m| m.width());
    let mut all: Vec<i32> = areas.chain(modes).chain(now).chain(render).map(|w| (w as f64 / scale).round() as i32).collect();
    all.sort_unstable_by(|a, b| b.cmp(a));
    all.dedup();
    all
}

/// At start and when `[[beam]]` changed.
pub fn config_changed(wm: &mut Wm) {
    let wanted: Vec<luneo_wmconf::Beam> = wm.conf.cur.beams.iter().filter(|b| b.enabled).cloned().collect();
    let mut i = 0;
    while i < wm.beams.list.len() {
        let old = &wm.beams.list[i].conf;
        if wanted.iter().any(|b| b.name == old.name && b.address == old.address) {
            i += 1;
        } else {
            let b = wm.beams.list.remove(i);
            b.link.stop.store(true, Ordering::Relaxed);
            wm.handle.remove(b.source);
            if let Some(mut s) = b.screen {
                s.unseen.iter_mut().for_each(|u| u.1.discarded());
                crate::netout::remove_own(wm, &s.output);
            }
        }
    }
    let mut again = Vec::new();
    for conf in wanted {
        let mode = match mode_of(&conf) {
            Ok(m) => m,
            Err(e) => {
                eprintln!("luneo-wm: beam {}: {e}", conf.name);
                continue;
            }
        };
        match wm.beams.list.iter_mut().find(|b| b.conf.name == conf.name) {
            Some(b) => {
                let old = std::mem::replace(&mut *b.link.mode.lock().unwrap(), mode);
                let moved = geometry_of(&b.conf) != geometry_of(&conf) || b.conf.flicker_filter != conf.flicker_filter || b.conf.game_filter != conf.game_filter || b.conf.render != conf.render;
                b.conf = conf;
                // In another mode the receiver's answer does it.
                if moved && old == mode && b.screen.is_some() {
                    again.push((b.conf.name.clone(), mode));
                }
            }
            None => start(wm, conf, mode),
        }
    }
    for (name, mode) in again {
        heard(wm, &name, Msg::Up(mode));
    }
}

fn start(wm: &mut Wm, conf: luneo_wmconf::Beam, mode: Mode) {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(crate::priority::high);
    let link = Arc::new(Link { stop: false.into(), up: false.into(), played: Mutex::new(None), mode: Mutex::new(mode), sent: Mutex::new(None), stats: Mutex::default(), on_way: Mutex::default() });
    let (tx, rx) = channel();
    let name = conf.name.clone();
    let source = wm.handle.insert_source(rx, move |ev, _, wm| {
        if let Event::Msg(m) = ev {
            heard(wm, &name, m);
        }
    });
    let Ok(source) = source else { return };
    let (frames, queue) = mpsc::channel();
    let (address, l, name) = (conf.address.clone(), link.clone(), conf.name.clone());
    let thread = std::thread::Builder::new().name("beam".into()).spawn(move || listen(&address, &name, &l, &tx, queue));
    if let Err(e) = thread {
        eprintln!("luneo-wm: beam {}: {e}", conf.name);
        wm.handle.remove(source);
        return;
    }
    wm.beams.list.push(Beam { conf, link, source, frames, screen: None });
}

// ---------------------------------------------------------------------------------------------
// In the compositor

fn heard(wm: &mut Wm, name: &str, msg: Msg) {
    let Some(i) = wm.beams.list.iter().position(|b| b.conf.name == name) else { return };
    match msg {
        Msg::Up(mode) => {
            let conf = &wm.beams.list[i].conf;
            let [_, _, w, h] = geometry_of(conf).area_in(mode.width(), mode.height()).map(|v| v as i32);
            let (w, h) = if conf.render_ok() && conf.render != [0, 0] { (conf.render[0].into(), conf.render[1].into()) } else { (w, h) };
            if wm.beams.list[i].screen.as_ref().is_some_and(|s| (s.size.w, s.size.h) == (w, h)) {
                if let Some(s) = &mut wm.beams.list[i].screen {
                    s.damage = None;
                    s.raster = (mode.width(), mode.height());
                }
                return;
            }
            down(wm, i);
            let refresh = (1_000_000_000_000 / mode.period_ns()) as i32;
            let output = format!("{}{name}", crate::netout::PREFIX);
            let made = crate::netout::create_paced(wm, None, &output, w, h, refresh, 1.0, &format!("beam-{name}"), true);
            wm.beams.list[i].screen = made.map(|output| Screen {
                output,
                size: (w, h).into(),
                raster: (mode.width(), mode.height()),
                damage: None,
                texture: None,
                fitted: None,
                fs_bg: Id::new(),
                waiting: None,
                game: None,
                unseen: VecDeque::new(),
                drawn: 0,
            });
        }
        Msg::Down => down(wm, i),
        Msg::Again => {
            if let Some(s) = &mut wm.beams.list[i].screen {
                s.damage = None;
            }
        }
        Msg::Shown { id, at, period, seq } => {
            let Some(s) = &mut wm.beams.list[i].screen else { return };
            // A picture left out because a newer one was there: what it had new is in the newer one.
            while s.unseen.front().is_some_and(|u| u.0 <= id) {
                let Some((_, mut fb)) = s.unseen.pop_front() else { break };
                fb.presented(Time::<Monotonic>::from(at), Refresh::fixed(period), seq as u64, Kind::Vsync);
            }
        }
        Msg::Tick(tick) => {
            let Some(output) = wm.beams.list[i].screen.as_ref().map(|s| s.output.clone()) else { return };
            // What is there already goes first; a game that drew all it was asked for has nothing new here.
            let sent = draw(wm, i, tick);
            if let Some(s) = &mut wm.beams.list[i].screen {
                s.waiting = (!sent).then_some(tick);
            }
            crate::netout::tick(wm, &output);
        }
    }
}

fn down(wm: &mut Wm, i: usize) {
    if let Some(mut s) = wm.beams.list[i].screen.take() {
        s.unseen.iter_mut().for_each(|u| u.1.discarded());
        crate::netout::remove_own(wm, &s.output);
    }
}

/// A window tree committed: the frame a receiver waits for goes out now.
pub fn committed(wm: &mut Wm, root: &WlSurface) {
    for i in 0..wm.beams.list.len() {
        let Some(s) = wm.beams.list[i].screen.as_ref().filter(|s| s.waiting.is_some()) else { continue };
        if !is_game(wm, &s.output, root) {
            continue;
        }
        let name = wm.beams.list[i].conf.name.clone();
        // Not within the commit: drawing reads the surfaces.
        wm.handle.insert_idle(move |wm| {
            let Some(i) = wm.beams.list.iter().position(|b| b.conf.name == name) else { return };
            let Some(tick) = wm.beams.list[i].screen.as_mut().and_then(|s| s.waiting.take()) else { return };
            if !draw(wm, i, tick)
                && let Some(s) = &mut wm.beams.list[i].screen
            {
                s.waiting = Some(tick);
            }
        });
    }
}

/// Whether `root` is a fullscreen window on `output`.
fn is_game(wm: &Wm, output: &Output, root: &WlSurface) -> bool {
    let Some(at) = wm.space.output_geometry(output) else { return false };
    wm.wins
        .iter()
        .find(|w| w.surface().as_ref() == Some(root))
        .is_some_and(|w| w.fullscreen && w.placed && wm.space.element_location(&w.window) == Some(at.loc))
}

/// Whether the pointer is drawn: over a game (there since `game`) only when it was moved since then, and lately.
fn shows_pointer(game: Option<Instant>, moved: Option<Instant>, now: Instant) -> bool {
    game.is_none_or(|since| moved.is_some_and(|m| m > since && now.saturating_duration_since(m) < POINTER_REST))
}

/// Draws the screen and hands it to the sender if anything changed.
fn draw(wm: &mut Wm, i: usize, tick: Tick) -> bool {
    let renderer: *mut GlesRenderer = match crate::backend::renderer(wm) {
        Some(crate::gfx::AnyRenderer::Gles(r)) => r,
        // Without a GPU: not supported.
        _ => return false,
    };
    // SAFETY: the renderer lives in wm.backend / wm.udev, which building elements doesn't touch (as in capture.rs).
    match draw_with(wm, unsafe { &mut *renderer }, i, tick) {
        Ok(sent) => sent,
        Err(e) => {
            eprintln!("luneo-wm: beam {}: {e}", wm.beams.list[i].conf.name);
            false
        }
    }
}

fn draw_with(wm: &mut Wm, renderer: &mut GlesRenderer, i: usize, tick: Tick) -> Result<bool, String> {
    let drawn = Instant::now();
    let Some(s) = &wm.beams.list[i].screen else { return Ok(false) };
    let (name, size, fs_bg) = (s.output.name(), s.size, s.fs_bg.clone());
    let scale = s.output.current_scale().fractional_scale();
    let output = s.output.clone();
    let covering = wm.wins.iter().find(|w| w.surface().is_some_and(|root| is_game(wm, &output, &root)));
    let covered = covering.is_some();
    let real_game = covering.is_some_and(crate::constraints::is_game);
    let moved = wm.pointer_moved;
    let Some(s) = &mut wm.beams.list[i].screen else { return Ok(false) };
    s.game = covered.then(|| s.game.unwrap_or(drawn));
    let cursor = shows_pointer(s.game, moved, drawn);
    let elems = crate::capture::elements(wm, renderer, &crate::capture::Src::Output(name), cursor, fs_bg);
    let geometry = geometry_of(&wm.beams.list[i].conf);
    let Some(s) = &mut wm.beams.list[i].screen else { return Ok(false) };
    let damage = s.damage.get_or_insert_with(|| OutputDamageTracker::new(size, scale, Transform::Normal));
    let states = match damage.damage_output(1, &elems) {
        Ok((Some(d), states)) if !d.is_empty() => states,
        Ok(_) => return Ok(false),
        Err(e) => return Err(e.to_string()),
    };
    let bsize = Size::from((size.w, size.h));
    if s.texture.is_none() {
        s.texture = Some(renderer.create_buffer(Fourcc::Abgr8888, bsize).map_err(|e| e.to_string())?);
    }
    let texture = s.texture.as_mut().expect("just made");
    let mut fb = renderer.bind(texture).map_err(|e| e.to_string())?;
    OutputDamageTracker::new(size, scale, Transform::Normal)
        .render_output(renderer, &mut fb, 0, &elems, [0.0, 0.0, 0.0, 1.0])
        .map_err(|e| e.to_string())?;
    let area = geometry.area_in(s.raster.0, s.raster.1);
    let fit = Size::<i32, Physical>::from((area[2] as i32, area[3] as i32));
    let mapping = if fit == size {
        renderer.copy_framebuffer(&fb, Rectangle::new((0, 0).into(), bsize), Fourcc::Abgr8888).map_err(|e| e.to_string())?
    } else {
        let small = Size::from((fit.w, fit.h));
        if s.fitted.as_ref().is_none_or(|f| f.0 != fit) {
            s.fitted = Some((fit, renderer.create_buffer(Fourcc::Abgr8888, small).map_err(|e| e.to_string())?));
        }
        let (_, texture) = s.fitted.as_mut().expect("just made");
        let mut to = renderer.bind(texture).map_err(|e| e.to_string())?;
        renderer.blit(&fb, &mut to, Rectangle::from_size(size), Rectangle::from_size(fit), TextureFilter::Linear).map_err(|e| e.to_string())?;
        renderer.copy_framebuffer(&to, Rectangle::new((0, 0).into(), small), Fourcc::Abgr8888).map_err(|e| e.to_string())?
    };
    drop(fb);
    let pixels = renderer.map_texture(&mapping).map_err(|e| e.to_string())?.to_vec();
    let feedback = crate::present::take(wm, &output, &states);
    let b = &mut wm.beams.list[i];
    let id = b.screen.as_mut().map_or(0, |s| {
        s.drawn += 1;
        s.unseen.push_back((s.drawn, feedback));
        // The receiver is silent, or all of them got lost.
        while s.unseen.len() > UNSEEN {
            s.unseen.pop_front().iter_mut().for_each(|u| u.1.discarded());
        }
        s.drawn
    });
    let raster = b.screen.as_ref().map_or((size.w as usize, size.h as usize), |s| s.raster);
    let interlaced = b.link.mode.lock().unwrap().timing().interlaced;
    let game = real_game || (covered && b.conf.game_filter != Flicker::Off);
    let flicker = if !interlaced { Flicker::Off } else if game { b.conf.game_filter } else { b.conf.flicker_filter };
    let frame = Frame { id, tick, app: (drawn - tick.at).as_micros() as u32, pixels, width: fit.w as usize, height: fit.h as usize, raster, geometry, flicker };
    if stats_on() {
        let mut st = b.link.stats.lock().unwrap();
        st.app.push((drawn - tick.at).as_micros() as u32);
        st.draw.push(drawn.elapsed().as_micros() as u32);
    }
    Ok(b.frames.send(frame).is_ok())
}

// ---------------------------------------------------------------------------------------------
// The threads

/// Finds the receiver, follows its vsyncs, tells the compositor when to begin a frame.
fn listen(address: &str, name: &str, link: &Link, tx: &Sender<Msg>, queue: mpsc::Receiver<Frame>) {
    let session = std::process::id() ^ (link as *const Link as usize as u32);
    let mut last_error = String::new();
    let socket = loop {
        if link.stop.load(Ordering::Relaxed) {
            return;
        }
        match connect(address) {
            Ok(s) => break Arc::new(s),
            Err(e) if e != last_error => {
                eprintln!("luneo-wm: beam {name}: {address}: {e}; trying again");
                last_error = e;
            }
            Err(_) => {}
        }
        std::thread::sleep(Duration::from_secs(3));
    };
    std::thread::scope(|scope| {
        let out = socket.clone();
        scope.spawn(move || transmit(&out, session, link, queue));
        // Of its own socket: the system then lets the sound in between the packets of a frame.
        if let Ok(own) = connect(address) {
            scope.spawn(move || crate::beam_sound::run(&own, session, name, link));
        }
        follow(&socket, name, session, link, tx);
    });
}

fn connect(address: &str) -> Result<UdpSocket, String> {
    let to: SocketAddr = match address.to_socket_addrs() {
        Ok(mut a) => a.next(),
        Err(_) => (address, PORT).to_socket_addrs().map_err(|e| e.to_string())?.next(),
    }
    .ok_or("no address")?;
    let any: SocketAddr = if to.is_ipv4() { ([0, 0, 0, 0], 0).into() } else { ([0u16; 8], 0).into() };
    let s = UdpSocket::bind(any).map_err(|e| e.to_string())?;
    s.connect(to).map_err(|e| e.to_string())?;
    s.set_nonblocking(true).map_err(|e| e.to_string())?;
    Ok(s)
}

fn follow(socket: &UdpSocket, name: &str, session: u32, link: &Link, tx: &Sender<Msg>) {
    // SAFETY: plain syscall for this thread: sleeps end on time (the default slack is 50 us).
    unsafe { libc::prctl(libc::PR_SET_TIMERSLACK, 1000 as libc::c_ulong) };
    let _precedence = crate::priority::realtime();
    let start = Instant::now();
    let now = || start.elapsed().as_micros() as u64;
    let mut pacer = Pacer::new(RESERVE_US);
    let mut next = None;
    let mut up: Option<Mode> = None;
    let (mut heard, mut asked, mut told) = (Instant::now(), None::<Instant>, Instant::now());
    let mut last: Option<Vsync> = None;
    // Pictures shown with lines missing, and those lines, since the last note in the log.
    let (mut torn, mut noted) = ((0u32, 0u32), Instant::now());
    // This computer's clock minus the receiver's, us.
    let mut offset: Option<i64> = None;
    while !link.stop.load(Ordering::Relaxed) {
        let mode = *link.mode.lock().unwrap();
        let off = up.is_none() && heard.elapsed() > OFF;
        if asked.is_none_or(|a| a.elapsed() >= if off { ASK_OFF } else { ASK }) || (up.is_some_and(|m| m != mode) && asked.is_none_or(|a| a.elapsed() >= Duration::from_millis(20))) {
            asked = Some(Instant::now());
            let mut p = [0; MAX_PACKET];
            if let Ok(n) = (SetMode { session, mode }).write(&mut p) {
                // Refused while the receiver is off: the next one may get through.
                let _ = socket.send(&p[..n]);
            }
        }
        let mut p = [0; MAX_PACKET];
        while let Ok(n) = socket.recv(&mut p) {
            let Ok(Packet::Vsync(v)) = Packet::parse(&p[..n]) else { continue };
            if v.session != session {
                continue;
            }
            heard = Instant::now();
            if let Some((seq, app)) = link.sent.lock().unwrap().take() {
                pacer.sent(seq, app);
            }
            pacer.report(&v, now());
            note(link, &v, last.as_ref());
            // The report that took the shortest way tells best how the clocks lie; they may drift apart.
            let clock = Duration::from(Clock::<Monotonic>::new().now()).as_micros() as i64;
            let ahead = clock - v.time_us as i64;
            offset = Some(offset.filter(|o| (ahead - o).abs() < 1_000_000).map_or(ahead, |o| ahead.min(o + 1)));
            if let Some(id) = shown(&mut link.on_way.lock().unwrap(), v.shown_frame) {
                let at = Duration::from_micros((v.time_us as i64 + offset.unwrap_or(ahead)).max(0) as u64);
                let _ = tx.send(Msg::Shown { id, at, period: Duration::from_nanos(v.period_ns as u64), seq: v.seq });
            }
            *link.played.lock().unwrap() = v.audio.map(|a| (a.position, heard));
            if v.missing_lines > 0 {
                torn = (torn.0 + 1, torn.1 + v.missing_lines as u32);
                let _ = tx.send(Msg::Again);
            }
            last = Some(v);
            if v.mode == mode && up != Some(mode) {
                if up.is_none() {
                    eprintln!("luneo-wm: beam {name}: connected, {mode}");
                }
                up = Some(mode);
                link.up.store(true, Ordering::Relaxed);
                let _ = tx.send(Msg::Up(mode));
            }
        }
        if up.is_some() && heard.elapsed() > GONE {
            eprintln!("luneo-wm: beam {name}: no answer any more");
            (up, next) = (None, None);
            link.up.store(false, Ordering::Relaxed);
            let _ = tx.send(Msg::Down);
        }
        if up.is_some() && next.is_none() {
            next = pacer.next(now());
        }
        let time = now();
        let wait = match next {
            Some(s) if s.at_us <= time => {
                next = None;
                let _ = tx.send(Msg::Tick(Tick { seq: s.seq, at: Instant::now() }));
                continue;
            }
            Some(s) => (s.at_us - time).min(20_000),
            // An answer ends the wait at once.
            None if off => WAIT_OFF_US,
            None => 20_000,
        };
        if torn.0 > 0 && noted.elapsed() > Duration::from_secs(5) {
            eprintln!("luneo-wm: beam {name}: {} pictures shown with {} lines missing (packets lost)", torn.0, torn.1);
            (torn, noted) = ((0, 0), Instant::now());
        }
        if stats_on() && told.elapsed() > Duration::from_secs(5) {
            told = Instant::now();
            print_stats(link, pacer.delay_us());
        }
        let mut fd = libc::pollfd { fd: socket.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        let ts = libc::timespec { tv_sec: 0, tv_nsec: (wait * 1000) as _ };
        // SAFETY: one valid pollfd and timespec that live through the call.
        let hit = unsafe { libc::ppoll(&mut fd, 1, &ts, std::ptr::null()) };
        if hit > 0 && fd.revents & libc::POLLERR != 0 {
            // "Port unreachable": taken by the next recv; don't spin on it.
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

/// The picture the receiver calls `number`, if it is new on the screen; it and the ones before it are no longer on their way.
fn shown(on_way: &mut VecDeque<(u32, u64)>, number: u32) -> Option<u64> {
    let at = on_way.iter().position(|w| w.0 == number)?;
    on_way.drain(..=at).next_back().map(|w| w.1)
}

/// Encodes and sends frames; of several waiting only the newest.
fn transmit(socket: &UdpSocket, session: u32, link: &Link, queue: mpsc::Receiver<Frame>) {
    let _precedence = crate::priority::realtime();
    let mut number = 0u32;
    let mut rgb = Vec::new();
    let mut packet = [0; MAX_PACKET];
    while let Ok(mut f) = queue.recv() {
        while let Ok(newer) = queue.try_recv() {
            f = newer;
        }
        let began = Instant::now();
        number = number.wrapping_add(1);
        rgb.clear();
        picture(&f, &mut rgb);
        {
            // Before it is sent: the report may come at once.
            let mut way = link.on_way.lock().unwrap();
            way.push_back((number, f.id));
            while way.len() > UNSEEN {
                way.pop_front();
            }
        }
        let (width, height) = f.raster;
        for (i, block) in rgb.chunks(LINES * width * 3).enumerate() {
            let small = Some(lz4_flex::block::compress(block)).filter(|c| c.len() < block.len());
            let first = i * LINES;
            let info = BlockInfo {
                session,
                frame: number,
                first_line: first as u16,
                lines: LINES.min(height - first) as u16,
                format: PixelFormat::Rgb888,
                encoding: if small.is_some() { Encoding::Lz4 } else { Encoding::Raw },
                odd_field: false,
                last_block: first + LINES >= height,
                len: 0,
            };
            for part in fragments(info, small.as_deref().unwrap_or(block)) {
                let Ok(n) = part.write(&mut packet) else { continue };
                while let Err(e) = socket.send(&packet[..n]) {
                    // The queue of the network card is full: it empties within microseconds.
                    if e.kind() != std::io::ErrorKind::WouldBlock {
                        break;
                    }
                    std::thread::sleep(Duration::from_micros(50));
                }
            }
        }
        *link.sent.lock().unwrap() = Some((f.tick.seq, f.app));
        if stats_on() {
            let mut st = link.stats.lock().unwrap();
            st.send.push(began.elapsed().as_micros() as u32);
            // For latency tests: when a picture that goes bright or dark reaches the screen (`note`).
            let bright = f.pixels[(f.height / 2 * f.width + f.width / 2) * 4 + 1] > 128;
            st.flip |= bright != st.bright;
            st.bright = bright;
        }
    }
}

/// The whole picture of the mode: the frame in its area, the lines' ends where the sides want them, black around it.
fn picture(f: &Frame, rgb: &mut Vec<u8>) {
    let (width, height) = f.raster;
    let [left, top, w, h] = f.geometry.area_in(width, height);
    let bends = f.geometry.bends();
    let source = f.pixels.as_chunks::<4>().0;
    if (w, h) != (f.width, f.height) || source.len() != w * h {
        // Drawn before the area changed: the next one fits.
        rgb.resize(width * height * 3, 0);
        return;
    }
    let calm = f.flicker.weights().map(|weights| calmed(source, w, weights));
    let source = calm.as_deref().unwrap_or(source);
    if (w, h) == (width, height) && !bends {
        rgb.extend(source.iter().flat_map(|p| [p[0], p[1], p[2]]));
        return;
    }
    rgb.resize(width * height * 3, 0);
    let sides = if bends { f.geometry.sides(w, h) } else { Vec::new() };
    for (y, line) in source.chunks_exact(w).enumerate() {
        let at = ((top + y) * width + left) * 3;
        let to = rgb[at..at + w * 3].as_chunks_mut::<3>().0;
        match sides.get(y) {
            Some(&(l, r)) => stretch(line, to, l, r),
            None => to.iter_mut().zip(line).for_each(|(t, p)| t.copy_from_slice(&p[..3])),
        }
    }
}

/// The flicker filter: every line mixed with the ones above and below, `(own, neighbour)` in eighths; black around the
/// picture. In linear light, so that a thin line is as bright in the field with its neighbours as in its own.
fn calmed(source: &[[u8; 4]], w: usize, (own, near): (u32, u32)) -> Vec<[u8; 4]> {
    let (light, code) = curve();
    let black = vec![[0u8; 4]; w];
    let mut out = Vec::with_capacity(source.len());
    let h = source.len() / w;
    let line = |y: usize| &source[y * w..(y + 1) * w];
    for y in 0..h {
        let above = if y > 0 { line(y - 1) } else { &black };
        let below = if y + 1 < h { line(y + 1) } else { &black };
        let this = line(y);
        // Most of a desktop: nothing to mix.
        if above == this && below == this {
            out.extend_from_slice(this);
            continue;
        }
        out.extend(this.iter().zip(above.iter().zip(below)).map(|(t, (a, b))| {
            if a == t && b == t {
                return *t;
            }
            let mix = |c: usize| {
                let sum = own * light[t[c] as usize] as u32 + near * (light[a[c] as usize] as u32 + light[b[c] as usize] as u32);
                code[((sum + 4) >> 3) as usize]
            };
            [mix(0), mix(1), mix(2), t[3]]
        }));
    }
    out
}

/// sRGB's curve: the light of each value in 1/65535, and back.
fn curve() -> &'static ([u16; 256], Vec<u8>) {
    static CURVE: std::sync::OnceLock<([u16; 256], Vec<u8>)> = std::sync::OnceLock::new();
    CURVE.get_or_init(|| {
        let to_light = |v: f64| if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) };
        let to_code = |l: f64| if l <= 0.0031308 { l * 12.92 } else { 1.055 * l.powf(1.0 / 2.4) - 0.055 };
        let light = std::array::from_fn(|i| (to_light(i as f64 / 255.0) * 65535.0).round() as u16);
        (light, (0..=65535).map(|i| (to_code(i as f64 / 65535.0) * 255.0).round() as u8).collect())
    })
}

/// A line drawn from `l` to `r`, both within it. Its ends are blended with the black there, so bent sides have no steps.
fn stretch(line: &[[u8; 4]], to: &mut [[u8; 3]], l: f32, r: f32) {
    let last = line.len() as i64 - 1;
    let step = line.len() as f64 / (r - l) as f64;
    let (from, end) = (l as usize, (r.ceil() as usize).min(to.len()));
    // Places in the line in 1/256 of a pixel, counted up in 1/2^32.
    let mut at = (((from as f64 + 0.5 - l as f64) * step - 0.5) * 4294967296.0) as i64;
    let by = (step * 4294967296.0) as i64;
    for t in &mut to[from..end] {
        let i = (at >> 32).clamp(0, last);
        let part = if i == at >> 32 { (at >> 24 & 255) as u32 } else { 0 };
        let (a, b) = (line[i as usize], line[(i + 1).min(last) as usize]);
        for c in 0..3 {
            t[c] = ((a[c] as u32 * (256 - part) + b[c] as u32 * part + 128) >> 8) as u8;
        }
        at += by;
    }
    let mut dim = |x: usize, cover: f32| to[x].iter_mut().for_each(|v| *v = (*v as f32 * cover + 0.5) as u8);
    dim(from, 1.0 - l.fract());
    if r.fract() > 0.0 {
        dim(end - 1, r.fract());
    }
}

fn note(link: &Link, v: &Vsync, last: Option<&Vsync>) {
    if !stats_on() {
        return;
    }
    let mut s = link.stats.lock().unwrap();
    s.missing += v.missing_lines as u32;
    if let Some(a) = v.audio {
        s.samples += s.counted.map_or(0, |c| a.missing.wrapping_sub(c));
        s.counted = Some(a.missing);
    }
    s.lost += last.map_or(0, |l| v.seq.wrapping_sub(l.seq).saturating_sub(1));
    if v.ready_us > 0 {
        s.ready.push(v.ready_us);
        if std::mem::take(&mut s.flip) {
            let t = Duration::from(smithay::utils::Clock::<smithay::utils::Monotonic>::new().now());
            eprintln!("FLIP {} {}", s.bright as u8, t.as_micros());
        }
    } else {
        s.late += 1;
    }
}

fn print_stats(link: &Link, delay: u32) {
    let mut s = {
        let mut now = link.stats.lock().unwrap();
        let next = Stats { bright: now.bright, flip: now.flip, counted: now.counted, ..Stats::default() };
        std::mem::replace(&mut *now, next)
    };
    let show = |v: &mut Vec<u32>| {
        v.sort_unstable();
        let at = |p: usize| v.get((v.len() * p / 100).min(v.len().saturating_sub(1))).copied().unwrap_or(0);
        format!("{}/{}/{}/{}", at(0), at(50), at(99), at(100))
    };
    let frames = s.ready.len();
    eprintln!(
        "beam: start {delay} us after the vsync; min/median/99 %/max us: app {}, draw {}, send {}, ready {}; {frames} new, {} vsyncs without, lines missing {}, reports lost {}, samples missing {}",
        show(&mut s.app), show(&mut s.draw), show(&mut s.send), show(&mut s.ready), s.late, s.missing, s.lost, s.samples
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pointer_over_a_game() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        assert!(shows_pointer(None, None, at(0)));
        // Moved to start the game, then left alone: never over it.
        assert!(!shows_pointer(Some(at(1000)), Some(at(500)), at(1001)));
        assert!(!shows_pointer(Some(at(1000)), None, at(1001)));
        assert!(shows_pointer(Some(at(1000)), Some(at(5000)), at(6900)));
        assert!(!shows_pointer(Some(at(1000)), Some(at(5000)), at(7000)));
    }

    #[test]
    fn picture_in_its_area() {
        let geometry = |area, pincushion| BeamGeometry { area, pincushion, ..Default::default() };
        let make = |geometry: BeamGeometry| {
            let [_, _, w, h] = geometry.area_in(720, 480);
            // Red counts the columns, green the lines.
            let pixels = (0..h).flat_map(|y| (0..w).flat_map(move |x| [(x % 251) as u8, (y % 251) as u8, 200, 255])).collect();
            let f = Frame { id: 0, tick: Tick { seq: 0, at: Instant::now() }, app: 0, pixels, width: w, height: h, raster: (720, 480), geometry, flicker: Flicker::Off };
            let mut rgb = Vec::new();
            picture(&f, &mut rgb);
            assert_eq!(rgb.len(), 720 * 480 * 3);
            rgb
        };
        let at = |rgb: &[u8], x: usize, y: usize| { let i = (y * 720 + x) * 3; [rgb[i], rgb[i + 1], rgb[i + 2]] };
        let all = make(geometry([0; 4], 0.0));
        assert_eq!((at(&all, 0, 0), at(&all, 719, 479)), ([0, 0, 200], [(719 % 251) as u8, (479 % 251) as u8, 200]));
        let part = make(geometry([50, 12, 660, 456], 0.0));
        assert_eq!((at(&part, 49, 12), at(&part, 50, 11), at(&part, 710, 100)), ([0; 3], [0; 3], [0; 3]));
        assert_eq!((at(&part, 50, 12), at(&part, 709, 467)), ([0, 0, 200], [(659 % 251) as u8, (455 % 251) as u8, 200]));
        let bent = make(geometry([50, 12, 660, 456], 10.0));
        // The middle reaches the edges, the corners don't.
        assert!(at(&bent, 50, 240)[2] > 190 && at(&bent, 55, 12) == [0; 3] && at(&bent, 62, 12)[2] == 200);
        // Without bends it is exact, and a stretch by nothing changes nothing.
        let line: Vec<[u8; 4]> = (0..660).map(|x| [(x % 251) as u8, 7, 9, 255]).collect();
        let mut to = vec![[0u8; 3]; 660];
        stretch(&line, &mut to, 0.0, 660.0);
        assert!(to.iter().zip(&line).all(|(t, p)| t[..] == p[..3]));
    }

    #[test]
    fn shown_pictures_leave_the_way() {
        let mut way = VecDeque::from([(7, 10), (8, 12), (9, 13)]);
        assert_eq!(shown(&mut way, 6), None);
        // 7 was never shown: it goes with 8.
        assert_eq!(shown(&mut way, 8), Some(12));
        assert_eq!(way, [(9, 13)]);
        assert_eq!(shown(&mut way, 8), None);
    }

    #[test]
    fn thin_lines_dont_flicker() {
        let light = |v: u8| curve().0[v as usize] as f64 / 65535.0;
        // A white line on black: the light of the field it is in, and of the other one.
        let fields = |flicker: Flicker| {
            let mut px = vec![[0, 0, 0, 255]; 4 * 9];
            px[4 * 4..4 * 5].fill([255; 4]);
            let out = calmed(&px, 4, flicker.weights().unwrap());
            let of = |odd: usize| (0..9).filter(|y| y % 2 == odd).map(|y| light(out[y * 4][0])).sum::<f64>();
            (of(0), of(1))
        };
        let (own, other) = fields(Flicker::Strong);
        assert!((own - 0.5).abs() < 0.01 && (other - 0.5).abs() < 0.01, "{own} {other}");
        let (own, other) = fields(Flicker::Light);
        assert!((own - 0.75).abs() < 0.01 && (other - 0.25).abs() < 0.01, "{own} {other}");
        // An even surface keeps every value, also the darkest.
        let flat: Vec<[u8; 4]> = (0..5).flat_map(|_| (0..=255).map(|v| [v, 255 - v, 1, 255])).collect();
        assert_eq!(calmed(&flat, 256, (4, 2))[256..1024], flat[256..1024]);
        assert!((0..=255u8).all(|v| curve().1[curve().0[v as usize] as usize] == v));
    }

    #[test]
    #[ignore = "measures"]
    fn time_of_a_picture() {
        let geometry = BeamGeometry { area: [20, 12, 680, 552], pincushion: 6.0, ..Default::default() };
        // No two pixels alike: the filter's worst case.
        let pixels: Vec<u8> = (0..680 * 552 * 4u32).map(|i| (i.wrapping_mul(2654435761) >> 24) as u8).collect();
        let mut f = Frame { id: 0, tick: Tick { seq: 0, at: Instant::now() }, app: 0, pixels, width: 680, height: 552, raster: (720, 576), geometry, flicker: Flicker::Off };
        for flicker in [Flicker::Off, Flicker::Strong] {
            f.flicker = flicker;
            let (mut rgb, start) = (Vec::new(), Instant::now());
            for _ in 0..200 {
                rgb.clear();
                picture(&f, &mut rgb);
            }
            eprintln!("{flicker:?}: {:?} per picture", start.elapsed() / 200);
        }
    }

    #[test]
    fn modes_from_the_config() {
        let beam = |mode: &str, shift| luneo_wmconf::Beam { name: "tv".into(), address: "tv".into(), mode: mode.into(), shift, geometry: Default::default(), flicker_filter: Default::default(), game_filter: Default::default(), render: [0, 0], enabled: true };
        assert_eq!(mode_of(&beam("240p60-256", [0, 0])).unwrap().name(), Some("240p60-256"));
        let moved = mode_of(&beam("240p60-256", [22, 1])).unwrap();
        assert_eq!((moved.name(), moved.width()), (None, 256));
        for (mode, shift) in [("nonsense", [0, 0]), ("720p60", [1, 0]), ("240p60-256", [500, 0])] {
            assert!(mode_of(&beam(mode, shift)).is_err(), "{mode} {shift:?}");
        }
    }
}
