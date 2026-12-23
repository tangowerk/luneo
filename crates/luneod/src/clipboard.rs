//! Clipboard history and paste, natively on Wayland (M8b).
//!
//! ext-data-control-v1 watches the selection: each new one is read once (text, else PNG/JPEG)
//! into the history in `$XDG_STATE_HOME/luneo/clipboard/` (index.json plus one file per entry).
//! Offers marked sensitive (`x-kde-passwordManagerHint`, password managers and our own emoji
//! inserts) are skipped. Limits: [`MAX_ENTRIES`] entries and [`MAX_IMAGE_TOTAL`] bytes of
//! images, oldest first out; a copy equal to an older entry moves that entry to the top.
//!
//! Paste sets clipboard and primary selection (foot and other terminals paste the primary
//! one on Shift+Insert), then a virtual keyboard sends Shift+Insert once the palette has given
//! the keyboard back.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Mutex;
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd};
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use calloop::generic::Generic;
use calloop::timer::{TimeoutAction, Timer};
use calloop::{Interest, Mode, PostAction, RegistrationToken};
use serde::{Deserialize, Serialize};
use smithay_client_toolkit::dispatch2::Dispatch2;
use wayland_client::{Connection, Proxy, QueueHandle};
use wayland_protocols::ext::data_control::v1::client::{
    ext_data_control_device_v1::{self, ExtDataControlDeviceV1},
    ext_data_control_manager_v1::ExtDataControlManagerV1,
    ext_data_control_offer_v1::{self, ExtDataControlOfferV1},
    ext_data_control_source_v1::{self, ExtDataControlSourceV1},
};
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::{
    zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1, zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1,
};

use crate::app::App;

pub const MAX_ENTRIES: usize = 200;
pub const MAX_IMAGE_TOTAL: u64 = 50 << 20;
const MAX_TEXT: usize = 1 << 20;
const MAX_IMAGE: usize = 20 << 20;
/// A selection that takes longer to read is dropped.
const READ_TIMEOUT: Duration = Duration::from_secs(3);
/// Palette closed → keyboard focus back at the window → keys.
const PASTE_DELAY: Duration = Duration::from_millis(150);
/// Characters of a text entry kept in the index (list, search, preview).
const PREVIEW_CHARS: usize = 400;
pub const SENSITIVE: &str = "x-kde-passwordManagerHint";
const TEXT_MIMES: [&str; 5] = ["text/plain;charset=utf-8", "text/plain", "UTF8_STRING", "STRING", "TEXT"];
const IMAGE_MIMES: [&str; 2] = ["image/png", "image/jpeg"];

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Text,
    Image,
}

/// One history entry (its content lives in `<dir>/<id>.<ext>`).
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Entry {
    pub id: u64,
    pub kind: Kind,
    pub mime: String,
    pub bytes: u64,
    /// Unix seconds of the (latest) copy.
    pub time: u64,
    /// Start of the text; empty for images.
    #[serde(default)]
    pub preview: String,
    #[serde(default)]
    pub size: Option<(u32, u32)>,
    hash: u64,
}

impl Entry {
    fn ext(&self) -> &'static str {
        match (self.kind, self.mime.as_str()) {
            (Kind::Text, _) => "txt",
            (Kind::Image, "image/jpeg") => "jpg",
            (Kind::Image, _) => "png",
        }
    }
}

/// What a source of ours hands out.
enum Payload {
    Bytes(Vec<u8>),
    File(PathBuf),
}

struct SourceData {
    payload: Payload,
}

#[derive(Default)]
pub struct OfferData {
    mimes: Mutex<Vec<String>>,
}

pub struct DeviceData;

#[derive(Default)]
pub struct Clip {
    mgr: Option<ExtDataControlManagerV1>,
    vkb_mgr: Option<ExtVkbManager>,
    device: Option<ExtDataControlDeviceV1>,
    selection: Option<ExtDataControlOfferV1>,
    /// The primary selection (marked text), read only for the chat's context chip.
    primary: Option<ExtDataControlOfferV1>,
    /// Running read for the chat's context chips.
    ctx_read: Option<(RegistrationToken, RegistrationToken)>,
    sources: Vec<ExtDataControlSourceV1>,
    vkb: Option<ZwpVirtualKeyboardV1>,
    /// Running read of the selection: fd source and its timeout.
    read: Option<(RegistrationToken, RegistrationToken)>,
    /// Running read for a Ctrl+V.
    paste_read: Option<(RegistrationToken, RegistrationToken)>,
    /// Running read for an agent (`clipboard_read`).
    agent_read: Option<(RegistrationToken, RegistrationToken)>,
    entries: Option<Vec<Entry>>,
    /// Overrides the state dir (tests).
    dir: Option<PathBuf>,
    paste_timer: Option<RegistrationToken>,
    /// What the clipboard holds now (the frame's card, B-218) and since when (unix s).
    pub current: Current,
    pub current_at: u64,
    /// The window that had the keyboard when `current` was copied (0: none).
    from: u32,
    /// Running read of a file list (text/uri-list) for `current`.
    files_read: Option<(RegistrationToken, RegistrationToken)>,
}

/// The clipboard's content as the frame shows it (B-218).
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Current {
    /// Empty, or nothing luneo reads (history off, other types).
    #[default]
    None,
    /// A history entry; text with its line and character count.
    Entry { id: u64, lines: usize, chars: usize },
    /// A password manager's offer: never read.
    Secret,
    /// Files copied in a file manager.
    Files(Vec<PathBuf>),
}

pub type ExtVkbManager = ZwpVirtualKeyboardManagerV1;

fn now_s() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

pub fn default_dir() -> PathBuf {
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    base.join("luneo/clipboard")
}

fn hash(data: &[u8]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    data.hash(&mut h);
    h.finish()
}

impl Clip {
    pub fn new(mgr: Option<ExtDataControlManagerV1>, vkb_mgr: Option<ExtVkbManager>) -> Clip {
        Clip { mgr, vkb_mgr, ..Default::default() }
    }

    fn dir(&self) -> PathBuf {
        self.dir.clone().unwrap_or_else(default_dir)
    }

    pub fn path(&self, e: &Entry) -> PathBuf {
        self.dir().join(format!("{}.{}", e.id, e.ext()))
    }

