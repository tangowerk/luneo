//! Webcam frames for the recording overlay (M8i): V4L2 MJPEG capture with mmap streaming on a
//! thread, decoded to RGBA (zune-jpeg); the recorder takes the newest frame.
//!
//! Only the few ioctls needed are declared here (no bindings crate). Stopping the thread closes
//! the device, so the camera light goes off with the overlay.

use std::fs::File;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

const VIDIOC_QUERYCAP: libc::c_ulong = 0x8068_5600;
const VIDIOC_S_FMT: libc::c_ulong = 0xc0d0_5605;
const VIDIOC_TRY_FMT: libc::c_ulong = 0xc0d0_5640;
const VIDIOC_REQBUFS: libc::c_ulong = 0xc014_5608;
const VIDIOC_QUERYBUF: libc::c_ulong = 0xc058_5609;
const VIDIOC_QBUF: libc::c_ulong = 0xc058_560f;
const VIDIOC_DQBUF: libc::c_ulong = 0xc058_5611;
const VIDIOC_STREAMON: libc::c_ulong = 0x4004_5612;
const VIDIOC_STREAMOFF: libc::c_ulong = 0x4004_5613;
const VIDIOC_S_PARM: libc::c_ulong = 0xc0cc_5616;
const VIDIOC_ENUM_FRAMESIZES: libc::c_ulong = 0xc02c_564a;

const BUF_TYPE_CAPTURE: u32 = 1;
const MEMORY_MMAP: u32 = 1;
const CAP_VIDEO_CAPTURE: u32 = 0x1;
const CAP_STREAMING: u32 = 0x0400_0000;
const CAP_DEVICE_CAPS: u32 = 0x8000_0000;
const PIX_MJPEG: u32 = u32::from_le_bytes(*b"MJPG");
const NBUF: u32 = 3;

