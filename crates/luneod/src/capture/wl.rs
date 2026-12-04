//! Screen capture over ext-image-copy-capture-v1 into shared memory (M8e).
//!
//! One-shot grabs: source (output, or a toplevel by Hyprland's `stableId`) → session → wait for
//! the buffer constraints → one frame into a memfd → RGBA pixels. Toplevels come from
//! ext-foreign-toplevel-list, bound only for the time of a window grab: Hyprland sends every
//! title change to its listeners, which would wake luneod all the time.

use std::collections::HashMap;
use std::fs::File;
use std::os::fd::{AsFd, FromRawFd};

use smithay_client_toolkit::dispatch2::Dispatch2;
use wayland_client::{
    Connection, Proxy, QueueHandle,
    protocol::{wl_buffer, wl_callback, wl_shm, wl_shm_pool},
};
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

use crate::app::{App, GlobalData};

/// What to grab.
#[derive(Clone, Debug, PartialEq)]
pub enum Source {
    /// Output by name.
    Output(String),
    /// Toplevel by Hyprland's `stableId` (= ext-foreign-toplevel identifier).
    Window(String),
}

/// A grabbed image: straight RGBA, opaque, `w`×`h` physical pixels.
pub struct Shot {
    pub w: u32,
    pub h: u32,
    pub px: Vec<u8>,
}

impl std::fmt::Debug for Shot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Shot({}x{})", self.w, self.h)
    }
}

pub type Done = Box<dyn FnOnce(&mut App, Result<Shot, String>)>;
/// Called with every frame of a stream (an error ends it).
pub type Each = Box<dyn FnMut(&mut App, Result<Shot, String>)>;

/// Shortest time between two frames of a stream.
const STREAM_GAP: std::time::Duration = std::time::Duration::from_millis(200);

/// Globals and running grabs.
#[derive(Default)]
pub struct Wl {
    shm: Option<wl_shm::WlShm>,
    copy: Option<ExtImageCopyCaptureManagerV1>,
    outputs: Option<ExtOutputImageCaptureSourceManagerV1>,
    toplevels: Option<ExtForeignToplevelImageCaptureSourceManagerV1>,
    /// Bound while window grabs wait for it.
    list: Option<ExtForeignToplevelListV1>,
    /// Toplevel handles of the bound list by identifier.
    handles: HashMap<String, ExtForeignToplevelHandleV1>,
    /// Window grabs waiting for the list's initial burst.
    waiting: Vec<(u64, String)>,
    jobs: HashMap<u64, Job>,
    next: u64,
}

struct Job {
    done: Option<Done>,
    /// Stream: a new frame after each one (the compositor sends it once the source changed).
    each: Option<Each>,
    gap: Option<calloop::RegistrationToken>,
    source: ExtImageCaptureSourceV1,
    session: Option<ExtImageCopyCaptureSessionV1>,
    frame: Option<ExtImageCopyCaptureFrameV1>,
    size: Option<(u32, u32)>,
    formats: Vec<wl_shm::Format>,
    /// The buffer and the size it was made for (the session's size may change later).
    buf: Option<(File, wl_buffer::WlBuffer, wl_shm::Format, (u32, u32))>,
    /// Frames retried after the source changed size.
    retries: u8,
}

impl Drop for Job {
    fn drop(&mut self) {
        if let Some(f) = self.frame.take() {
            f.destroy();
        }
        if let Some(s) = self.session.take() {
            s.destroy();
        }
        self.source.destroy();
        if let Some((_, b, _, _)) = self.buf.take() {
            b.destroy();
        }
    }
}

/// User data of a session / frame: the job id.
pub struct JobData(u64);
/// User data of the toplevel list's sync callback.
pub struct ListSync;
/// User data of a toplevel handle: its identifier once known.
#[derive(Default)]
pub struct HandleData(std::sync::Mutex<Option<String>>);

