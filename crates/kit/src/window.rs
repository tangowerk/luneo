//! One toplevel window with its event loop: Wayland objects, frames, input, clipboard, drags.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::os::fd::{AsFd, AsRawFd, OwnedFd};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use calloop::channel::{Event as ChannelEvent, Sender, channel};
use calloop::timer::{TimeoutAction, Timer};
use calloop::{EventLoop, LoopHandle, RegistrationToken};
use luneo_render::theme::{self, FONT_FILES, Theme, ThemeName, Token};
use luneo_render::{Canvas, Kept, DRM_FORMAT_ARGB8888, ImageKey, ImagePool, NewBuffer, Present, RenderError, Renderer};
use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState, Region},
    data_device_manager::{
        DataDeviceManagerState, WritePipe,
        data_device::{DataDevice, DataDeviceHandler},
        data_offer::{DataOfferHandler, DragOffer},
        data_source::{CopyPasteSource, DataSourceHandler, DragSource},
    },
    delegate_dispatch2, delegate_registry,
    dispatch2::Dispatch2,
    dmabuf::{DmabufFeedback, DmabufHandler, DmabufState},
    output::{OutputHandler, OutputState},
    reexports::calloop_wayland_source::WaylandSource,
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    seat::{
        Capability, SeatHandler, SeatState,
        keyboard::{KeyEvent, KeyboardHandler, Keysym, Modifiers, RawModifiers},
        pointer::{PointerEvent, PointerEventKind, PointerHandler, cursor_shape::CursorShapeManager},
    },
    shell::{
        WaylandSurface,
        wlr_layer::{Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface, LayerSurfaceConfigure},
        xdg::{
            XdgShell,
            window::{Window, WindowConfigure, WindowDecorations, WindowHandler},
        },
    },
};
use wayland_client::{
    Connection, Proxy, QueueHandle,
    globals::{GlobalList, registry_queue_init},
    protocol::{
        wl_buffer, wl_data_device::WlDataDevice, wl_data_device_manager::DndAction, wl_data_source::WlDataSource, wl_keyboard, wl_output,
        wl_pointer, wl_seat, wl_shm, wl_surface,
    },
};
use wayland_protocols::wp::{
    cursor_shape::v1::client::wp_cursor_shape_device_v1::WpCursorShapeDeviceV1,
    fractional_scale::v1::client::{wp_fractional_scale_manager_v1, wp_fractional_scale_v1},
    linux_dmabuf::zv1::client::{zwp_linux_buffer_params_v1, zwp_linux_dmabuf_feedback_v1},
    linux_drm_syncobj::v1::client::{
        wp_linux_drm_syncobj_manager_v1, wp_linux_drm_syncobj_surface_v1, wp_linux_drm_syncobj_timeline_v1,
    },
    viewporter::client::{wp_viewport, wp_viewporter},
};

pub use smithay_client_toolkit::seat::keyboard;
pub use wayland_protocols::wp::cursor_shape::v1::client::wp_cursor_shape_device_v1::Shape;

use crate::images::{self, Images};

type Timeline = wp_linux_drm_syncobj_timeline_v1::WpLinuxDrmSyncobjTimelineV1;

/// Two presses this close (time, distance) are a double click.
const DOUBLE: Duration = Duration::from_millis(400);
const DOUBLE_PX: f32 = 5.0;
/// A window that drew nothing for this long gives its spare image back.
const QUIET: Duration = Duration::from_secs(3);
/// Logical pixels per wheel step.
const WHEEL_PX: f32 = 60.0;
const URI_LIST: &str = "text/uri-list";
const TEXTS: [&str; 5] = ["text/plain;charset=utf-8", "text/plain", "UTF8_STRING", "TEXT", "STRING"];
const PICTURES: [&str; 4] = ["image/png", "image/jpeg", "image/webp", "image/gif"];
/// The most read from another app.
const MAX_TEXT: u64 = 4 << 20;
const MAX_PICTURE: u64 = 64 << 20;

/// Something to do on the app's thread, sent from another one ([`Cx::sender`]).
pub type Job<A> = Box<dyn FnOnce(&mut A, &mut Cx<A>) + Send>;

/// What came in by paste or drop.
#[derive(Debug, Clone, PartialEq)]
pub enum Paste {
    Text(String),
    Files(Vec<PathBuf>),
    /// Type and file contents.
    Picture(String, Vec<u8>),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Pointer {
    Move,
    /// The pointer left the window.
    Leave,
    /// Linux button code; `clicks`: 2 for a double click, 3 for a triple one.
    Press { button: u32, clicks: u32 },
    Release { button: u32 },
    /// Wheel `steps` (down and right positive) and the same way in logical pixels.
    Scroll { steps: f32, dx: f32, dy: f32 },
}

/// An app in one window.
#[allow(unused_variables)]
pub trait App: Sized + 'static {
    /// Before a frame: the place to hand images to the renderer ([`Cx::put_image`]).
    fn prepare(&mut self, cx: &mut Cx<Self>) {}
    /// Draws the whole window (`w`×`h` logical pixels).
    fn paint(&mut self, cx: &mut Cx<Self>, c: &mut Canvas, w: f32, h: f32);
    /// Whether something in the window moves by itself: then [`App::over`] draws it, and the rest is kept.
    fn moving(&self) -> bool {
        false
    }
    /// Draws what moves over the painted window: after each whole frame, and alone when only [`Cx::animate`] asked.
    fn over(&mut self, cx: &mut Cx<Self>, c: &mut Canvas) {}
    /// A key press; `repeat`: held down.
    fn key(&mut self, cx: &mut Cx<Self>, e: &KeyEvent, repeat: bool) {}
    fn key_up(&mut self, cx: &mut Cx<Self>, e: &KeyEvent) {}
    fn pointer(&mut self, cx: &mut Cx<Self>, x: f32, y: f32, p: Pointer) {}
    /// Keyboard focus came or went.
    fn focus(&mut self, cx: &mut Cx<Self>, on: bool) {}
    /// The desktop's theme changed ([`Cx::theme`] is the new one already): what was laid out with the old one is void.
    fn themed(&mut self, cx: &mut Cx<Self>) {}
    /// The window has a new size or scale (also before the first frame).
    fn resized(&mut self, cx: &mut Cx<Self>) {}
    /// The window is to be closed; false keeps it.
    fn close(&mut self, cx: &mut Cx<Self>) -> bool {
        true
    }
    /// Size when the compositor leaves it to the app.
    fn first_size(&self, scale: f32) -> (u32, u32) {
        (1000, 700)
    }
    /// The one size the window has, laid out with `c`: such a window floats. None: any size.
    fn fixed(&mut self, cx: &mut Cx<Self>, c: &mut Canvas) -> Option<(u32, u32)> {
        None
    }
    /// A drag over the window at this place (None: it left): whether a drop is taken there.
    fn drag_over(&mut self, cx: &mut Cx<Self>, at: Option<(f32, f32)>) -> bool {
        false
    }
    fn dropped(&mut self, cx: &mut Cx<Self>, x: f32, y: f32, p: Paste) {}
    /// The clipboard's contents, asked for with [`Cx::paste`].
    fn pasted(&mut self, cx: &mut Cx<Self>, p: Paste) {}
}

