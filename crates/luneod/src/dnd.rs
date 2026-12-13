//! Drag and drop on luneo's own surfaces (wl_data_device): files dropped on an open chat are
//! attached to the draft, text is inserted; media dragged out of a chat go to other apps as
//! files (`text/uri-list`, images also as their own type).
//!
//! The clipboard runs on ext-data-control (clipboard.rs); this is the seat's ordinary data
//! device, used only for drags: its selection offers are destroyed at once.
use std::fs::File;
use std::io::Write;
use std::path::PathBuf;

use smithay_client_toolkit::dispatch2::Dispatch2;
use wayland_client::protocol::{
    wl_data_device::{self, WlDataDevice},
    wl_data_device_manager::{DndAction, WlDataDeviceManager},
    wl_data_offer::{self, WlDataOffer},
    wl_data_source::{self, WlDataSource},
};
use wayland_client::{Connection, Proxy, QueueHandle};

use crate::app::{App, Role};

const URI_LIST: &str = "text/uri-list";
const TEXT: [&str; 2] = ["text/plain;charset=utf-8", "text/plain"];
const MAX_DROP: usize = 1 << 20;

#[derive(Default)]
pub struct Dnd {
    pub mgr: Option<WlDataDeviceManager>,
    device: Option<WlDataDevice>,
    /// The drag over one of our surfaces: its offer, the enter serial, the type it has that we
    /// take, the surface, and the chat a drop would go to right now.
    over: Option<Over>,
    /// Our own drag out, kept until the compositor is done with it.
    source: Option<WlDataSource>,
    /// A drop being read.
    read: Option<(calloop::RegistrationToken, calloop::RegistrationToken)>,
}

struct Over {
    offer: WlDataOffer,
    serial: u32,
    mime: Option<String>,
    role: Option<Role>,
    target: Option<String>,
}

#[derive(Default)]
pub struct OfferData {
    mimes: std::sync::Mutex<Vec<String>>,
}

pub struct DeviceData;

pub struct SourceData {
    files: Vec<PathBuf>,
    /// The type of the single image dragged (offered as its bytes too).
    image: Option<String>,
}

impl Dnd {
    pub fn new(mgr: Option<WlDataDeviceManager>) -> Dnd {
        Dnd { mgr, ..Default::default() }
    }
}

pub fn seat_ready(app: &mut App) {
    if app.dnd.device.is_some() {
        return;
    }
    let (Some(mgr), Some(seat)) = (app.dnd.mgr.as_ref(), app.seat()) else { return };
    let dev = mgr.get_data_device(seat, &app.qh(), DeviceData);
    app.dnd.device = Some(dev);
}

/// Where a drop at (x, y) would go now; accepts or refuses the offer to match.
fn track(app: &mut App, x: f32, y: f32) {
    let Some(o) = app.dnd.over.as_ref() else { return };
    let on_card = o.role == Some(Role::Card) && o.mime.is_some();
    let (target, changed) = crate::chats::drop_target(app, on_card.then_some((x, y)));
    let Some(o) = app.dnd.over.as_mut() else { return };
    // Accepted per position: the source shows whether a drop would land.
    let take = target.is_some();
    if o.offer.version() >= 3 {
        let a = if take { DndAction::Copy } else { DndAction::empty() };
        o.offer.set_actions(a, a);
    }
    o.offer.accept(o.serial, if take { o.mime.clone() } else { None });
    o.target = target;
    if changed {
        crate::card::refresh(app);
    }
}

fn mimes(o: &WlDataOffer) -> Vec<String> {
    o.data::<OfferData>().map(|d| d.mimes.lock().expect("offer mimes").clone()).unwrap_or_default()
}

/// The type taken from an offer: files first, then text.
fn pick(mimes: &[String]) -> Option<String> {
    let has = |m: &str| mimes.iter().any(|x| x == m);
    if has(URI_LIST) {
        return Some(URI_LIST.into());
    }
    TEXT.iter().find(|m| has(m)).map(|m| m.to_string())
}

fn unhighlight(app: &mut App) {
    if crate::chats::drop_target(app, None).1 {
        crate::card::refresh(app);
    }
}

fn leave(app: &mut App) {
    if let Some(o) = app.dnd.over.take() {
        // Destroyed after a drop once its data is read.
        if app.dnd.read.is_none() {
            o.offer.destroy();
        }
    }
    unhighlight(app);
}

fn dropped(app: &mut App) {
    let Some(Over { offer, mime: Some(mime), target: Some(chat), .. }) = app.dnd.over.take() else {
        leave(app);
        return;
    };
    unhighlight(app);
    if let Some((a, b)) = app.dnd.read.take() {
        app.handle().remove(a);
        app.handle().remove(b);
    }
    let o2 = offer.clone();
    let m2 = mime.clone();
    app.dnd.read = crate::clipboard::read_pipe(
        app,
        |fd| offer.receive(mime.clone(), fd),
        MAX_DROP,
        Box::new(move |app, data| {
            app.dnd.read = None;
            if o2.version() >= 3 {
                o2.finish();
            }
            o2.destroy();
            let Some(d) = data else { return };
            let text = String::from_utf8_lossy(&d).into_owned();
            if m2 == URI_LIST {
                let files = crate::clipboard::uri_files(&text);
                if !files.is_empty() {
                    crate::chats::attach(app, &chat, files);
                }
            } else {
                crate::chats::drop_text(app, &chat, &text);
            }
            crate::card::refresh(app);
        }),
    );
}

