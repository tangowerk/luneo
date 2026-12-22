//! Screen capture (W7): ext-image-capture-source-v1 (outputs, and toplevels from
//! ext-foreign-toplevel-list, see toplevels.rs) and ext-image-copy-capture-v1 (sessions and
//! frames into the client's shm or dmabuf buffers).
//!
//! - Only luneo's own processes may capture (privileged.rs: luneod, luneo-rec, luneo-cast);
//!   `LUNEO_WM_CAPTURE_ANY=1` opens it to every client in a nested luneo-wm (tests with grim).
//! - A frame is rendered from the same elements the output shows (`udev::elements`, on both
//!   backends), or a window's surfaces alone, into the client's buffer: a dmabuf is rendered into
//!   directly, shm goes through an offscreen texture and a readback.
//! - Each session keeps a damage tracker of what the client got last: the first frame comes at
//!   once, later frames only once the source changed (checked after every repaint,
//!   `rendered`), with the damage rectangles. A source that changes size sends new constraints;
//!   frames with a buffer of the old size fail with `buffer_constraints`.
//! - paint_cursors: the pointer is drawn where luneo-wm draws it itself (DRM outputs, the active
//!   one); nested, the host draws the cursor and captures have none. Windows never get one.
//! - Cursor sessions exist (luneod/luneo-rec don't use them); their capture session is stopped
//!   at once.

use std::sync::Mutex;

use smithay::backend::allocator::{Buffer, Fourcc};
use smithay::backend::egl::EGLDevice;
use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::element::Id;
use smithay::backend::renderer::element::surface::WaylandSurfaceRenderElement;
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::reexports::wayland_protocols::ext::foreign_toplevel_list::v1::server::ext_foreign_toplevel_handle_v1::ExtForeignToplevelHandleV1;
use smithay::reexports::wayland_protocols::ext::image_capture_source::v1::server::{
    ext_foreign_toplevel_image_capture_source_manager_v1::{self as top_mgr, ExtForeignToplevelImageCaptureSourceManagerV1},
    ext_image_capture_source_v1::{self as src_v1, ExtImageCaptureSourceV1},
    ext_output_image_capture_source_manager_v1::{self as out_mgr, ExtOutputImageCaptureSourceManagerV1},
};
use smithay::reexports::wayland_protocols::ext::image_copy_capture::v1::server::{
    ext_image_copy_capture_cursor_session_v1::{self as cursor_v1, ExtImageCopyCaptureCursorSessionV1},
    ext_image_copy_capture_frame_v1::{self as frame_v1, ExtImageCopyCaptureFrameV1, FailureReason},
    ext_image_copy_capture_manager_v1::{self as mgr_v1, ExtImageCopyCaptureManagerV1},
    ext_image_copy_capture_session_v1::{self as session_v1, ExtImageCopyCaptureSessionV1},
};
use smithay::reexports::wayland_server::backend::ClientId;
use smithay::reexports::wayland_server::protocol::{wl_buffer::WlBuffer, wl_output, wl_shm};
use smithay::reexports::wayland_server::{Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource};
use smithay::utils::{Physical, Point, Rectangle, Scale, Size, Transform};

use crate::state::Wm;
use crate::udev::DrmElement;

const CLEAR: [f32; 4] = [0.0, 0.0, 0.0, 1.0];

/// Capture state: toplevel handles, sessions, frames waiting for a change.
#[derive(Default)]
pub struct Capture {
    pub toplevels: crate::toplevels::Toplevels,
    sessions: Vec<Session>,
    /// Frames asked for (`capture` sent) and not answered yet.
    pending: Vec<ExtImageCopyCaptureFrameV1>,
    next: u64,
    /// The render node's dev_t and the dmabuf formats offered (looked up once).
    dmabuf: Option<Option<(u64, Vec<(u32, Vec<u64>)>)>>,
    /// An idle check of pending frames is queued.
    idle: bool,
    /// Frames sent (introspection).
    pub frames: u64,
    /// ext-data-control (clipctl.rs).
    pub data_control: Option<smithay::wayland::selection::ext_data_control::DataControlState>,
}

/// What a capture source shows.
#[derive(Clone, Debug, PartialEq)]
pub enum Src {
    Output(String),
    Window(u32),
    /// A toplevel that was gone when the source was made, or a cursor session's source.
    Gone,
}