#[repr(C)]
struct Capability {
    driver: [u8; 16],
    card: [u8; 32],
    bus_info: [u8; 32],
    version: u32,
    capabilities: u32,
    device_caps: u32,
    reserved: [u32; 3],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct PixFormat {
    width: u32,
    height: u32,
    pixelformat: u32,
    field: u32,
    bytesperline: u32,
    sizeimage: u32,
    colorspace: u32,
    priv_: u32,
    flags: u32,
    ycbcr_enc: u32,
    quantization: u32,
    xfer_func: u32,
}

/// `struct v4l2_format`: the union holds pointers (v4l2_window), so it is 8-aligned.
#[repr(C)]
struct Format {
    type_: u32,
    _pad: u32,
    pix: PixFormat,
    _rest: [u8; 200 - 48],
}

#[repr(C)]
struct StreamParm {
    type_: u32,
    capability: u32,
    capturemode: u32,
    num: u32,
    den: u32,
    extendedmode: u32,
    readbuffers: u32,
    reserved: [u32; 4],
    _rest: [u8; 200 - 40],
}

#[repr(C)]
struct RequestBuffers {
    count: u32,
    type_: u32,
    memory: u32,
    capabilities: u32,
    flags: u8,
    reserved: [u8; 3],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Buffer {
    index: u32,
    type_: u32,
    bytesused: u32,
    flags: u32,
    field: u32,
    _pad: u32,
    timestamp: [i64; 2],
    timecode: [u32; 4],
    sequence: u32,
    memory: u32,
    offset: u64,
    length: u32,
    reserved2: u32,
    request_fd: u32,
    _pad2: u32,
}

#[repr(C)]
struct FrmSizeEnum {
    index: u32,
    pixel_format: u32,
    type_: u32,
    w: u32,
    h: u32,
    _step: [u32; 4],
    reserved: [u32; 2],
}

const _: () = {
    assert!(std::mem::size_of::<Capability>() == 104);
    assert!(std::mem::size_of::<Format>() == 208);
    assert!(std::mem::size_of::<StreamParm>() == 204);
    assert!(std::mem::size_of::<RequestBuffers>() == 20);
    assert!(std::mem::size_of::<Buffer>() == 88);
    assert!(std::mem::size_of::<FrmSizeEnum>() == 44);
};

fn ioctl<T>(fd: i32, req: libc::c_ulong, arg: &mut T) -> std::io::Result<()> {
    loop {
        // SAFETY: `arg` is the request's struct (layouts checked above).
        let r = unsafe { libc::ioctl(fd, req, arg as *mut T) };
        if r >= 0 {
            return Ok(());
        }
        let e = std::io::Error::last_os_error();
        if e.kind() != std::io::ErrorKind::Interrupted {
            return Err(e);
        }
    }
}

fn zeroed<T>() -> T {
    // SAFETY: plain-old-data kernel structs.
    unsafe { std::mem::zeroed() }
}

fn cstr(b: &[u8]) -> String {
    String::from_utf8_lossy(b.split(|&c| c == 0).next().unwrap_or(b)).into_owned()
}

/// A capture device: path and card name.
#[derive(Debug, Clone)]
pub struct Device {
    pub path: PathBuf,
    pub card: String,
}

/// Capture devices that stream MJPEG, sorted by node number.
pub fn devices() -> Vec<Device> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir("/dev") else { return out };
    let mut paths: Vec<PathBuf> =
        rd.filter_map(|e| e.ok()).map(|e| e.path()).filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("video"))).collect();
    paths.sort_by_key(|p| p.file_name().and_then(|n| n.to_str()).and_then(|n| n[5..].parse::<u32>().ok()).unwrap_or(u32::MAX));
    for p in paths {
        let Ok(f) = File::open(&p) else { continue };
        let fd = f.as_raw_fd();
        let mut cap: Capability = zeroed();
        if ioctl(fd, VIDIOC_QUERYCAP, &mut cap).is_err() {
            continue;
        }
        let caps = if cap.capabilities & CAP_DEVICE_CAPS != 0 { cap.device_caps } else { cap.capabilities };
        if caps & CAP_VIDEO_CAPTURE == 0 || caps & CAP_STREAMING == 0 {
            continue;
        }
        if sizes(fd).is_empty() {
            continue;
        }
        out.push(Device { path: p, card: cstr(&cap.card) });
    }
    out
}

/// The camera to use: `pref` (a path or part of the card name), else an external one (any whose
/// name doesn't say "Integrated"), else the first.
pub fn pick(pref: Option<&str>) -> Option<Device> {
    let list = devices();
    if let Some(p) = pref.filter(|p| !p.is_empty() && *p != "auto") {
        let lp = p.to_lowercase();
        return list.into_iter().find(|d| d.path == Path::new(p) || d.card.to_lowercase().contains(&lp));
    }
    list.iter().find(|d| !d.card.to_lowercase().contains("integrated")).cloned().or_else(|| list.into_iter().next())
}

/// Discrete MJPEG frame sizes.
fn sizes(fd: i32) -> Vec<(u32, u32)> {
    let mut v = Vec::new();
    for index in 0..64 {
        let mut e: FrmSizeEnum = zeroed();
        e.index = index;
        e.pixel_format = PIX_MJPEG;
        if ioctl(fd, VIDIOC_ENUM_FRAMESIZES, &mut e).is_err() {
            break;
        }
        if e.type_ == 1 {
            v.push((e.w, e.h));
        }
    }
    v
}

/// Smallest size at least `want` wide, 16:9 preferred.
fn choose(sizes: &[(u32, u32)], want: u32) -> Option<(u32, u32)> {
    let wide = |s: &&(u32, u32)| s.0 * 9 == s.1 * 16;
    let big = |s: &&(u32, u32)| s.0 >= want;
    sizes
        .iter()
        .filter(wide)
        .filter(big)
        .min_by_key(|s| s.0)
        .or_else(|| sizes.iter().filter(big).min_by_key(|s| s.0))
        .or_else(|| sizes.iter().max_by_key(|s| s.0))
        .copied()
}