    fn load(&mut self) -> &mut Vec<Entry> {
        if self.entries.is_none() {
            let v = std::fs::read(self.dir().join("index.json"))
                .ok()
                .and_then(|b| serde_json::from_slice::<Vec<Entry>>(&b).ok())
                .unwrap_or_default();
            self.entries = Some(v);
        }
        self.entries.as_mut().expect("loaded")
    }

    /// History, newest first.
    /// An entry of the loaded history (None if not loaded or gone).
    pub fn peek(&self, id: u64) -> Option<&Entry> {
        self.entries.as_ref()?.iter().find(|e| e.id == id)
    }

    pub fn entries(&mut self) -> &[Entry] {
        self.load()
    }

    fn save(&mut self) {
        let dir = self.dir();
        let Some(v) = &self.entries else { return };
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::set_permissions(&dir, std::os::unix::fs::PermissionsExt::from_mode(0o700));
        let tmp = dir.join("index.json.tmp");
        if std::fs::write(&tmp, serde_json::to_vec(v).unwrap_or_default()).is_ok() {
            let _ = std::fs::rename(&tmp, dir.join("index.json"));
        }
    }

    /// Adds a copy (or moves an equal one to the top) and prunes. Returns the entry's id.
    pub fn add(&mut self, kind: Kind, mime: &str, data: &[u8]) -> Option<u64> {
        let h = hash(data);
        let now = now_s();
        let dir = self.dir();
        let v = self.load();
        if let Some(i) = v.iter().position(|e| e.hash == h && e.kind == kind) {
            let mut e = v.remove(i);
            e.time = now;
            let id = e.id;
            v.insert(0, e);
            self.save();
            return Some(id);
        }
        let id = v.iter().map(|e| e.id).max().unwrap_or(0) + 1;
        let (preview, size) = match kind {
            Kind::Text => {
                let s = String::from_utf8_lossy(data);
                (s.chars().take(PREVIEW_CHARS).collect(), None)
            }
            Kind::Image => (String::new(), image_size(data)),
        };
        let e = Entry { id, kind, mime: mime.to_string(), bytes: data.len() as u64, time: now, preview, size, hash: h };
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::set_permissions(&dir, std::os::unix::fs::PermissionsExt::from_mode(0o700));
        let path = dir.join(format!("{}.{}", e.id, e.ext()));
        if std::fs::write(&path, data).is_err() {
            return None;
        }
        v.insert(0, e);
        self.prune();
        self.save();
        Some(id)
    }

    fn prune(&mut self) {
        let dir = self.dir();
        let v = self.entries.as_mut().expect("loaded");
        let mut drop: Vec<Entry> = Vec::new();
        while v.len() > MAX_ENTRIES {
            drop.extend(v.pop());
        }
        let mut img: u64 = v.iter().filter(|e| e.kind == Kind::Image).map(|e| e.bytes).sum();
        while img > MAX_IMAGE_TOTAL {
            let Some(i) = v.iter().rposition(|e| e.kind == Kind::Image) else { break };
            let e = v.remove(i);
            img -= e.bytes;
            drop.push(e);
        }
        for e in drop {
            let _ = std::fs::remove_file(dir.join(format!("{}.{}", e.id, e.ext())));
        }
    }

    pub fn remove(&mut self, id: u64) -> bool {
        let dir = self.dir();
        let v = self.load();
        let Some(i) = v.iter().position(|e| e.id == id) else { return false };
        let e = v.remove(i);
        let _ = std::fs::remove_file(dir.join(format!("{}.{}", e.id, e.ext())));
        self.save();
        true
    }

    pub fn clear(&mut self) -> usize {
        let n = self.load().len();
        let ids: Vec<u64> = self.load().iter().map(|e| e.id).collect();
        for id in ids {
            self.remove(id);
        }
        n
    }

    pub fn get(&mut self, id: u64) -> Option<Entry> {
        self.load().iter().find(|e| e.id == id).cloned()
    }

    /// Frees the in-memory index (it is read again on the next use).
    pub fn unload(&mut self) {
        self.entries = None;
    }
}

/// Width and height from a PNG or JPEG header.
fn image_size(data: &[u8]) -> Option<(u32, u32)> {
    if data.len() > 24 && data.starts_with(b"\x89PNG") {
        let w = u32::from_be_bytes(data[16..20].try_into().ok()?);
        let h = u32::from_be_bytes(data[20..24].try_into().ok()?);
        return Some((w, h));
    }
    // JPEG: walk the segments to a SOFn marker.
    let mut i = 2;
    while i + 9 < data.len() {
        if data[i] != 0xFF {
            return None;
        }
        let m = data[i + 1];
        let len = u16::from_be_bytes([data[i + 2], data[i + 3]]) as usize;
        if matches!(m, 0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF) {
            let h = u16::from_be_bytes([data[i + 5], data[i + 6]]) as u32;
            let w = u16::from_be_bytes([data[i + 7], data[i + 8]]) as u32;
            return Some((w, h));
        }
        i += 2 + len;
    }
    None
}

/// Which MIME type of an offer to keep, and as what. None: skip it.
fn choose(mimes: &[String]) -> Option<(Kind, String)> {
    if mimes.iter().any(|m| m == SENSITIVE) {
        return None;
    }
    if let Some(m) = TEXT_MIMES.iter().find(|t| mimes.iter().any(|m| m == *t)) {
        return Some((Kind::Text, m.to_string()));
    }
    IMAGE_MIMES.iter().find(|t| mimes.iter().any(|m| m == *t)).map(|m| (Kind::Image, m.to_string()))
}

// ---------------------------------------------------------------------------------------------
// Wayland

/// Creates the data device once the seat and the manager are there.
pub fn seat_ready(app: &mut App) {
    if app.clip.device.is_some() {
        return;
    }
    let (Some(mgr), Some(seat)) = (app.clip.mgr.as_ref(), app.seat()) else { return };
    let dev = mgr.get_data_device(seat, &app.qh(), DeviceData);
    app.clip.device = Some(dev);
}

impl Dispatch2<ExtDataControlManagerV1, App> for crate::app::GlobalData {
    fn event(&self, _: &mut App, _: &ExtDataControlManagerV1, _: <ExtDataControlManagerV1 as Proxy>::Event, _: &Connection, _: &QueueHandle<App>) {}
}

impl Dispatch2<ZwpVirtualKeyboardManagerV1, App> for crate::app::GlobalData {
    fn event(&self, _: &mut App, _: &ZwpVirtualKeyboardManagerV1, _: <ZwpVirtualKeyboardManagerV1 as Proxy>::Event, _: &Connection, _: &QueueHandle<App>) {}
}