struct Session {
    id: u64,
    res: ExtImageCopyCaptureSessionV1,
    src: Src,
    cursor: bool,
    /// Buffer size last announced (physical px).
    size: (i32, i32),
    /// What the client got last, for damage.
    damage: Option<OutputDamageTracker>,
    /// Render id of the black behind a fullscreen window.
    fs_bg: Id,
    stopped: bool,
    /// Its first frame waits until then (since luneo-wm's start): a throttled test monitor's apps
    /// draw their current state first (vout.rs).
    hold: Option<std::time::Duration>,
}

/// How long a throttled test monitor's first capture frame waits for its apps' new drawing.
const HOLD: std::time::Duration = std::time::Duration::from_millis(50);

pub struct SessionData(u64);

/// A frame's state.
#[derive(Default)]
pub struct FrameState {
    session: u64,
    buffer: Option<WlBuffer>,
    captured: bool,
    done: bool,
}

pub struct FrameData(Mutex<FrameState>);

/// Global data: the display, to look at a client's process (privileged.rs).
pub struct Global(DisplayHandle);

pub fn init(dh: &DisplayHandle) {
    dh.create_global::<Wm, ExtImageCopyCaptureManagerV1, Global>(1, Global(dh.clone()));
    dh.create_global::<Wm, ExtOutputImageCaptureSourceManagerV1, Global>(1, Global(dh.clone()));
    dh.create_global::<Wm, ExtForeignToplevelImageCaptureSourceManagerV1, Global>(1, Global(dh.clone()));
    crate::toplevels::init(dh);
}

fn may_capture(client: &Client, g: &Global) -> bool {
    crate::privileged::may_capture(&g.0, client)
}

// ---------------------------------------------------------------------------------------------
// Sizes and elements

/// The output a capture of `src` is rendered at (its scale) and the size in physical pixels.
fn geometry(wm: &Wm, src: &Src) -> Option<(smithay::output::Output, (i32, i32))> {
    match src {
        Src::Output(name) => {
            let o = match wm.screens.iter().find(|s| s.output.name() == *name) {
                Some(s) => s.output.clone(),
                None => crate::vout::by_name(wm, name)?,
            };
            let mode = o.current_mode()?;
            let size = o.current_transform().transform_size(mode.size);
            Some((o, (size.w, size.h)))
        }
        Src::Window(id) => {
            let w = wm.win(*id)?;
            let o = crate::screens::showing_output(wm, &w.window).or_else(|| wm.output.clone())?;
            let scale = o.current_scale().fractional_scale();
            let g = w.window.geometry();
            let size = g.size.to_f64().to_physical(scale).to_i32_round::<i32>();
            (size.w > 0 && size.h > 0).then_some((o, (size.w, size.h)))
        }
        Src::Gone => None,
    }
}

/// While the session is locked (lane A's lock, W6) no capture shows the desktop: an output shows
/// what its screen shows (the lock surface on black, no pointer), a window source nothing (a
/// black frame). Running streams go on with that picture and come back after the unlock.
pub fn capture_blocked(wm: &Wm) -> bool {
    wm.lock.locked
}

/// What a frame of `src` shows, front to back, in the frame's physical coordinates.
pub fn elements<R: crate::gfx::Gfx>(wm: &mut Wm, renderer: &mut R, src: &Src, cursor: bool, fs_bg: Id) -> Vec<DrmElement<R>> {
    // A virtual output (A-13) shows test windows only, no screen of the person: also while locked.
    if let Src::Output(name) = src
        && let Some(o) = crate::vout::by_name(wm, name)
    {
        return crate::vout::elements(wm, renderer, &o);
    }
    if capture_blocked(wm) {
        let Src::Output(name) = src else { return Vec::new() };
        let Some(o) = wm.screens.iter().find(|s| s.output.name() == *name).map(|s| s.output.clone()) else {
            return Vec::new();
        };
        return crate::lock::elements(wm, renderer, &o).into_iter().map(DrmElement::from).collect();
    }
    match src {
        Src::Output(name) => {
            let Some(o) = wm.screens.iter().find(|s| s.output.name() == *name).map(|s| s.output.clone()) else {
                return Vec::new();
            };
            let active = wm.output.as_ref() == Some(&o);
            crate::udev::elements(wm, renderer, &o, active, fs_bg, cursor && wm.udev.is_some())
        }
        Src::Window(id) => {
            let Some((o, _)) = geometry(wm, src) else { return Vec::new() };
            let Some(w) = wm.win(*id) else { return Vec::new() };
            let scale = o.current_scale().fractional_scale();
            let at: Point<i32, Physical> = (Point::<f64, smithay::utils::Logical>::default() - w.window.geometry().loc.to_f64()).to_physical(scale).to_i32_round();
            use smithay::backend::renderer::element::AsRenderElements;
            w.window
                .render_elements::<WaylandSurfaceRenderElement<R>>(renderer, at, Scale::from(scale), 1.0)
                .into_iter()
                .map(|e| DrmElement::from(crate::backend::MapElement::from(e)))
                .collect()
        }
        Src::Gone => Vec::new(),
    }
}