impl Wl {
    pub fn new(
        shm: Option<wl_shm::WlShm>,
        copy: Option<ExtImageCopyCaptureManagerV1>,
        outputs: Option<ExtOutputImageCaptureSourceManagerV1>,
        toplevels: Option<ExtForeignToplevelImageCaptureSourceManagerV1>,
    ) -> Wl {
        Wl { shm, copy, outputs, toplevels, ..Default::default() }
    }

    pub fn available(&self) -> bool {
        self.shm.is_some() && self.copy.is_some() && self.outputs.is_some()
    }

    pub fn busy(&self) -> bool {
        !self.jobs.is_empty() || !self.waiting.is_empty()
    }
}

/// Grabs `source`; `done` runs on the loop with the pixels or an error.
pub fn grab(app: &mut App, source: Source, cursor: bool, done: Done) {
    if !app.cap.wl.available() {
        return done(app, Err("the compositor offers no ext-image-copy-capture".into()));
    }
    let qh = app.qh();
    let w = &mut app.cap.wl;
    w.next += 1;
    let id = w.next;
    match source {
        Source::Output(name) => {
            let Some(out) = app.output_by_name(&name) else {
                return done(app, Err(format!("no output {name}")));
            };
            let w = &mut app.cap.wl;
            let src = w.outputs.as_ref().expect("checked").create_source(&out, &qh, GlobalData);
            w.jobs.insert(id, Job::new(src, done));
            start(app, id, cursor);
        }
        Source::Window(stable) => {
            if w.toplevels.is_none() {
                return done(app, Err("the compositor can't capture single windows".into()));
            }
            // The source is made once the list has named its toplevels.
            w.waiting.push((id, stable));
            PENDING.with(|p| p.borrow_mut().insert(id, (done, cursor)));
            if w.list.is_none() {
                match app.bind_toplevel_list() {
                    Some(list) => {
                        app.cap.wl.list = Some(list);
                        app.sync_display(ListSync);
                    }
                    None => fail_waiting(app, "the compositor lists no toplevels"),
                }
            }
        }
    }
}

thread_local! {
    /// Window grabs waiting for the toplevel list (their callback and cursor flag).
    static PENDING: std::cell::RefCell<HashMap<u64, (Done, bool)>> = Default::default();
}

impl Job {
    fn new(source: ExtImageCaptureSourceV1, done: Done) -> Job {
        Job { done: Some(done), each: None, gap: None, source, session: None, frame: None, size: None, formats: Vec::new(), buf: None, retries: 0 }
    }
}

/// Streams an output: `each` gets a frame now and then one whenever the output changed, at
/// most every [`STREAM_GAP`] (nothing while it is still). Returns the stream's id.
pub fn stream(app: &mut App, output: &str, cursor: bool, each: Each) -> Result<u64, String> {
    if !app.cap.wl.available() {
        return Err("the compositor offers no ext-image-copy-capture".into());
    }
    let Some(out) = app.output_by_name(output) else { return Err(format!("no output {output}")) };
    let qh = app.qh();
    let w = &mut app.cap.wl;
    w.next += 1;
    let id = w.next;
    let src = w.outputs.as_ref().expect("checked").create_source(&out, &qh, GlobalData);
    let mut job = Job::new(src, Box::new(|_, _| {}));
    job.done = None;
    job.each = Some(each);
    w.jobs.insert(id, job);
    start(app, id, cursor);
    Ok(id)
}

/// Ends a stream (its callback isn't called again).
pub fn stop_stream(app: &mut App, id: u64) {
    if let Some(mut job) = app.cap.wl.jobs.remove(&id)
        && let Some(t) = job.gap.take()
    {
        app.handle().remove(t);
    }
}