impl Dispatch2<ZwpVirtualKeyboardV1, App> for crate::app::GlobalData {
    fn event(&self, _: &mut App, _: &ZwpVirtualKeyboardV1, _: <ZwpVirtualKeyboardV1 as Proxy>::Event, _: &Connection, _: &QueueHandle<App>) {}
}

impl Dispatch2<ExtDataControlDeviceV1, App> for DeviceData {
    fn event(&self, app: &mut App, dev: &ExtDataControlDeviceV1, event: ext_data_control_device_v1::Event, _: &Connection, _: &QueueHandle<App>) {
        match event {
            ext_data_control_device_v1::Event::Selection { id } => selection(app, id),
            ext_data_control_device_v1::Event::PrimarySelection { id } => {
                if let Some(old) = std::mem::replace(&mut app.clip.primary, id) {
                    old.destroy();
                }
            }
            ext_data_control_device_v1::Event::Finished => {
                dev.destroy();
                if app.clip.device.as_ref() == Some(dev) {
                    app.clip.device = None;
                }
            }
            _ => {}
        }
    }

    fn event_created_child(opcode: u16, qh: &QueueHandle<App>) -> std::sync::Arc<dyn wayland_client::backend::ObjectData> {
        assert_eq!(opcode, ext_data_control_device_v1::EVT_DATA_OFFER_OPCODE, "unexpected child of the data device");
        qh.make_data::<ExtDataControlOfferV1, _>(OfferData::default())
    }
}

impl Dispatch2<ExtDataControlOfferV1, App> for OfferData {
    fn event(&self, _: &mut App, _: &ExtDataControlOfferV1, event: ext_data_control_offer_v1::Event, _: &Connection, _: &QueueHandle<App>) {
        if let ext_data_control_offer_v1::Event::Offer { mime_type } = event {
            self.mimes.lock().expect("offer mimes").push(mime_type);
        }
    }
}

impl Dispatch2<ExtDataControlSourceV1, App> for SourceData {
    fn event(&self, app: &mut App, src: &ExtDataControlSourceV1, event: ext_data_control_source_v1::Event, _: &Connection, _: &QueueHandle<App>) {
        match event {
            ext_data_control_source_v1::Event::Send { fd, .. } => {
                // Off the loop: the reader may take its time (or never read).
                let data = match &self.payload {
                    Payload::Bytes(b) => Some(b.clone()),
                    Payload::File(p) => std::fs::read(p).ok(),
                };
                if let Some(data) = data {
                    let _ = std::thread::Builder::new().name("luneo-clip-send".into()).spawn(move || {
                        blocking(&fd);
                        let mut f = File::from(fd);
                        let _ = f.write_all(&data);
                    });
                }
            }
            ext_data_control_source_v1::Event::Cancelled => {
                src.destroy();
                app.clip.sources.retain(|s| s != src);
            }
            _ => {}
        }
    }
}

/// Makes a pipe end handed to luneod for writing blocking: a reader may have created it
/// non-blocking (both ends), and `write_all` would then stop at the first full pipe buffer.
pub fn blocking(fd: &impl AsRawFd) {
    let fd = fd.as_raw_fd();
    // SAFETY: F_GETFL/F_SETFL on an fd owned by the caller.
    unsafe {
        let fl = libc::fcntl(fd, libc::F_GETFL);
        if fl >= 0 && fl & libc::O_NONBLOCK != 0 {
            libc::fcntl(fd, libc::F_SETFL, fl & !libc::O_NONBLOCK);
        }
    }
}

struct Fd(RawFd);
impl AsFd for Fd {
    fn as_fd(&self) -> BorrowedFd<'_> {
        // SAFETY: the pipe's read end lives in the source's closure, removed with it.
        unsafe { BorrowedFd::borrow_raw(self.0) }
    }
}

fn cancel_read(app: &mut App) {
    if let Some((a, b)) = app.clip.read.take() {
        app.handle().remove(a);
        app.handle().remove(b);
    }
}

pub type Done = Box<dyn FnOnce(&mut App, Option<Vec<u8>>)>;

/// Reads `mime` of `offer` without blocking the loop; `done` gets the bytes (None: failed,
/// too large or timed out). Returns the fd source and its timeout timer.
fn read_offer(app: &mut App, offer: &ExtDataControlOfferV1, mime: &str, limit: usize, done: Done) -> Option<(RegistrationToken, RegistrationToken)> {
    read_pipe(app, |fd| offer.receive(mime.to_string(), fd), limit, done)
}