pub struct Options {
    pub app_id: &'static str,
    pub title: String,
    pub min_size: Option<(u32, u32)>,
    pub theme: Theme,
    /// Scale of the first frame until the compositor says it (120ths).
    pub scale120: u32,
    /// GPU budget for images.
    pub image_budget: usize,
}

/// `--theme NAME` and `--override KEY=VALUE`, as luneod passes them to its apps.
pub struct ThemeArgs {
    name: ThemeName,
    overrides: Vec<(String, Token)>,
}

impl Default for ThemeArgs {
    fn default() -> Self {
        ThemeArgs { name: ThemeName::Ember, overrides: Vec::new() }
    }
}

impl ThemeArgs {
    /// Takes argument `a` when it is one of the two (its value from `next`); false: not one of them.
    pub fn take(&mut self, a: &str, mut next: impl FnMut() -> Option<String>) -> Result<bool, String> {
        match a {
            "--theme" => {
                let v = next().ok_or("--theme needs a value")?;
                self.name = ThemeName::parse(&v).ok_or_else(|| format!("unknown theme {v}"))?;
            }
            "--override" => {
                let v = next().ok_or("--override needs a value")?;
                let (k, t) = v.split_once('=').ok_or("--override needs KEY=VALUE")?;
                self.overrides.push((k.to_string(), Token::parse(t)));
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    pub fn theme(&self) -> Theme {
        let mut t = *theme::theme(self.name);
        for (k, v) in &self.overrides {
            if let Err(e) = theme::apply_override(&mut t, k, v) {
                eprintln!("theme: {e}");
            }
        }
        t
    }
}

/// What the app draws on.
enum Shell {
    Window(Window),
    /// Over everything on a screen ([`run_over`]).
    Over(LayerSurface),
}

impl Shell {
    fn wl_surface(&self) -> &wl_surface::WlSurface {
        match self {
            Shell::Window(w) => w.wl_surface(),
            Shell::Over(l) => l.wl_surface(),
        }
    }
}

/// The window's side of an app: what it draws on and asks the desktop for.
pub struct Cx<A: App> {
    pub theme: Theme,
    pub mods: Modifiers,
    /// Where the pointer is (None: not in the window).
    pub pointer_at: Option<(f32, f32)>,
    pub focused: bool,
    pub images: Images,
    /// Ends the app after this event.
    pub exit: bool,
    logical: (u32, u32),
    scale120: u32,
    app_id: &'static str,
    qh: QueueHandle<Win<A>>,
    handle: LoopHandle<'static, Win<A>>,
    jobs: Sender<Job<A>>,
    /// Events of luneod the app follows, until the thread for them runs.
    follows: Vec<crate::desk::Follower<A>>,
    compositor: CompositorState,
    dmabuf: DmabufState,
    syncobj: Option<wp_linux_drm_syncobj_manager_v1::WpLinuxDrmSyncobjManagerV1>,
    /// For the renderer's wl_shm path (B-134).
    shm: Option<wl_shm::WlShm>,
    feedback: Option<DmabufFeedback>,
    renderer: Option<Renderer>,
    /// Compositor device and modifiers, to make a new renderer after a lost device.
    gpu_target: (Option<u64>, Vec<u64>),
    pointer: Option<(wl_pointer::WlPointer, Option<WpCursorShapeDeviceV1>)>,
    enter_serial: u32,
    /// Of the latest press or key: copying and dragging need it.
    serial: u32,
    shape: Shape,
    /// Set before the window was there.
    early_title: std::cell::RefCell<Option<String>>,
    clicks: (u32, u32, Instant, (f32, f32)),
    window: Option<Shell>,
    viewport: Option<wp_viewport::WpViewport>,
    sync: Option<wp_linux_drm_syncobj_surface_v1::WpLinuxDrmSyncobjSurfaceV1>,
    configured: bool,
    pool: ImagePool,
    /// Timeline None: wl_shm or implicit sync; wl_buffer.release frees the image.
    buffers: HashMap<u64, (wl_buffer::WlBuffer, Option<Timeline>)>,
    frame_pending: bool,
    /// The compositor was told that nothing shows through the window.
    opaque: bool,
    /// The last commit, while the timer that frees the spare image runs.
    drawn: Option<Instant>,
    dirty: bool,
    /// The next frame of what moves is wanted, not before `pace`.
    animate: bool,
    pace: Option<Instant>,
    /// Refresh rate of the output the window is on.
    hz: f64,
    /// The last whole frame without what moves, and its size.
    kept: Option<(Kept, (u32, u32))>,
    /// No new frame until then ([`Cx::hold`]).
    held: Option<Instant>,
    image_budget: usize,
    data_mgr: Option<DataDeviceManagerState>,
    data_dev: Option<DataDevice>,
    copied: Option<(CopyPasteSource, Data)>,
    dragged: Option<(DragSource, Data)>,
    /// A drag over the window: where, and whether a drop is taken there.
    drag: Option<(f32, f32, bool)>,
}

/// What a copy or a drag out of the window hands to other apps.
#[derive(Clone)]
enum Data {
    Text(String),
    /// Files; with the type of a single picture, also offered as its bytes.
    Files(Vec<PathBuf>, Option<String>),
}

impl Data {
    fn mimes(&self) -> Vec<String> {
        match self {
            Data::Text(_) => TEXTS.iter().map(|s| s.to_string()).collect(),
            Data::Files(_, p) => std::iter::once(URI_LIST.to_string()).chain(p.clone()).collect(),
        }
    }

    fn write(self, mime: String, fd: WritePipe) {
        // Off the loop: the reader may take its time.
        let _ = std::thread::Builder::new().name("luneo-send".into()).spawn(move || {
            let data = match self {
                Data::Text(t) => t.into_bytes(),
                Data::Files(f, _) if mime == URI_LIST => uri_list(&f).into_bytes(),
                Data::Files(f, _) => f.first().and_then(|p| std::fs::read(p).ok()).unwrap_or_default(),
            };
            blocking(&fd);
            let _ = std::fs::File::from(OwnedFd::from(fd)).write_all(&data);
        });
    }
}

fn blocking(fd: &impl AsRawFd) {
    // SAFETY: fcntl on an fd we own.
    unsafe {
        let fl = libc::fcntl(fd.as_raw_fd(), libc::F_GETFL);
        libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, fl & !libc::O_NONBLOCK);
    }
}

/// `file://` lines of a `text/uri-list` as paths.
pub fn uri_files(list: &str) -> Vec<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    list.lines()
        .map(str::trim)
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| l.strip_prefix("file://"))
        .filter_map(|l| l.find('/').map(|i| &l[i..]))
        .map(|p| {
            let b = p.as_bytes();
            let mut out = Vec::with_capacity(b.len());
            let mut i = 0;
            while i < b.len() {
                let hex = (b[i] == b'%').then(|| b.get(i + 1..i + 3)).flatten();
                match hex.and_then(|h| std::str::from_utf8(h).ok()).and_then(|h| u8::from_str_radix(h, 16).ok()) {
                    Some(v) => {
                        out.push(v);
                        i += 3;
                    }
                    None => {
                        out.push(b[i]);
                        i += 1;
                    }
                }
            }
            PathBuf::from(std::ffi::OsString::from_vec(out))
        })
        .collect()
}