/// The render node and the dmabuf formats offered to capture clients.
fn dmabuf_info(wm: &mut Wm) -> Option<(u64, Vec<(u32, Vec<u64>)>)> {
    if let Some(d) = &wm.capture.dmabuf {
        return d.clone();
    }
    // Pixman (B-141): shared memory only.
    let Some(crate::gfx::AnyRenderer::Gles(r)) = crate::backend::renderer(wm) else {
        wm.capture.dmabuf = Some(None);
        return None;
    };
    let dev = EGLDevice::device_for_display(r.egl_context().display())
        .and_then(|d| d.render_device_path())
        .ok()
        .and_then(|p| std::fs::metadata(p).ok())
        .map(|m| std::os::unix::fs::MetadataExt::rdev(&m));
    let info = dev.map(|dev| {
        let mut by: Vec<(u32, Vec<u64>)> = Vec::new();
        for f in r.egl_context().dmabuf_render_formats().iter() {
            if !matches!(f.code, Fourcc::Argb8888 | Fourcc::Xrgb8888 | Fourcc::Abgr8888 | Fourcc::Xbgr8888) {
                continue;
            }
            let m: u64 = f.modifier.into();
            match by.iter_mut().find(|(c, _)| *c == f.code as u32) {
                Some((_, v)) => v.push(m),
                None => by.push((f.code as u32, vec![m])),
            }
        }
        (dev, by)
    });
    wm.capture.dmabuf = Some(info.clone());
    info
}

fn send_constraints(wm: &mut Wm, i: usize) {
    let info = dmabuf_info(wm);
    let s = &wm.capture.sessions[i];
    s.res.buffer_size(s.size.0 as u32, s.size.1 as u32);
    s.res.shm_format(wl_shm::Format::Xrgb8888);
    s.res.shm_format(wl_shm::Format::Argb8888);
    if let Some((dev, formats)) = info {
        s.res.dmabuf_device(dev.to_ne_bytes().to_vec());
        for (code, mods) in formats {
            s.res.dmabuf_format(code, mods.iter().flat_map(|m| m.to_ne_bytes()).collect());
        }
    }
    s.res.done();
}

// ---------------------------------------------------------------------------------------------
// Frames

/// After every repaint: frames whose source changed get it.
pub fn rendered(wm: &mut Wm) {
    if wm.capture.pending.is_empty() {
        return;
    }
    check(wm);
}

/// Answers pending frames soon (a first frame, a new request).
fn check_soon(wm: &mut Wm) {
    if wm.capture.idle {
        return;
    }
    wm.capture.idle = true;
    wm.handle.insert_idle(|wm| {
        wm.capture.idle = false;
        check(wm);
    });
}

fn fail(frame: &ExtImageCopyCaptureFrameV1, reason: FailureReason) {
    if let Some(d) = frame.data::<FrameData>() {
        d.0.lock().unwrap().done = true;
    }
    frame.failed(reason);
}

