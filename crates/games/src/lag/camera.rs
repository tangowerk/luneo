//! The camera, straight from V4L2: its frames come with the kernel's timestamps.

use std::fs::File;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use super::measure::{Frame, GRID};

/// Below this a camera is too slow; also keeps the built-in one of a laptop out of it.
const LEAST_RATE: u32 = 90;
const CAPTURE: u32 = 1;
const MMAP: u32 = 1;
const YUYV: u32 = u32::from_le_bytes(*b"YUYV");
const BUFFERS: u32 = 8;

const fn ioctl(way: u64, number: u64, size: usize) -> u64 {
    way << 30 | (size as u64) << 16 | (b'V' as u64) << 8 | number
}
const READ: u64 = 2;
const WRITE: u64 = 1;

#[repr(C)]
struct Format {
    kind: u32,
    /// The union begins aligned to 8 bytes.
    _pad: u32,
    width: u32,
    height: u32,
    pixels: u32,
    field: u32,
    line: u32,
    size: u32,
    _rest: [u32; 44],
}

#[repr(C)]
struct Buffer {
    index: u32,
    kind: u32,
    used: u32,
    flags: u32,
    field: u32,
    _pad: u32,
    seconds: i64,
    micros: i64,
    _timecode: [u32; 4],
    sequence: u32,
    memory: u32,
    offset: u64,
    length: u32,
    _rest: [u32; 3],
}

const _: () = assert!(size_of::<Format>() == 208 && size_of::<Buffer>() == 88);

fn call<T>(f: &File, request: u64, arg: &mut T) -> std::io::Result<()> {
    loop {
        // SAFETY: every caller passes the struct whose size is in the request number.
        if unsafe { libc::ioctl(f.as_raw_fd(), request as _, arg as *mut T) } >= 0 {
            return Ok(());
        }
        let e = std::io::Error::last_os_error();
        if e.kind() != std::io::ErrorKind::Interrupted {
            return Err(e);
        }
    }
}

fn open(path: &Path) -> std::io::Result<File> {
    std::fs::OpenOptions::new().read(true).write(true).custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC).open(path)
}

/// A size of the picture and the rate it comes at.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Size {
    pub width: u32,
    pub height: u32,
    pub rate: u32,
}

/// The fast sizes a camera has uncompressed, the fastest first. Asking doesn't turn it on.
fn sizes(f: &File) -> Vec<Size> {
    let mut all = Vec::new();
    for i in 0.. {
        // v4l2_frmsizeenum: index, format, type (1: single sizes), width, height.
        let mut size = [0u32; 11];
        (size[0], size[1]) = (i, YUYV);
        if i > 64 || call(f, ioctl(READ | WRITE, 74, 44), &mut size).is_err() {
            break;
        }
        if size[2] != 1 {
            continue;
        }
        let mut rate = 0;
        for j in 0..64 {
            // v4l2_frmivalenum: index, format, width, height, type, then the time between frames as a fraction.
            let mut every = [0u32; 13];
            (every[0], every[1], every[2], every[3]) = (j, YUYV, size[3], size[4]);
            if call(f, ioctl(READ | WRITE, 75, 52), &mut every).is_err() {
                break;
            }
            if every[4] == 1 && every[5] > 0 {
                rate = rate.max(every[6] / every[5]);
            }
        }
        if rate >= LEAST_RATE && size[3] as usize >= GRID.0 * 4 && size[4] as usize >= GRID.1 * 4 {
            all.push(Size { width: size[3], height: size[4], rate });
        }
    }
    all.sort_by_key(|s| (std::cmp::Reverse(s.rate), std::cmp::Reverse(s.width * s.height)));
    all
}

/// The high-speed camera: `wanted`, or the only one that is fast enough.
pub fn choose(wanted: Option<PathBuf>) -> Result<(PathBuf, Vec<Size>), String> {
    let paths = match wanted {
        Some(p) => vec![p],
        None => {
            let mut l: Vec<PathBuf> = (0..32).map(|i| PathBuf::from(format!("/dev/video{i}"))).filter(|p| p.exists()).collect();
            l.sort();
            l
        }
    };
    paths
        .into_iter()
        .filter_map(|p| open(&p).ok().map(|f| (p, sizes(&f))))
        .find(|(_, s)| !s.is_empty())
        .ok_or_else(|| format!("No camera with at least {LEAST_RATE} pictures per second (uncompressed) is connected."))
}

/// Size of the picture shown for aiming.
pub const PREVIEW: (usize, usize) = (GRID.0 * 4, GRID.1 * 4);

pub struct Camera {
    file: File,
    maps: Vec<(*mut libc::c_void, usize)>,
    size: Size,
    line: usize,
}