/// Paths as a `text/uri-list`.
pub fn uri_list(paths: &[PathBuf]) -> String {
    use std::fmt::Write;
    use std::os::unix::ffi::OsStrExt;
    let mut s = String::new();
    for p in paths {
        s.push_str("file://");
        for &b in p.as_os_str().as_bytes() {
            if b.is_ascii_alphanumeric() || b"/-._~".contains(&b) {
                s.push(b as char);
            } else {
                let _ = write!(s, "%{b:02X}");
            }
        }
        s.push_str("\r\n");
    }
    s
}

/// The type to take from an offer: files, then pictures (paste only), then text.
fn pick(mimes: &[String], pictures: bool) -> Option<String> {
    let has = |m: &&str| mimes.iter().any(|x| x == *m);
    std::iter::once(URI_LIST)
        .chain(PICTURES.into_iter().filter(|_| pictures))
        .chain(TEXTS)
        .find(|m| has(&m))
        .map(str::to_string)
}

fn to_paste(mime: &str, d: Vec<u8>) -> Paste {
    if mime.starts_with("image/") {
        return Paste::Picture(mime.into(), d);
    }
    let text = String::from_utf8_lossy(&d).into_owned();
    if mime == URI_LIST {
        let files = uri_files(&text);
        if !files.is_empty() {
            return Paste::Files(files);
        }
    }
    Paste::Text(text)
}

impl<A: App> Cx<A> {
    /// Draws a new frame as soon as the screen takes one (also from inside `paint`: an animation).
    pub fn redraw(&mut self) {
        self.dirty = true;
    }

    /// Ends the program: its window closes.
    pub fn quit(&mut self) {
        self.exit = true;
    }

    /// Draws only [`App::over`] again, on a whole fraction of the screen's refreshes (at most ~60 a second). To be
    /// asked for again in each frame.
    pub fn animate(&mut self) {
        self.animate = true;
    }

    /// Keeps the frame on screen until [`Cx::show`], at most for `max`: what comes next is on its way, and a
    /// frame without it would only flicker.
    pub fn hold(&mut self, max: Duration) {
        self.held = Some(Instant::now() + max);
        self.after(max, |_, cx| cx.redraw());
    }

    pub fn show(&mut self) {
        self.held = None;
        self.dirty = true;
    }

    /// Logical window size.
    pub fn size(&self) -> (f32, f32) {
        (self.logical.0 as f32, self.logical.1 as f32)
    }

    pub fn scale(&self) -> f32 {
        self.scale120 as f32 / 120.0
    }

    /// Sends jobs to the app from other threads.
    pub fn sender(&self) -> Sender<Job<A>> {
        self.jobs.clone()
    }