/// Sessions whose source went away or changed size; then every pending frame whose source
/// changed since its session's last frame.
fn check(wm: &mut Wm) {
    // Sources first: stopped, resized.
    for i in 0..wm.capture.sessions.len() {
        if wm.capture.sessions[i].stopped {
            continue;
        }
        let src = wm.capture.sessions[i].src.clone();
        match geometry(wm, &src) {
            None => {
                let s = &mut wm.capture.sessions[i];
                s.stopped = true;
                s.res.stopped();
            }
            Some((_, size)) if size != wm.capture.sessions[i].size => {
                wm.capture.sessions[i].size = size;
                wm.capture.sessions[i].damage = None;
                send_constraints(wm, i);
            }
            _ => {}
        }
    }
    let pending = std::mem::take(&mut wm.capture.pending);
    let mut keep = Vec::new();
    for frame in pending {
        if !frame.is_alive() {
            continue;
        }
        let Some(fd) = frame.data::<FrameData>() else { continue };
        let (sid, buffer) = {
            let st = fd.0.lock().unwrap();
            (st.session, st.buffer.clone())
        };
        let Some(i) = wm.capture.sessions.iter().position(|s| s.id == sid) else {
            fail(&frame, FailureReason::Stopped);
            continue;
        };
        if wm.capture.sessions[i].stopped {
            fail(&frame, FailureReason::Stopped);
            continue;
        }
        if wm.capture.sessions[i].hold.is_some_and(|h| wm.start.elapsed() < h) {
            keep.push(frame);
            continue;
        }
        let Some(buffer) = buffer.filter(|b| b.is_alive()) else {
            fail(&frame, FailureReason::Unknown);
            continue;
        };
        match capture_into(wm, i, &buffer) {
            Ok(Some(damage)) => {
                frame.transform(wl_output::Transform::Normal);
                for r in damage {
                    frame.damage(r.loc.x, r.loc.y, r.size.w, r.size.h);
                }
                let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
                // SAFETY: plain syscall into a local.
                unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
                let sec = ts.tv_sec as u64;
                frame.presentation_time((sec >> 32) as u32, sec as u32, ts.tv_nsec as u32);
                fd.0.lock().unwrap().done = true;
                frame.ready();
                wm.capture.frames += 1;
            }
            Ok(None) => keep.push(frame),
            Err(reason) => {
                if crate::backend::debug() {
                    eprintln!("luneo-wm: capture frame failed: {reason:?}");
                }
                fail(&frame, reason);
            }
        }
    }
    wm.capture.pending.extend(keep);
}

/// Renders session `i`'s source into `buffer` if it changed since the session's last frame:
/// the damage (buffer coordinates), None when nothing changed.
fn capture_into(wm: &mut Wm, i: usize, buffer: &WlBuffer) -> Result<Option<Vec<Rectangle<i32, Physical>>>, FailureReason> {
    let (src, cursor, size, fs_bg) = {
        let s = &wm.capture.sessions[i];
        (s.src.clone(), s.cursor, s.size, s.fs_bg.clone())
    };
    let Some((output, _)) = geometry(wm, &src) else { return Err(FailureReason::Stopped) };
    let scale = output.current_scale().fractional_scale();
    let psize: Size<i32, Physical> = Size::from(size);
    // Buffer checks before any work.
    let target = if let Ok(d) = smithay::wayland::dmabuf::get_dmabuf(buffer) {
        if (d.width() as i32, d.height() as i32) != size {
            return Err(FailureReason::BufferConstraints);
        }
        Target::Dma(d.clone())
    } else {
        let ok = smithay::wayland::shm::with_buffer_contents(buffer, |_, _, d| {
            (d.width == size.0 && d.height == size.1 && d.stride >= size.0 * 4)
                .then_some(d.format)
                .filter(|f| matches!(f, wl_shm::Format::Xrgb8888 | wl_shm::Format::Argb8888))
        });
        match ok {
            Ok(Some(f)) => Target::Shm(f),
            _ => return Err(FailureReason::BufferConstraints),
        }
    };
    match crate::backend::renderer(wm) {
        Some(crate::gfx::AnyRenderer::Gles(r)) => {
            let r: *mut GlesRenderer = r;
            // SAFETY: the renderer lives in wm.backend / wm.udev, which building elements doesn't
            // touch (the same split as the backends' render paths).
            capture_with(wm, i, unsafe { &mut *r }, buffer, src, cursor, size, fs_bg, target, scale, psize)
        }
        Some(crate::gfx::AnyRenderer::Pixman(r)) => {
            let r: *mut smithay::backend::renderer::pixman::PixmanRenderer = r;
            // SAFETY: as above.
            capture_with(wm, i, unsafe { &mut *r }, buffer, src, cursor, size, fs_bg, target, scale, psize)
        }
        None => Err(FailureReason::Unknown),
    }
}