impl Camera {
    pub fn start(path: &Path, size: Size) -> Result<Camera, String> {
        let f = open(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let err = |what: &'static str| move |e: std::io::Error| format!("camera: {what}: {e}");
        let mut format = Format { kind: CAPTURE, _pad: 0, width: size.width, height: size.height, pixels: YUYV, field: 1, line: 0, size: 0, _rest: [0; 44] };
        call(&f, ioctl(READ | WRITE, 5, 208), &mut format).map_err(err("format"))?;
        if (format.width, format.height, format.pixels) != (size.width, size.height, YUYV) {
            return Err("camera: it doesn't take the size".into());
        }
        // v4l2_streamparm: type, capability, mode, time per frame.
        let mut rate = [0u32; 51];
        (rate[0], rate[3], rate[4]) = (CAPTURE, 1, size.rate);
        call(&f, ioctl(READ | WRITE, 22, 204), &mut rate).map_err(err("rate"))?;
        let mut request = [BUFFERS, CAPTURE, MMAP, 0, 0];
        call(&f, ioctl(READ | WRITE, 8, 20), &mut request).map_err(err("buffers"))?;
        let mut camera = Camera { file: f, maps: Vec::new(), size, line: format.line as usize };
        for i in 0..request[0] {
            let mut b = buffer(i);
            call(&camera.file, ioctl(READ | WRITE, 9, 88), &mut b).map_err(err("buffers"))?;
            // SAFETY: the driver's buffer, unmapped in Drop.
            let at = unsafe { libc::mmap(std::ptr::null_mut(), b.length as usize, libc::PROT_READ, libc::MAP_SHARED, camera.file.as_raw_fd(), b.offset as libc::off_t) };
            if at == libc::MAP_FAILED {
                return Err(format!("camera: buffers: {}", std::io::Error::last_os_error()));
            }
            camera.maps.push((at, b.length as usize));
            call(&camera.file, ioctl(READ | WRITE, 15, 88), &mut b).map_err(err("buffers"))?;
        }
        call(&camera.file, ioctl(WRITE, 18, 4), &mut { CAPTURE }).map_err(err("start"))?;
        Ok(camera)
    }

    /// The next frame, reduced; every one that `preview` takes also as grey pixels, [`PREVIEW`].
    pub fn next(&mut self, preview: Option<&mut Vec<u8>>) -> Result<Frame, String> {
        let mut p = libc::pollfd { fd: self.file.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: one valid pollfd.
        if unsafe { libc::poll(&mut p, 1, 2000) } <= 0 {
            return Err("The camera sends no pictures.".into());
        }
        let mut b = buffer(0);
        call(&self.file, ioctl(READ | WRITE, 17, 88), &mut b).map_err(|e| format!("The camera stopped: {e}"))?;
        let (map, length) = self.maps[b.index as usize];
        // SAFETY: mapped in `start`, and the driver leaves the buffer alone until it is queued again.
        let bytes = unsafe { std::slice::from_raw_parts(map as *const u8, length.min(b.used as usize)) };
        let cells = reduce(bytes, self.line, self.size, GRID);
        if let Some(out) = preview {
            *out = reduce(bytes, self.line, self.size, PREVIEW).iter().map(|v| *v as u8).collect();
        }
        let (at, number) = (b.seconds * 1_000_000 + b.micros, b.sequence);
        call(&self.file, ioctl(READ | WRITE, 15, 88), &mut b).map_err(|e| format!("The camera stopped: {e}"))?;
        Ok(Frame { at, number, cells })
    }
}

impl Drop for Camera {
    fn drop(&mut self) {
        let _ = call(&self.file, ioctl(WRITE, 19, 4), &mut { CAPTURE });
        for (at, length) in self.maps.drain(..) {
            // SAFETY: exactly the mappings of `start`.
            unsafe { libc::munmap(at, length) };
        }
    }
}

fn buffer(index: u32) -> Buffer {
    Buffer { index, kind: CAPTURE, used: 0, flags: 0, field: 0, _pad: 0, seconds: 0, micros: 0, _timecode: [0; 4], sequence: 0, memory: MMAP, offset: 0, length: 0, _rest: [0; 3] }
}

/// Mean brightness of the cells of a YUYV picture; every other pixel and line is enough.
fn reduce(bytes: &[u8], line: usize, size: Size, grid: (usize, usize)) -> Vec<f32> {
    let (cw, ch) = (size.width as usize / grid.0, size.height as usize / grid.1);
    let mut cells = vec![0f32; grid.0 * grid.1];
    if bytes.len() < line * size.height as usize || line < size.width as usize * 2 {
        return cells;
    }
    let step = if ch >= 4 { 2 } else { 1 };
    for (row, cells) in cells.chunks_exact_mut(grid.0).enumerate() {
        let mut sums = vec![0u32; grid.0];
        let mut count = 0;
        for y in (row * ch..(row + 1) * ch).step_by(step) {
            let l = &bytes[y * line..];
            for (sum, px) in sums.iter_mut().zip(l.chunks_exact(cw * 2)) {
                *sum += px.iter().step_by(2 * step).map(|v| *v as u32).sum::<u32>();
            }
            count += cw.div_ceil(step) as u32;
        }
        cells.iter_mut().zip(sums).for_each(|(c, s)| *c = s as f32 / count as f32);
    }
    cells
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "asks the cameras of this computer"]
    fn which_camera() {
        eprintln!("{:?}", choose(None));
    }

    #[test]
    fn reduces_a_picture() {
        let size = Size { width: 640, height: 480, rate: 120 };
        // Lines with 16 bytes too many; brightness in the even bytes, colour (255) in the odd ones.
        let line = 640 * 2 + 16;
        let mut bytes = vec![255u8; line * 480];
        for y in 0..480 {
            for x in 0..640 {
                bytes[y * line + x * 2] = if (80..160).contains(&x) && y >= 240 { 200 } else { 10 };
            }
        }
        let cells = reduce(&bytes, line, size, GRID);
        assert_eq!((cells[0], cells[30 * 80 + 10], cells[29 * 80 + 10], cells[59 * 80 + 19], cells[59 * 80 + 20]), (10.0, 200.0, 10.0, 200.0, 10.0));
        let fine = reduce(&bytes, line, size, (320, 240));
        assert_eq!((fine.len(), fine[239 * 320 + 40], fine[239 * 320 + 39]), (320 * 240, 200.0, 10.0));
        assert!(reduce(&bytes[..1000], line, size, GRID).iter().all(|c| *c == 0.0));
    }
}