    pub fn app_id(&self) -> &'static str {
        self.app_id
    }

    /// Hears luneod's `event` for as long as the window is open. Only while the app is made ([`run`]'s `make`).
    pub fn follow(&mut self, event: &'static str, f: fn(&mut A, &mut Cx<A>, crate::desk::News)) {
        self.follows.push((event, f));
    }

    fn listen(&mut self, themes: bool) {
        let on = std::mem::take(&mut self.follows);
        if on.is_empty() && !themes {
            return;
        }
        let tx = self.jobs.clone();
        let run = move || crate::desk::follow(&tx, &on, themes);
        if let Err(e) = std::thread::Builder::new().name("luneo-desk".into()).stack_size(256 << 10).spawn(run) {
            eprintln!("{}: thread: {e}", self.app_id);
        }
    }

    /// Runs `work` on its own thread and `done` with its result back here.
    pub fn spawn<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> T + Send + 'static,
        done: impl FnOnce(&mut A, &mut Cx<A>, T) + Send + 'static,
    ) {
        let tx = self.jobs.clone();
        let r = std::thread::Builder::new().name("luneo-work".into()).spawn(move || {
            let v = work();
            let _ = tx.send(Box::new(move |a, cx| done(a, cx, v)));
        });
        if let Err(e) = r {
            eprintln!("{}: thread: {e}", self.app_id);
        }
    }

    /// Calls `f` once after `d`.
    pub fn after(&self, d: Duration, f: impl FnOnce(&mut A, &mut Cx<A>) + 'static) -> Option<RegistrationToken> {
        let mut f = Some(f);
        self.handle
            .insert_source(Timer::from_duration(d), move |_, _, w: &mut Win<A>| {
                if let Some(f) = f.take() {
                    f(&mut w.app, &mut w.cx);
                }
                TimeoutAction::Drop
            })
            .ok()
    }

    pub fn cancel(&self, t: RegistrationToken) {
        self.handle.remove(t);
    }

    pub fn set_title(&self, title: &str) {
        match &self.window {
            Some(Shell::Window(w)) => w.set_title(title),
            // The app may know it before there is a window (its data came first).
            None => *self.early_title.borrow_mut() = Some(title.to_string()),
            _ => {}
        }
    }

    pub fn cursor(&mut self, s: Shape) {
        if s != self.shape {
            self.shape = s;
            self.apply_cursor();
        }
    }

    fn apply_cursor(&self) {
        if let Some((_, Some(d))) = &self.pointer {
            d.set_shape(self.enter_serial, self.shape);
        }
    }

    /// Premultiplied RGBA for [`Canvas::image`]; not from inside `paint`.
    pub fn put_image(&mut self, key: ImageKey, px: Vec<u8>) -> bool {
        self.renderer.as_mut().is_some_and(|r| r.put_image(key, px))
    }

    pub fn drop_image(&mut self, key: ImageKey) {
        if let Some(r) = self.renderer.as_mut() {
            r.drop_image(key);
        }
    }

    pub fn has_image(&self, key: ImageKey) -> bool {
        self.renderer.as_ref().is_some_and(|r| r.has_image(key))
    }

    pub fn copy_text(&mut self, text: impl Into<String>) {
        self.copy(Data::Text(text.into()));
    }

    /// Puts a file on the clipboard; `picture`: its type, when it is an image.
    pub fn copy_file(&mut self, path: PathBuf, picture: Option<String>) {
        self.copy(Data::Files(vec![path], picture));
    }

    fn copy(&mut self, d: Data) {
        let (Some(m), Some(dev)) = (&self.data_mgr, &self.data_dev) else { return };
        let src = m.create_copy_paste_source(&self.qh, d.mimes());
        src.set_selection(dev, self.serial);
        self.copied = Some((src, d));
    }

    /// Drags files out of the window (while a button is down).
    pub fn drag_out(&mut self, files: Vec<PathBuf>, picture: Option<String>) {
        let (Some(m), Some(dev), Some(w)) = (&self.data_mgr, &self.data_dev, &self.window) else { return };
        let d = Data::Files(files, picture);
        let src = m.create_drag_and_drop_source(&self.qh, d.mimes(), DndAction::Copy);
        src.start_drag(dev, w.wl_surface(), None, self.serial);
        self.dragged = Some((src, d));
    }

    /// Reads the clipboard; [`App::pasted`] gets it.
    pub fn paste(&mut self) {
        let Some(offer) = self.data_dev.as_ref().and_then(|d| d.data().selection_offer()) else { return };
        let Some(mime) = offer.with_mime_types(|m| pick(m, true)) else { return };
        match offer.receive(mime.clone()) {
            Ok(p) => self.read(p.into(), mime, |a, cx, d| a.pasted(cx, d)),
            Err(e) => eprintln!("{}: paste: {e}", self.app_id),
        }
    }

    fn read(&self, fd: OwnedFd, mime: String, done: impl FnOnce(&mut A, &mut Cx<A>, Paste) + Send + 'static) {
        let max = if mime.starts_with("image/") { MAX_PICTURE } else { MAX_TEXT };
        self.spawn(
            move || {
                blocking(&fd);
                let mut d = Vec::new();
                let r = std::fs::File::from(fd).take(max + 1).read_to_end(&mut d);
                (r.is_ok() && !d.is_empty() && d.len() as u64 <= max).then(|| to_paste(&mime, d))
            },
            |a, cx, d| {
                if let Some(d) = d {
                    done(a, cx, d);
                }
            },
        );
    }

    fn init_gpu(&mut self) -> Result<(), String> {
        let (dev, mods) = match self.feedback.take() {
            Some(fb) => {
                let dev = fb.main_device();
                let table = fb.format_table();
                let mut mods: Vec<u64> = fb
                    .tranches()
                    .iter()
                    .filter(|t| t.device == dev)
                    .flat_map(|t| t.formats.iter())
                    .filter_map(|&i| table.get(i as usize))
                    .filter(|f| f.format == DRM_FORMAT_ARGB8888)
                    .map(|f| f.modifier)
                    .collect();
                mods.sort_unstable();
                mods.dedup();
                (Some(dev), mods)
            }
            None => (None, Vec::new()),
        };
        self.renderer = Some(Renderer::new(dev, &mods, FONT_FILES)?);
        self.gpu_target = (dev, mods);
        Ok(())
    }

    /// The Vulkan device is gone: drop its images and start over on a new one.
    fn gpu_lost(&mut self) {
        eprintln!("{}: GPU device lost; restarting the renderer", self.app_id);
        for (_, (b, t)) in self.buffers.drain() {
            b.destroy();
            if let Some(t) = t {
                t.destroy();
            }
        }
        // The images belong to the lost device: leave them to the process exit.
        std::mem::forget(std::mem::take(&mut self.pool));
        self.renderer = None;
        let (dev, mods) = &self.gpu_target;
        match Renderer::new(*dev, mods, FONT_FILES) {
            Ok(r) => {
                self.renderer = Some(r);
                self.images.theme_changed();
                // The new device may present the other way (dmabuf ↔ shm).
                if let Some(surface) = self.window.as_ref().map(|w| w.wl_surface().clone()) {
                    self.update_sync(&surface);
                }
                // On the next turn of the loop, not from inside `present`.
                self.handle.insert_idle(|w| w.cx.dirty = true);
            }
            Err(e) => eprintln!("{}: no renderer ({e}); the window stays as it is", self.app_id),
        }
    }

    /// Explicit sync only on the dmabuf path: shm buffers carry no syncobj points (they come
    /// back by wl_buffer.release), and a syncobj surface with a shm buffer is a protocol error.
    fn update_sync(&mut self, surface: &wl_surface::WlSurface) {
        let dmabuf = self.renderer.as_ref().is_some_and(|r| r.path().present == Present::Dmabuf);
        match (dmabuf, self.sync.take()) {
            (true, None) => self.sync = self.syncobj.as_ref().map(|m| m.get_surface(surface, &self.qh, GlobalData)),
            (true, Some(sync)) => self.sync = Some(sync),
            (false, Some(sync)) => sync.destroy(),
            (false, None) => {}
        }
    }

    /// The compositor let go of a buffer; with explicit sync its timeline says so instead.
    fn released(&self, buffer: &wl_buffer::WlBuffer) {
        if let Some(r) = &self.renderer
            && let Some((&id, (_, None))) = self.buffers.iter().find(|(_, (b, _))| b == buffer)
        {
            r.buffer_released(&self.pool, id);
        }
    }

    fn pixels(&self) -> (u32, u32) {
        let s = self.scale();
        ((self.logical.0 as f32 * s).round() as u32, (self.logical.1 as f32 * s).round() as u32)
    }

    /// Starts loading the images the last frame lacked.
    fn load_missing(&mut self) {
        let Some(missing) = self.renderer.as_mut().map(|r| r.take_missing()) else { return };
        if missing.is_empty() || !self.images.request(missing.clone()) {
            return;
        }
        let (tx, rx) = channel();
        let r = self.handle.insert_source(rx, |e, _, w: &mut Win<A>| {
            if let ChannelEvent::Msg(d) = e {
                w.cx.image_done(d);
            }
        });
        match r.map_err(|e| e.to_string()).and_then(|_| self.images.start(tx)) {
            Ok(()) => {
                self.images.request(missing);
            }
            Err(e) => eprintln!("{}: images: {e}", self.app_id),
        }
    }

    fn image_done(&mut self, d: images::Done) {
        let key = d.key;
        if let Some(px) = self.images.done(d)
            && let Some(r) = self.renderer.as_mut()
        {
            r.put_image(key, px);
            r.trim_images(self.image_budget, 4);
        }
        self.dirty = true;
    }

    /// Renders the canvas and hands the frame to the compositor.
    fn present(&mut self) {
        let (w, h) = self.pixels();
        let scale = self.scale();
        let Some(r) = self.renderer.as_mut() else { return };
        let covers = r.covers(w, h);
        let frame = match r.try_render(&mut self.pool, w, h) {
            Ok(f) => f,
            Err(RenderError::Lost) => return self.gpu_lost(),
            Err(e) => {
                // Nothing submitted: try again shortly.
                eprintln!("{}: frame skipped ({e})", self.app_id);
                self.after(Duration::from_millis(100), |_, cx| cx.redraw());
                return;
            }
        };
        drop_freed(&mut self.pool, &mut self.buffers);
        let Some(win) = &self.window else { return };
        if let Some(new) = frame.new {
            let entry = match &new.buf {
                NewBuffer::Dmabuf { modifier, planes, timeline } => {
                    let Ok(params) = self.dmabuf.create_params(&self.qh) else { return };
                    for (plane, (fd, offset, stride)) in planes.iter().enumerate() {
                        params.add(fd.as_fd(), plane as u32, *offset, *stride, *modifier);
                    }
                    let (buffer, _) = params.create_immed(
                        new.w as i32,
                        new.h as i32,
                        DRM_FORMAT_ARGB8888,
                        zwp_linux_buffer_params_v1::Flags::empty(),
                        &self.qh,
                    );
                    (buffer, self.syncobj.as_ref().map(|m| m.import_timeline(timeline.as_fd(), &self.qh, GlobalData)))
                }
                NewBuffer::Shm { fd, stride, size } => {
                    let Some(shm) = &self.shm else { return };
                    let pool = shm.create_pool(fd.as_fd(), *size as i32, &self.qh, GlobalData);
                    let fmt = wl_shm::Format::Argb8888;
                    let buffer = pool.create_buffer(0, new.w as i32, new.h as i32, *stride as i32, fmt, &self.qh, ShmRelease);
                    pool.destroy();
                    (buffer, None)
                }
            };
            self.buffers.insert(frame.id, entry);
        }
        let Some((buffer, timeline)) = self.buffers.get(&frame.id) else { return };
        let surface = win.wl_surface();
        match &self.viewport {
            Some(v) => v.set_destination(self.logical.0 as i32, self.logical.1 as i32),
            None => surface.set_buffer_scale(scale.ceil() as i32),
        }
        match (&self.sync, timeline) {
            (Some(sync), Some(timeline)) => {
                sync.set_acquire_point(timeline, (frame.acquire >> 32) as u32, frame.acquire as u32);
                sync.set_release_point(timeline, (frame.release >> 32) as u32, frame.release as u32);
            }
            // wl_shm, or a compositor without drm-syncobj (nested ones): drawn before the commit.
            (None, None) => {
                r.wait_drawn(&self.pool, frame.id, frame.acquire, Duration::from_millis(200));
            }
            _ => return,
        }
        // Nothing shows through a filled window: the compositor may skip what lies under it.
        if covers != self.opaque {
            if !covers {
                surface.set_opaque_region(None);
                self.opaque = false;
            } else if let Ok(region) = Region::new(&self.compositor) {
                region.add(0, 0, i32::MAX / 2, i32::MAX / 2);
                surface.set_opaque_region(Some(region.wl_region()));
                self.opaque = true;
            }
        }
        surface.attach(Some(buffer), 0, 0);
        surface.damage_buffer(0, 0, w as i32, h as i32);
        surface.frame(&self.qh, smithay_client_toolkit::compositor::FrameCallbackData(surface.clone()));
        surface.commit();
        self.frame_pending = true;
        if self.drawn.replace(Instant::now()).is_none() {
            self.trim_later();
        }
    }

    /// Frees the spare image once the window stood still for [`QUIET`].
    fn trim_later(&mut self) {
        let ok = self.handle.insert_source(Timer::from_duration(QUIET), |_, _, w: &mut Win<A>| {
            let cx = &mut w.cx;
            let still = cx.drawn.map_or(QUIET, |t| t.elapsed());
            if still < QUIET {
                return TimeoutAction::ToDuration(QUIET - still);
            }
            cx.drawn = None;
            if let Some(r) = cx.renderer.as_mut() {
                r.trim(&mut cx.pool);
                drop_freed(&mut cx.pool, &mut cx.buffers);
            }
            TimeoutAction::Drop
        });
        if ok.is_err() {
            self.drawn = None;
        }
    }
}