/// The size `Cam::open` will use (no streaming: the camera light stays off).
pub fn probe(dev: &Device, want: u32) -> Result<(u32, u32), String> {
    let f = File::open(&dev.path).map_err(|e| format!("{}: {e}", dev.path.display()))?;
    let fd = f.as_raw_fd();
    let (w, h) = choose(&sizes(fd), want).ok_or("camera offers no MJPEG size")?;
    let mut fmt: Format = zeroed();
    fmt.type_ = BUF_TYPE_CAPTURE;
    fmt.pix.width = w;
    fmt.pix.height = h;
    fmt.pix.pixelformat = PIX_MJPEG;
    // TRY_FMT: what S_FMT would give, without changing the device.
    ioctl(fd, VIDIOC_TRY_FMT, &mut fmt).map_err(|e| format!("camera format: {e}"))?;
    Ok((fmt.pix.width, fmt.pix.height))
}

struct Shared {
    frame: Mutex<Option<Vec<u8>>>,
    seq: AtomicU64,
    error: Mutex<Option<String>>,
}

pub struct Cam {
    pub w: u32,
    pub h: u32,
    pub card: String,
    shared: Arc<Shared>,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
    taken: u64,
}

impl Cam {
    /// Opens `dev` at a size at least `want` pixels wide, 30 fps, and starts streaming.
    /// `wake` is pinged for every decoded frame (wakes the recorder's loop).
    pub fn open(dev: &Device, want: u32, wake: Option<calloop::ping::Ping>) -> Result<Cam, String> {
        let f = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&dev.path)
            .map_err(|e| format!("{}: {e}", dev.path.display()))?;
        let fd = f.as_raw_fd();
        let (w, h) = choose(&sizes(fd), want).ok_or("camera offers no MJPEG size")?;
        let mut fmt: Format = zeroed();
        fmt.type_ = BUF_TYPE_CAPTURE;
        fmt.pix.width = w;
        fmt.pix.height = h;
        fmt.pix.pixelformat = PIX_MJPEG;
        ioctl(fd, VIDIOC_S_FMT, &mut fmt).map_err(|e| format!("camera format: {e}"))?;
        if fmt.pix.pixelformat != PIX_MJPEG {
            return Err("camera refused MJPEG".into());
        }
        let (w, h) = (fmt.pix.width, fmt.pix.height);
        let mut parm: StreamParm = zeroed();
        parm.type_ = BUF_TYPE_CAPTURE;
        parm.num = 1;
        parm.den = 30;
        let _ = ioctl(fd, VIDIOC_S_PARM, &mut parm);

        let mut req = RequestBuffers { count: NBUF, type_: BUF_TYPE_CAPTURE, memory: MEMORY_MMAP, capabilities: 0, flags: 0, reserved: [0; 3] };
        ioctl(fd, VIDIOC_REQBUFS, &mut req).map_err(|e| format!("camera buffers: {e}"))?;
        let mut maps = Vec::new();
        for index in 0..req.count {
            let mut b: Buffer = zeroed();
            b.index = index;
            b.type_ = BUF_TYPE_CAPTURE;
            b.memory = MEMORY_MMAP;
            ioctl(fd, VIDIOC_QUERYBUF, &mut b).map_err(|e| format!("camera buffer: {e}"))?;
            // SAFETY: maps the driver's buffer; unmapped in Stream::drop.
            let p = unsafe {
                libc::mmap(std::ptr::null_mut(), b.length as usize, libc::PROT_READ, libc::MAP_SHARED, fd, b.offset as libc::off_t)
            };
            if p == libc::MAP_FAILED {
                return Err("camera mmap failed".into());
            }
            maps.push((p as usize, b.length as usize));
            ioctl(fd, VIDIOC_QBUF, &mut b).map_err(|e| format!("camera queue: {e}"))?;
        }
        let mut t = BUF_TYPE_CAPTURE as i32;
        ioctl(fd, VIDIOC_STREAMON, &mut t).map_err(|e| format!("camera stream: {e}"))?;
        let stream = Stream { f, maps };

