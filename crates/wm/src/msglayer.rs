//! `luneo-wm msg vout-layer` and `vout-claims` (A-15): test clients for layer surfaces on a
//! virtual output and for claim_done, playing luneod's part in a debug guest (luneod wires the
//! real thing, lane B).
//!
//! - `vout-layer NAME WxH [--no-seats] [--hold S]`: show_test_seats (unless --no-seats),
//!   create_virtual_output, a 300x200 top layer surface (keyboard on demand) on it, the test seat
//!   bound (by the name test_seat gave) from a registry made after the output, as luneod must. Prints one JSON line per input event and the seat it came
//!   from (`test` or `seat0`), and `{"ready":…}` once the surface shows. A second connection
//!   (another client) asks for a layer surface on the same output: `foreign_closed` must follow.
//! - `vout-claims NAME N`: creates the output, then N times starts a short-lived child (`sleep
//!   0.05`), claims it, waits for claim_done and for the child's end; then claims refused on
//!   purpose (pid 1, an unknown output). Prints every claim_done and a summary.

use std::os::fd::AsFd;
use std::time::{Duration, Instant};

use wayland_client::protocol::{
    wl_buffer, wl_compositor, wl_keyboard, wl_output, wl_pointer, wl_registry, wl_seat, wl_shm, wl_shm_pool, wl_surface,
};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum, delegate_noop};
use wayland_protocols_wlr::layer_shell::v1::client::{zwlr_layer_shell_v1, zwlr_layer_surface_v1};

use crate::msg::client::luneo_wm_v1::{self, LuneoWmV1};

#[derive(Default)]
struct St {
    wm: Option<LuneoWmV1>,
    compositor: Option<wl_compositor::WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    layers: Option<zwlr_layer_shell_v1::ZwlrLayerShellV1>,
    /// (registry name, output, its name)
    outputs: Vec<(u32, wl_output::WlOutput, String)>,
    /// (seat, its name)
    seats: Vec<(wl_seat::WlSeat, String)>,
    test_seat: Option<String>,
    claims: Vec<(String, i32, bool)>,
    configured: Option<(u32, u32)>,
    closed: bool,
    /// (pointer or keyboard, seat label)
    devices: Vec<(u32, String)>,
}