/// Destroys the buffers of the images `pool` gave up.
fn drop_freed(pool: &mut ImagePool, buffers: &mut HashMap<u64, (wl_buffer::WlBuffer, Option<Timeline>)>) {
    for id in pool.take_freed() {
        if let Some((b, t)) = buffers.remove(&id) {
            b.destroy();
            if let Some(t) = t {
                t.destroy();
            }
        }
    }
}

/// The Wayland state: the app and its window.
pub struct Win<A: App> {
    app: A,
    cx: Cx<A>,
    registry_state: RegistryState,
    output_state: OutputState,
    seat_state: SeatState,
    cursor_mgr: Option<CursorShapeManager>,
    frac_mgr: Option<wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
}

impl<A: App> Win<A> {
    fn paint(&mut self) {
        let whole = std::mem::take(&mut self.cx.dirty);
        self.cx.animate = false;
        self.cx.pace = None;
        if !whole && self.paint_over() {
            return;
        }
        self.app.prepare(&mut self.cx);
        // The canvas borrows the renderer, the app gets both.
        let Some(mut r) = self.cx.renderer.take() else { return };
        let (w, h) = self.cx.size();
        r.set_square(self.cx.theme.radius == 0.0);
        let mut c = r.canvas(self.cx.scale());
        self.app.paint(&mut self.cx, &mut c, w, h);
        self.cx.kept = None;
        if self.app.moving() {
            c.unclip();
            self.cx.kept = Some((c.keep(c.mark()), self.cx.logical));
            self.app.over(&mut self.cx, &mut c);
        }
        drop(c);
        self.cx.renderer = Some(r);
    }

    /// What the app says of its size.
    fn fixed(&mut self) -> Option<(u32, u32)> {
        let mut r = self.cx.renderer.take()?;
        let scale = self.cx.scale();
        let size = self.app.fixed(&mut self.cx, &mut r.canvas(scale));
        self.cx.renderer = Some(r);
        size
    }

    /// Draws what moves over the kept frame. False: that doesn't fit any more.
    fn paint_over(&mut self) -> bool {
        let Some((kept, size)) = self.cx.kept.take() else { return false };
        if size != self.cx.logical || !self.app.moving() {
            return false;
        }
        let Some(mut r) = self.cx.renderer.take() else { return false };
        let drawn = match r.canvas_from(&kept, &[], self.cx.scale()) {
            Some(mut c) => {
                self.app.over(&mut self.cx, &mut c);
                true
            }
            None => false,
        };
        self.cx.renderer = Some(r);
        self.cx.kept = drawn.then_some((kept, size));
        drawn
    }

    /// Draws the frame that is due, if the screen takes one.
    fn flush(&mut self) {
        let still = !self.cx.animate || self.cx.pace.is_some_and(|t| Instant::now() < t);
        if (!self.cx.dirty && still) || self.cx.frame_pending || !self.cx.configured || self.cx.renderer.is_none() || self.cx.exit {
            return;
        }
        if self.cx.held.is_some_and(|t| Instant::now() < t) {
            return;
        }
        self.cx.held = None;
        self.paint();
        self.cx.present();
        self.cx.load_missing();
    }

    fn on_scale(&mut self, scale120: u32) {
        if scale120 != self.cx.scale120 {
            self.cx.scale120 = scale120;
            self.app.resized(&mut self.cx);
            self.cx.dirty = true;
        }
    }

    fn pointer_event(&mut self, x: f32, y: f32, p: Pointer) {
        self.app.pointer(&mut self.cx, x, y, p);
    }
}

type Connected<A> = (Win<A>, Loop<A>, GlobalList, Option<wp_viewporter::WpViewporter>);
type Loop<A> = EventLoop<'static, Win<A>>;