        let shared = Arc::new(Shared { frame: Mutex::new(None), seq: AtomicU64::new(0), error: Mutex::new(None) });
        let stop = Arc::new(AtomicBool::new(false));
        let (sh, st) = (shared.clone(), stop.clone());
        let thread = std::thread::Builder::new()
            .name("luneo-rec-cam".into())
            .spawn(move || run(stream, w, h, sh, st, wake))
            .map_err(|e| e.to_string())?;
        Ok(Cam { w, h, card: dev.card.clone(), shared, stop, thread: Some(thread), taken: 0 })
    }

    /// The newest frame (RGBA, w×h) if it is newer than the last one taken.
    pub fn take(&mut self) -> Option<Vec<u8>> {
        let seq = self.shared.seq.load(Ordering::Acquire);
        if seq == self.taken {
            return None;
        }
        self.taken = seq;
        self.shared.frame.lock().ok()?.take()
    }

    pub fn has_new(&self) -> bool {
        self.shared.seq.load(Ordering::Acquire) != self.taken
    }

    pub fn error(&self) -> Option<String> {
        self.shared.error.lock().ok()?.take()
    }
}

impl Drop for Cam {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

struct Stream {
    f: File,
    maps: Vec<(usize, usize)>,
}

impl Drop for Stream {
    fn drop(&mut self) {
        let mut t = BUF_TYPE_CAPTURE as i32;
        let _ = ioctl(self.f.as_raw_fd(), VIDIOC_STREAMOFF, &mut t);
        for (p, len) in &self.maps {
            // SAFETY: mapped in Cam::open with this length.
            unsafe { libc::munmap(*p as *mut libc::c_void, *len) };
        }
    }
}

/// Shortest time between two decoded frames (30 fps with some slack for jitter).
const MIN_INTERVAL: std::time::Duration = std::time::Duration::from_millis(30);

fn run(stream: Stream, w: u32, h: u32, shared: Arc<Shared>, stop: Arc<AtomicBool>, wake: Option<calloop::ping::Ping>) {
    let fd = stream.f.as_raw_fd();
    let mut fails = 0;
    let mut last: Option<std::time::Instant> = None;
    while !stop.load(Ordering::Acquire) {
        let mut pfd = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
        // SAFETY: one pollfd.
        let r = unsafe { libc::poll(&mut pfd, 1, 200) };
        if r <= 0 {
            continue;
        }
        let mut b: Buffer = zeroed();
        b.type_ = BUF_TYPE_CAPTURE;
        b.memory = MEMORY_MMAP;
        if let Err(e) = ioctl(fd, VIDIOC_DQBUF, &mut b) {
            if let Ok(mut g) = shared.error.lock() {
                *g = Some(format!("camera: {e}"));
            }
            return;
        }
        // Some cameras ignore the requested rate (60–120 fps): at most ~30 frames are decoded.
        if last.is_some_and(|t| t.elapsed() < MIN_INTERVAL) {
            if ioctl(fd, VIDIOC_QBUF, &mut b).is_err() {
                return;
            }
            continue;
        }
        last = Some(std::time::Instant::now());
        let (p, len) = stream.maps[b.index as usize];
        let n = (b.bytesused as usize).min(len);
        // SAFETY: the driver filled `n` bytes of this mapping; we hold it until QBUF.
        let data = unsafe { std::slice::from_raw_parts(p as *const u8, n) };
        match decode(data, w, h) {
            Some(px) => {
                fails = 0;
                if let Ok(mut g) = shared.frame.lock() {
                    *g = Some(px);
                }
                shared.seq.fetch_add(1, Ordering::Release);
                if let Some(p) = &wake {
                    p.ping();
                }
            }
            None => {
                fails += 1;
                if fails == 30
                    && let Ok(mut g) = shared.error.lock()
                {
                    *g = Some("camera frames don't decode".into());
                }
            }
        }
        if ioctl(fd, VIDIOC_QBUF, &mut b).is_err() {
            return;
        }
    }
    drop(stream);
}

fn decode(data: &[u8], w: u32, h: u32) -> Option<Vec<u8>> {
    use zune_jpeg::zune_core::{bytestream::ZCursor, colorspace::ColorSpace, options::DecoderOptions};
    let opts = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGBA);
    let mut d = zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(data), opts);
    let px = d.decode().ok()?;
    let (dw, dh) = d.dimensions()?;
    ((dw as u32, dh as u32) == (w, h)).then_some(px)
}

