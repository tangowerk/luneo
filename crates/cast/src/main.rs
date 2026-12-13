//! luneo-cast: one screen-cast stream of luneo's portal (W7). Captures an output (optionally a
//! region of it) or a window over ext-image-copy-capture-v1 into shared memory and offers the
//! frames as a PipeWire video source (BGRx, MemFd buffers). luneod starts one per shared source
//! and hands the node id to xdg-desktop-portal.
//!
//! stdout: JSON lines `{"event":"node","id":N,"width":W,"height":H}` once the node exists,
//! `{"event":"stopped","reason":…}` at the end. stdin: EOF (luneod closes it) or `stop` ends the
//! stream. It dies with luneod (PR_SET_PDEATHSIG).
//!
//! Frames: one capture in flight; a frame comes once the source changed (the compositor waits for
//! damage), at most `--fps` per second. The capture lands in one of two shm buffers and is copied
//! into a PipeWire buffer in the stream's process callback (driver stream, triggered per frame).
//! The stream keeps the size it started with: a window that grows is cut, one that shrinks gets
//! black around it.

use std::cell::RefCell;
use std::fs::File;
use std::io::Write;
use std::os::fd::{AsFd, AsRawFd, FromRawFd};
use std::rc::Rc;
use std::time::{Duration, Instant};

use pipewire as pw;
use pw::spa;
use wayland_client::protocol::{wl_buffer, wl_output, wl_registry, wl_shm, wl_shm_pool};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum};
use wayland_protocols::ext::foreign_toplevel_list::v1::client::{
    ext_foreign_toplevel_handle_v1::{self, ExtForeignToplevelHandleV1},
    ext_foreign_toplevel_list_v1::{self, ExtForeignToplevelListV1},
};
use wayland_protocols::ext::image_capture_source::v1::client::{
    ext_foreign_toplevel_image_capture_source_manager_v1::ExtForeignToplevelImageCaptureSourceManagerV1,
    ext_image_capture_source_v1::ExtImageCaptureSourceV1,
    ext_output_image_capture_source_manager_v1::ExtOutputImageCaptureSourceManagerV1,
};
use wayland_protocols::ext::image_copy_capture::v1::client::{
    ext_image_copy_capture_frame_v1::{self, ExtImageCopyCaptureFrameV1},
    ext_image_copy_capture_manager_v1::{self, ExtImageCopyCaptureManagerV1},
    ext_image_copy_capture_session_v1::{self, ExtImageCopyCaptureSessionV1},
};

const USAGE: &str = "usage: luneo-cast (--output NAME [--crop X,Y,W,H] | --window ID) [--fps N] [--cursor on|off]";

#[derive(Clone, Debug)]
enum Target {
    Output(String),
    Window(String),
}

struct Opts {
    target: Target,
    /// Physical pixels of the output.
    crop: Option<(u32, u32, u32, u32)>,
    fps: u32,
    cursor: bool,
}

fn parse(args: &[String]) -> Result<Opts, String> {
    let mut target = None;
    let mut crop = None;
    let mut fps = 60;
    let mut cursor = true;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut val = || it.next().cloned().ok_or(format!("{a} needs a value"));
        match a.as_str() {
            "--output" => target = Some(Target::Output(val()?)),
            "--window" => target = Some(Target::Window(val()?)),
            "--crop" => {
                let v: Vec<u32> = val()?.split(',').filter_map(|s| s.trim().parse().ok()).collect();
                if v.len() != 4 || v[2] == 0 || v[3] == 0 {
                    return Err("--crop X,Y,W,H".into());
                }
                crop = Some((v[0], v[1], v[2], v[3]));
            }
            "--fps" => fps = val()?.parse::<u32>().map_err(|e| e.to_string())?.clamp(1, 240),
            "--cursor" => cursor = val()? != "off",
            _ => return Err(USAGE.into()),
        }
    }
    Ok(Opts { target: target.ok_or(USAGE)?, crop, fps, cursor })
}