/// Reads what `receive` asks a peer to write into a fresh pipe (its write end), without
/// blocking the loop; `done` as in [`read_offer`]. Drag-and-drop uses it for wl_data_offer.
pub fn read_pipe(app: &mut App, receive: impl FnOnce(BorrowedFd), limit: usize, done: Done) -> Option<(RegistrationToken, RegistrationToken)> {
    let mut fds = [0 as RawFd; 2];
    // SAFETY: plain pipe2 into a local array. Only the read end is non-blocking: O_NONBLOCK on
    // pipe2 marks both ends, and a writer with a non-blocking end (luneod's own source, when a
    // paste reads luneod's selection) stops at EAGAIN once the 64 KiB pipe buffer is full.
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return None;
    }
    // SAFETY: fcntl on the read end just created.
    if unsafe { libc::fcntl(fds[0], libc::F_SETFL, libc::O_NONBLOCK) } != 0 {
        // SAFETY: both fds are owned here and not used afterwards.
        unsafe {
            libc::close(fds[0]);
            libc::close(fds[1]);
        }
        return None;
    }
    // SAFETY: both fds were just created and are owned here.
    let (mut rd, wr) = unsafe { (File::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
    receive(wr.as_fd());
    drop(wr); // the request holds its own copy
    let raw = rd.as_raw_fd();
    let done = Rc::new(RefCell::new(Some(done)));
    let finish = |app: &mut App, done: &Rc<RefCell<Option<Done>>>, data: Option<Vec<u8>>| {
        if let Some(f) = done.borrow_mut().take() {
            f(app, data);
        }
    };
    let d1 = done.clone();
    let timer_slot: Rc<RefCell<Option<RegistrationToken>>> = Rc::new(RefCell::new(None));
    let ts = timer_slot.clone();
    let mut buf: Vec<u8> = Vec::new();
    let src = app
        .handle()
        .insert_source(Generic::new(Fd(raw), Interest::READ, Mode::Level), move |_, _, app: &mut App| {
            let mut chunk = [0u8; 64 * 1024];
            let result = loop {
                match rd.read(&mut chunk) {
                    Ok(0) => break Some(std::mem::take(&mut buf)),
                    Ok(n) => {
                        buf.extend_from_slice(&chunk[..n]);
                        if buf.len() > limit {
                            break None;
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return Ok(PostAction::Continue),
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break None,
                }
            };
            if let Some(t) = ts.borrow_mut().take() {
                app.handle().remove(t);
            }
            finish(app, &d1, result);
            Ok(PostAction::Remove)
        })
        .ok()?;
    let d2 = done;
    let timer = app.handle().insert_source(Timer::from_duration(READ_TIMEOUT), move |_, _, app: &mut App| {
        app.handle().remove(src);
        finish(app, &d2, None);
        TimeoutAction::Drop
    });
    match timer {
        Ok(t) => {
            *timer_slot.borrow_mut() = Some(t);
            Some((src, t))
        }
        Err(_) => {
            app.handle().remove(src);
            None
        }
    }
}

/// A new selection: read it into the history unless it is sensitive or of no kept type.
fn selection(app: &mut App, offer: Option<ExtDataControlOfferV1>) {
    cancel_read(app);
    if let Some((a, b)) = app.clip.files_read.take() {
        app.handle().remove(a);
        app.handle().remove(b);
    }
    if let Some(old) = app.clip.selection.take() {
        old.destroy();
    }
    set_current(app, Current::None);
    let Some(offer) = offer else { return };
    app.clip.from = app.core.wm.focus.0;
    let mimes = offer_mimes(&offer);
    app.clip.selection = Some(offer.clone());
    if !app.core.config.clipboard.history {
        return;
    }
    if mimes.iter().any(|m| m == SENSITIVE) {
        return set_current(app, Current::Secret);
    }
    // Files from a file manager: their list for the frame (the text form still goes to the history).
    if mimes.iter().any(|m| m == "text/uri-list") {
        app.clip.files_read = read_offer(
            app,
            &offer,
            "text/uri-list",
            MAX_TEXT,
            Box::new(|app, data| {
                app.clip.files_read = None;
                let files = data.map(|d| uri_files(&String::from_utf8_lossy(&d))).unwrap_or_default();
                if !files.is_empty() {
                    set_current(app, Current::Files(files));
                }
            }),
        );
    }
    let Some((kind, mime)) = choose(&mimes) else {
        if mimes.iter().any(|m| m == "text/html") && !mimes.iter().any(|m| m == SENSITIVE) {
            html_image(app, &offer);
        }
        return;
    };
    let limit = if kind == Kind::Text { MAX_TEXT } else { MAX_IMAGE };
    let m = mime.clone();
    app.clip.read = read_offer(
        app,
        &offer,
        &mime,
        limit,
        Box::new(move |app, data| {
            app.clip.read = None;
            if let Some(data) = data {
                captured(app, kind, &m, data);
            }
        }),
    );
}

/// A window closed (before it leaves the list): when it is the one that copied and its program ends, what it copied
/// is gone with it, and nothing says so (luneo-wm sends no event): luneo offers the entry on (os-tester 0.8.0 AI5).
pub fn window_closed(app: &mut App, id: u32) {
    let Current::Entry { id: entry, .. } = app.clip.current else { return };
    let pid = app.core.wm.windows.iter().find(|w| w.id == id).map_or(0, |w| w.pid);
    if id != app.clip.from || pid <= 0 {
        return;
    }
    app.clip.from = 0;
    keep_on(app, entry, pid as u32, app.clip.current_at, &[300, 700, 2000]);
}

/// Looks after each of `waits` (ms) whether program `pid` ended; one that lives on still offers its copy itself.
fn keep_on(app: &mut App, entry: u64, pid: u32, at: u64, waits: &'static [u64]) {
    let Some((ms, rest)) = waits.split_first() else { return };
    let _ = crate::capture::control::later(app, Duration::from_millis(*ms), move |app| {
        let same = matches!(app.clip.current, Current::Entry { id, .. } if id == entry) && app.clip.current_at == at;
        if !same {
            return;
        }
        if std::path::Path::new(&format!("/proc/{pid}")).exists() {
            return keep_on(app, entry, pid, at, rest);
        }
        if app.clip.get(entry).is_some() && let Err(e) = use_entry(app, entry, false) {
            eprintln!("luneod: clipboard: {e}");
        }
    });
}

/// Browsers copy some images only as `text/html` with an `<img>` (B-069): the image behind its
/// `src` (a data: URL or http(s)) goes into the history.
fn html_image(app: &mut App, offer: &ExtDataControlOfferV1) {
    app.clip.read = read_offer(
        app,
        offer,
        "text/html",
        MAX_TEXT,
        Box::new(|app, data| {
            app.clip.read = None;
            let Some(src) = data.and_then(|d| img_src(&String::from_utf8_lossy(&d))) else { return };
            if let Some(bytes) = data_url(&src) {
                image_bytes(app, bytes);
            } else if crate::fetch::is_remote(&src) {
                crate::fetch::image_public(app, &src, MAX_IMAGE as u64, |app, res| match res {
                    Ok(b) => image_bytes(app, b),
                    Err(e) => eprintln!("luneod: clipboard image: {e}"),
                });
            }
        }),
    );
}

/// Keeps image bytes as PNG or JPEG (sniffed); other formats are dropped.
fn image_bytes(app: &mut App, data: Vec<u8>) {
    let mime = if data.starts_with(b"\x89PNG") {
        "image/png"
    } else if data.starts_with(&[0xff, 0xd8]) {
        "image/jpeg"
    } else {
        return;
    };
    captured(app, Kind::Image, mime, data);
}

/// The `src` of the first `<img>` in `html` (entities `&amp;` resolved).
fn img_src(html: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let i = lower.find("<img")?;
    let tag_end = lower[i..].find('>').map_or(lower.len(), |e| i + e);
    let tag = &html[i..tag_end];
    let tl = &lower[i..tag_end];
    let mut from = 0;
    while let Some(p) = tl[from..].find("src") {
        let at = from + p;
        from = at + 3;
        // A whole attribute name (not data-src, srcset).
        let before = tl[..at].chars().last().unwrap_or(' ');
        let rest = tl[at + 3..].trim_start();
        if !before.is_whitespace() || !rest.starts_with('=') {
            continue;
        }
        let v = tag[at + 3..].trim_start()[1..].trim_start();
        let (q, body) = match v.chars().next()? {
            c @ ('"' | '\'') => (Some(c), &v[1..]),
            _ => (None, v),
        };
        let end = match q {
            Some(c) => body.find(c)?,
            None => body.find(|c: char| c.is_whitespace() || c == '>').unwrap_or(body.len()),
        };
        return Some(body[..end].replace("&amp;", "&"));
    }
    None
}

/// Bytes of a base64 `data:image/…` URL.
fn data_url(src: &str) -> Option<Vec<u8>> {
    let rest = src.strip_prefix("data:image/")?;
    let (meta, b64) = rest.split_once(',')?;
    if !meta.ends_with(";base64") {
        return None;
    }
    base64_decode(b64)
}

pub fn base64_decode(s: &str) -> Option<Vec<u8>> {
    let val = |c: u8| -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => return None,
        } as u32)
    };
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0);
    for c in s.bytes().filter(|c| !c.is_ascii_whitespace() && *c != b'=') {
        acc = (acc << 6) | val(c)?;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

fn offer_mimes(offer: &ExtDataControlOfferV1) -> Vec<String> {
    offer.data::<OfferData>().map(|d| d.mimes.lock().expect("offer mimes").clone()).unwrap_or_default()
}

/// Drops a running paste read (its owner gets no result).
fn cancel_paste_read(app: &mut App) {
    if let Some((s, t)) = app.clip.paste_read.take() {
        app.handle().remove(s);
        app.handle().remove(t);
    }
}

/// Text of the current selection (sensitive ones too: pasting an API key into the palette),
/// handed to `done` once read. Nothing happens without a text selection.
pub fn read_text(app: &mut App, done: impl FnOnce(&mut App, String) + 'static) {
    read_text_started(app, done);
}

/// As [`read_text`]; true when a read started (`done` follows on success; a failed or replaced
/// read says nothing).
pub fn read_text_started(app: &mut App, done: impl FnOnce(&mut App, String) + 'static) -> bool {
    let Some(offer) = app.clip.selection.clone() else { return false };
    let mimes = offer_mimes(&offer);
    let Some(mime) = TEXT_MIMES.iter().find(|t| mimes.iter().any(|m| m == *t)) else { return false };
    cancel_paste_read(app);
    app.clip.paste_read = read_offer(
        app,
        &offer,
        mime,
        MAX_TEXT,
        Box::new(move |app, data| {
            app.clip.paste_read = None;
            if let Some(d) = data {
                done(app, String::from_utf8_lossy(&d).into_owned());
            }
        }),
    );
    app.clip.paste_read.is_some()
}

/// Whether the clipboard (`primary`: the marked text) holds text the chat may take as context
/// (not a password manager's).
pub fn has_context_text(app: &App, primary: bool) -> bool {
    let offer = if primary { app.clip.primary.as_ref() } else { app.clip.selection.as_ref() };
    let Some(offer) = offer else { return false };
    let mimes = offer_mimes(offer);
    !mimes.iter().any(|m| m == SENSITIVE) && TEXT_MIMES.iter().any(|t| mimes.iter().any(|m| m == *t))
}

/// Reads the clipboard's (`primary`: the marked text's) text for the chat's context; `done`
/// always runs, with None when there is none or it can't be read.
pub fn read_context_text(app: &mut App, primary: bool, done: impl FnOnce(&mut App, Option<String>) + 'static) {
    let offer = if primary { app.clip.primary.clone() } else { app.clip.selection.clone() };
    let Some(offer) = offer.filter(|_| has_context_text(app, primary)) else { return done(app, None) };
    let mimes = offer_mimes(&offer);
    let Some(mime) = TEXT_MIMES.iter().find(|t| mimes.iter().any(|m| m == *t)) else { return done(app, None) };
    let done = Rc::new(RefCell::new(Some(done)));
    let d = done.clone();
    let started = read_offer(
        app,
        &offer,
        mime,
        MAX_TEXT,
        Box::new(move |app, data| {
            app.clip.ctx_read = None;
            if let Some(f) = d.borrow_mut().take() {
                f(app, data.map(|d| String::from_utf8_lossy(&d).trim().to_string()).filter(|t| !t.is_empty()));
            }
        }),
    );
    match started {
        Some(t) => app.clip.ctx_read = Some(t),
        None => {
            if let Some(f) = done.borrow_mut().take() {
                f(app, None);
            }
        }
    }
}

/// What a paste into a chat brings: files (copied in a file manager), an image, or text.
pub enum Paste {
    Files(Vec<PathBuf>),
    Image(String, Vec<u8>),
    Text(String),
}

/// Local files of a `text/uri-list` (comments and other schemes skipped).
pub fn uri_files(list: &str) -> Vec<PathBuf> {
    list.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(|l| l.strip_prefix("file://"))
        // file://host/path: only the local host (empty or localhost).
        .filter_map(|l| if l.starts_with('/') { Some(l) } else { l.strip_prefix("localhost") })
        .map(|l| PathBuf::from(percent_decode(l)))
        .collect()
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let Ok(v) = u8::from_str_radix(std::str::from_utf8(&b[i + 1..i + 3]).unwrap_or("zz"), 16)
        {
            out.push(v);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `text/uri-list` for local files.
pub fn uri_list(paths: &[PathBuf]) -> String {
    let mut out = String::new();
    for p in paths {
        out.push_str("file://");
        for &c in p.to_string_lossy().as_bytes() {
            if c.is_ascii_alphanumeric() || b"/-_.~".contains(&c) {
                out.push(c as char);
            } else {
                out.push_str(&format!("%{c:02X}"));
            }
        }
        out.push_str("\r\n");
    }
    out
}

/// Reads the clipboard for a paste into a chat: files first, then an image, then text.
pub fn read_paste(app: &mut App, done: impl FnOnce(&mut App, Paste) + 'static) {
    let Some(offer) = app.clip.selection.clone() else { return };
    let mimes = offer_mimes(&offer);
    let has = |m: &str| mimes.iter().any(|x| x == m);
    let (mime, limit) = if has("text/uri-list") {
        ("text/uri-list".to_string(), MAX_TEXT)
    } else if let Some(m) = IMAGE_MIMES.iter().chain(["image/webp", "image/gif"].iter()).find(|m| has(m)) {
        (m.to_string(), MAX_IMAGE)
    } else if let Some(m) = TEXT_MIMES.iter().find(|m| has(m)) {
        (m.to_string(), MAX_TEXT)
    } else {
        return;
    };
    cancel_paste_read(app);
    let m2 = mime.clone();
    app.clip.paste_read = read_offer(
        app,
        &offer,
        &mime,
        limit,
        Box::new(move |app, data| {
            app.clip.paste_read = None;
            let Some(d) = data else { return };
            let p = if m2 == "text/uri-list" {
                let files = uri_files(&String::from_utf8_lossy(&d));
                if files.is_empty() { Paste::Text(String::from_utf8_lossy(&d).into_owned()) } else { Paste::Files(files) }
            } else if m2.starts_with("image/") {
                Paste::Image(m2, d)
            } else {
                Paste::Text(String::from_utf8_lossy(&d).into_owned())
            };
            done(app, p);
        }),
    );
}

/// The current clipboard text for an agent (MCP `clipboard_read`): never sensitive offers
/// (password managers); images and other types are only described.
pub fn read_for_agent(app: &mut App, done: Box<dyn FnOnce(&mut App, Result<String, String>)>) {
    let Some(offer) = app.clip.selection.clone() else { return done(app, Err("the clipboard is empty".into())) };
    if app.clip.agent_read.is_some() {
        return done(app, Err("another clipboard read is still running".into()));
    }
    let mimes = offer_mimes(&offer);
    if mimes.iter().any(|m| m == SENSITIVE) {
        return done(app, Err("the clipboard holds a password-manager entry: not handed out".into()));
    }
    let Some(mime) = TEXT_MIMES.iter().find(|t| mimes.iter().any(|m| m == *t)) else {
        let shown: Vec<&str> = mimes.iter().map(String::as_str).take(6).collect();
        return done(app, Err(format!("the clipboard holds no text (types: {})", shown.join(", "))));
    };
    let done = Rc::new(RefCell::new(Some(done)));
    let d2 = done.clone();
    let token = read_offer(
        app,
        &offer,
        mime,
        MAX_TEXT,
        Box::new(move |app, data| {
            app.clip.agent_read = None;
            if let Some(f) = d2.borrow_mut().take() {
                f(app, data.map(|d| String::from_utf8_lossy(&d).into_owned()).ok_or_else(|| "reading the clipboard failed (too large or no answer)".to_string()));
            }
        }),
    );
    match token {
        Some(t) => app.clip.agent_read = Some(t),
        None => {
            if let Some(f) = done.borrow_mut().take() {
                f(app, Err("reading the clipboard failed".into()));
            }
        }
    }
}

/// Puts a file's content on the clipboard as `mime` (kept in the history like any copy).
pub fn copy_file(app: &mut App, mime: &str, path: &std::path::Path) -> Result<(), String> {
    let path = path.to_path_buf();
    set(app, &[mime], || Payload::File(path.clone()), false)
}

/// Puts bytes on the clipboard as `mime` (kept in the history like any copy).
pub fn copy_bytes(app: &mut App, mime: &str, data: Vec<u8>) -> Result<(), String> {
    set(app, &[mime], || Payload::Bytes(data.clone()), false)
}

/// Puts local files on the clipboard (file managers paste them).
pub fn copy_files(app: &mut App, paths: &[PathBuf]) -> Result<(), String> {
    let bytes = uri_list(paths).into_bytes();
    set(app, &["text/uri-list"], || Payload::Bytes(bytes.clone()), false)
}

/// Puts plain text on the clipboard (kept in the history like any copy).
pub fn copy_text(app: &mut App, text: &str) -> Result<(), String> {
    let bytes = text.as_bytes().to_vec();
    set(app, &TEXT_MIMES, || Payload::Bytes(bytes.clone()), false)
}

fn captured(app: &mut App, kind: Kind, mime: &str, data: Vec<u8>) {
    if kind == Kind::Text && String::from_utf8_lossy(&data).trim().is_empty() {
        return;
    }
    if kind == Kind::Image && image_size(&data).is_none() {
        return;
    }
    let id = app.clip.add(kind, mime, &data);
    if let Some(id) = id
        && !matches!(app.clip.current, Current::Files(_))
    {
        let (lines, chars) = match kind {
            Kind::Text => {
                let s = String::from_utf8_lossy(&data);
                (s.trim_end().lines().count().max(1), s.chars().count())
            }
            Kind::Image => (0, 0),
        };
        set_current(app, Current::Entry { id, lines, chars });
    }
    if crate::palette::is_open(app) {
        crate::palette::clipboard_changed(app);
    }
}

/// The clipboard's content changed: the frame's card follows (B-218).
fn set_current(app: &mut App, c: Current) {
    if app.clip.current == c {
        return;
    }
    app.clip.current = c;
    app.clip.current_at = now_s();
    crate::clipcard::changed(app);
}

/// Puts text on the clipboard and pastes it into the focused window (the clipboard card's editor).
pub fn copy_and_paste(app: &mut App, text: &str) -> Result<(), String> {
    let bytes = text.as_bytes().to_vec();
    set(app, &TEXT_MIMES, || Payload::Bytes(bytes.clone()), true)?;
    paste_later(app);
    Ok(())
}

/// Offers `payload` under `mimes` as clipboard and (for pastes) primary selection.
fn set(app: &mut App, mimes: &[&str], payload: impl Fn() -> Payload, primary: bool) -> Result<(), String> {
    let (Some(mgr), Some(dev)) = (app.clip.mgr.clone(), app.clip.device.clone()) else {
        return Err("the compositor offers no ext-data-control".into());
    };
    let qh = app.qh();
    let make = |p: Payload| {
        let s = mgr.create_data_source(&qh, SourceData { payload: p });
        for m in mimes {
            s.offer(m.to_string());
        }
        s
    };
    let s = make(payload());
    dev.set_selection(Some(&s));
    app.clip.sources.push(s);
    if primary {
        let p = make(payload());
        dev.set_primary_selection(Some(&p));
        app.clip.sources.push(p);
    }
    Ok(())
}

/// Puts a history entry on the clipboard; with `paste` also into the focused window.
pub fn use_entry(app: &mut App, id: u64, paste: bool) -> Result<(), String> {
    let e = app.clip.get(id).ok_or("no such clipboard entry")?;
    let path = app.clip.path(&e);
    let mimes: Vec<&str> = match e.kind {
        Kind::Text => TEXT_MIMES.to_vec(),
        Kind::Image => vec![e.mime.as_str()],
    };
    set(app, &mimes, || Payload::File(path.clone()), paste)?;
    if paste {
        paste_later(app);
    }
    Ok(())
}

/// Puts text on the clipboard marked sensitive (not kept by clipboard managers, ours
/// included); with `paste` also into the focused window.
pub fn put_text(app: &mut App, text: &str, paste: bool) -> Result<(), String> {
    let mut mimes = TEXT_MIMES.to_vec();
    mimes.push(SENSITIVE);
    let bytes = text.as_bytes().to_vec();
    set(app, &mimes, || Payload::Bytes(bytes.clone()), paste)?;
    if paste {
        paste_later(app);
    }
    Ok(())
}

/// Text of a text entry (whole, from disk).
pub fn text_of(app: &mut App, id: u64) -> Option<String> {
    let e = app.clip.get(id).filter(|e| e.kind == Kind::Text)?;
    std::fs::read(app.clip.path(&e)).ok().map(|b| String::from_utf8_lossy(&b).into_owned())
}

fn paste_later(app: &mut App) {
    if let Some(t) = app.clip.paste_timer.take() {
        app.handle().remove(t);
    }
    let t = app.handle().insert_source(Timer::from_duration(PASTE_DELAY), |_, _, app: &mut App| {
        app.clip.paste_timer = None;
        // Our own offer has come back as the selection by now.
        let r = if picture_for_agent(app) { combo(app, &[(KEY_LEFTCTRL, MOD_CTRL)], KEY_V) } else { shift_insert(app) };
        if let Err(e) = r {
            eprintln!("luneod: paste: {e}");
        }
        TimeoutAction::Drop
    });
    app.clip.paste_timer = t.ok();
}

const KEY_LEFTSHIFT: u32 = 42;
const KEY_LEFTCTRL: u32 = 29;
const KEY_INSERT: u32 = 110;
const KEY_C: u32 = 46;
const KEY_V: u32 = 47;
const MOD_SHIFT: u32 = 1;
const MOD_CTRL: u32 = 4;

/// Keymap of the virtual keyboard: Shift, Control, Insert, C and V (evdev codes + 8).
const KEYMAP: &str = "xkb_keymap {
xkb_keycodes \"luneo\" { minimum = 8; maximum = 255; <LFSH> = 50; <LCTL> = 37; <INS> = 118; <AB03> = 54; <AB04> = 55; };
xkb_types \"luneo\" { include \"complete\" };
xkb_compat \"luneo\" { include \"complete\" };
xkb_symbols \"luneo\" { key <LFSH> { [ Shift_L ] }; key <LCTL> { [ Control_L ] }; key <INS> { [ Insert ] };
  key <AB03> { [ c, C ] }; key <AB04> { [ v, V ] }; modifier_map Shift { <LFSH> }; modifier_map Control { <LCTL> }; };
};
";

/// Copy or paste in the focused window (the frame's clipboard card, B-218): Ctrl+C / Ctrl+V, in a
/// terminal Ctrl+Shift+C / Ctrl+Shift+V (Ctrl+C there would stop the running program).
pub fn key_in_focused(app: &mut App, paste: bool) -> Result<(), String> {
    let focus = app.core.wm.focus.0;
    let w = crate::wmc::window(&app.core.wm, focus).ok_or("no window has the keyboard")?;
    // Never a window the stage doesn't show: its keys would go somewhere unseen (os-tester C1).
    if w.hidden || w.minimized {
        return Err("the window with the keyboard isn't shown".into());
    }
    // By class, or by the program behind the window (a terminal started with its own class).
    let comm = (w.pid > 0).then(|| std::fs::read_to_string(format!("/proc/{}/comm", w.pid)).unwrap_or_default());
    let term = crate::launch::is_terminal(&w.app_id) || comm.is_some_and(|c| crate::launch::is_terminal(c.trim()));
    let key = if paste { KEY_V } else { KEY_C };
    // A terminal pastes text only; the agent in it fetches a picture itself on Ctrl+V.
    let term = term && !(paste && picture_for_agent(app));
    let mods: &[(u32, u32)] = if term { &[(KEY_LEFTCTRL, MOD_CTRL), (KEY_LEFTSHIFT, MOD_SHIFT)] } else { &[(KEY_LEFTCTRL, MOD_CTRL)] };
    combo(app, mods, key)
}

/// Whether the clipboard holds a picture (and no text) and a coding agent runs in the terminal with the keyboard:
/// it takes the picture with Ctrl+V, the terminal's own paste brings nothing. A shell would quote the next key.
pub fn picture_for_agent(app: &App) -> bool {
    let focus = app.core.wm.focus.0;
    app.clip.selection.as_ref().is_some_and(|o| only_picture(&offer_mimes(o)))
        && crate::wmc::window(&app.core.wm, focus).is_some_and(|w| w.pid > 0 && crate::agents::in_terminal(w.pid as i64).is_some())
}

/// Whether an offer has a picture but nothing a terminal pastes (text, copied files).
fn only_picture(mimes: &[String]) -> bool {
    mimes.iter().any(|m| m.starts_with("image/")) && !mimes.iter().any(|m| m == "text/uri-list" || TEXT_MIMES.contains(&m.as_str()))
}

fn shift_insert(app: &mut App) -> Result<(), String> {
    combo(app, &[(KEY_LEFTSHIFT, MOD_SHIFT)], KEY_INSERT)
}

/// Presses `key` with the modifier keys `mods` ((evdev code, xkb mask)) on luneo's virtual keyboard.
fn combo(app: &mut App, mods: &[(u32, u32)], key: u32) -> Result<(), String> {
    if app.clip.vkb.is_none() {
        let (Some(mgr), Some(seat)) = (app.clip.vkb_mgr.as_ref(), app.seat()) else {
            return Err("the compositor offers no virtual keyboard".into());
        };
        let kb = mgr.create_virtual_keyboard(seat, &app.qh(), crate::app::GlobalData);
        let fd = keymap_fd()?;
        kb.keymap(1 /* xkb_v1 */, fd.as_fd(), KEYMAP.len() as u32 + 1);
        app.clip.vkb = Some(kb);
    }
    let kb = app.clip.vkb.as_ref().expect("created");
    let t = now_ms();
    let mut mask = 0;
    for &(k, m) in mods {
        kb.key(t, k, 1);
        mask |= m;
        kb.modifiers(mask, 0, 0, 0);
    }
    kb.key(t, key, 1);
    kb.key(t + 1, key, 0);
    for &(k, _) in mods.iter().rev() {
        kb.key(t + 1, k, 0);
    }
    kb.modifiers(0, 0, 0, 0);
    Ok(())
}

fn now_ms() -> u32 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: plain clock read into a local.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    (ts.tv_sec as u64 * 1000 + ts.tv_nsec as u64 / 1_000_000) as u32
}