/// Starts dragging `files` out of the card (pointer press `serial`). `image`: the type of a
/// single image, offered as its bytes as well (image editors, browsers).
pub fn drag_out(app: &mut App, serial: u32, files: Vec<PathBuf>, image: Option<String>) -> bool {
    let (Some(mgr), Some(dev)) = (app.dnd.mgr.clone(), app.dnd.device.clone()) else { return false };
    let Some(surface) = app.card_surface() else { return false };
    if let Some(old) = app.dnd.source.take() {
        old.destroy();
    }
    let src = mgr.create_data_source(&app.qh(), SourceData { files, image: image.clone() });
    src.offer(URI_LIST.into());
    if let Some(m) = image {
        src.offer(m);
    }
    if src.version() >= 3 {
        src.set_actions(DndAction::Copy);
    }
    dev.start_drag(Some(&src), &surface, None, serial);
    app.dnd.source = Some(src);
    true
}

pub fn state(app: &App) -> serde_json::Value {
    serde_json::json!({
        "device": app.dnd.device.is_some(),
        "over": app.dnd.over.as_ref().map(|o| serde_json::json!({ "mime": o.mime, "target": o.target.is_some() })),
        "dragging_out": app.dnd.source.is_some(),
    })
}

impl Dispatch2<WlDataDeviceManager, App> for crate::app::GlobalData {
    fn event(&self, _: &mut App, _: &WlDataDeviceManager, _: <WlDataDeviceManager as Proxy>::Event, _: &Connection, _: &QueueHandle<App>) {}
}

impl Dispatch2<WlDataDevice, App> for DeviceData {
    fn event(&self, app: &mut App, _: &WlDataDevice, event: wl_data_device::Event, _: &Connection, _: &QueueHandle<App>) {
        match event {
            wl_data_device::Event::Enter { serial, surface, x, y, id } => {
                leave(app);
                let Some(offer) = id else { return };
                let role = app.role_of(&surface);
                let mime = pick(&mimes(&offer));
                app.dnd.over = Some(Over { offer, serial, mime, role, target: None });
                track(app, x as f32, y as f32);
            }
            wl_data_device::Event::Motion { x, y, .. } => track(app, x as f32, y as f32),
            wl_data_device::Event::Leave => leave(app),
            wl_data_device::Event::Drop => dropped(app),
            wl_data_device::Event::Selection { id } => {
                // The clipboard is read through ext-data-control.
                if let Some(o) = id
                    && app.dnd.over.as_ref().is_none_or(|x| x.offer != o)
                {
                    o.destroy();
                }
            }
            _ => {}
        }
    }

    fn event_created_child(opcode: u16, qh: &QueueHandle<App>) -> std::sync::Arc<dyn wayland_client::backend::ObjectData> {
        assert_eq!(opcode, wl_data_device::EVT_DATA_OFFER_OPCODE, "unexpected child of the data device");
        qh.make_data::<WlDataOffer, _>(OfferData::default())
    }
}

impl Dispatch2<WlDataOffer, App> for OfferData {
    fn event(&self, _: &mut App, _: &WlDataOffer, event: wl_data_offer::Event, _: &Connection, _: &QueueHandle<App>) {
        if let wl_data_offer::Event::Offer { mime_type } = event {
            self.mimes.lock().expect("offer mimes").push(mime_type);
        }
    }
}

impl Dispatch2<WlDataSource, App> for SourceData {
    fn event(&self, app: &mut App, src: &WlDataSource, event: wl_data_source::Event, _: &Connection, _: &QueueHandle<App>) {
        match event {
            wl_data_source::Event::Send { mime_type, fd } => {
                let data = if mime_type == URI_LIST {
                    Some(crate::clipboard::uri_list(&self.files).into_bytes())
                } else if self.image.as_deref() == Some(mime_type.as_str()) {
                    self.files.first().and_then(|p| std::fs::read(p).ok())
                } else {
                    None
                };
                if let Some(data) = data {
                    // Off the loop: the reader may take its time.
                    let _ = std::thread::Builder::new().name("luneo-dnd-send".into()).spawn(move || {
                        crate::clipboard::blocking(&fd);
                        let _ = File::from(fd).write_all(&data);
                    });
                }
            }
            wl_data_source::Event::Cancelled | wl_data_source::Event::DndFinished => {
                src.destroy();
                if app.dnd.source.as_ref() == Some(src) {
                    app.dnd.source = None;
                }
            }
            _ => {}
        }
    }
}