/// A stream's frame is ready: hand it over, then ask for the next one after a gap.
fn stream_ready(app: &mut App, id: u64) {
    let Some(job) = app.cap.wl.jobs.get_mut(&id) else { return };
    let Some((file, _, fmt, (w, h))) = job.buf.as_ref() else {
        return finish(app, id, Err("frame without buffer".into()));
    };
    let (w, h) = (*w, *h);
    let r = read_rgba(file, w, h, *fmt).map(|px| Shot { w, h, px });
    if let Some(f) = job.frame.take() {
        f.destroy();
    }
    let Some(mut each) = job.each.take() else { return };
    each(app, r);
    let Some(job) = app.cap.wl.jobs.get_mut(&id) else { return };
    job.each = Some(each);
    let t = app.handle().insert_source(calloop::timer::Timer::from_duration(STREAM_GAP), move |_, _, app: &mut App| {
        if let Some(j) = app.cap.wl.jobs.get_mut(&id) {
            j.gap = None;
            constraints_done(app, id);
        }
        calloop::timer::TimeoutAction::Drop
    });
    match t {
        Ok(t) => {
            if let Some(j) = app.cap.wl.jobs.get_mut(&id) {
                j.gap = Some(t);
            }
        }
        Err(e) => finish(app, id, Err(format!("stream timer: {e}"))),
    }
}

fn start(app: &mut App, id: u64, cursor: bool) {
    let qh = app.qh();
    let w = &mut app.cap.wl;
    let Some(job) = w.jobs.get_mut(&id) else { return };
    let opts = if cursor {
        ext_image_copy_capture_manager_v1::Options::PaintCursors
    } else {
        ext_image_copy_capture_manager_v1::Options::empty()
    };
    job.session = Some(w.copy.as_ref().expect("checked").create_session(&job.source, opts, &qh, JobData(id)));
}

fn finish(app: &mut App, id: u64, r: Result<Shot, String>) {
    let Some(mut job) = app.cap.wl.jobs.remove(&id) else { return };
    let done = job.done.take();
    let each = job.each.take();
    if let Some(t) = job.gap.take() {
        app.handle().remove(t);
    }
    drop(job);
    if let Some(d) = done {
        d(app, r);
    } else if let Some(mut e) = each {
        e(app, r.and(Err("the stream ended".into())));
    }
}

fn fail_waiting(app: &mut App, why: &str) {
    let ids: Vec<u64> = app.cap.wl.waiting.drain(..).map(|(id, _)| id).collect();
    for id in ids {
        if let Some((d, _)) = PENDING.with(|p| p.borrow_mut().remove(&id)) {
            d(app, Err(why.into()));
        }
    }
    drop_list(app);
}

fn drop_list(app: &mut App) {
    let w = &mut app.cap.wl;
    for (_, h) in w.handles.drain() {
        h.destroy();
    }
    if let Some(l) = w.list.take() {
        l.stop();
    }
}

/// The toplevel list has sent its initial toplevels: start the waiting window grabs.
fn list_ready(app: &mut App) {
    let qh = app.qh();
    let waiting: Vec<(u64, String)> = app.cap.wl.waiting.drain(..).collect();
    for (id, stable) in waiting {
        let Some((done, cursor)) = PENDING.with(|p| p.borrow_mut().remove(&id)) else { continue };
        let w = &mut app.cap.wl;
        let Some(h) = w.handles.get(&stable) else {
            done(app, Err(format!("no window {stable}")));
            continue;
        };
        let src = w.toplevels.as_ref().expect("checked").create_source(h, &qh, GlobalData);
        w.jobs.insert(id, Job::new(src, done));
        start(app, id, cursor);
    }
    drop_list(app);
}

/// Session constraints are complete: allocate the buffer and capture one frame.
fn constraints_done(app: &mut App, id: u64) {
    let qh = app.qh();
    let w = &mut app.cap.wl;
    let Some(job) = w.jobs.get_mut(&id) else { return };
    let Some((bw, bh)) = job.size.filter(|s| s.0 > 0 && s.1 > 0) else {
        return finish(app, id, Err("capture without a buffer size".into()));
    };
    let fmt = [wl_shm::Format::Xrgb8888, wl_shm::Format::Argb8888, wl_shm::Format::Xbgr8888, wl_shm::Format::Abgr8888]
        .into_iter()
        .find(|f| job.formats.contains(f));
    let Some(fmt) = fmt else {
        return finish(app, id, Err("no 32-bit shm format offered".into()));
    };
    if job.buf.is_none() {
        let len = bw as usize * bh as usize * 4;
        let file = match memfd(len) {
            Ok(f) => f,
            Err(e) => return finish(app, id, Err(e)),
        };
        let pool = w.shm.as_ref().expect("checked").create_pool(file.as_fd(), len as i32, &qh, GlobalData);
        let buf = pool.create_buffer(0, bw as i32, bh as i32, bw as i32 * 4, fmt, &qh, GlobalData);
        pool.destroy();
        job.buf = Some((file, buf, fmt, (bw, bh)));
    }
    if job.frame.is_none() {
        let session = job.session.as_ref().expect("session");
        let frame = session.create_frame(&qh, JobData(id));
        frame.attach_buffer(&job.buf.as_ref().expect("buf").1);
        frame.damage_buffer(0, 0, bw as i32, bh as i32);
        frame.capture();
        job.frame = Some(frame);
    }
}