fn connect<A: App>(o: &Options, make: impl FnOnce(&mut Cx<A>) -> Result<A, String>) -> Result<Connected<A>, String> {
    let conn = Connection::connect_to_env().map_err(|e| format!("no Wayland display: {e}"))?;
    let (globals, queue) = registry_queue_init::<Win<A>>(&conn).map_err(|e| e.to_string())?;
    let qh = queue.handle();
    let mut event_loop: Loop<A> = EventLoop::try_new().map_err(|e| e.to_string())?;
    let handle = event_loop.handle();
    let (jobs, rx) = channel::<Job<A>>();
    let viewporter = globals.bind(&qh, 1..=1, GlobalData).ok();
    let mut cx = Cx {
        theme: o.theme,
        mods: Modifiers::default(),
        pointer_at: None,
        focused: false,
        images: Images::default(),
        exit: false,
        logical: (0, 0),
        scale120: o.scale120,
        app_id: o.app_id,
        qh: qh.clone(),
        handle: handle.clone(),
        jobs,
        follows: Vec::new(),
        compositor: CompositorState::bind(&globals, &qh).map_err(|_| "compositor lacks wl_compositor")?,
        dmabuf: DmabufState::new(&globals, &qh),
        syncobj: globals.bind(&qh, 1..=1, GlobalData).ok(),
        shm: globals.bind(&qh, 1..=1, GlobalData).ok(),
        feedback: None,
        renderer: None,
        gpu_target: (None, Vec::new()),
        pointer: None,
        enter_serial: 0,
        serial: 0,
        shape: Shape::Default,
        early_title: Default::default(),
        clicks: (0, 0, Instant::now(), (0.0, 0.0)),
        window: None,
        viewport: None,
        sync: None,
        configured: false,
        pool: ImagePool::default(),
        buffers: HashMap::new(),
        frame_pending: false,
        opaque: false,
        drawn: None,
        dirty: true,
        animate: false,
        pace: None,
        hz: 60.0,
        kept: None,
        held: None,
        image_budget: o.image_budget,
        data_mgr: DataDeviceManagerState::bind(&globals, &qh).ok(),
        data_dev: None,
        copied: None,
        dragged: None,
        drag: None,
    };
    let app = make(&mut cx)?;
    let mut win = Win {
        app,
        registry_state: RegistryState::new(&globals),
        output_state: OutputState::new(&globals, &qh),
        seat_state: SeatState::new(&globals, &qh),
        cursor_mgr: CursorShapeManager::bind(&globals, &qh).ok(),
        frac_mgr: globals.bind(&qh, 1..=1, GlobalData).ok(),
        keyboard: None,
        cx,
    };
    WaylandSource::new(conn, queue).insert(handle.clone()).map_err(|e| e.to_string())?;
    handle
        .insert_source(rx, |e, _, w: &mut Win<A>| {
            if let ChannelEvent::Msg(job) = e {
                job(&mut w.app, &mut w.cx);
            }
        })
        .map_err(|e| e.to_string())?;
    let asked = win.cx.dmabuf.get_default_feedback(&qh).is_ok();
    let t = Instant::now();
    while asked && win.cx.feedback.is_none() && t.elapsed() < Duration::from_secs(2) {
        event_loop.dispatch(Some(Duration::from_millis(50)), &mut win).map_err(|e| e.to_string())?;
    }
    win.cx.init_gpu()?;
    Ok((win, event_loop, globals, viewporter))
}

/// Opens the window and runs until it is closed; returns the app.
pub fn run<A: App>(o: Options, make: impl FnOnce(&mut Cx<A>) -> Result<A, String>) -> Result<A, String> {
    let (app_id, title, min) = (o.app_id, o.title.clone(), o.min_size);
    open(o, make, |win, surface, globals, _| {
        let qh = win.cx.qh.clone();
        let xdg = XdgShell::bind(globals, &qh).map_err(|_| "compositor lacks xdg-shell")?;
        let w = xdg.create_window(surface, WindowDecorations::RequestServer, &qh);
        w.set_app_id(app_id);
        w.set_title(win.cx.early_title.take().unwrap_or(title));
        let fixed = win.fixed();
        w.set_min_size(fixed.or(min));
        w.set_max_size(fixed);
        w.commit();
        // The compositor leaves the size to us: then that one.
        win.cx.logical = fixed.unwrap_or_default();
        Ok(Shell::Window(w))
    })
}

/// Covers a whole screen, over fullscreen windows too, and has the keyboard until the app ends. `output`: its name, else the active one.
pub fn run_over<A: App>(o: Options, output: Option<&str>, make: impl FnOnce(&mut Cx<A>) -> Result<A, String>) -> Result<A, String> {
    let app_id = o.app_id;
    open(o, make, |win, surface, globals, event_loop| {
        let qh = win.cx.qh.clone();
        let shell = LayerShell::bind(globals, &qh).map_err(|_| "compositor lacks wlr-layer-shell")?;
        let find = |win: &Win<A>| win.output_state.outputs().find(|w| win.output_state.info(w).is_some_and(|i| i.name.as_deref() == output));
        let t = Instant::now();
        while output.is_some() && find(win).is_none() && t.elapsed() < Duration::from_secs(1) {
            event_loop.dispatch(Some(Duration::from_millis(20)), win).map_err(|e| e.to_string())?;
        }
        let on = output.and_then(|_| find(win));
        if output.is_some() && on.is_none() {
            return Err("this screen isn't there".into());
        }
        let l = shell.create_layer_surface(&qh, surface, Layer::Overlay, Some(app_id), on.as_ref());
        l.set_anchor(Anchor::all());
        l.set_exclusive_zone(-1);
        l.set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
        l.commit();
        Ok(Shell::Over(l))
    })
}

fn open<A: App>(
    o: Options,
    make: impl FnOnce(&mut Cx<A>) -> Result<A, String>,
    shell: impl FnOnce(&mut Win<A>, wl_surface::WlSurface, &GlobalList, &mut Loop<A>) -> Result<Shell, String>,
) -> Result<A, String> {
    let (mut win, mut event_loop, globals, viewporter) = connect(&o, make)?;
    let qh = win.cx.qh.clone();
    let surface = win.cx.compositor.create_surface(&qh);
    let _frac = win.frac_mgr.as_ref().map(|m| m.get_fractional_scale(&surface, &qh, GlobalData));
    win.cx.viewport = viewporter.as_ref().map(|v| v.get_viewport(&surface, &qh, GlobalData));
    win.cx.update_sync(&surface);
    let shell = shell(&mut win, surface, &globals, &mut event_loop)?;
    win.cx.window = Some(shell);
    win.cx.listen(true);
    while !win.cx.exit {
        event_loop.dispatch(None, &mut win).map_err(|e| e.to_string())?;
        win.flush();
    }
    Ok(win.app)
}

/// One frame without a window (`w`×`h` logical, RGBA of its physical size), for checks: `ready`
/// tells when the app has what it needs; its images are loaded then too.
pub fn snapshot<A: App>(
    o: Options,
    size: (u32, u32),
    make: impl FnOnce(&mut Cx<A>) -> Result<A, String>,
    ready: impl Fn(&A) -> bool,
) -> Result<(A, u32, u32, Vec<u8>), String> {
    let (mut win, mut event_loop, _, _) = connect(&o, make)?;
    win.cx.logical = size;
    win.app.resized(&mut win.cx);
    win.cx.listen(false);
    let t = Instant::now();
    // Two quiet frames in a row: the first may lay out what the second draws.
    let mut quiet = 0;
    while quiet < 2 && t.elapsed() < Duration::from_secs(20) {
        event_loop.dispatch(Some(Duration::from_millis(10)), &mut win).map_err(|e| e.to_string())?;
        win.paint();
        win.cx.load_missing();
        quiet = if ready(&win.app) && win.cx.images.pending_count() == 0 { quiet + 1 } else { 0 };
    }
    let (w, h) = win.cx.pixels();
    let px = win.cx.renderer.as_mut().ok_or("no renderer")?.snapshot(w, h)?;
    Ok((win.app, w, h, px))
}

/// User data for the extra protocol objects.
struct GlobalData;

macro_rules! ignore_events {
    ($($t:ty),* $(,)?) => {$(
        impl<A: App> Dispatch2<$t, Win<A>> for GlobalData {
            fn event(&self, _: &mut Win<A>, _: &$t, _: <$t as Proxy>::Event, _: &Connection, _: &QueueHandle<Win<A>>) {}
        }
    )*};
}

ignore_events!(
    wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1,
    wp_viewporter::WpViewporter,
    wp_viewport::WpViewport,
    wp_linux_drm_syncobj_manager_v1::WpLinuxDrmSyncobjManagerV1,
    wp_linux_drm_syncobj_surface_v1::WpLinuxDrmSyncobjSurfaceV1,
    wp_linux_drm_syncobj_timeline_v1::WpLinuxDrmSyncobjTimelineV1,
    wl_shm::WlShm,
    wayland_client::protocol::wl_shm_pool::WlShmPool,
);

