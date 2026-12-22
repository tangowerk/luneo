//! luneo-beam (B-198): a TV set as a screen, driven by a receiver in the network that shows exactly the pixels it gets.
//! `[[beam]]` in luneo.toml names it; its network display (netout.rs) exists while the receiver answers.
//!
//! - The receiver's vsync is the clock, not a timer here. A thread per receiver hears its reports, and `Pacer` says
//!   when a frame must begin to be there just before the next vsync: as late as possible, for little input lag.
//! - Then the screen's windows get their frame callbacks. A fullscreen window (a game) answers with a commit, which is
//!   drawn and sent at once; otherwise what there is goes out at the tick. Nothing changed: nothing is sent.
//! - Encoding and sending are another thread's work. Lost packets aren't sent again; a report of missing lines makes the
//!   next tick send the whole picture.

use std::net::{SocketAddr, ToSocketAddrs, UdpSocket};
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use luneo_beam_proto::{BlockInfo, Encoding, MAX_PACKET, Mode, PORT, Pacer, Packet, PixelFormat, RESERVE_US, SetMode, Vsync, fragments};
use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::element::Id;
use smithay::backend::renderer::gles::{GlesRenderer, GlesTexture};
use smithay::backend::renderer::{Bind, ExportMem, Offscreen};
use smithay::output::Output;
use smithay::reexports::calloop::RegistrationToken;
use smithay::reexports::calloop::channel::{Event, Sender, channel};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Physical, Rectangle, Size, Transform};

use crate::state::Wm;

/// Lines per block, as large as LZ4 likes and as small as a lost packet should cost.
const LINES: usize = 16;
/// The receiver is gone after this long without a report.
const GONE: Duration = Duration::from_secs(2);
/// How often the mode is asked for: also keeps the display ours while nothing changes.
const ASK: Duration = Duration::from_millis(300);
/// Over a fullscreen window the pointer is only drawn this long after it was moved: nobody at the TV set moves it out of the way.
const POINTER_REST: Duration = Duration::from_secs(2);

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
    size: Size<i32, Physical>,
    damage: Option<OutputDamageTracker>,
    texture: Option<GlesTexture>,
    fs_bg: Id,
    /// Callbacks went out after this vsync, the game's frame isn't there yet.
    waiting: Option<Tick>,
    /// Since when a fullscreen window covers it.
    game: Option<Instant>,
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
}

#[derive(Clone, Copy)]
struct Tick {
    seq: u32,
    at: Instant,
}

struct Frame {
    tick: Tick,
    /// From the tick until the application was ready, us.
    app: u32,
    /// RGBA, without padding.
    pixels: Vec<u8>,
    width: usize,
    height: usize,
}

enum Msg {
    /// The receiver answers, in this mode.
    Up(Mode),
    Tick(Tick),
    /// Lines got lost: send everything again.
    Again,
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
            if let Some(s) = b.screen {
                crate::netout::remove_own(wm, &s.output);
            }
        }
    }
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
                *b.link.mode.lock().unwrap() = mode;
                b.conf = conf;
            }
            None => start(wm, conf, mode),
        }
    }
}