#[allow(clippy::too_many_arguments)]
fn capture_with<R: crate::gfx::Gfx>(
    wm: &mut Wm,
    i: usize,
    renderer: &mut R,
    buffer: &WlBuffer,
    src: Src,
    cursor: bool,
    size: (i32, i32),
    fs_bg: Id,
    target: Target,
    scale: f64,
    psize: Size<i32, Physical>,
) -> Result<Option<Vec<Rectangle<i32, Physical>>>, FailureReason> {
    let elems = elements(wm, renderer, &src, cursor, fs_bg);
    let s = &mut wm.capture.sessions[i];
    let tracker = s.damage.get_or_insert_with(|| OutputDamageTracker::new(psize, scale, Transform::Normal));
    let damage = match tracker.damage_output(1, &elems) {
        Ok((Some(d), _)) if !d.is_empty() => d.clone(),
        Ok(_) => return Ok(None),
        Err(_) => return Err(FailureReason::Unknown),
    };
    // The session's tracker now counts this frame as delivered: if writing it fails, forget the
    // tracker so the next frame is whole again (else the stream would wait for damage forever).
    let written = write_frame(renderer, buffer, target, size, psize, scale, &elems);
    if let Err(e) = written {
        wm.capture.sessions[i].damage = None;
        return Err(e);
    }
    let _ = renderer.cleanup_texture_cache();
    Ok(Some(damage))
}

/// Where a frame goes: the client's shm buffer (in this format) or its dmabuf.
enum Target {
    Shm(wl_shm::Format),
    Dma(smithay::backend::allocator::dmabuf::Dmabuf),
}