/// The keymap in a sealed memfd (NUL-terminated, as the protocol wants).
fn keymap_fd() -> Result<OwnedFd, String> {
    // SAFETY: memfd_create with a static name.
    let fd = unsafe { libc::memfd_create(c"luneo-keymap".as_ptr(), libc::MFD_CLOEXEC) };
    if fd < 0 {
        return Err("memfd_create failed".into());
    }
    // SAFETY: fresh fd owned here.
    let mut f = unsafe { File::from_raw_fd(fd) };
    f.write_all(KEYMAP.as_bytes()).and_then(|_| f.write_all(&[0])).map_err(|e| e.to_string())?;
    Ok(OwnedFd::from(f))
}

/// Path of an image entry, for thumbnails.
pub fn image_path(app: &mut App, id: u64) -> Option<PathBuf> {
    let e = app.clip.get(id).filter(|e| e.kind == Kind::Image)?;
    Some(app.clip.path(&e))
}

pub fn state(app: &App) -> serde_json::Value {
    let c = &app.clip;
    let list = c.entries.as_deref();
    serde_json::json!({
        "watching": c.device.is_some(),
        "paste": c.vkb_mgr.is_some(),
        "loaded": list.is_some(),
        "entries": list.map(|v| v.len()),
        "image_bytes": list.map(|v| v.iter().filter(|e| e.kind == Kind::Image).map(|e| e.bytes).sum::<u64>()),
        "own_sources": c.sources.len(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn html_img_src() {
        assert_eq!(img_src(r#"<meta charset='utf-8'><img src="https://x/a.png?w=1&amp;h=2" alt="a">"#).unwrap(), "https://x/a.png?w=1&h=2");
        assert_eq!(img_src("<IMG data-src='no' SRC='y.jpg'>").unwrap(), "y.jpg");
        assert_eq!(img_src("<img srcset=\"a 1x\" src=b.png>").unwrap(), "b.png");
        assert!(img_src("<p>no image</p>").is_none());
    }

    #[test]
    fn a_picture_without_text_goes_to_the_agent() {
        let m = |l: &[&str]| only_picture(&l.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert!(m(&["image/png"]), "luneo's screenshot");
        assert!(m(&["text/html", "image/png"]), "a picture copied in the browser");
        assert!(!m(&["text/plain", "image/png"]), "the terminal pastes the text");
        assert!(!m(&["text/uri-list", "image/png"]), "copied files");
        assert!(!m(&["text/plain"]) && !m(&[]));
    }

    #[test]
    fn data_urls() {
        assert_eq!(data_url("data:image/png;base64,iVBORw0KGgo=").unwrap(), b"\x89PNG\r\n\x1a\n");
        assert!(data_url("data:text/plain;base64,aGk=").is_none());
        assert_eq!(base64_decode("aGVsbG8gd29ybGQ").unwrap(), b"hello world");
    }

    fn clip() -> Clip {
        let dir = std::env::temp_dir().join(format!("luneo-clip-test-{}-{}", std::process::id(), now_ms()));
        Clip { dir: Some(dir), ..Default::default() }
    }

    #[test]
    fn dedupe_moves_to_top_and_prunes() {
        let mut c = clip();
        let a = c.add(Kind::Text, "text/plain", b"one").unwrap();
        let b = c.add(Kind::Text, "text/plain", b"two").unwrap();
        assert_eq!(c.entries()[0].id, b);
        assert_eq!(c.add(Kind::Text, "text/plain", b"one"), Some(a));
        assert_eq!(c.entries()[0].id, a);
        assert_eq!(c.entries().len(), 2);
        for i in 0..MAX_ENTRIES + 5 {
            c.add(Kind::Text, "text/plain", format!("n{i}").as_bytes());
        }
        assert_eq!(c.entries().len(), MAX_ENTRIES);
        c.unload();
        assert_eq!(c.entries().len(), MAX_ENTRIES, "index persisted");
        let first = c.entries()[0].id;
        assert!(c.remove(first));
        assert_eq!(c.clear(), MAX_ENTRIES - 1);
        let _ = std::fs::remove_dir_all(c.dir());
    }

    #[test]
    fn choose_prefers_text_and_skips_sensitive() {
        let m = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(choose(&m(&["image/png", "text/plain"])).unwrap().0, Kind::Text);
        assert_eq!(choose(&m(&["text/html", "image/png"])).unwrap().0, Kind::Image);
        assert!(choose(&m(&["text/plain", SENSITIVE])).is_none());
        assert!(choose(&m(&["application/x-foo"])).is_none());
    }

    #[test]
    fn png_size() {
        let mut d = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        d.extend_from_slice(&640u32.to_be_bytes());
        d.extend_from_slice(&480u32.to_be_bytes());
        d.extend_from_slice(&[0; 8]);
        assert_eq!(image_size(&d), Some((640, 480)));
    }
}

#[cfg(test)]
mod uri_tests {
    use super::*;

    #[test]
    fn uri_lists() {
        let l = "# comment\r\nfile:///home/user/Bild%20eins.png\r\nfile://localhost/tmp/x.pdf\r\nhttps://example.org/a\r\nfile://otherhost/y\r\n";
        assert_eq!(uri_files(l), vec![PathBuf::from("/home/user/Bild eins.png"), PathBuf::from("/tmp/x.pdf")]);
        let back = uri_list(&[PathBuf::from("/home/user/Bild eins.png")]);
        assert_eq!(back, "file:///home/user/Bild%20eins.png\r\n");
        assert_eq!(uri_files(&back), vec![PathBuf::from("/home/user/Bild eins.png")]);
    }
}