fn start(wm: &mut Wm, conf: luneo_wmconf::Beam, mode: Mode) {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(crate::priority::high);
    let link = Arc::new(Link { stop: false.into(), up: false.into(), played: Mutex::new(None), mode: Mutex::new(mode), sent: Mutex::new(None), stats: Mutex::default() });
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
            let (w, h) = (mode.width() as i32, mode.height() as i32);
            if wm.beams.list[i].screen.as_ref().is_some_and(|s| (s.size.w, s.size.h) == (w, h)) {
                if let Some(s) = &mut wm.beams.list[i].screen {
                    s.damage = None;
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
                damage: None,
                texture: None,
                fs_bg: Id::new(),
                waiting: None,
                game: None,
            });
        }
        Msg::Down => down(wm, i),
        Msg::Again => {
            if let Some(s) = &mut wm.beams.list[i].screen {
                s.damage = None;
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
    if let Some(s) = wm.beams.list[i].screen.take() {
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
    let covered = wm.wins.iter().any(|w| w.surface().is_some_and(|root| is_game(wm, &output, &root)));
    let moved = wm.pointer_moved;
    let Some(s) = &mut wm.beams.list[i].screen else { return Ok(false) };
    s.game = covered.then(|| s.game.unwrap_or(drawn));
    let cursor = shows_pointer(s.game, moved, drawn);
    let elems = crate::capture::elements(wm, renderer, &crate::capture::Src::Output(name), cursor, fs_bg);
    let Some(s) = &mut wm.beams.list[i].screen else { return Ok(false) };
    let damage = s.damage.get_or_insert_with(|| OutputDamageTracker::new(size, scale, Transform::Normal));
    match damage.damage_output(1, &elems) {
        Ok((Some(d), _)) if !d.is_empty() => {}
        Ok(_) => return Ok(false),
        Err(e) => return Err(e.to_string()),
    }
    let bsize = Size::from((size.w, size.h));
    if s.texture.is_none() {
        s.texture = Some(renderer.create_buffer(Fourcc::Abgr8888, bsize).map_err(|e| e.to_string())?);
    }
    let texture = s.texture.as_mut().expect("just made");
    let mut fb = renderer.bind(texture).map_err(|e| e.to_string())?;
    OutputDamageTracker::new(size, scale, Transform::Normal)
        .render_output(renderer, &mut fb, 0, &elems, [0.0, 0.0, 0.0, 1.0])
        .map_err(|e| e.to_string())?;
    let region = Rectangle::new((0, 0).into(), bsize);
    let mapping = renderer.copy_framebuffer(&fb, region, Fourcc::Abgr8888).map_err(|e| e.to_string())?;
    drop(fb);
    let pixels = renderer.map_texture(&mapping).map_err(|e| e.to_string())?.to_vec();
    let b = &wm.beams.list[i];
    let frame = Frame { tick, app: (drawn - tick.at).as_micros() as u32, pixels, width: size.w as usize, height: size.h as usize };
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
    while !link.stop.load(Ordering::Relaxed) {
        let mode = *link.mode.lock().unwrap();
        if asked.is_none_or(|a| a.elapsed() >= ASK) || (up.is_some_and(|m| m != mode) && asked.is_none_or(|a| a.elapsed() >= Duration::from_millis(20))) {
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
            *link.played.lock().unwrap() = v.audio.map(|a| (a.position, heard));
            if v.missing_lines > 0 {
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
            None => 20_000,
        };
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
        rgb.extend(f.pixels.as_chunks::<4>().0.iter().flat_map(|p| [p[0], p[1], p[2]]));
        for (i, block) in rgb.chunks(LINES * f.width * 3).enumerate() {
            let small = Some(lz4_flex::block::compress(block)).filter(|c| c.len() < block.len());
            let first = i * LINES;
            let info = BlockInfo {
                session,
                frame: number,
                first_line: first as u16,
                lines: LINES.min(f.height - first) as u16,
                format: PixelFormat::Rgb888,
                encoding: if small.is_some() { Encoding::Lz4 } else { Encoding::Raw },
                odd_field: false,
                last_block: first + LINES >= f.height,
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
    fn modes_from_the_config() {
        let beam = |mode: &str, shift| luneo_wmconf::Beam { name: "tv".into(), address: "tv".into(), mode: mode.into(), shift, enabled: true };
        assert_eq!(mode_of(&beam("240p60-256", [0, 0])).unwrap().name(), Some("240p60-256"));
        let moved = mode_of(&beam("240p60-256", [22, 1])).unwrap();
        assert_eq!((moved.name(), moved.width()), (None, 256));
        for (mode, shift) in [("nonsense", [0, 0]), ("720p60", [1, 0]), ("240p60-256", [500, 0])] {
            assert!(mode_of(&beam(mode, shift)).is_err(), "{mode} {shift:?}");
        }
    }
}