fn emit(v: serde_json::Value) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{v}");
    let _ = out.flush();
}

fn main() {
    // Dies with luneod (the master's condition: no stream outlives the daemon that granted it).
    // SAFETY: plain prctl/getppid calls.
    unsafe {
        libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
        if libc::getppid() == 1 {
            std::process::exit(0);
        }
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|a| a == "--help" || a == "-h") {
        println!("{USAGE}");
        return;
    }
    let r = parse(&args).and_then(run);
    match r {
        Ok(reason) => emit(serde_json::json!({"event": "stopped", "reason": reason})),
        Err(e) => {
            emit(serde_json::json!({"event": "error", "message": e}));
            eprintln!("luneo-cast: {e}");
            std::process::exit(1);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Wayland side

struct Shm {
    map: *mut u8,
    len: usize,
    buf: wl_buffer::WlBuffer,
    _file: File,
}

impl Drop for Shm {
    fn drop(&mut self) {
        self.buf.destroy();
        // SAFETY: the mapping made in `shm_buffer`.
        unsafe { libc::munmap(self.map.cast(), self.len) };
    }
}

#[derive(Default)]
struct Wl {
    shm: Option<wl_shm::WlShm>,
    copy: Option<ExtImageCopyCaptureManagerV1>,
    out_src: Option<ExtOutputImageCaptureSourceManagerV1>,
    top_src: Option<ExtForeignToplevelImageCaptureSourceManagerV1>,
    list: Option<ExtForeignToplevelListV1>,
    outputs: Vec<(wl_output::WlOutput, Option<String>)>,
    handles: Vec<(ExtForeignToplevelHandleV1, Option<String>)>,
    session: Option<ExtImageCopyCaptureSessionV1>,
    /// Buffer size from the session's constraints (latest `done`).
    size: Option<(u32, u32)>,
    building: Option<(u32, u32)>,
    /// The two capture buffers and the size they were made for.
    bufs: Vec<Shm>,
    bufs_size: (u32, u32),
    /// The frame in flight and the buffer it writes.
    frame: Option<(ExtImageCopyCaptureFrameV1, usize)>,
    /// A buffer holding a new picture for the stream.
    ready: Option<usize>,
    /// The buffer the stream copies from next must not be written meanwhile.
    stopped: Option<String>,
    frames: u64,
    failed: u32,
    /// LUNEO_CAST_DEBUG: when the frame in flight was asked for, and latencies (ready − asked) in µs.
    asked: Option<u64>,
    lat: Vec<u64>,
}

fn now_us() -> u64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: plain syscall into a local.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec as u64 * 1_000_000 + ts.tv_nsec as u64 / 1000
}

fn memfd(len: usize) -> Result<File, String> {
    // SAFETY: memfd_create with a static name; the fd is owned by the File below.
    let fd = unsafe { libc::memfd_create(c"luneo-cast".as_ptr(), libc::MFD_CLOEXEC) };
    if fd < 0 {
        return Err(format!("memfd: {}", std::io::Error::last_os_error()));
    }
    let f = unsafe { File::from_raw_fd(fd) };
    f.set_len(len as u64).map_err(|e| e.to_string())?;
    Ok(f)
}

fn shm_buffer(shm: &wl_shm::WlShm, (w, h): (u32, u32), qh: &QueueHandle<Wl>) -> Result<Shm, String> {
    let stride = w * 4;
    let len = (stride * h) as usize;
    let file = memfd(len)?;
    // SAFETY: mapping the whole memfd we just sized.
    let map = unsafe {
        libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, file.as_raw_fd(), 0)
    };
    if map == libc::MAP_FAILED {
        return Err(format!("mmap: {}", std::io::Error::last_os_error()));
    }
    let pool = shm.create_pool(file.as_fd(), len as i32, qh, ());
    let buf = pool.create_buffer(0, w as i32, h as i32, stride as i32, wl_shm::Format::Xrgb8888, qh, ());
    pool.destroy();
    Ok(Shm { map: map.cast(), len, buf, _file: file })
}

impl Wl {
    /// Asks for the next frame into a buffer the stream isn't about to read.
    fn request(&mut self, qh: &QueueHandle<Wl>) -> Result<(), String> {
        if self.frame.is_some() || self.stopped.is_some() {
            return Ok(());
        }
        let Some(size) = self.size else { return Ok(()) };
        if self.bufs.is_empty() || self.bufs_size != size {
            self.bufs.clear();
            let shm = self.shm.as_ref().ok_or("no wl_shm")?;
            for _ in 0..2 {
                self.bufs.push(shm_buffer(shm, size, qh)?);
            }
            self.bufs_size = size;
            self.ready = None;
        }
        let i = match self.ready {
            Some(r) => 1 - r,
            None => 0,
        };
        let session = self.session.as_ref().ok_or("no session")?;
        let f = session.create_frame(qh, ());
        f.attach_buffer(&self.bufs[i].buf);
        f.damage_buffer(0, 0, size.0 as i32, size.1 as i32);
        f.capture();
        self.frame = Some((f, i));
        self.asked = Some(now_us());
        Ok(())
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for Wl {
    fn event(st: &mut Wl, r: &wl_registry::WlRegistry, ev: wl_registry::Event, _: &(), _: &Connection, qh: &QueueHandle<Wl>) {
        if let wl_registry::Event::Global { name, interface, version } = ev {
            match interface.as_str() {
                "wl_shm" => st.shm = Some(r.bind(name, 1, qh, ())),
                "wl_output" if version >= 4 => st.outputs.push((r.bind(name, 4, qh, ()), None)),
                "ext_image_copy_capture_manager_v1" => st.copy = Some(r.bind(name, 1, qh, ())),
                "ext_output_image_capture_source_manager_v1" => st.out_src = Some(r.bind(name, 1, qh, ())),
                "ext_foreign_toplevel_image_capture_source_manager_v1" => st.top_src = Some(r.bind(name, 1, qh, ())),
                "ext_foreign_toplevel_list_v1" => st.list = Some(r.bind(name, 1, qh, ())),
                _ => {}
            }
        }
    }
}

impl Dispatch<wl_output::WlOutput, ()> for Wl {
    fn event(st: &mut Wl, o: &wl_output::WlOutput, ev: wl_output::Event, _: &(), _: &Connection, _: &QueueHandle<Wl>) {
        if let wl_output::Event::Name { name } = ev {
            if let Some(e) = st.outputs.iter_mut().find(|(x, _)| x == o) {
                e.1 = Some(name);
            }
        }
    }
}

impl Dispatch<ExtForeignToplevelListV1, ()> for Wl {
    fn event(st: &mut Wl, _: &ExtForeignToplevelListV1, ev: ext_foreign_toplevel_list_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Wl>) {
        if let ext_foreign_toplevel_list_v1::Event::Toplevel { toplevel } = ev {
            st.handles.push((toplevel, None));
        }
    }

    wayland_client::event_created_child!(Wl, ExtForeignToplevelListV1, [
        ext_foreign_toplevel_list_v1::EVT_TOPLEVEL_OPCODE => (ExtForeignToplevelHandleV1, ()),
    ]);
}

impl Dispatch<ExtForeignToplevelHandleV1, ()> for Wl {
    fn event(st: &mut Wl, h: &ExtForeignToplevelHandleV1, ev: ext_foreign_toplevel_handle_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Wl>) {
        if let ext_foreign_toplevel_handle_v1::Event::Identifier { identifier } = ev {
            if let Some(e) = st.handles.iter_mut().find(|(x, _)| x == h) {
                e.1 = Some(identifier);
            }
        }
    }
}

impl Dispatch<ExtImageCopyCaptureSessionV1, ()> for Wl {
    fn event(st: &mut Wl, _: &ExtImageCopyCaptureSessionV1, ev: ext_image_copy_capture_session_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Wl>) {
        use ext_image_copy_capture_session_v1::Event as E;
        match ev {
            E::BufferSize { width, height } => st.building = Some((width, height)),
            E::Done => {
                if let Some(s) = st.building.take() {
                    st.size = Some(s);
                }
            }
            E::Stopped => {
                st.stopped.get_or_insert_with(|| "source gone".into());
            }
            _ => {}
        }
    }
}

impl Dispatch<ExtImageCopyCaptureFrameV1, ()> for Wl {
    fn event(st: &mut Wl, _: &ExtImageCopyCaptureFrameV1, ev: ext_image_copy_capture_frame_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Wl>) {
        use ext_image_copy_capture_frame_v1::Event as E;
        match ev {
            E::Ready => {
                if let Some((f, i)) = st.frame.take() {
                    f.destroy();
                    st.ready = Some(i);
                    st.frames += 1;
                    st.failed = 0;
                }
                if let Some(p) = st.asked.take()
                    && std::env::var_os("LUNEO_CAST_DEBUG").is_some()
                {
                    st.lat.push(now_us().saturating_sub(p));
                    if st.lat.len() == 120 {
                        st.lat.sort_unstable();
                        let avg = st.lat.iter().sum::<u64>() / 120;
                        eprintln!("luneo-cast: latency avg {avg} µs, median {} µs, max {} µs", st.lat[60], st.lat[119]);
                        st.lat.clear();
                    }
                }
            }
            E::Failed { reason } => {
                if let Some((f, _)) = st.frame.take() {
                    f.destroy();
                }
                st.failed += 1;
                if matches!(reason, WEnum::Value(ext_image_copy_capture_frame_v1::FailureReason::Stopped)) {
                    st.stopped.get_or_insert_with(|| "source gone".into());
                } else if st.failed > 50 {
                    st.stopped.get_or_insert_with(|| "capture keeps failing".into());
                }
            }
            _ => {}
        }
    }
}

macro_rules! ignore {
    ($($t:ty),* $(,)?) => {$(
        impl Dispatch<$t, ()> for Wl {
            fn event(_: &mut Wl, _: &$t, _: <$t as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Wl>) {}
        }
    )*};
}
ignore!(
    wl_shm::WlShm,
    wl_shm_pool::WlShmPool,
    wl_buffer::WlBuffer,
    ExtImageCopyCaptureManagerV1,
    ExtOutputImageCaptureSourceManagerV1,
    ExtForeignToplevelImageCaptureSourceManagerV1,
    ExtImageCaptureSourceV1,
);

/// Connects, finds the source and opens the session; returns once its size is known.
fn open(opts: &Opts) -> Result<(Connection, EventQueue<Wl>, Wl), String> {
    let conn = Connection::connect_to_env().map_err(|e| format!("wayland: {e}"))?;
    let mut queue = conn.new_event_queue();
    let qh = queue.handle();
    let mut st = Wl::default();
    conn.display().get_registry(&qh, ());
    queue.roundtrip(&mut st).map_err(|e| e.to_string())?;
    queue.roundtrip(&mut st).map_err(|e| e.to_string())?;
    let copy = st.copy.clone().ok_or("the compositor offers no ext-image-copy-capture (or not to us)")?;
    let source = match &opts.target {
        Target::Output(name) => {
            let o = st.outputs.iter().find(|(_, n)| n.as_deref() == Some(name.as_str())).map(|(o, _)| o.clone());
            let o = o.ok_or(format!("no output {name}"))?;
            st.out_src.as_ref().ok_or("no output capture source")?.create_source(&o, &qh, ())
        }
        Target::Window(id) => {
            let h = st.handles.iter().find(|(_, i)| i.as_deref() == Some(id.as_str())).map(|(h, _)| h.clone());
            let h = h.ok_or(format!("no window {id}"))?;
            st.top_src.as_ref().ok_or("no toplevel capture source")?.create_source(&h, &qh, ())
        }
    };
    // The toplevel list streams every title change: done with it.
    if let Some(l) = st.list.take() {
        l.stop();
    }
    let opt = if opts.cursor {
        ext_image_copy_capture_manager_v1::Options::PaintCursors
    } else {
        ext_image_copy_capture_manager_v1::Options::empty()
    };
    st.session = Some(copy.create_session(&source, opt, &qh, ()));
    let t0 = Instant::now();
    while st.size.is_none() && st.stopped.is_none() {
        if t0.elapsed() > Duration::from_secs(3) {
            return Err("no buffer constraints from the compositor".into());
        }
        queue.blocking_dispatch(&mut st).map_err(|e| e.to_string())?;
    }
    if let Some(r) = st.stopped.take() {
        return Err(r);
    }
    Ok((conn, queue, st))
}

// ---------------------------------------------------------------------------------------------
// PipeWire side

fn format_pod(w: u32, h: u32, fps: u32) -> Vec<u8> {
    use spa::param::format::{FormatProperties, MediaSubtype, MediaType};
    use spa::param::video::VideoFormat;
    let obj = spa::pod::object!(
        spa::utils::SpaTypes::ObjectParamFormat,
        spa::param::ParamType::EnumFormat,
        spa::pod::property!(FormatProperties::MediaType, Id, MediaType::Video),
        spa::pod::property!(FormatProperties::MediaSubtype, Id, MediaSubtype::Raw),
        spa::pod::property!(FormatProperties::VideoFormat, Choice, Enum, Id, VideoFormat::BGRx, VideoFormat::BGRx, VideoFormat::BGRA),
        spa::pod::property!(FormatProperties::VideoSize, Rectangle, spa::utils::Rectangle { width: w, height: h }),
        spa::pod::property!(FormatProperties::VideoFramerate, Fraction, spa::utils::Fraction { num: 0, denom: 1 }),
        spa::pod::property!(
            FormatProperties::VideoMaxFramerate,
            Choice,
            Range,
            Fraction,
            spa::utils::Fraction { num: fps, denom: 1 },
            spa::utils::Fraction { num: 1, denom: 1 },
            spa::utils::Fraction { num: fps, denom: 1 }
        ),
    );
    spa::pod::serialize::PodSerializer::serialize(std::io::Cursor::new(Vec::new()), &spa::pod::Value::Object(obj))
        .expect("format pod")
        .0
        .into_inner()
}

fn buffers_pod(w: u32, h: u32) -> Vec<u8> {
    use spa::pod::{ChoiceValue, Object, Property, PropertyFlags, Value};
    use spa::utils::{Choice, ChoiceEnum, ChoiceFlags};
    let int = |key: u32, v: i32| Property { key, flags: PropertyFlags::empty(), value: Value::Int(v) };
    let obj = Object {
        type_: spa::utils::SpaTypes::ObjectParamBuffers.as_raw(),
        id: spa::param::ParamType::Buffers.as_raw(),
        properties: vec![
            Property {
                key: spa::sys::SPA_PARAM_BUFFERS_buffers,
                flags: PropertyFlags::empty(),
                value: Value::Choice(ChoiceValue::Int(Choice(ChoiceFlags::empty(), ChoiceEnum::Range { default: 4, min: 2, max: 16 }))),
            },
            int(spa::sys::SPA_PARAM_BUFFERS_blocks, 1),
            int(spa::sys::SPA_PARAM_BUFFERS_size, (w * h * 4) as i32),
            int(spa::sys::SPA_PARAM_BUFFERS_stride, (w * 4) as i32),
            int(spa::sys::SPA_PARAM_BUFFERS_dataType, (1 << spa::sys::SPA_DATA_MemFd) as i32),
        ],
    };
    spa::pod::serialize::PodSerializer::serialize(std::io::Cursor::new(Vec::new()), &Value::Object(obj))
        .expect("buffers pod")
        .0
        .into_inner()
}

/// Copies the captured picture (or the crop of it) into a stream buffer of `out` size.
fn copy_frame(src: &Shm, src_size: (u32, u32), crop: (u32, u32, u32, u32), dst: &mut [u8], out: (u32, u32), dst_stride: usize) {
    let (cx, cy, cw, ch) = crop;
    let sw = src_size.0 as usize;
    // SAFETY: the mapping is `len` bytes; reads stay inside it below.
    let s = unsafe { std::slice::from_raw_parts(src.map, src.len) };
    for y in 0..out.1 as usize {
        let d = &mut dst[y * dst_stride..y * dst_stride + out.0 as usize * 4];
        let sy = cy as usize + y;
        if y >= ch as usize || sy >= src_size.1 as usize {
            d.fill(0);
            continue;
        }
        let x0 = cx as usize;
        let n = (cw as usize).min(sw.saturating_sub(x0)).min(out.0 as usize);
        let off = (sy * sw + x0) * 4;
        d[..n * 4].copy_from_slice(&s[off..off + n * 4]);
        d[n * 4..].fill(0);
    }
}

struct Shared {
    wl: Wl,
    stream_size: (u32, u32),
    crop: Option<(u32, u32, u32, u32)>,
    streaming: bool,
    node_sent: bool,
    /// When the last frame went out (pacing to `fps`).
    last: Option<Instant>,
    quit: Option<String>,
    copied: u64,
    /// The newest capture has not reached a PipeWire buffer yet (none was free when the process
    /// ran): the pacing timer triggers again. Without it a still source (a locked screen, a paused
    /// window) would leave its last change stuck here and the stream on the frame before.
    unsent: bool,
}

fn run(opts: Opts) -> Result<String, String> {
    let (conn, queue, wl) = open(&opts)?;
    let full = wl.size.unwrap_or((1, 1));
    let crop = opts.crop.map(|(x, y, w, h)| (x.min(full.0 - 1), y.min(full.1 - 1), w, h));
    let crop = crop.map(|(x, y, w, h)| (x, y, w.min(full.0 - x), h.min(full.1 - y)));
    let size = crop.map_or(full, |c| (c.2, c.3));
    let gap = Duration::from_secs_f64(1.0 / opts.fps as f64);

    pw::init();
    let mainloop = pw::main_loop::MainLoopRc::new(None).map_err(|e| format!("pipewire: {e}"))?;
    let context = pw::context::ContextRc::new(&mainloop, None).map_err(|e| format!("pipewire: {e}"))?;
    let core = context.connect_rc(None).map_err(|e| format!("pipewire: {e}"))?;
    let stream = pw::stream::StreamRc::new(
        core,
        "luneo-cast",
        // A stream, not a Video/Source device: WirePlumber picks its default video source (what
        // a camera app opens without asking) among Video/Source nodes only, and a screen must
        // never become that. Portal clients link to the node by id (a defined target), which
        // works for streams too.
        pw::properties::properties! {
            *pw::keys::MEDIA_CLASS => "Stream/Output/Video",
            *pw::keys::MEDIA_TYPE => "Video",
            *pw::keys::MEDIA_CATEGORY => "Source",
            *pw::keys::MEDIA_ROLE => "Screen",
            *pw::keys::NODE_NAME => "luneo-cast",
        },
    )
    .map_err(|e| format!("pipewire stream: {e}"))?;

    let shared = Rc::new(RefCell::new(Shared {
        wl,
        stream_size: size,
        crop,
        streaming: false,
        node_sent: false,
        last: None,
        quit: None,
        copied: 0,
        unsent: false,
    }));
    let queue = Rc::new(RefCell::new(queue));
    let qh = queue.borrow().handle();

    let ml = mainloop.clone();
    let sh = shared.clone();
    let qh2 = qh.clone();
    let conn2 = conn.clone();
    let _listener = stream
        .add_local_listener_with_user_data(())
        .state_changed(move |s, _, old, new| {
            if std::env::var_os("LUNEO_CAST_DEBUG").is_some() {
                eprintln!("luneo-cast: stream {old:?} -> {new:?}");
            }
            let mut g = sh.borrow_mut();
            if !g.node_sent && s.node_id() != u32::MAX {
                g.node_sent = true;
                let (w, h) = g.stream_size;
                emit(serde_json::json!({"event": "node", "id": s.node_id(), "width": w, "height": h}));
            }
            match new {
                pw::stream::StreamState::Streaming => {
                    g.streaming = true;
                    if let Err(e) = g.wl.request(&qh2) {
                        g.quit = Some(e);
                    }
                    let _ = conn2.flush();
                }
                pw::stream::StreamState::Error(e) => {
                    g.quit = Some(format!("stream error: {e}"));
                    ml.quit();
                }
                _ => g.streaming = false,
            }
        })
        .param_changed(move |s, _, id, param| {
            if id != spa::param::ParamType::Format.as_raw() || param.is_none() {
                return;
            }
            let _ = (s, size);
            let bytes = buffers_pod(size.0, size.1);
            if let Some(pod) = spa::pod::Pod::from_bytes(&bytes) {
                let _ = s.update_params(&mut [pod]);
            }
        })
        // ALLOC_BUFFERS: the memory is ours to provide, one memfd per buffer (consumers map it).
        .add_buffer(move |_, _, b| {
            let len = (size.0 * size.1 * 4) as usize;
            // SAFETY: PipeWire hands a valid buffer whose datas we fill in before it is used.
            unsafe {
                let buf = (*b).buffer;
                for i in 0..(*buf).n_datas as usize {
                    let d = &mut *(*buf).datas.add(i);
                    let Ok(f) = memfd(len) else { continue };
                    let fd = std::os::fd::IntoRawFd::into_raw_fd(f);
                    let map = libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, fd, 0);
                    if map == libc::MAP_FAILED {
                        libc::close(fd);
                        continue;
                    }
                    d.type_ = spa::sys::SPA_DATA_MemFd;
                    d.flags = spa::sys::SPA_DATA_FLAG_READWRITE;
                    d.fd = fd as i64;
                    d.mapoffset = 0;
                    d.maxsize = len as u32;
                    d.data = map;
                }
            }
        })
        .remove_buffer(|_, _, b| {
            // SAFETY: undoes add_buffer for the same buffer.
            unsafe {
                let buf = (*b).buffer;
                for i in 0..(*buf).n_datas as usize {
                    let d = &mut *(*buf).datas.add(i);
                    if d.type_ == spa::sys::SPA_DATA_MemFd && !d.data.is_null() {
                        libc::munmap(d.data, d.maxsize as usize);
                        libc::close(d.fd as i32);
                        d.data = std::ptr::null_mut();
                    }
                }
            }
        })
        .process({
            let sh = shared.clone();
            move |s, _| {
                let mut g = sh.borrow_mut();
                let Some(i) = g.wl.ready else { return };
                let Some(mut buf) = s.dequeue_buffer() else { return };
                g.unsent = false;
                let out = g.stream_size;
                let src_size = g.wl.bufs_size;
                let crop = g.crop.unwrap_or((0, 0, src_size.0, src_size.1));
                let datas = buf.datas_mut();
                if let Some(d) = datas.first_mut() {
                    if g.copied == 0 && std::env::var_os("LUNEO_CAST_DEBUG").is_some() {
                        eprintln!("luneo-cast: buffer type {:?} fd {} mapped {}", d.type_(), d.fd(), d.data().is_some());
                    }
                    let stride = out.0 as usize * 4;
                    if let Some(dst) = d.data() {
                        if dst.len() >= stride * out.1 as usize {
                            copy_frame(&g.wl.bufs[i], src_size, crop, dst, out, stride);
                        }
                    }
                    let c = d.chunk_mut();
                    *c.offset_mut() = 0;
                    *c.stride_mut() = stride as i32;
                    *c.size_mut() = (stride * out.1 as usize) as u32;
                }
                g.copied += 1;
                g.last = Some(Instant::now());
            }
        })
        .register()
        .map_err(|e| format!("pipewire listener: {e}"))?;

    let fmt = format_pod(size.0, size.1, opts.fps);
    let mut params = [spa::pod::Pod::from_bytes(&fmt).ok_or("format pod")?];
    stream
        .connect(
            spa::utils::Direction::Output,
            None,
            pw::stream::StreamFlags::DRIVER | pw::stream::StreamFlags::ALLOC_BUFFERS,
            &mut params,
        )
        .map_err(|e| format!("pipewire connect: {e}"))?;

    // The pacing timer asks for the next frame.
    let timer = {
        let sh = shared.clone();
        let qh = qh.clone();
        let conn = conn.clone();
        let stream = stream.clone();
        mainloop.loop_().add_timer(move |_| {
            let mut g = sh.borrow_mut();
            if g.streaming {
                if let Err(e) = g.wl.request(&qh) {
                    g.quit = Some(e);
                }
            }
            let retry = g.streaming && g.unsent;
            drop(g);
            if retry {
                let _ = stream.trigger_process();
            }
            let _ = conn.flush();
        })
    };
    // Ticks once per frame slot while the process runs: a request goes out when none is in
    // flight (the compositor answers only once the source changed).
    let _ = timer.update_timer(Some(gap), Some(gap));

    // Wayland events: a frame is ready → hand it to the stream, plan the next request.
    let wl_fd = conn.backend().poll_fd().as_raw_fd();
    let _wl_io = {
        let sh = shared.clone();
        let queue = queue.clone();
        let conn = conn.clone();
        let ml = mainloop.clone();
        let stream = stream.clone();
        mainloop.loop_().add_io(wl_fd, spa::support::system::IoFlags::IN, move |_| {
            if let Some(g) = conn.prepare_read() {
                let _ = g.read();
            }
            let mut q = queue.borrow_mut();
            let had = sh.borrow().wl.frames;
            {
                let mut g = sh.borrow_mut();
                if let Err(e) = q.dispatch_pending(&mut g.wl) {
                    g.quit = Some(format!("wayland: {e}"));
                }
            }
            let (new_frame, stop) = {
                let mut g = sh.borrow_mut();
                let stop = g.wl.stopped.take().or(g.quit.take());
                (g.wl.frames != had, stop)
            };
            if let Some(r) = stop {
                sh.borrow_mut().quit = Some(r);
                ml.quit();
                return;
            }
            if new_frame {
                sh.borrow_mut().unsent = true;
                let _ = stream.trigger_process();
            }
            let _ = conn.flush();
        })
    };

    // stdin: EOF or `stop` ends the stream.
    let _stdin = {
        let ml = mainloop.clone();
        let sh = shared.clone();
        mainloop.loop_().add_io(0, spa::support::system::IoFlags::IN, move |_| {
            let mut buf = [0u8; 256];
            // SAFETY: reading into a local buffer.
            let n = unsafe { libc::read(0, buf.as_mut_ptr().cast(), buf.len()) };
            if n <= 0 || std::str::from_utf8(&buf[..n as usize]).is_ok_and(|s| s.contains("stop")) {
                sh.borrow_mut().quit = Some("stopped".into());
                ml.quit();
            }
        })
    };
    let _term = {
        let ml = mainloop.clone();
        mainloop.loop_().add_signal_local(pw::loop_::Signal::TERM, move || ml.quit())
    };
    let _int = {
        let ml = mainloop.clone();
        mainloop.loop_().add_signal_local(pw::loop_::Signal::INT, move || ml.quit())
    };
    let _ = conn.flush();
    mainloop.run();
    let g = shared.borrow();
    eprintln!("luneo-cast: {} frames captured, {} sent", g.wl.frames, g.copied);
    Ok(g.quit.clone().unwrap_or_else(|| "stopped".into()))
}