/// User data of wl_shm buffers: their release frees the image for the next frame.
struct ShmRelease;

impl<A: App> Dispatch2<wl_buffer::WlBuffer, Win<A>> for ShmRelease {
    fn event(&self, w: &mut Win<A>, buffer: &wl_buffer::WlBuffer, event: wl_buffer::Event, _: &Connection, _: &QueueHandle<Win<A>>) {
        if let wl_buffer::Event::Release = event {
            w.cx.released(buffer);
        }
    }
}

impl<A: App> Dispatch2<wp_fractional_scale_v1::WpFractionalScaleV1, Win<A>> for GlobalData {
    fn event(
        &self,
        w: &mut Win<A>,
        _: &wp_fractional_scale_v1::WpFractionalScaleV1,
        event: wp_fractional_scale_v1::Event,
        _: &Connection,
        _: &QueueHandle<Win<A>>,
    ) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event {
            w.on_scale(scale);
        }
    }
}

impl<A: App> WindowHandler for Win<A> {
    fn request_close(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &Window) {
        if self.app.close(&mut self.cx) {
            self.cx.exit = true;
        }
    }

    fn configure(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &Window, cfg: WindowConfigure, _: u32) {
        let size = match cfg.new_size {
            (Some(w), Some(h)) => (w.get(), h.get()),
            _ if self.cx.logical.0 > 0 => self.cx.logical,
            _ => {
                let (w, h) = self.app.first_size(self.cx.scale());
                // Not larger than the compositor has room for.
                cfg.suggested_bounds.map_or((w, h), |(bw, bh)| (w.min(bw.max(1)), h.min(bh.max(1))))
            }
        };
        if size != self.cx.logical || !self.cx.configured {
            self.cx.logical = size;
            self.cx.configured = true;
            self.app.resized(&mut self.cx);
        }
        self.cx.dirty = true;
    }
}

impl<A: App> LayerShellHandler for Win<A> {
    /// Its screen is gone.
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &LayerSurface) {
        self.app.close(&mut self.cx);
        self.cx.exit = true;
    }

    fn configure(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &LayerSurface, cfg: LayerSurfaceConfigure, _: u32) {
        if cfg.new_size != self.cx.logical || !self.cx.configured {
            self.cx.logical = cfg.new_size;
            self.cx.configured = true;
            self.app.resized(&mut self.cx);
        }
        self.cx.dirty = true;
    }
}

impl<A: App> KeyboardHandler for Win<A> {
    fn enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: &wl_surface::WlSurface, _: u32, _: &[u32], _: &[Keysym]) {
        self.cx.focused = true;
        self.app.focus(&mut self.cx, true);
    }
    fn leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: &wl_surface::WlSurface, _: u32) {
        self.cx.focused = false;
        self.app.focus(&mut self.cx, false);
    }
    fn press_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, serial: u32, e: KeyEvent) {
        self.cx.serial = serial;
        self.app.key(&mut self.cx, &e, false);
    }
    // Repeats come through the callback given to get_keyboard_with_repeat.
    fn repeat_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, _: KeyEvent) {}
    fn release_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, e: KeyEvent) {
        self.app.key_up(&mut self.cx, &e);
    }
    fn update_modifiers(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, m: Modifiers, _: RawModifiers, _: u32) {
        self.cx.mods = m;
    }
}

impl<A: App> PointerHandler for Win<A> {
    fn pointer_frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_pointer::WlPointer, events: &[PointerEvent]) {
        for e in events {
            let (x, y) = (e.position.0 as f32, e.position.1 as f32);
            match e.kind {
                PointerEventKind::Enter { serial } => {
                    self.cx.enter_serial = serial;
                    self.cx.pointer_at = Some((x, y));
                    self.cx.apply_cursor();
                    self.pointer_event(x, y, Pointer::Move);
                }
                PointerEventKind::Leave { .. } => {
                    self.cx.pointer_at = None;
                    self.pointer_event(x, y, Pointer::Leave);
                }
                PointerEventKind::Motion { .. } => {
                    self.cx.pointer_at = Some((x, y));
                    self.pointer_event(x, y, Pointer::Move);
                }
                PointerEventKind::Press { button, serial, .. } => {
                    self.cx.serial = serial;
                    let (b, n, t, at) = self.cx.clicks;
                    let again = b == button && t.elapsed() < DOUBLE && (x - at.0).abs() < DOUBLE_PX && (y - at.1).abs() < DOUBLE_PX;
                    let clicks = if again { n + 1 } else { 1 };
                    self.cx.clicks = (button, clicks, Instant::now(), (x, y));
                    self.pointer_event(x, y, Pointer::Press { button, clicks });
                }
                PointerEventKind::Release { button, .. } => self.pointer_event(x, y, Pointer::Release { button }),
                PointerEventKind::Axis { vertical, horizontal, .. } => {
                    // (wheel steps, logical px)
                    let way = |v120: i32, discrete: i32, abs: f64| {
                        if v120 != 0 {
                            (v120 as f32 / 120.0, v120 as f32 / 120.0 * WHEEL_PX)
                        } else if discrete != 0 {
                            (discrete as f32, discrete as f32 * WHEEL_PX)
                        } else {
                            (abs as f32 / 15.0, abs as f32)
                        }
                    };
                    let (steps, dy) = way(vertical.value120, vertical.discrete, vertical.absolute);
                    let (_, dx) = way(horizontal.value120, horizontal.discrete, horizontal.absolute);
                    if dx != 0.0 || dy != 0.0 {
                        self.pointer_event(x, y, Pointer::Scroll { steps, dx, dy });
                    }
                }
            }
        }
    }
}

impl<A: App> DataDeviceHandler for Win<A> {
    fn enter(&mut self, c: &Connection, qh: &QueueHandle<Self>, d: &WlDataDevice, x: f64, y: f64, _: &wl_surface::WlSurface) {
        self.motion(c, qh, d, x, y);
    }

    fn leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice) {
        // Also after a drop: `drop_performed` took `drag` then.
        if self.cx.drag.take().is_some() {
            self.app.drag_over(&mut self.cx, None);
            self.cx.dirty = true;
        }
    }

    fn motion(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice, x: f64, y: f64) {
        let Some(offer) = self.cx.data_dev.as_ref().and_then(|d| d.data().drag_offer()) else { return };
        let (x, y) = (x as f32, y as f32);
        let mime = offer.with_mime_types(|m| pick(m, false));
        let take = mime.is_some() && self.app.drag_over(&mut self.cx, Some((x, y)));
        // Accepted per position: the source shows whether a drop would land.
        let a = if take { DndAction::Copy } else { DndAction::empty() };
        offer.set_actions(a, a);
        offer.accept_mime_type(offer.serial, mime.filter(|_| take));
        self.cx.drag = Some((x, y, take));
        self.cx.dirty = true;
    }

    fn selection(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice) {}

    fn drop_performed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice) {
        let Some(offer) = self.cx.data_dev.as_ref().and_then(|d| d.data().drag_offer()) else { return };
        let at = self.cx.drag.take();
        self.app.drag_over(&mut self.cx, None);
        self.cx.dirty = true;
        let mime = offer.with_mime_types(|m| pick(m, false));
        let (Some((x, y, true)), Some(mime)) = (at, mime) else { return offer.destroy() };
        match offer.receive(mime.clone()) {
            Ok(p) => self.cx.read(p.into(), mime, move |a, cx, d| {
                offer.finish();
                offer.destroy();
                a.dropped(cx, x, y, d);
            }),
            Err(e) => {
                eprintln!("{}: drop: {e}", self.cx.app_id);
                offer.destroy();
            }
        }
    }
}