impl St {
    fn label_of(&self, id: u32) -> String {
        self.devices.iter().find(|d| d.0 == id).map_or("?".into(), |d| d.1.clone())
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for St {
    fn event(st: &mut St, r: &wl_registry::WlRegistry, e: wl_registry::Event, _: &(), _: &Connection, qh: &QueueHandle<St>) {
        let wl_registry::Event::Global { name, interface, version } = e else { return };
        match interface.as_str() {
            "luneo_wm_v1" => st.wm = Some(r.bind(name, version.min(12), qh, ())),
            "wl_compositor" => st.compositor = Some(r.bind(name, version.min(4), qh, ())),
            "wl_shm" => st.shm = Some(r.bind(name, 1, qh, ())),
            "zwlr_layer_shell_v1" => st.layers = Some(r.bind(name, version.min(4), qh, ())),
            "wl_output" if version >= 4 => {
                let o: wl_output::WlOutput = r.bind(name, 4, qh, ());
                st.outputs.push((name, o, String::new()));
            }
            "wl_seat" if version >= 2 => {
                let s: wl_seat::WlSeat = r.bind(name, version.min(5), qh, ());
                st.seats.push((s, String::new()));
            }
            _ => {}
        }
    }
}

/// The registry made after test_seat (A-15): luneo-wm lists a test seat shown with
/// show_test_seats only in registries made after the output; only seats are taken from it.
impl Dispatch<wl_registry::WlRegistry, u8> for St {
    fn event(st: &mut St, r: &wl_registry::WlRegistry, e: wl_registry::Event, _: &u8, _: &Connection, qh: &QueueHandle<St>) {
        if let wl_registry::Event::Global { name, interface, version } = e
            && interface == "wl_seat"
            && version >= 2
        {
            let s: wl_seat::WlSeat = r.bind(name, version.min(5), qh, ());
            st.seats.push((s, String::new()));
        }
    }
}

impl Dispatch<wl_output::WlOutput, ()> for St {
    fn event(st: &mut St, o: &wl_output::WlOutput, e: wl_output::Event, _: &(), _: &Connection, _: &QueueHandle<St>) {
        if let wl_output::Event::Name { name } = e
            && let Some(x) = st.outputs.iter_mut().find(|x| x.1 == *o)
        {
            x.2 = name;
        }
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for St {
    fn event(st: &mut St, s: &wl_seat::WlSeat, e: wl_seat::Event, _: &(), _: &Connection, _: &QueueHandle<St>) {
        if let wl_seat::Event::Name { name } = e
            && let Some(x) = st.seats.iter_mut().find(|x| x.0 == *s)
        {
            x.1 = name;
        }
    }
}

impl Dispatch<LuneoWmV1, ()> for St {
    fn event(st: &mut St, _: &LuneoWmV1, e: luneo_wm_v1::Event, _: &(), _: &Connection, _: &QueueHandle<St>) {
        match e {
            luneo_wm_v1::Event::TestSeat { name, seat } => {
                println!("{{\"event\":\"test_seat\",\"name\":{name:?},\"seat\":{seat:?}}}");
                st.test_seat = Some(seat);
            }
            luneo_wm_v1::Event::ClaimDone { name, pid, ok } => {
                println!("{{\"event\":\"claim_done\",\"name\":{name:?},\"pid\":{pid},\"ok\":{}}}", ok != 0);
                st.claims.push((name, pid, ok != 0));
            }
            _ => {}
        }
    }
}

impl Dispatch<zwlr_layer_surface_v1::ZwlrLayerSurfaceV1, ()> for St {
    fn event(
        st: &mut St,
        l: &zwlr_layer_surface_v1::ZwlrLayerSurfaceV1,
        e: zwlr_layer_surface_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<St>,
    ) {
        match e {
            zwlr_layer_surface_v1::Event::Configure { serial, width, height } => {
                l.ack_configure(serial);
                st.configured = Some((width, height));
            }
            zwlr_layer_surface_v1::Event::Closed => st.closed = true,
            _ => {}
        }
    }
}

impl Dispatch<wl_pointer::WlPointer, ()> for St {
    fn event(st: &mut St, p: &wl_pointer::WlPointer, e: wl_pointer::Event, _: &(), _: &Connection, _: &QueueHandle<St>) {
        let seat = st.label_of(p.id().protocol_id());
        let line = match e {
            wl_pointer::Event::Enter { surface_x, surface_y, .. } => {
                format!("\"pointer_enter\",\"x\":{surface_x:.0},\"y\":{surface_y:.0}")
            }
            wl_pointer::Event::Leave { .. } => "\"pointer_leave\"".into(),
            wl_pointer::Event::Button { button, state: WEnum::Value(s), .. } => {
                format!("\"button\",\"button\":{button},\"pressed\":{}", s == wl_pointer::ButtonState::Pressed)
            }
            _ => return,
        };
        println!("{{\"event\":{line},\"seat\":{seat:?}}}");
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for St {
    fn event(st: &mut St, k: &wl_keyboard::WlKeyboard, e: wl_keyboard::Event, _: &(), _: &Connection, _: &QueueHandle<St>) {
        let seat = st.label_of(k.id().protocol_id());
        let line = match e {
            wl_keyboard::Event::Enter { .. } => "\"keyboard_enter\"".into(),
            wl_keyboard::Event::Leave { .. } => "\"keyboard_leave\"".into(),
            wl_keyboard::Event::Key { key, state: WEnum::Value(s), .. } => {
                format!("\"key\",\"key\":{key},\"pressed\":{}", s == wl_keyboard::KeyState::Pressed)
            }
            _ => return,
        };
        println!("{{\"event\":{line},\"seat\":{seat:?}}}");
    }
}

delegate_noop!(St: ignore wl_compositor::WlCompositor);
delegate_noop!(St: ignore wl_shm::WlShm);
delegate_noop!(St: ignore wl_shm_pool::WlShmPool);
delegate_noop!(St: ignore wl_buffer::WlBuffer);
delegate_noop!(St: ignore wl_surface::WlSurface);
delegate_noop!(St: ignore zwlr_layer_shell_v1::ZwlrLayerShellV1);

fn connect() -> Result<(Connection, EventQueue<St>, St), String> {
    let conn = Connection::connect_to_env().map_err(|e| format!("no Wayland display: {e}"))?;
    let mut q = conn.new_event_queue();
    conn.display().get_registry(&q.handle(), ());
    let mut st = St::default();
    q.roundtrip(&mut st).map_err(|e| e.to_string())?;
    q.roundtrip(&mut st).map_err(|e| e.to_string())?;
    Ok((conn, q, st))
}

fn rt(q: &mut EventQueue<St>, st: &mut St) -> Result<(), String> {
    q.roundtrip(st).map(|_| ()).map_err(|e| e.to_string())
}

/// A solid w×h ARGB buffer in a memfd.
fn buffer(st: &St, qh: &QueueHandle<St>, w: i32, h: i32) -> Result<wl_buffer::WlBuffer, String> {
    use std::io::Write;
    use std::os::fd::FromRawFd;
    let shm = st.shm.as_ref().ok_or("no wl_shm")?;
    // SAFETY: a fresh fd owned by the File below.
    let fd = unsafe { libc::memfd_create(c"luneo-wm-layer".as_ptr(), libc::MFD_CLOEXEC) };
    if fd < 0 {
        return Err("memfd_create failed".into());
    }
    let mut f = unsafe { std::fs::File::from_raw_fd(fd) };
    let px: Vec<u8> = [0x40u8, 0x80, 0xe0, 0xff].repeat((w * h) as usize);
    f.write_all(&px).map_err(|e| e.to_string())?;
    let pool = shm.create_pool(f.as_fd(), w * h * 4, qh, ());
    let b = pool.create_buffer(0, w, h, w * 4, wl_shm::Format::Argb8888, qh, ());
    pool.destroy();
    Ok(b)
}

fn create_output(wm: &LuneoWmV1, q: &mut EventQueue<St>, st: &mut St, name: &str, size: &str) -> Result<(), String> {
    let (w, h) = size.split_once('x').ok_or("size: WxH")?;
    let (w, h): (i32, i32) = (w.parse().map_err(|_| "bad width")?, h.parse().map_err(|_| "bad height")?);
    wm.create_virtual_output(name.into(), w, h, 1.0, String::new());
    rt(q, st)?;
    rt(q, st)?;
    if !st.outputs.iter().any(|o| o.2 == name) {
        return Err(format!("no output {name} came (a debug test guest with its virtual-output switch?)"));
    }
    Ok(())
}

pub fn layer(args: &[String]) -> Result<(), String> {
    let name = args.get(1).ok_or("missing name")?.clone();
    let size = args.get(2).ok_or("missing size WxH")?.clone();
    let no_seats = args.iter().any(|a| a == "--no-seats");
    let hold = args.iter().position(|a| a == "--hold").and_then(|i| args.get(i + 1)).and_then(|s| s.parse::<u64>().ok());
    let (_conn, mut q, mut st) = connect()?;
    let qh = q.handle();
    let wm = st.wm.clone().ok_or("no luneo_wm_v1")?;
    if wm.version() < 12 {
        return Err("luneo-wm offers luneo_wm_v1 < 12".into());
    }
    if !no_seats {
        wm.show_test_seats(1);
    }
    create_output(&wm, &mut q, &mut st, &name, &size)?;
    rt(&mut q, &mut st)?;
    // The test seat is listed only in a registry made now (what luneod must do too).
    if st.test_seat.is_some() {
        _conn.display().get_registry(&qh, 1u8);
        rt(&mut q, &mut st)?;
        rt(&mut q, &mut st)?;
        // seat0 came twice: keep one object per seat name.
        let mut seen = Vec::new();
        st.seats.retain(|(s, n)| {
            let keep = !seen.contains(n);
            if keep {
                seen.push(n.clone());
            } else {
                s.release();
            }
            keep
        });
    }
    // Input devices of every seat this client sees: the test seat's events must come there only.
    for (seat, sname) in st.seats.clone() {
        let label = if Some(&sname) == st.test_seat.as_ref() { "test".to_string() } else { sname.clone() };
        let p = seat.get_pointer(&qh, ());
        let k = seat.get_keyboard(&qh, ());
        st.devices.push((p.id().protocol_id(), label.clone()));
        st.devices.push((k.id().protocol_id(), label.clone()));
        println!("{{\"event\":\"seat\",\"name\":{sname:?},\"label\":{label:?}}}");
    }
    let out = st.outputs.iter().find(|o| o.2 == name).map(|o| o.1.clone()).ok_or("output gone")?;
    let compositor = st.compositor.clone().ok_or("no wl_compositor")?;
    let shell = st.layers.clone().ok_or("no layer shell")?;
    let surface = compositor.create_surface(&qh, ());
    let ls = shell.get_layer_surface(&surface, Some(&out), zwlr_layer_shell_v1::Layer::Top, "luneo-test".into(), &qh, ());
    ls.set_size(300, 200);
    ls.set_anchor(zwlr_layer_surface_v1::Anchor::Top | zwlr_layer_surface_v1::Anchor::Left);
    ls.set_keyboard_interactivity(zwlr_layer_surface_v1::KeyboardInteractivity::OnDemand);
    surface.commit();
    rt(&mut q, &mut st)?;
    if st.closed || st.configured.is_none() {
        return Err("the layer surface was closed or not configured".into());
    }
    let b = buffer(&st, &qh, 300, 200)?;
    surface.attach(Some(&b), 0, 0);
    surface.damage_buffer(0, 0, 300, 200);
    surface.commit();
    rt(&mut q, &mut st)?;
    println!("{{\"ready\":{name:?},\"closed\":{}}}", st.closed);
    // Another client's layer surface on the same output: refused.
    {
        let (_c2, mut q2, mut st2) = connect()?;
        let qh2 = q2.handle();
        let out2 = st2.outputs.iter().find(|o| o.2 == name).map(|o| o.1.clone()).ok_or("output not seen by a second client")?;
        let s2 = st2.compositor.clone().ok_or("no wl_compositor")?.create_surface(&qh2, ());
        let ls2 = st2.layers.clone().ok_or("no layer shell")?.get_layer_surface(
            &s2,
            Some(&out2),
            zwlr_layer_shell_v1::Layer::Top,
            "foreign".into(),
            &qh2,
            (),
        );
        ls2.set_size(100, 100);
        s2.commit();
        rt(&mut q2, &mut st2)?;
        println!("{{\"event\":\"foreign_closed\",\"closed\":{}}}", st2.closed);
    }
    let end = hold.map(|s| Instant::now() + Duration::from_secs(s));
    loop {
        use std::io::Write;
        let _ = std::io::stdout().flush();
        if end.is_some_and(|e| Instant::now() >= e) || st.closed {
            println!("{{\"event\":\"end\",\"closed\":{}}}", st.closed);
            return Ok(());
        }
        q.flush().map_err(|e| e.to_string())?;
        if let Some(guard) = q.prepare_read() {
            let fd = guard.connection_fd();
            let mut pfd = libc::pollfd { fd: std::os::fd::AsRawFd::as_raw_fd(&fd), events: libc::POLLIN, revents: 0 };
            // SAFETY: one valid pollfd.
            unsafe { libc::poll(&mut pfd, 1, 200) };
            if pfd.revents & libc::POLLIN != 0 {
                let _ = guard.read();
            }
        }
        q.dispatch_pending(&mut st).map_err(|e| e.to_string())?;
    }
}

pub fn claims(args: &[String]) -> Result<(), String> {
    let name = args.get(1).ok_or("missing name")?.clone();
    let n: usize = args.get(2).and_then(|s| s.parse().ok()).ok_or("missing count")?;
    let (_conn, mut q, mut st) = connect()?;
    let wm = st.wm.clone().ok_or("no luneo_wm_v1")?;
    if wm.version() < 12 {
        return Err("luneo-wm offers luneo_wm_v1 < 12".into());
    }
    create_output(&wm, &mut q, &mut st, &name, "640x480")?;
    let mut ok = 0;
    for _ in 0..n {
        let mut child = std::process::Command::new("sleep").arg("0.05").spawn().map_err(|e| e.to_string())?;
        let pid = child.id() as i32;
        wm.claim_process(name.clone(), pid);
        rt(&mut q, &mut st)?;
        if st.claims.last().is_some_and(|c| c.1 == pid && c.2) {
            ok += 1;
        }
        let _ = child.wait();
    }
    let before = st.claims.len();
    wm.claim_process(name.clone(), 1);
    wm.claim_process("LUNEO-TEST-nope".into(), std::process::id() as i32);
    rt(&mut q, &mut st)?;
    let refused = st.claims[before..].iter().filter(|c| !c.2).count();
    println!("{{\"claimed_ok\":{ok},\"of\":{n},\"refused\":{refused},\"of_refused\":2}}");
    Ok(())
}