/// Width of the preview frames luneod shows while placing the webcam box.
pub const PREVIEW_W: u32 = 480;

/// A preview frame: the camera picture cover-cropped to 16:9 and averaged down to at most
/// `PREVIEW_W` wide (RGBA). Returns (pixels, width, height).
pub fn preview(px: &[u8], w: u32, h: u32) -> (Vec<u8>, u32, u32) {
    // 16:9 crop, centred.
    let (cw, ch) = if w * 9 > h * 16 { (h * 16 / 9, h) } else { (w, w * 9 / 16) };
    let (x0, y0) = ((w - cw) / 2, (h - ch) / 2);
    let k = cw.div_ceil(PREVIEW_W).max(1);
    let (pw, ph) = (cw / k, ch / k);
    let mut out = Vec::with_capacity((pw * ph * 4) as usize);
    for y in 0..ph {
        for x in 0..pw {
            let mut acc = [0u32; 3];
            for dy in 0..k {
                let row = ((y0 + y * k + dy) * w + x0 + x * k) as usize * 4;
                for dx in 0..k as usize {
                    let i = row + dx * 4;
                    acc[0] += px[i] as u32;
                    acc[1] += px[i + 1] as u32;
                    acc[2] += px[i + 2] as u32;
                }
            }
            let n = k * k;
            out.extend_from_slice(&[(acc[0] / n) as u8, (acc[1] / n) as u8, (acc[2] / n) as u8, 255]);
        }
    }
    (out, pw, ph)
}

/// Where this process writes its preview frames (raw RGBA; replaced atomically).
pub fn preview_path() -> PathBuf {
    let dir = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    dir.join(format!("luneo-cam-{}.rgba", std::process::id()))
}

/// Writes a preview frame; returns the event for luneod.
pub fn write_preview(px: &[u8], w: u32, h: u32) -> Result<serde_json::Value, String> {
    let (data, pw, ph) = preview(px, w, h);
    let path = preview_path();
    let tmp = path.with_extension("rgba.part");
    std::fs::write(&tmp, &data).and_then(|_| std::fs::rename(&tmp, &path)).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(serde_json::json!({"event": "preview", "path": path, "w": pw, "h": ph}))
}

#[cfg(test)]
mod tests {
    use super::{choose, preview};

    #[test]
    fn preview_crops_and_shrinks() {
        // 1280x960 (4:3) → 16:9 crop 1280x720 → k = 3 → 426x240.
        let px = vec![200u8; 1280 * 960 * 4];
        let (p, w, h) = preview(&px, 1280, 960);
        assert_eq!((w, h), (426, 240));
        assert_eq!(p.len(), 426 * 240 * 4);
        assert_eq!(&p[..4], &[200, 200, 200, 255]);
        let (_, w, h) = preview(&vec![0u8; 320 * 180 * 4], 320, 180);
        assert_eq!((w, h), (320, 180));
    }

    #[test]
    fn picks_small_wide() {
        let s = [(1920, 1080), (640, 480), (1280, 720), (640, 360), (320, 180)];
        assert_eq!(choose(&s, 600), Some((640, 360)));
        assert_eq!(choose(&[(800, 600), (1600, 1200)], 640), Some((800, 600)));
    }
}