impl<A: App> DataOfferHandler for Win<A> {
    fn source_actions(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &mut DragOffer, _: DndAction) {}
    fn selected_action(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &mut DragOffer, _: DndAction) {}
}

impl<A: App> DataSourceHandler for Win<A> {
    fn accept_mime(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataSource, _: Option<String>) {}

    fn send_request(&mut self, _: &Connection, _: &QueueHandle<Self>, src: &WlDataSource, mime: String, fd: WritePipe) {
        let copied = self.cx.copied.as_ref().filter(|(s, _)| s.inner() == src).map(|(_, d)| d);
        let dragged = self.cx.dragged.as_ref().filter(|(s, _)| s.inner() == src).map(|(_, d)| d);
        if let Some(d) = copied.or(dragged) {
            d.clone().write(mime, fd);
        }
    }

    fn cancelled(&mut self, _: &Connection, _: &QueueHandle<Self>, src: &WlDataSource) {
        self.cx.copied.take_if(|(s, _)| s.inner() == src);
        self.cx.dragged.take_if(|(s, _)| s.inner() == src);
    }

    fn dnd_dropped(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataSource) {}

    fn dnd_finished(&mut self, _: &Connection, _: &QueueHandle<Self>, src: &WlDataSource) {
        self.cx.dragged.take_if(|(s, _)| s.inner() == src);
    }

    fn action(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataSource, _: DndAction) {}
}

impl<A: App> DmabufHandler for Win<A> {
    fn dmabuf_state(&mut self) -> &mut DmabufState {
        &mut self.cx.dmabuf
    }
    fn dmabuf_feedback(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        proxy: &zwp_linux_dmabuf_feedback_v1::ZwpLinuxDmabufFeedbackV1,
        feedback: DmabufFeedback,
    ) {
        self.cx.feedback = Some(feedback);
        proxy.destroy();
    }
    fn created(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &zwp_linux_buffer_params_v1::ZwpLinuxBufferParamsV1, _: wl_buffer::WlBuffer) {}
    fn failed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &zwp_linux_buffer_params_v1::ZwpLinuxBufferParamsV1) {
        eprintln!("{}: dmabuf import failed", self.cx.app_id);
    }
    fn released(&mut self, _: &Connection, _: &QueueHandle<Self>, buffer: &wl_buffer::WlBuffer) {
        self.cx.released(buffer);
    }
}

impl<A: App> CompositorHandler for Win<A> {
    fn scale_factor_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, factor: i32) {
        if self.frac_mgr.is_none() {
            self.on_scale(factor as u32 * 120);
        }
    }
    fn transform_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: wl_output::Transform) {}
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {
        self.cx.frame_pending = false;
        if self.cx.animate {
            // Committed now it shows at the next refresh: wait out the ones to skip, with a little margin.
            let skip = (self.cx.hz / 61.0).ceil().max(1.0);
            let wait = (skip - 1.0) / self.cx.hz - 0.002;
            if wait > 0.0 {
                let d = Duration::from_secs_f64(wait);
                self.cx.pace = Some(Instant::now() + d);
                self.cx.after(d, |_, _| {});
            }
        }
    }
    fn surface_enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, o: &wl_output::WlOutput) {
        let mode = self.output_state.info(o).and_then(|i| i.modes.into_iter().find(|m| m.current));
        self.cx.hz = mode.map(|m| m.refresh_rate as f64 / 1000.0).filter(|r| *r > 1.0).unwrap_or(60.0);
    }
    fn surface_leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
}

impl<A: App> OutputHandler for Win<A> {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

/// Whether something of the compositor's waits to be read.
fn unread(k: &wl_keyboard::WlKeyboard) -> bool {
    use std::os::fd::AsRawFd;
    let Some(b) = k.backend().upgrade() else { return false };
    let mut p = libc::pollfd { fd: b.poll_fd().as_raw_fd(), events: libc::POLLIN, revents: 0 };
    // SAFETY: one valid pollfd, zero timeout.
    unsafe { libc::poll(&mut p, 1, 0) > 0 && p.revents & libc::POLLIN != 0 }
}

impl<A: App> SeatHandler for Win<A> {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat_state
    }
    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
    fn new_capability(&mut self, _: &Connection, qh: &QueueHandle<Self>, seat: wl_seat::WlSeat, cap: Capability) {
        if self.cx.data_dev.is_none() {
            self.cx.data_dev = self.cx.data_mgr.as_ref().map(|m| m.get_data_device(qh, &seat));
        }
        if cap == Capability::Keyboard && self.keyboard.is_none() {
            // After a slow frame the repeat timer fires before the key's release, which still waits unread: letters nobody
            // typed. A key really held repeats on the next tick.
            let repeat = Box::new(|w: &mut Win<A>, k: &wl_keyboard::WlKeyboard, e: KeyEvent| {
                if !unread(k) {
                    w.app.key(&mut w.cx, &e, true);
                }
            });
            match self.seat_state.get_keyboard_with_repeat(qh, &seat, None, self.cx.handle.clone(), repeat) {
                Ok(k) => self.keyboard = Some(k),
                Err(e) => eprintln!("{}: keyboard: {e}", self.cx.app_id),
            }
        }
        if cap == Capability::Pointer
            && self.cx.pointer.is_none()
            && let Ok(p) = self.seat_state.get_pointer(qh, &seat)
        {
            let shape = self.cursor_mgr.as_ref().map(|m| m.get_shape_device(&p, qh));
            self.cx.pointer = Some((p, shape));
        }
    }
    fn remove_capability(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat, cap: Capability) {
        if cap == Capability::Keyboard
            && let Some(k) = self.keyboard.take()
        {
            k.release();
        }
        if cap == Capability::Pointer
            && let Some((p, shape)) = self.cx.pointer.take()
        {
            if let Some(s) = shape {
                s.destroy();
            }
            p.release();
        }
    }
    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl<A: App> ProvidesRegistryState for Win<A> {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    registry_handlers![OutputState, SeatState];
}

delegate_registry!(@<A: App> Win<A>);
delegate_dispatch2!(@<A: App> Win<A>);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uri_list_round_trip() {
        let p = vec![PathBuf::from("/tmp/Ein Bild ü%.png"), PathBuf::from("/a/b")];
        assert_eq!(uri_files(&uri_list(&p)), p);
        assert_eq!(uri_files("# x\r\nfile://host/a%20b\r\nhttps://x/y\r\n"), [PathBuf::from("/a b")]);
    }

    #[test]
    fn files_before_pictures_before_text() {
        let m = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(pick(&m(&["text/plain", "image/png", URI_LIST]), true).as_deref(), Some(URI_LIST));
        assert_eq!(pick(&m(&["text/plain", "image/png"]), true).as_deref(), Some("image/png"));
        assert_eq!(pick(&m(&["text/plain", "image/png"]), false).as_deref(), Some("text/plain"));
        assert_eq!(pick(&m(&["x/y"]), true), None);
    }
}