fn write_frame<R: crate::gfx::Gfx>(
    renderer: &mut R,
    buffer: &WlBuffer,
    target: Target,
    size: (i32, i32),
    psize: Size<i32, Physical>,
    scale: f64,
    elems: &[DrmElement<R>],
) -> Result<(), FailureReason> {
    let mut full = OutputDamageTracker::new(psize, scale, Transform::Normal);
    match target {
        Target::Dma(mut dmabuf) => {
            let mut fb = renderer.bind(&mut dmabuf).map_err(|_| FailureReason::BufferConstraints)?;
            let res = full.render_output(renderer, &mut fb, 0, &elems, CLEAR).map_err(|_| FailureReason::Unknown)?;
            // The client reads the buffer once `ready` comes: wait for the GPU (implicit sync
            // would do on most drivers; this holds everywhere).
            let _ = res.sync.wait();
        }
        Target::Shm(format) => {
            let bsize = smithay::utils::Size::<i32, smithay::utils::Buffer>::from(size);
            let mut tex = renderer.offscreen(bsize).map_err(|_| FailureReason::Unknown)?;
            let mut fb = renderer.bind_off(&mut tex).map_err(|_| FailureReason::Unknown)?;
            full.render_output(renderer, &mut fb, 0, &elems, CLEAR).map_err(|_| FailureReason::Unknown)?;
            let region = Rectangle::new((0, 0).into(), bsize);
            // BGRA straight from GL where the driver reads it, else RGBA swapped here.
            let (mapping, swap) = match renderer.copy_framebuffer(&fb, region, Fourcc::Argb8888) {
                Ok(m) => (m, false),
                Err(_) => (renderer.copy_framebuffer(&fb, region, Fourcc::Abgr8888).map_err(|_| FailureReason::Unknown)?, true),
            };
            drop(fb);
            let px = renderer.map_texture(&mapping).map_err(|_| FailureReason::Unknown)?;
            let opaque = format == wl_shm::Format::Xrgb8888;
            let w = size.0 as usize;
            smithay::wayland::shm::with_buffer_contents_mut(buffer, |ptr, len, d| {
                let stride = d.stride as usize;
                for y in 0..size.1 as usize {
                    let off = d.offset as usize + y * stride;
                    if off + w * 4 > len {
                        break;
                    }
                    // SAFETY: bounds checked against the pool's length above.
                    let dst = unsafe { std::slice::from_raw_parts_mut(ptr.add(off), w * 4) };
                    let row = &px[y * w * 4..(y + 1) * w * 4];
                    if swap {
                        for (o, i) in dst.chunks_exact_mut(4).zip(row.chunks_exact(4)) {
                            o[0] = i[2];
                            o[1] = i[1];
                            o[2] = i[0];
                            o[3] = if opaque { 255 } else { i[3] };
                        }
                    } else {
                        dst.copy_from_slice(row);
                    }
                }
            })
            .map_err(|_| FailureReason::BufferConstraints)?;
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Protocol

impl GlobalDispatch<ExtImageCopyCaptureManagerV1, Global> for Wm {
    fn bind(_: &mut Wm, _: &DisplayHandle, _: &Client, r: New<ExtImageCopyCaptureManagerV1>, _: &Global, init: &mut DataInit<'_, Wm>) {
        init.init(r, ());
    }
    fn can_view(client: Client, g: &Global) -> bool {
        may_capture(&client, g)
    }
}

impl GlobalDispatch<ExtOutputImageCaptureSourceManagerV1, Global> for Wm {
    fn bind(_: &mut Wm, _: &DisplayHandle, _: &Client, r: New<ExtOutputImageCaptureSourceManagerV1>, _: &Global, init: &mut DataInit<'_, Wm>) {
        init.init(r, ());
    }
    fn can_view(client: Client, g: &Global) -> bool {
        may_capture(&client, g)
    }
}

impl GlobalDispatch<ExtForeignToplevelImageCaptureSourceManagerV1, Global> for Wm {
    fn bind(
        _: &mut Wm,
        _: &DisplayHandle,
        _: &Client,
        r: New<ExtForeignToplevelImageCaptureSourceManagerV1>,
        _: &Global,
        init: &mut DataInit<'_, Wm>,
    ) {
        init.init(r, ());
    }
    fn can_view(client: Client, g: &Global) -> bool {
        may_capture(&client, g)
    }
}

impl Dispatch<ExtOutputImageCaptureSourceManagerV1, ()> for Wm {
    fn request(
        _: &mut Wm,
        _: &Client,
        _: &ExtOutputImageCaptureSourceManagerV1,
        request: out_mgr::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Wm>,
    ) {
        if let out_mgr::Request::CreateSource { source, output } = request {
            let name = smithay::output::Output::from_resource(&output).map(|o| o.name());
            init.init(source, name.map_or(Src::Gone, Src::Output));
        }
    }
}

impl Dispatch<ExtForeignToplevelImageCaptureSourceManagerV1, ()> for Wm {
    fn request(
        wm: &mut Wm,
        _: &Client,
        _: &ExtForeignToplevelImageCaptureSourceManagerV1,
        request: top_mgr::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Wm>,
    ) {
        if let top_mgr::Request::CreateSource { source, toplevel_handle } = request {
            let id = crate::toplevels::window_of(wm, &toplevel_handle);
            init.init(source, id.map_or(Src::Gone, Src::Window));
        }
    }
}

impl Dispatch<ExtImageCaptureSourceV1, Src> for Wm {
    fn request(
        _: &mut Wm,
        _: &Client,
        _: &ExtImageCaptureSourceV1,
        _: src_v1::Request,
        _: &Src,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Wm>,
    ) {
    }
}

/// Whether a capture session looks at output `name` (a throttled virtual output gets full rate).
pub fn watches(wm: &Wm, name: &str) -> bool {
    wm.capture.sessions.iter().any(|s| !s.stopped && matches!(&s.src, Src::Output(n) if n == name))
}

fn new_session(wm: &mut Wm, src: Src, cursor: bool, res: New<ExtImageCopyCaptureSessionV1>, init: &mut DataInit<'_, Wm>) {
    wm.capture.next += 1;
    let id = wm.capture.next;
    let res = init.init(res, SessionData(id));
    let geo = geometry(wm, &src);
    // A test monitor drawing at its idle rate: full rate now, the first frame a moment later.
    let throttled = match &src {
        Src::Output(n) => crate::vout::throttled(wm, n),
        _ => false,
    };
    let hold = throttled.then(|| wm.start.elapsed() + HOLD);
    wm.capture.sessions.push(Session {
        id,
        res: res.clone(),
        src,
        cursor,
        size: geo.as_ref().map_or((0, 0), |g| g.1),
        damage: None,
        fs_bg: Id::new(),
        stopped: geo.is_none(),
        hold,
    });
    if geo.is_none() {
        res.stopped();
        return;
    }
    let i = wm.capture.sessions.len() - 1;
    send_constraints(wm, i);
    if let Src::Output(n) = &wm.capture.sessions[i].src {
        let n = n.clone();
        crate::vout::woken(wm, &n);
    }
    if throttled {
        let _ = wm.handle.insert_source(smithay::reexports::calloop::timer::Timer::from_duration(HOLD), |_, _, wm: &mut Wm| {
            check_soon(wm);
            smithay::reexports::calloop::timer::TimeoutAction::Drop
        });
    }
}

impl Dispatch<ExtImageCopyCaptureManagerV1, ()> for Wm {
    fn request(
        wm: &mut Wm,
        _: &Client,
        _: &ExtImageCopyCaptureManagerV1,
        request: mgr_v1::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Wm>,
    ) {
        match request {
            mgr_v1::Request::CreateSession { session, source, options } => {
                let src = source.data::<Src>().cloned().unwrap_or(Src::Gone);
                let cursor = options.into_result().is_ok_and(|o| o.contains(mgr_v1::Options::PaintCursors));
                new_session(wm, src, cursor, session, init);
            }
            mgr_v1::Request::CreatePointerCursorSession { session, .. } => {
                init.init(session, ());
            }
            _ => {}
        }
    }
}

impl Dispatch<ExtImageCopyCaptureCursorSessionV1, ()> for Wm {
    fn request(
        wm: &mut Wm,
        _: &Client,
        _: &ExtImageCopyCaptureCursorSessionV1,
        request: cursor_v1::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Wm>,
    ) {
        if let cursor_v1::Request::GetCaptureSession { session } = request {
            new_session(wm, Src::Gone, false, session, init);
        }
    }
}

impl Dispatch<ExtImageCopyCaptureSessionV1, SessionData> for Wm {
    fn request(
        wm: &mut Wm,
        _: &Client,
        _: &ExtImageCopyCaptureSessionV1,
        request: session_v1::Request,
        data: &SessionData,
        _: &DisplayHandle,
        init: &mut DataInit<'_, Wm>,
    ) {
        if let session_v1::Request::CreateFrame { frame } = request {
            let f = init.init(frame, FrameData(Mutex::new(FrameState { session: data.0, ..Default::default() })));
            if wm.capture.sessions.iter().any(|s| s.id == data.0 && s.stopped) {
                fail(&f, FailureReason::Stopped);
            }
        }
    }

    fn destroyed(wm: &mut Wm, _: ClientId, _: &ExtImageCopyCaptureSessionV1, data: &SessionData) {
        wm.capture.sessions.retain(|s| s.id != data.0);
    }
}

impl Dispatch<ExtImageCopyCaptureFrameV1, FrameData> for Wm {
    fn request(
        wm: &mut Wm,
        _: &Client,
        resource: &ExtImageCopyCaptureFrameV1,
        request: frame_v1::Request,
        data: &FrameData,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Wm>,
    ) {
        match request {
            frame_v1::Request::AttachBuffer { buffer } => {
                data.0.lock().unwrap().buffer = Some(buffer);
            }
            frame_v1::Request::DamageBuffer { x, y, width, height } => {
                if x < 0 || y < 0 || width <= 0 || height <= 0 {
                    resource.post_error(frame_v1::Error::InvalidBufferDamage, "invalid buffer damage");
                }
                // luneo-wm always renders the whole frame: the client's damage needs no tracking.
            }
            frame_v1::Request::Capture => {
                let mut st = data.0.lock().unwrap();
                if st.captured {
                    resource.post_error(frame_v1::Error::AlreadyCaptured, "capture sent twice");
                    return;
                }
                if st.buffer.is_none() {
                    resource.post_error(frame_v1::Error::NoBuffer, "capture without a buffer");
                    return;
                }
                st.captured = true;
                if st.done {
                    return;
                }
                drop(st);
                wm.capture.pending.push(resource.clone());
                check_soon(wm);
            }
            _ => {}
        }
    }

    fn destroyed(wm: &mut Wm, _: ClientId, resource: &ExtImageCopyCaptureFrameV1, _: &FrameData) {
        wm.capture.pending.retain(|f| f != resource);
    }
}

/// Keeps `ExtForeignToplevelHandleV1` in the signature list of the module (sources name one).
#[allow(dead_code)]
fn _handle(_: &ExtForeignToplevelHandleV1) {}