fn ready(app: &mut App, id: u64) {
    let Some(job) = app.cap.wl.jobs.get(&id) else { return };
    if job.each.is_some() {
        return stream_ready(app, id);
    }
    // The buffer's own size: the session may announce a new one (window resized) before the
    // frame is ready, and reading past the memfd's end would be SIGBUS.
    let Some((file, _, fmt, (w, h))) = job.buf.as_ref() else {
        return finish(app, id, Err("frame without buffer".into()));
    };
    let (w, h) = (*w, *h);
    let r = read_rgba(file, w, h, *fmt).map(|px| Shot { w, h, px });
    finish(app, id, r);
}

/// The frame failed: after a size change (window still opening or resizing) a new buffer
/// is made for the new size and the frame is taken again.
fn frame_failed(app: &mut App, id: u64, reason: wayland_client::WEnum<ext_image_copy_capture_frame_v1::FailureReason>) {
    use ext_image_copy_capture_frame_v1::FailureReason as R;
    let retry = matches!(reason, wayland_client::WEnum::Value(R::BufferConstraints))
        && app.cap.wl.jobs.get(&id).is_some_and(|j| j.retries < 5 && j.session.is_some());
    if !retry {
        return finish(app, id, Err(format!("capture failed ({reason:?})")));
    }
    if let Some(j) = app.cap.wl.jobs.get_mut(&id) {
        j.retries += 1;
        if let Some(f) = j.frame.take() {
            f.destroy();
        }
        if let Some((_, b, _, _)) = j.buf.take() {
            b.destroy();
        }
    }
    constraints_done(app, id);
}

fn memfd(len: usize) -> Result<File, String> {
    // SAFETY: plain syscall with a static name.
    let fd = unsafe { libc::memfd_create(c"luneo-capture".as_ptr(), libc::MFD_CLOEXEC) };
    if fd < 0 {
        return Err(format!("memfd: {}", std::io::Error::last_os_error()));
    }
    // SAFETY: fd was just created and is owned here.
    let f = unsafe { File::from_raw_fd(fd) };
    f.set_len(len as u64).map_err(|e| format!("memfd: {e}"))?;
    Ok(f)
}

/// Reads the shm buffer into straight RGBA (alpha forced opaque).
fn read_rgba(file: &File, w: u32, h: u32, fmt: wl_shm::Format) -> Result<Vec<u8>, String> {
    use std::os::fd::AsRawFd;
    let len = w as usize * h as usize * 4;
    // SAFETY: maps the memfd we sized to `len`, read only, unmapped below.
    let p = unsafe { libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ, libc::MAP_SHARED, file.as_raw_fd(), 0) };
    if p == libc::MAP_FAILED {
        return Err(format!("mmap: {}", std::io::Error::last_os_error()));
    }
    // SAFETY: `p` maps `len` readable bytes until munmap.
    let src = unsafe { std::slice::from_raw_parts(p as *const u8, len) };
    let mut px = vec![0u8; len];
    let bgr = matches!(fmt, wl_shm::Format::Xrgb8888 | wl_shm::Format::Argb8888);
    for (d, s) in px.chunks_exact_mut(4).zip(src.chunks_exact(4)) {
        if bgr {
            d.copy_from_slice(&[s[2], s[1], s[0], 255]);
        } else {
            d.copy_from_slice(&[s[0], s[1], s[2], 255]);
        }
    }
    // SAFETY: unmaps exactly what was mapped above.
    unsafe { libc::munmap(p, len) };
    Ok(px)
}

// ---------------------------------------------------------------------------------------------
// Dispatch

macro_rules! ignore {
    ($($t:ty),* $(,)?) => {$(
        impl Dispatch2<$t, App> for GlobalData {
            fn event(&self, _: &mut App, _: &$t, _: <$t as Proxy>::Event, _: &Connection, _: &QueueHandle<App>) {}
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

impl Dispatch2<ExtImageCopyCaptureSessionV1, App> for JobData {
    fn event(&self, app: &mut App, _: &ExtImageCopyCaptureSessionV1, ev: ext_image_copy_capture_session_v1::Event, _: &Connection, _: &QueueHandle<App>) {
        let id = self.0;
        use ext_image_copy_capture_session_v1::Event as E;
        match ev {
            E::BufferSize { width, height } => {
                if let Some(j) = app.cap.wl.jobs.get_mut(&id) {
                    j.size = Some((width, height));
                }
            }
            E::ShmFormat { format } => {
                if let (Some(j), wayland_client::WEnum::Value(f)) = (app.cap.wl.jobs.get_mut(&id), format) {
                    j.formats.push(f);
                }
            }
            E::Done => constraints_done(app, id),
            E::Stopped => finish(app, id, Err("the capture source went away".into())),
            _ => {}
        }
    }
}

impl Dispatch2<ExtImageCopyCaptureFrameV1, App> for JobData {
    fn event(&self, app: &mut App, _: &ExtImageCopyCaptureFrameV1, ev: ext_image_copy_capture_frame_v1::Event, _: &Connection, _: &QueueHandle<App>) {
        use ext_image_copy_capture_frame_v1::Event as E;
        match ev {
            E::Ready => ready(app, self.0),
            E::Failed { reason } => frame_failed(app, self.0, reason),
            _ => {}
        }
    }
}

impl Dispatch2<ExtForeignToplevelListV1, App> for GlobalData {
    fn event(&self, _: &mut App, list: &ExtForeignToplevelListV1, ev: ext_foreign_toplevel_list_v1::Event, _: &Connection, _: &QueueHandle<App>) {
        if let ext_foreign_toplevel_list_v1::Event::Finished = ev {
            list.destroy();
        }
    }

    fn event_created_child(opcode: u16, qh: &QueueHandle<App>) -> std::sync::Arc<dyn wayland_client::backend::ObjectData> {
        assert_eq!(opcode, ext_foreign_toplevel_list_v1::EVT_TOPLEVEL_OPCODE, "unexpected child of the toplevel list");
        qh.make_data::<ExtForeignToplevelHandleV1, _>(HandleData::default())
    }
}

impl Dispatch2<ExtForeignToplevelHandleV1, App> for HandleData {
    fn event(&self, app: &mut App, h: &ExtForeignToplevelHandleV1, ev: ext_foreign_toplevel_handle_v1::Event, _: &Connection, _: &QueueHandle<App>) {
        match ev {
            ext_foreign_toplevel_handle_v1::Event::Identifier { identifier } => {
                *self.0.lock().expect("handle id") = Some(identifier.clone());
                if app.cap.wl.list.is_some() {
                    app.cap.wl.handles.insert(identifier, h.clone());
                } else {
                    h.destroy();
                }
            }
            ext_foreign_toplevel_handle_v1::Event::Closed => {
                if let Some(id) = self.0.lock().expect("handle id").take() {
                    app.cap.wl.handles.remove(&id);
                }
                h.destroy();
            }
            _ => {}
        }
    }
}

impl Dispatch2<wl_callback::WlCallback, App> for ListSync {
    fn event(&self, app: &mut App, _: &wl_callback::WlCallback, ev: wl_callback::Event, _: &Connection, _: &QueueHandle<App>) {
        if let wl_callback::Event::Done { .. } = ev {
            list_ready(app);
        }
    }
}
