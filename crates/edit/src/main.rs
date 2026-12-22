//! luneo-edit: annotate a screenshot (M8i).
//!
//! `luneo-edit FILE [--out PATH] [--objects JSON-FILE] [--theme T] [--override K=V]… [--scale120 N] [--clipboard]`
//! opens a window (app id `luneo-edit`) with the image and a toolbar: arrow, rectangle, pen,
//! text, numbered markers, pixelate, highlighter, crop; objects stay editable (select tool),
//! undo/redo. Enter saves to `--out` (default `<stem>-annotated.png` next to FILE), asks for a
//! clipboard copy and closes; Ctrl+S saves, Ctrl+C copies, Esc discards (twice when changed).
//! `--clipboard` (the image came from the clipboard, B-218): Ctrl+S and closing the window with
//! changes also put the result back on the clipboard; only Esc discards.
//!
//! Events go to stdout as JSON lines for luneod (which owns the clipboard, so a copy outlives
//! this window): `{"event":"saved","path":…,"copy":bool,"close":bool}`, `{"event":"copy","path":…}`
//! (a temporary PNG), `{"event":"closed"}`.
//!
//! `--apply FILE --out PATH` draws a JSON document from stdin (`{"objects":[…],"crop":[x,y,w,h]}`)
//! headless and prints `{"event":"saved",…}`. `--snapshot DIR` writes the window (GPU) and the
//! export (CPU) as PAM files for checks without a screen.

mod cpu;
mod image;
mod model;
mod paint;

use std::collections::HashMap;
use std::io::Write;
use std::os::fd::AsFd;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use calloop::timer::{TimeoutAction, Timer};
use calloop::{EventLoop, LoopHandle};
use luneo_render::theme::{self, FONT_FILES, ICON_FONT, Theme, ThemeName, Token};
use luneo_render::{DRM_FORMAT_ARGB8888, Font, ImagePool, NewBuffer, Present, RenderError, Renderer, Rgba};
use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState},
    delegate_dispatch2, delegate_registry,
    dispatch2::Dispatch2,
    dmabuf::{DmabufFeedback, DmabufHandler, DmabufState},
    output::{OutputHandler, OutputState},
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    seat::{
        Capability, SeatHandler, SeatState,
        keyboard::{KeyEvent, KeyboardHandler, Keysym, Modifiers, RawModifiers},
        pointer::{PointerEvent, PointerEventKind, PointerHandler, cursor_shape::CursorShapeManager},
    },
    shell::{
        WaylandSurface,
        xdg::{
            XdgShell,
            window::{Window, WindowConfigure, WindowDecorations, WindowHandler},
        },
    },
    reexports::calloop_wayland_source::WaylandSource,
};
use wayland_client::{
    Connection, Proxy, QueueHandle,
    globals::registry_queue_init,
    protocol::{wl_buffer, wl_keyboard, wl_output, wl_pointer, wl_seat, wl_shm, wl_surface},
};
use wayland_protocols::wp::{
    cursor_shape::v1::client::wp_cursor_shape_device_v1::{self, WpCursorShapeDeviceV1},
    fractional_scale::v1::client::{wp_fractional_scale_manager_v1, wp_fractional_scale_v1},
    linux_dmabuf::zv1::client::{zwp_linux_buffer_params_v1, zwp_linux_dmabuf_feedback_v1},
    linux_drm_syncobj::v1::client::{
        wp_linux_drm_syncobj_manager_v1, wp_linux_drm_syncobj_surface_v1, wp_linux_drm_syncobj_timeline_v1,
    },
    viewporter::client::{wp_viewport, wp_viewporter},
};

use crate::image::Img;
use crate::model::{Doc, History, Obj, Pt, Shape, Tool};
use crate::paint::Xf;

type Timeline = wp_linux_drm_syncobj_timeline_v1::WpLinuxDrmSyncobjTimelineV1;

pub const APP_ID: &str = "luneo-edit";
/// Texture key of the visible image part.
const VIEW_KEY: u64 = 1;
/// Toolbar geometry (logical px).
const BAR_Y: f32 = 10.0;
const BAR_H: f32 = 44.0;
const BTN: f32 = 32.0;
const FOOT_H: f32 = 30.0;
/// How long a status note stays in the footer.
const NOTE: Duration = Duration::from_millis(2500);

struct Opts {
    file: Option<PathBuf>,
    out: Option<PathBuf>,
    objects: Option<PathBuf>,
    theme: Theme,
    scale120: Option<u32>,
    apply: bool,
    snapshot: Option<PathBuf>,
    clipboard: bool,
}

fn parse_args() -> Result<Opts, String> {
    let mut theme_name = ThemeName::Ember;
    let mut overrides = Vec::new();
    let mut o = Opts {
        file: None,
        out: None,
        objects: None,
        theme: *theme::theme(theme_name),
        scale120: None,
        apply: false,
        snapshot: None,
        clipboard: false,
    };
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        let mut val = |n: &str| args.next().ok_or_else(|| format!("{n} needs a value"));
        match a.as_str() {
            "--out" => o.out = Some(val("--out")?.into()),
            "--objects" => o.objects = Some(val("--objects")?.into()),
            "--theme" => {
                let v = val("--theme")?;
                theme_name = ThemeName::parse(&v).ok_or_else(|| format!("unknown theme {v}"))?;
            }
            "--override" => {
                let v = val("--override")?;
                let (k, t) = v.split_once('=').ok_or("--override needs KEY=VALUE")?;
                overrides.push((k.to_string(), Token::parse(t)));
            }
            "--scale120" => o.scale120 = val("--scale120")?.parse().ok(),
            "--apply" => o.apply = true,
            "--clipboard" => o.clipboard = true,
            "--snapshot" => o.snapshot = Some(val("--snapshot")?.into()),
            "-h" | "--help" => {
                println!(
                    "usage: luneo-edit FILE [--out PATH] [--objects JSON] [--theme T] [--override K=V]… [--scale120 N] [--clipboard]\n       \
                     luneo-edit --apply FILE --out PATH < doc.json\n       luneo-edit FILE --snapshot DIR"
                );
                std::process::exit(0);
            }
            s if !s.starts_with("--") && o.file.is_none() => o.file = Some(s.into()),
            _ => return Err(format!("unknown argument {a}")),
        }
    }
    o.theme = *theme::theme(theme_name);
    for (k, v) in overrides {
        if let Err(e) = theme::apply_override(&mut o.theme, &k, &v) {
            eprintln!("luneo-edit: {e}");
        }
    }
    Ok(o)
}

/// `<stem>-annotated.png` next to `file` (an already annotated file is overwritten).
fn default_out(file: &Path) -> PathBuf {
    let stem = file.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "image".into());
    let dir = file.parent().unwrap_or(Path::new("."));
    if stem.ends_with("-annotated") {
        return dir.join(format!("{stem}.png"));
    }
    let p = dir.join(format!("{stem}-annotated.png"));
    if !p.exists() {
        return p;
    }
    (2..).map(|i| dir.join(format!("{stem}-annotated-{i}.png"))).find(|p| !p.exists()).expect("a free name")
}

fn emit(v: serde_json::Value) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{v}");
    let _ = out.flush();
}

fn main() {
    let opts = match parse_args() {
        Ok(o) => o,
        Err(e) => {
            eprintln!("luneo-edit: {e}");
            std::process::exit(2);
        }
    };
    let r = if opts.apply { apply(&opts) } else { run(opts) };
    if let Err(e) = r {
        eprintln!("luneo-edit: {e}");
        std::process::exit(1);
    }
}

fn load_doc(path: Option<&Path>, stdin: bool, img: &Img, accent: Rgba) -> Result<Doc, String> {
    let text = match (path, stdin) {
        (Some(p), _) => std::fs::read_to_string(p).map_err(|e| format!("{}: {e}", p.display()))?,
        (None, true) => std::io::read_to_string(std::io::stdin()).map_err(|e| format!("stdin: {e}"))?,
        (None, false) => return Ok(Doc::default()),
    };
    let j: model::JsonDoc = serde_json::from_str(&text).map_err(|e| format!("objects: {e}"))?;
    j.into_doc(img.w, img.h, accent)
}

/// Headless: image + JSON document → PNG.
fn apply(o: &Opts) -> Result<(), String> {
    let file = o.file.as_ref().ok_or("--apply needs an image file")?;
    let out = o.out.as_ref().ok_or("--apply needs --out")?;
    let img = image::load(file)?;
    let doc = load_doc(o.objects.as_deref(), true, &img, o.theme.accent)?;
    let mut fonts = cpu::Fonts::new(FONT_FILES);
    let res = image::render(&img, &doc, &mut fonts, model::unit(img.w, img.h))?;
    image::write_png(&res, out)?;
    emit(serde_json::json!({ "event": "saved", "path": out, "w": res.w, "h": res.h, "copy": false, "close": true }));
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Btn {
    Tool(Tool),
    Color(usize),
    Width(usize),
    Undo,
    Redo,
    Copy,
    Save,
    Done,
}

impl Btn {
    fn tip(self) -> String {
        match self {
            Btn::Tool(t) => format!("{} ({})", t.name(), t.key().to_ascii_uppercase()),
            Btn::Color(i) => format!("Colour ({})", i + 1),
            Btn::Width(i) => ["Thin", "Medium", "Thick"][i].to_string(),
            Btn::Undo => "Undo (Ctrl+Z)".into(),
            Btn::Redo => "Redo (Ctrl+Shift+Z)".into(),
            Btn::Copy => "Copy (Ctrl+C)".into(),
            Btn::Save => "Save (Ctrl+S)".into(),
            Btn::Done => "Save, copy and close (Enter)".into(),
        }
    }
}

/// Toolbar layout: buttons with their boxes, the bar's box, the x of the group separators.
type Bar = (Vec<(Btn, [f32; 4])>, [f32; 4], Vec<f32>);

/// Toolbar buttons and their boxes for a window `lw` wide.
fn toolbar(lw: f32) -> Bar {
    let groups: [Vec<Btn>; 5] = [
        Tool::ALL.iter().map(|t| Btn::Tool(*t)).collect(),
        (0..6).map(Btn::Color).collect(),
        (0..3).map(Btn::Width).collect(),
        vec![Btn::Undo, Btn::Redo],
        vec![Btn::Copy, Btn::Save, Btn::Done],
    ];
    let gap = 4.0;
    let sep = 14.0;
    let n: usize = groups.iter().map(|g| g.len()).sum();
    let width = n as f32 * BTN + (n - groups.len()) as f32 * gap + (groups.len() - 1) as f32 * sep + 16.0;
    let x0 = ((lw - width) / 2.0).max(8.0);
    let mut x = x0 + 8.0;
    let y = BAR_Y + (BAR_H - BTN) / 2.0;
    let mut out = Vec::new();
    let mut seps = Vec::new();
    for (gi, g) in groups.iter().enumerate() {
        if gi > 0 {
            seps.push(x - gap + sep / 2.0);
            x += sep - gap;
        }
        for b in g {
            out.push((*b, [x, y, BTN, BTN]));
            x += BTN + gap;
        }
    }
    (out, [x0, BAR_Y, width, BAR_H], seps)
}

fn inside(r: [f32; 4], x: f32, y: f32) -> bool {
    x >= r[0] && x < r[0] + r[2] && y >= r[1] && y < r[1] + r[3]
}

enum Drag {
    None,
    /// Drawing the draft object.
    Draw,
    /// Moving the selected object; whether it moved yet (history pushed).
    Move { last: Pt, moved: bool },
    Pan { last: (f32, f32) },
    Crop { start: Pt },
}

struct View {
    /// Logical px per image px.
    k: f32,
    /// Logical position of the image origin.
    ox: f32,
    oy: f32,
    /// The user zoomed or panned: keep the view on resize.
    manual: bool,
}

struct App {
    qh: QueueHandle<App>,
    handle: LoopHandle<'static, App>,
    registry_state: RegistryState,
    output_state: OutputState,
    seat_state: SeatState,
    compositor: CompositorState,
    xdg: XdgShell,
    frac_mgr: Option<wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1>,
    viewporter: Option<wp_viewporter::WpViewporter>,
    dmabuf: DmabufState,
    syncobj: Option<wp_linux_drm_syncobj_manager_v1::WpLinuxDrmSyncobjManagerV1>,
    /// For the renderer's wl_shm path (B-134).
    shm: Option<wl_shm::WlShm>,
    cursor_mgr: Option<CursorShapeManager>,
    feedback: Option<DmabufFeedback>,
    renderer: Option<Renderer>,
    /// Compositor device and modifiers, to make a new renderer after a lost device.
    gpu_target: (Option<u64>, Vec<u64>),
    keyboard: Option<wl_keyboard::WlKeyboard>,
    pointer: Option<(wl_pointer::WlPointer, Option<WpCursorShapeDeviceV1>)>,
    pointer_serial: u32,
    mods: Modifiers,

    window: Option<Window>,
    viewport: Option<wp_viewport::WpViewport>,
    frac: Option<wp_fractional_scale_v1::WpFractionalScaleV1>,
    sync: Option<wp_linux_drm_syncobj_surface_v1::WpLinuxDrmSyncobjSurfaceV1>,
    scale120: u32,
    logical: (u32, u32),
    configured: bool,
    pool: ImagePool,
    /// Timeline None: wl_shm buffer.
    buffers: HashMap<u64, (wl_buffer::WlBuffer, Option<Timeline>)>,
    frame_pending: bool,
    dirty: bool,
    /// (source rect, physical size) of the uploaded view texture.
    view_tex: Option<([i64; 4], u32, u32)>,

    theme: Theme,
    out: PathBuf,
    img: Img,
    unit: f32,
    doc: Doc,
    hist: History,
    /// The document as last saved (or loaded): changed = differs from it.
    saved_doc: Doc,
    tool: Tool,
    color: usize,
    width: usize,
    selected: Option<usize>,
    editing: Option<usize>,
    draft: Option<Obj>,
    crop_draft: Option<[f32; 4]>,
    drag: Drag,
    /// Where the current drawing drag started (image px).
    drag_start: Pt,
    space: bool,
    pointer_at: (f32, f32),
    hover: Option<Btn>,
    text_boxes: Vec<(usize, f32, f32)>,
    view: View,
    note: Option<(String, Instant)>,
    note_timer: Option<calloop::RegistrationToken>,
    confirm_discard: bool,
    fonts: Option<cpu::Fonts>,
    exit: bool,
    /// The image came from the clipboard: saving and closing put the result back there.
    clipboard: bool,
}

fn run(o: Opts) -> Result<(), String> {
    let file = o.file.clone().ok_or("no image file given")?;
    let img = image::load(&file)?;
    let doc = load_doc(o.objects.as_deref(), false, &img, o.theme.accent)?;
    let out = o.out.clone().unwrap_or_else(|| default_out(&file));

    let conn = Connection::connect_to_env().map_err(|e| format!("no Wayland display: {e}"))?;
    let (globals, event_queue) = registry_queue_init::<App>(&conn).map_err(|e| e.to_string())?;
    let qh = event_queue.handle();
    let mut event_loop: EventLoop<App> = EventLoop::try_new().map_err(|e| e.to_string())?;
    let handle = event_loop.handle();
    WaylandSource::new(conn.clone(), event_queue).insert(handle.clone()).map_err(|e| e.to_string())?;

    let unit = model::unit(img.w, img.h);
    let mut app = App {
        qh: qh.clone(),
        handle: handle.clone(),
        registry_state: RegistryState::new(&globals),
        output_state: OutputState::new(&globals, &qh),
        seat_state: SeatState::new(&globals, &qh),
        compositor: CompositorState::bind(&globals, &qh).map_err(|_| "compositor lacks wl_compositor")?,
        xdg: XdgShell::bind(&globals, &qh).map_err(|_| "compositor lacks xdg-shell")?,
        frac_mgr: globals.bind(&qh, 1..=1, GlobalData).ok(),
        viewporter: globals.bind(&qh, 1..=1, GlobalData).ok(),
        dmabuf: DmabufState::new(&globals, &qh),
        syncobj: globals.bind(&qh, 1..=1, GlobalData).ok(),
        shm: globals.bind(&qh, 1..=1, GlobalData).ok(),
        cursor_mgr: CursorShapeManager::bind(&globals, &qh).ok(),
        feedback: None,
        renderer: None,
        gpu_target: (None, Vec::new()),
        keyboard: None,
        pointer: None,
        pointer_serial: 0,
        mods: Modifiers::default(),
        window: None,
        viewport: None,
        frac: None,
        sync: None,
        scale120: o.scale120.unwrap_or(120),
        logical: (0, 0),
        configured: false,
        pool: ImagePool::default(),
        buffers: HashMap::new(),
        frame_pending: false,
        dirty: true,
        view_tex: None,
        theme: o.theme,
        out,
        img,
        unit,
        // Objects handed in (an agent's annotation) are already in the output file.
        saved_doc: if o.objects.is_some() { doc.clone() } else { Doc::default() },
        doc,
        hist: History::default(),
        tool: Tool::Arrow,
        color: 1,
        width: 1,
        selected: None,
        editing: None,
        draft: None,
        crop_draft: None,
        drag: Drag::None,
        drag_start: (0.0, 0.0),
        space: false,
        pointer_at: (0.0, 0.0),
        hover: None,
        text_boxes: Vec::new(),
        view: View { k: 1.0, ox: 0.0, oy: 0.0, manual: false },
        note: None,
        note_timer: None,
        confirm_discard: false,
        fonts: None,
        exit: false,
        clipboard: o.clipboard,
    };
    let r = app.init_gpu(&mut event_loop)?;
    app.renderer = Some(r);

    if let Some(dir) = o.snapshot.clone() {
        return app.snapshot(&dir);
    }

    let surface = app.compositor.create_surface(&qh);
    app.frac = app.frac_mgr.as_ref().map(|m| m.get_fractional_scale(&surface, &qh, GlobalData));
    app.viewport = app.viewporter.as_ref().map(|v| v.get_viewport(&surface, &qh, GlobalData));
    app.update_sync(&surface);
    let w = app.xdg.create_window(surface, WindowDecorations::RequestServer, &qh);
    w.set_app_id(APP_ID);
    let name = file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    w.set_title(format!("Annotate – {name}"));
    w.set_min_size(Some(((toolbar(f32::MAX / 4.0).1[2] + 16.0) as u32, 420)));
    w.commit();
    app.window = Some(w);

    while !app.exit {
        event_loop.dispatch(None, &mut app).map_err(|e| e.to_string())?;
    }
    emit(serde_json::json!({ "event": "closed" }));
    Ok(())
}

impl App {
    fn init_gpu(&mut self, event_loop: &mut EventLoop<'static, App>) -> Result<Renderer, String> {
        let feedback = self.dmabuf.get_default_feedback(&self.qh).is_ok();
        let t = Instant::now();
        while feedback && self.feedback.is_none() && t.elapsed() < Duration::from_secs(2) {
            event_loop.dispatch(Some(Duration::from_millis(50)), self).map_err(|e| e.to_string())?;
        }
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
        let r = Renderer::new(dev, &mods, FONT_FILES);
        self.gpu_target = (dev, mods);
        r
    }

    /// The Vulkan device is gone: drop its images and start over on a new one (the document
    /// lives on the CPU, so nothing is lost).
    fn gpu_lost(&mut self) {
        eprintln!("luneo-edit: GPU device lost; restarting the renderer");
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
                // The new device may present the other way (dmabuf ↔ shm).
                if let Some(surface) = self.window.as_ref().map(|w| w.wl_surface().clone()) {
                    self.update_sync(&surface);
                }
                // From the loop, not from inside `present`.
                self.handle.insert_idle(|app| app.redraw());
            }
            Err(e) => eprintln!("luneo-edit: no renderer ({e}); the window stays as it is, saving still works"),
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

    fn scale(&self) -> f32 {
        self.scale120 as f32 / 120.0
    }

    /// Image area (logical): below the toolbar, above the footer.
    fn area(&self) -> [f32; 4] {
        let (lw, lh) = (self.logical.0 as f32, self.logical.1 as f32);
        let top = BAR_Y + BAR_H + 10.0;
        [12.0, top, (lw - 24.0).max(1.0), (lh - top - FOOT_H - 6.0).max(1.0)]
    }

    fn fit(&mut self) {
        let a = self.area();
        let k = (a[2] / self.img.w as f32).min(a[3] / self.img.h as f32).min(1.0 / self.scale());
        self.view.k = k;
        self.view.ox = a[0] + (a[2] - self.img.w as f32 * k) / 2.0;
        self.view.oy = a[1] + (a[3] - self.img.h as f32 * k) / 2.0;
        self.view.manual = false;
    }

    fn xf(&self) -> Xf {
        Xf { k: self.view.k, ox: self.view.ox, oy: self.view.oy }
    }

    fn to_img(&self, x: f32, y: f32) -> Pt {
        ((x - self.view.ox) / self.view.k, (y - self.view.oy) / self.view.k)
    }

    fn changed(&self) -> bool {
        self.doc != self.saved_doc
    }

    fn redraw(&mut self) {
        self.dirty = true;
        if !self.frame_pending {
            self.present();
        }
    }

    fn set_note(&mut self, text: impl Into<String>) {
        self.note = Some((text.into(), Instant::now()));
        if let Some(t) = self.note_timer.take() {
            self.handle.remove(t);
        }
        self.note_timer = self
            .handle
            .insert_source(Timer::from_duration(NOTE), |_, _, app: &mut App| {
                app.note_timer = None;
                app.note = None;
                app.redraw();
                TimeoutAction::Drop
            })
            .ok();
        self.redraw();
    }

    /// Puts the visible part of the image at the window's pixel size as texture. Returns the
    /// logical box it is drawn at.
    fn update_view_texture(&mut self) -> Option<[f32; 4]> {
        let s = self.scale();
        let a = self.area();
        let (k, ox, oy) = (self.view.k, self.view.ox, self.view.oy);
        // Image box ∩ area, on whole physical pixels.
        let x0 = (ox.max(a[0]) * s).round();
        let y0 = (oy.max(a[1]) * s).round();
        let x1 = ((ox + self.img.w as f32 * k).min(a[0] + a[2]) * s).round();
        let y1 = ((oy + self.img.h as f32 * k).min(a[1] + a[3]) * s).round();
        if x1 - x0 < 1.0 || y1 - y0 < 1.0 {
            return None;
        }
        let (dw, dh) = ((x1 - x0) as u32, (y1 - y0) as u32);
        // Source rect in image px (k is logical per image px; physical = logical × s).
        let sx = ((x0 / s - ox) / k) as f64;
        let sy = ((y0 / s - oy) / k) as f64;
        let sw = ((x1 - x0) / s / k) as f64;
        let sh = ((y1 - y0) / s / k) as f64;
        let id = [(sx * 64.0) as i64, (sy * 64.0) as i64, (sw * 64.0) as i64, (sh * 64.0) as i64];
        let r = self.renderer.as_mut()?;
        if self.view_tex != Some((id, dw, dh)) {
            if let Some((_, w, h)) = self.view_tex.take() {
                r.drop_image((VIEW_KEY, w, h));
            }
            let px = image::view(&self.img, sx, sy, sw, sh, dw, dh);
            if !r.put_image((VIEW_KEY, dw, dh), px) {
                return None;
            }
            self.view_tex = Some((id, dw, dh));
        }
        Some([x0 / s, y0 / s, dw as f32 / s, dh as f32 / s])
    }

    /// Builds the frame into the renderer's canvas.
    fn paint(&mut self) {
        let (lw, lh) = (self.logical.0 as f32, self.logical.1 as f32);
        let view_box = self.update_view_texture();
        let s = self.scale();
        let xf = self.xf();
        let t = self.theme;
        let unit = self.unit;
        let hover = self.hover;
        let (tool, color, width) = (self.tool, self.color, self.width);
        let colors = model::colors(t.accent);
        let area = self.area();
        let Some(r) = self.renderer.as_mut() else { return };
        let mut c = r.canvas(s);
        c.rect(0.0, 0.0, lw, lh, t.surface);
        // Checkerboard-free backdrop under the image: transparent images show the surface tint.
        let img_box = [xf.ox, xf.oy, self.img.w as f32 * xf.k, self.img.h as f32 * xf.k];
        if let Some(sh) = t.shadow {
            c.shadow(img_box[0], img_box[1] + sh.dy, img_box[2], img_box[3], 0.0, sh.blur.min(12.0), sh.color);
        }
        if let Some(b) = view_box {
            c.image(b[0], b[1], b[2], b[3], 0.0, VIEW_KEY);
        }
        let src = self.img.src();
        self.text_boxes = paint::draw_doc(&mut c, &self.doc.objs, xf, &src, unit, self.editing);
        if let Some(d) = &self.draft {
            paint::draw_obj(&mut c, d, xf, &src, unit, false);
        }
        // Crop: dim outside, outline inside.
        let crop = self.crop_draft.or(self.doc.crop);
        if let Some(cr) = crop {
            let q = xf.r(cr);
            let dim = Rgba(0, 0, 0, 150);
            let [ix, iy, iw, ih] = img_box;
            c.rect(ix, iy, iw, (q[1] - iy).max(0.0), dim);
            c.rect(ix, q[1] + q[3], iw, (iy + ih - q[1] - q[3]).max(0.0), dim);
            c.rect(ix, q[1], (q[0] - ix).max(0.0), q[3], dim);
            c.rect(q[0] + q[2], q[1], (ix + iw - q[0] - q[2]).max(0.0), q[3], dim);
            c.border(q[0] - 1.0, q[1] - 1.0, q[2] + 2.0, q[3] + 2.0, 0.0, 1.5, t.accent);
        }
        // Selection outline.
        if let Some(i) = self.selected
            && let Some(o) = self.doc.objs.get(i)
        {
            let b = bbox(o, &self.text_boxes, i);
            let q = xf.r(b);
            let m = 5.0;
            c.border(q[0] - m, q[1] - m, q[2] + 2.0 * m, q[3] + 2.0 * m, 4.0, 1.5, t.accent);
        }
        // Clip to the image area: cover what reaches beyond it (zoomed in) with the window colour.
        let [ax, ay, aw, ah] = area;
        c.rect(0.0, 0.0, lw, ay, t.surface);
        c.rect(0.0, ay + ah, lw, (lh - ay - ah).max(0.0), t.surface);
        c.rect(0.0, ay, ax, ah, t.surface);
        c.rect(ax + aw, ay, (lw - ax - aw).max(0.0), ah, t.surface);

        // Toolbar.
        let (btns, bar, seps) = toolbar(lw);
        if let Some(sh) = t.shadow {
            c.shadow(bar[0], bar[1] + sh.dy, bar[2], bar[3], t.radius, sh.blur, sh.color);
        }
        c.rrect(bar[0], bar[1], bar[2], bar[3], t.radius.max(6.0), t.surface_2);
        c.border(bar[0], bar[1], bar[2], bar[3], t.radius.max(6.0), t.border.max(1.0), t.line);
        for x in seps {
            c.rect(x, bar[1] + 10.0, 1.0, bar[3] - 20.0, t.line);
        }
        let icon = |size: f32| Font { family: ICON_FONT, size, weight: 400 };
        for (b, r) in &btns {
            let active = match b {
                Btn::Tool(x) => *x == tool,
                Btn::Color(i) => *i == color,
                Btn::Width(i) => *i == width,
                _ => false,
            };
            let disabled = match b {
                Btn::Undo => !self.hist.can_undo(),
                Btn::Redo => !self.hist.can_redo(),
                _ => false,
            };
            if active && matches!(b, Btn::Tool(_)) {
                c.rrect(r[0], r[1], r[2], r[3], t.radius.min(8.0), t.accent);
            } else if hover == Some(*b) && !disabled {
                c.rrect(r[0], r[1], r[2], r[3], t.radius.min(8.0), t.surface_hi);
            }
            let fg = if active && matches!(b, Btn::Tool(_)) {
                t.on_accent
            } else if disabled {
                t.faint
            } else {
                t.text
            };
            let (cx, cy) = (r[0] + r[2] / 2.0, r[1] + r[3] / 2.0);
            match b {
                Btn::Color(i) => {
                    let rad = if active { 10.0 } else { 8.0 };
                    if active {
                        c.rrect(cx - 13.0, cy - 13.0, 26.0, 26.0, 13.0, t.text);
                        c.rrect(cx - 11.5, cy - 11.5, 23.0, 23.0, 11.5, t.surface_2);
                    }
                    c.rrect(cx - rad, cy - rad, 2.0 * rad, 2.0 * rad, rad, colors[*i]);
                }
                Btn::Width(i) => {
                    let d = [4.0, 8.0, 13.0][*i];
                    let col = if active { t.accent } else { t.muted };
                    c.rrect(cx - d / 2.0, cy - d / 2.0, d, d, d / 2.0, col);
                }
                _ => {
                    let g = match b {
                        Btn::Tool(x) => x.icon(),
                        Btn::Undo => "\u{f054c}",
                        Btn::Redo => "\u{f044e}",
                        Btn::Copy => "\u{f018f}",
                        Btn::Save => "\u{f0193}",
                        Btn::Done => "\u{f012c}",
                        _ => "",
                    };
                    let f = icon(18.0);
                    let w = c.measure(g, f);
                    c.text(cx - w / 2.0, cy, g, f, fg);
                }
            }
        }

        // Footer: tooltip / note / hints, zoom and size.
        let fy = lh - FOOT_H / 2.0 - 4.0;
        let small = Font { family: t.font_ui, size: t.fs_small, weight: 400 };
        let (msg, col) = if self.confirm_discard {
            ("Unsaved changes: Esc again discards them, Enter saves".to_string(), t.warn)
        } else if let Some((n, _)) = &self.note {
            (n.clone(), t.text)
        } else if let Some(b) = hover {
            (b.tip(), t.text)
        } else if self.editing.is_some() {
            ("Type the text · Shift+Enter new line · Enter or Esc to finish".to_string(), t.muted)
        } else {
            let h = match tool {
                Tool::Select => "Click an object to select it · drag to move · Del removes",
                Tool::Crop => "Drag the part to keep · Esc removes the crop",
                Tool::Number => "Click to place the next number",
                Tool::Text => "Click to place text, click a text to edit it",
                _ if self.clipboard => "Drag to draw · wheel zooms · Enter or closing copies back to the clipboard",
                _ => "Drag to draw · wheel zooms · Space+drag pans · Enter saves and copies",
            };
            (h.to_string(), t.muted)
        };
        c.text(16.0, fy, &msg, small, col);
        let (cw, ch) = {
            let (_, _, w, h) = image::crop_box(&self.img, self.doc.crop);
            (w, h)
        };
        let info = format!("{} × {} · {:.0} %", cw, ch, xf.k * s * 100.0);
        let iw = c.measure(&info, small);
        c.text(lw - 16.0 - iw, fy, &info, small, t.muted);
        let _ = c;
    }

    fn present(&mut self) {
        if !self.configured || self.logical.0 == 0 || self.renderer.is_none() {
            return;
        }
        let s = self.scale();
        let (lw, lh) = self.logical;
        let (w, h) = ((lw as f32 * s).round() as u32, (lh as f32 * s).round() as u32);
        self.paint();
        let r = self.renderer.as_mut().expect("renderer");
        let frame = match r.try_render(&mut self.pool, w, h) {
            Ok(f) => f,
            Err(RenderError::Lost) => return self.gpu_lost(),
            Err(e) => {
                // Nothing submitted; `dirty` stays set and the next event draws again.
                eprintln!("luneo-edit: frame skipped ({e})");
                return;
            }
        };
        let _ = r.take_missing();
        for id in self.pool.take_freed() {
            if let Some((b, t)) = self.buffers.remove(&id) {
                b.destroy();
                if let Some(t) = t {
                    t.destroy();
                }
            }
        }
        let Some(win) = &self.window else { return };
        if let Some(new) = frame.new {
            let entry = match &new.buf {
                NewBuffer::Dmabuf { modifier, planes, timeline } => {
                    let Some(syncobj) = &self.syncobj else { return };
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
                    (buffer, Some(syncobj.import_timeline(timeline.as_fd(), &self.qh, GlobalData)))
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
            Some(v) => v.set_destination(lw as i32, lh as i32),
            None => surface.set_buffer_scale(s.ceil() as i32),
        }
        match (&self.sync, timeline) {
            (Some(sync), Some(timeline)) => {
                sync.set_acquire_point(timeline, (frame.acquire >> 32) as u32, frame.acquire as u32);
                sync.set_release_point(timeline, (frame.release >> 32) as u32, frame.release as u32);
            }
            (None, None) => {}
            // A dmabuf needs explicit sync here (no implicit-sync fallback in the editor).
            _ => return,
        }
        surface.attach(Some(buffer), 0, 0);
        surface.damage_buffer(0, 0, w as i32, h as i32);
        surface.frame(&self.qh, smithay_client_toolkit::compositor::FrameCallbackData(surface.clone()));
        surface.commit();
        self.frame_pending = true;
        self.dirty = false;
    }

    /// GPU frame and CPU export as PAM files (checks without a screen).
    fn snapshot(&mut self, dir: &Path) -> Result<(), String> {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        self.logical = (1400, 900);
        self.fit();
        self.hover = Some(Btn::Tool(Tool::Arrow));
        // Twice: the first frame lays out text boxes.
        for _ in 0..2 {
            self.paint();
        }
        let s = self.scale();
        let (w, h) = ((1400.0 * s).round() as u32, (900.0 * s).round() as u32);
        let r = self.renderer.as_mut().expect("renderer");
        let px = r.snapshot(w, h)?;
        write_pam(&dir.join("window.pam"), w, h, &px)?;
        let fonts = self.fonts.get_or_insert_with(|| cpu::Fonts::new(FONT_FILES));
        let res = image::render(&self.img, &self.doc, fonts, self.unit)?;
        write_pam(&dir.join("export.pam"), res.w, res.h, &res.px)?;
        println!("{}", dir.display());
        Ok(())
    }

    fn export(&mut self) -> Result<Img, String> {
        self.commit_text();
        let fonts = self.fonts.get_or_insert_with(|| cpu::Fonts::new(FONT_FILES));
        image::render(&self.img, &self.doc, fonts, self.unit)
    }

    fn save(&mut self, copy: bool, close: bool) {
        let r = self.export().and_then(|img| image::write_png(&img, &self.out));
        match r {
            Ok(()) => {
                self.saved_doc = self.doc.clone();
                emit(serde_json::json!({ "event": "saved", "path": self.out, "copy": copy, "close": close }));
                if close {
                    self.exit = true;
                } else {
                    let name = self.out.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    self.set_note(format!("Saved {name}"));
                }
            }
            Err(e) => {
                eprintln!("luneo-edit: save: {e}");
                self.set_note(format!("Saving failed: {e}"));
            }
        }
    }

    fn copy(&mut self) {
        let dir = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
        let path = dir.join(format!("luneo-edit-{}.png", std::process::id()));
        match self.export().and_then(|img| image::write_png(&img, &path)) {
            Ok(()) => {
                emit(serde_json::json!({ "event": "copy", "path": path }));
                self.set_note("Copied to the clipboard");
            }
            Err(e) => self.set_note(format!("Copy failed: {e}")),
        }
    }

    fn cur_color(&self) -> Rgba {
        model::colors(self.theme.accent)[self.color]
    }

    fn cur_width(&self) -> f32 {
        model::widths(self.unit)[self.width]
    }

    /// Ends text editing; an empty text object is dropped.
    fn commit_text(&mut self) {
        let Some(i) = self.editing.take() else { return };
        if matches!(self.doc.objs.get(i), Some(Obj { shape: Shape::Text { text, .. }, .. }) if text.trim().is_empty()) {
            self.hist.discard(&mut self.doc);
            self.selected = None;
        }
        self.redraw();
    }

    fn set_tool(&mut self, t: Tool) {
        self.commit_text();
        self.tool = t;
        if t != Tool::Select {
            self.selected = None;
        }
        self.update_cursor();
        self.redraw();
    }

    fn update_cursor(&self) {
        let Some((_, Some(dev))) = &self.pointer else { return };
        let (x, y) = self.pointer_at;
        let shape = if self.hover.is_some() || inside(toolbar(self.logical.0 as f32).1, x, y) {
            wp_cursor_shape_device_v1::Shape::Default
        } else if self.space || matches!(self.drag, Drag::Pan { .. }) {
            wp_cursor_shape_device_v1::Shape::Grabbing
        } else {
            match self.tool {
                Tool::Select => {
                    if matches!(self.drag, Drag::Move { .. }) {
                        wp_cursor_shape_device_v1::Shape::Move
                    } else {
                        wp_cursor_shape_device_v1::Shape::Default
                    }
                }
                Tool::Text => wp_cursor_shape_device_v1::Shape::Text,
                _ => wp_cursor_shape_device_v1::Shape::Crosshair,
            }
        };
        dev.set_shape(self.pointer_serial, shape);
    }

    /// Colour or width picked: also applies to the selected object.
    fn style_changed(&mut self) {
        let (col, w) = (self.cur_color(), self.cur_width());
        if let Some(i) = self.selected.or(self.editing)
            && let Some(o) = self.doc.objs.get(i)
            && (o.color != col || o.width != w)
        {
            if self.editing.is_none() {
                self.hist.push(&self.doc);
            }
            let o = &mut self.doc.objs[i];
            o.color = col;
            o.width = w;
        }
        self.redraw();
    }

    fn button(&mut self, b: Btn) {
        match b {
            Btn::Tool(t) => self.set_tool(t),
            Btn::Color(i) => {
                self.color = i;
                self.style_changed();
            }
            Btn::Width(i) => {
                self.width = i;
                self.style_changed();
            }
            Btn::Undo => self.undo(),
            Btn::Redo => self.redo(),
            Btn::Copy => self.copy(),
            Btn::Save => self.save(self.clipboard, false),
            Btn::Done => self.save(true, true),
        }
    }

    fn undo(&mut self) {
        self.commit_text();
        if self.hist.undo(&mut self.doc) {
            self.selected = None;
        }
        self.redraw();
    }

    fn redo(&mut self) {
        self.commit_text();
        if self.hist.redo(&mut self.doc) {
            self.selected = None;
        }
        self.redraw();
    }

    fn zoom_at(&mut self, factor: f32, x: f32, y: f32) {
        let a = self.area();
        let fit = (a[2] / self.img.w as f32).min(a[3] / self.img.h as f32);
        let k = (self.view.k * factor).clamp(fit.min(0.05) * 0.5, 16.0 / self.scale());
        let f = k / self.view.k;
        self.view.ox = x - (x - self.view.ox) * f;
        self.view.oy = y - (y - self.view.oy) * f;
        self.view.k = k;
        self.view.manual = true;
        self.redraw();
    }

    fn hit(&self, p: Pt) -> Option<usize> {
        let tol = 4.0 / self.view.k;
        (0..self.doc.objs.len()).rev().find(|&i| {
            let tb = self.text_boxes.iter().find(|b| b.0 == i).map(|b| (b.1, b.2));
            self.doc.objs[i].hit(p, tol, tb)
        })
    }

    fn press(&mut self, x: f32, y: f32, button: u32) {
        self.confirm_discard = false;
        if button == 0x112 || (button == 0x110 && self.space) {
            self.drag = Drag::Pan { last: (x, y) };
            self.update_cursor();
            return;
        }
        if button != 0x110 {
            return;
        }
        let (btns, bar, _) = toolbar(self.logical.0 as f32);
        if let Some((b, _)) = btns.iter().find(|(_, r)| inside(*r, x, y)) {
            self.button(*b);
            return;
        }
        if inside(bar, x, y) {
            return;
        }
        let p = self.to_img(x, y);
        let (color, width) = (self.cur_color(), self.cur_width());
        match self.tool {
            Tool::Select => {
                self.commit_text();
                self.selected = self.hit(p);
                if let Some(i) = self.selected {
                    // Toolbar shows the selected object's style.
                    let o = &self.doc.objs[i];
                    if let Some(ci) = model::colors(self.theme.accent).iter().position(|c| *c == o.color) {
                        self.color = ci;
                    }
                    if let Some(wi) = model::widths(self.unit).iter().position(|w| *w == o.width) {
                        self.width = wi;
                    }
                    self.drag = Drag::Move { last: p, moved: false };
                }
            }
            Tool::Text => {
                if let Some(i) = self.editing {
                    // Click outside the text being typed finishes it.
                    let inside_it = self.hit(p) == Some(i);
                    self.commit_text();
                    if !inside_it {
                        self.redraw();
                        return;
                    }
                }
                if let Some(i) = self.hit(p).filter(|&i| matches!(self.doc.objs[i].shape, Shape::Text { .. })) {
                    self.hist.push(&self.doc);
                    self.editing = Some(i);
                } else {
                    self.hist.push(&self.doc);
                    let fs = width * model::TEXT_PER_WIDTH;
                    self.doc.objs.push(Obj { shape: Shape::Text { at: (p.0, p.1 - fs * 0.6), text: String::new() }, color, width });
                    self.editing = Some(self.doc.objs.len() - 1);
                }
            }
            Tool::Number => {
                self.hist.push(&self.doc);
                let n = self.doc.next_number();
                self.doc.objs.push(Obj { shape: Shape::Number { at: p, n }, color, width });
            }
            Tool::Crop => {
                self.drag = Drag::Crop { start: p };
                self.crop_draft = Some([p.0, p.1, 0.0, 0.0]);
            }
            Tool::Arrow | Tool::Rect | Tool::Pen | Tool::Pixelate | Tool::Highlight => {
                let shape = match self.tool {
                    Tool::Arrow => Shape::Arrow { from: p, to: p },
                    Tool::Rect => Shape::Rect { r: [p.0, p.1, 0.0, 0.0] },
                    Tool::Pen => Shape::Pen { pts: vec![p] },
                    Tool::Pixelate => Shape::Pixelate { r: [p.0, p.1, 0.0, 0.0] },
                    _ => Shape::Highlight { from: p, to: p },
                };
                self.draft = Some(Obj { shape, color, width });
                self.drag = Drag::Draw;
                self.drag_start = p;
            }
        }
        self.update_cursor();
        self.redraw();
    }

    fn motion(&mut self, x: f32, y: f32) {
        self.pointer_at = (x, y);
        let hover = toolbar(self.logical.0 as f32).0.into_iter().find(|(_, r)| inside(*r, x, y)).map(|(b, _)| b);
        if hover != self.hover {
            self.hover = hover;
            self.update_cursor();
            self.redraw();
        }
        let p = self.to_img(x, y);
        let start = self.drag_start;
        match &mut self.drag {
            Drag::None => {}
            Drag::Pan { last } => {
                self.view.ox += x - last.0;
                self.view.oy += y - last.1;
                *last = (x, y);
                self.view.manual = true;
                self.redraw();
            }
            Drag::Move { last, moved } => {
                let (dx, dy) = (p.0 - last.0, p.1 - last.1);
                *last = p;
                let first = !*moved;
                *moved = true;
                if first {
                    self.hist.push(&self.doc);
                }
                if let Some(i) = self.selected {
                    self.doc.objs[i].translate(dx, dy);
                }
                self.redraw();
            }
            Drag::Crop { start } => {
                let (iw, ih) = (self.img.w as f32, self.img.h as f32);
                let clamp = |q: Pt| (q.0.clamp(0.0, iw), q.1.clamp(0.0, ih));
                self.crop_draft = Some(model::norm(clamp(*start), clamp(p)));
                self.redraw();
            }
            Drag::Draw => {
                if let Some(d) = &mut self.draft {
                    match &mut d.shape {
                        Shape::Arrow { to, .. } | Shape::Highlight { to, .. } => *to = p,
                        Shape::Rect { r } | Shape::Pixelate { r } => *r = model::norm(start, p),
                        Shape::Pen { pts } => {
                            let last = *pts.last().expect("pen starts with a point");
                            // Skip points closer than ~1.5 logical px.
                            if ((p.0 - last.0).powi(2) + (p.1 - last.1).powi(2)).sqrt() * self.view.k >= 1.5 {
                                pts.push(p);
                            }
                        }
                        _ => {}
                    }
                }
                self.redraw();
            }
        }
    }

    fn release(&mut self, _x: f32, _y: f32) {
        match std::mem::replace(&mut self.drag, Drag::None) {
            Drag::Draw => {
                if let Some(d) = self.draft.take() {
                    let k = self.view.k;
                    let big = |a: Pt, b: Pt| ((a.0 - b.0).abs().max((a.1 - b.1).abs())) * k >= 4.0;
                    let keep = match &d.shape {
                        Shape::Arrow { from, to } | Shape::Highlight { from, to } => big(*from, *to),
                        Shape::Rect { r } | Shape::Pixelate { r } => r[2] * k >= 4.0 && r[3] * k >= 4.0,
                        Shape::Pen { pts } => !pts.is_empty(),
                        _ => true,
                    };
                    if keep {
                        self.hist.push(&self.doc);
                        self.doc.objs.push(d);
                    }
                }
            }
            Drag::Crop { .. } => {
                let k = self.view.k;
                let crop = self.crop_draft.take().filter(|r| r[2] * k >= 8.0 && r[3] * k >= 8.0);
                // A click without a drag changes nothing: no undo step.
                if crop != self.doc.crop {
                    self.hist.push(&self.doc);
                    self.doc.crop = crop;
                }
            }
            _ => {}
        }
        self.update_cursor();
        self.redraw();
    }

    fn key(&mut self, e: KeyEvent) {
        let ctrl = self.mods.ctrl;
        let shift = self.mods.shift;
        let sym = e.keysym;
        if sym != Keysym::Escape {
            self.confirm_discard = false;
        }
        // Typing into a text object.
        if let Some(i) = self.editing
            && !ctrl
        {
            let Some(Obj { shape: Shape::Text { text, .. }, .. }) = self.doc.objs.get_mut(i) else {
                self.editing = None;
                return;
            };
            match sym {
                Keysym::Escape => self.commit_text(),
                Keysym::Return | Keysym::KP_Enter if !shift => self.commit_text(),
                Keysym::Return | Keysym::KP_Enter => text.push('\n'),
                Keysym::BackSpace => {
                    text.pop();
                }
                _ => {
                    if let Some(u) = e.utf8.as_deref().filter(|u| u.chars().all(|c| !c.is_control())) {
                        text.push_str(u);
                    }
                }
            }
            self.redraw();
            return;
        }
        if ctrl {
            match sym {
                Keysym::z | Keysym::Z if shift => self.redo(),
                Keysym::z => self.undo(),
                Keysym::y => self.redo(),
                Keysym::c => self.copy(),
                Keysym::s => self.save(self.clipboard, false),
                Keysym::_0 => {
                    self.fit();
                    self.redraw();
                }
                _ => {}
            }
            return;
        }
        match sym {
            Keysym::Return | Keysym::KP_Enter => self.save(true, true),
            Keysym::Escape => {
                if self.drag_active() {
                    self.drag = Drag::None;
                    self.draft = None;
                    self.crop_draft = None;
                } else if self.selected.is_some() {
                    self.selected = None;
                } else if self.tool == Tool::Crop && self.doc.crop.is_some() {
                    self.hist.push(&self.doc);
                    self.doc.crop = None;
                } else if self.changed() && !self.confirm_discard {
                    self.confirm_discard = true;
                } else {
                    self.exit = true;
                }
                self.redraw();
            }
            Keysym::Delete | Keysym::BackSpace => {
                if let Some(i) = self.selected.take() {
                    self.hist.push(&self.doc);
                    self.doc.objs.remove(i);
                    self.redraw();
                }
            }
            Keysym::space => {
                self.space = true;
                self.update_cursor();
            }
            Keysym::plus | Keysym::equal | Keysym::KP_Add => {
                let (x, y) = self.center();
                self.zoom_at(1.25, x, y);
            }
            Keysym::minus | Keysym::KP_Subtract => {
                let (x, y) = self.center();
                self.zoom_at(0.8, x, y);
            }
            Keysym::_0 => {
                self.fit();
                self.redraw();
            }
            _ => {
                let ch = e.utf8.as_deref().and_then(|u| u.chars().next()).map(|c| c.to_ascii_lowercase());
                if let Some(t) = Tool::ALL.iter().find(|t| Some(t.key()) == ch) {
                    self.set_tool(*t);
                } else if let Some(d) = ch.and_then(|c| c.to_digit(10)).filter(|d| (1..=6).contains(d)) {
                    self.color = d as usize - 1;
                    self.style_changed();
                }
            }
        }
    }

    fn drag_active(&self) -> bool {
        !matches!(self.drag, Drag::None)
    }

    fn center(&self) -> (f32, f32) {
        let a = self.area();
        (a[0] + a[2] / 2.0, a[1] + a[3] / 2.0)
    }

    fn on_scale(&mut self, scale120: u32) {
        if scale120 != self.scale120 {
            self.scale120 = scale120;
            if !self.view.manual {
                self.fit();
            }
            self.redraw();
        }
    }
}

/// Object bounds in image px.
fn bbox(o: &Obj, boxes: &[(usize, f32, f32)], i: usize) -> [f32; 4] {
    let pts = |ps: &[Pt]| {
        let x0 = ps.iter().map(|p| p.0).fold(f32::MAX, f32::min);
        let y0 = ps.iter().map(|p| p.1).fold(f32::MAX, f32::min);
        let x1 = ps.iter().map(|p| p.0).fold(f32::MIN, f32::max);
        let y1 = ps.iter().map(|p| p.1).fold(f32::MIN, f32::max);
        [x0, y0, x1 - x0, y1 - y0]
    };
    let grow = |r: [f32; 4], m: f32| [r[0] - m, r[1] - m, r[2] + 2.0 * m, r[3] + 2.0 * m];
    match &o.shape {
        Shape::Arrow { from, to } => grow(pts(&[*from, *to]), o.width * 2.0),
        Shape::Highlight { from, to } => grow(pts(&[*from, *to]), o.width * model::HIGHLIGHT_PER_WIDTH / 2.0),
        Shape::Rect { r } => grow(*r, o.width / 2.0),
        Shape::Pixelate { r } => *r,
        Shape::Pen { pts: p } => grow(pts(p), o.width / 2.0),
        Shape::Text { at, .. } => {
            let (w, h) = boxes.iter().find(|b| b.0 == i).map(|b| (b.1, b.2)).unwrap_or((10.0, 10.0));
            [at.0, at.1, w, h]
        }
        Shape::Number { at, .. } => {
            let r = o.width * model::MARKER_PER_WIDTH;
            [at.0 - r, at.1 - r, 2.0 * r, 2.0 * r]
        }
    }
}

/// PAM (RGB_ALPHA) for checks.
fn write_pam(path: &Path, w: u32, h: u32, px: &[u8]) -> Result<(), String> {
    let mut f = std::fs::File::create(path).map_err(|e| format!("{}: {e}", path.display()))?;
    write!(f, "P7\nWIDTH {w}\nHEIGHT {h}\nDEPTH 4\nMAXVAL 255\nTUPLTYPE RGB_ALPHA\nENDHDR\n").map_err(|e| e.to_string())?;
    f.write_all(px).map_err(|e| e.to_string())
}

/// User data for the extra protocol objects.
struct GlobalData;

macro_rules! ignore_events {
    ($($t:ty),* $(,)?) => {$(
        impl Dispatch2<$t, App> for GlobalData {
            fn event(&self, _: &mut App, _: &$t, _: <$t as Proxy>::Event, _: &Connection, _: &QueueHandle<App>) {}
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

impl Dispatch2<wl_buffer::WlBuffer, App> for ShmRelease {
    fn event(&self, app: &mut App, buffer: &wl_buffer::WlBuffer, event: wl_buffer::Event, _: &Connection, _: &QueueHandle<App>) {
        if let wl_buffer::Event::Release = event
            && let Some(r) = &app.renderer
            && let Some((&id, _)) = app.buffers.iter().find(|(_, (b, _))| b == buffer)
        {
            r.buffer_released(&app.pool, id);
        }
    }
}

impl Dispatch2<wp_fractional_scale_v1::WpFractionalScaleV1, App> for GlobalData {
    fn event(
        &self,
        app: &mut App,
        _: &wp_fractional_scale_v1::WpFractionalScaleV1,
        event: wp_fractional_scale_v1::Event,
        _: &Connection,
        _: &QueueHandle<App>,
    ) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event {
            app.on_scale(scale);
        }
    }
}

impl WindowHandler for App {
    fn request_close(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &Window) {
        // Closing the window keeps nothing (like Esc twice); changes were visible on screen.
        // An image from the clipboard goes back there changed (KC 2026-12-21: closing the editor
        // lost the edit).
        if self.clipboard && self.changed() {
            return self.save(true, true);
        }
        self.exit = true;
    }

    fn configure(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &Window, cfg: WindowConfigure, _: u32) {
        let size = match cfg.new_size {
            (Some(w), Some(h)) => (w.get(), h.get()),
            _ if self.logical.0 > 0 => self.logical,
            _ => {
                // Unconstrained: the image at most 1:1, within 1600×1000.
                let s = self.scale();
                // At least as wide as the toolbar (os-tester 0.7.0 C2: 760 cut off Redo and the rest).
                let min = toolbar(f32::MAX / 4.0).1[2] + 16.0;
                let w = (self.img.w as f32 / s + 24.0).clamp(min.max(760.0), 1600.0_f32.max(min));
                let h = (self.img.h as f32 / s + BAR_Y + BAR_H + 10.0 + FOOT_H + 6.0).clamp(460.0, 1000.0);
                (w as u32, h as u32)
            }
        };
        let first = !self.configured;
        let resized = size != self.logical;
        self.logical = size;
        self.configured = true;
        if first || (resized && !self.view.manual) {
            self.fit();
        }
        self.dirty = true;
        if !self.frame_pending || first {
            self.present();
        }
    }
}

impl KeyboardHandler for App {
    fn enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: &wl_surface::WlSurface, _: u32, _: &[u32], _: &[Keysym]) {}
    fn leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: &wl_surface::WlSurface, _: u32) {
        self.space = false;
    }
    fn press_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, e: KeyEvent) {
        self.key(e);
    }
    // Repeats come through the callback given to get_keyboard_with_repeat.
    fn repeat_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, _: KeyEvent) {}
    fn release_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, e: KeyEvent) {
        if e.keysym == Keysym::space {
            self.space = false;
            self.update_cursor();
        }
    }
    fn update_modifiers(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, m: Modifiers, _: RawModifiers, _: u32) {
        self.mods = m;
    }
}

impl PointerHandler for App {
    fn pointer_frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_pointer::WlPointer, events: &[PointerEvent]) {
        for e in events {
            let (x, y) = (e.position.0 as f32, e.position.1 as f32);
            match e.kind {
                PointerEventKind::Enter { serial } => {
                    self.pointer_serial = serial;
                    self.pointer_at = (x, y);
                    self.update_cursor();
                }
                PointerEventKind::Leave { .. } => {
                    if self.hover.take().is_some() {
                        self.redraw();
                    }
                }
                PointerEventKind::Motion { .. } => self.motion(x, y),
                PointerEventKind::Press { button, .. } => self.press(x, y, button),
                PointerEventKind::Release { .. } => self.release(x, y),
                PointerEventKind::Axis { vertical, .. } => {
                    let steps = if vertical.discrete != 0 {
                        vertical.discrete as f32
                    } else if vertical.value120 != 0 {
                        vertical.value120 as f32 / 120.0
                    } else {
                        (vertical.absolute / 15.0) as f32
                    };
                    if steps != 0.0 {
                        self.zoom_at(1.15f32.powf(-steps), x, y);
                    }
                }
            }
        }
    }
}

impl DmabufHandler for App {
    fn dmabuf_state(&mut self) -> &mut DmabufState {
        &mut self.dmabuf
    }
    fn dmabuf_feedback(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        proxy: &zwp_linux_dmabuf_feedback_v1::ZwpLinuxDmabufFeedbackV1,
        feedback: DmabufFeedback,
    ) {
        self.feedback = Some(feedback);
        proxy.destroy();
    }
    fn created(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &zwp_linux_buffer_params_v1::ZwpLinuxBufferParamsV1, _: wl_buffer::WlBuffer) {}
    fn failed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &zwp_linux_buffer_params_v1::ZwpLinuxBufferParamsV1) {
        eprintln!("luneo-edit: dmabuf import failed");
    }
    fn released(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_buffer::WlBuffer) {}
}

impl CompositorHandler for App {
    fn scale_factor_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, factor: i32) {
        if self.frac_mgr.is_none() {
            self.on_scale(factor as u32 * 120);
        }
    }
    fn transform_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: wl_output::Transform) {}
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {
        self.frame_pending = false;
        if self.dirty {
            self.present();
        }
    }
    fn surface_enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
    fn surface_leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
}

impl OutputHandler for App {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl SeatHandler for App {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat_state
    }
    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
    fn new_capability(&mut self, _: &Connection, qh: &QueueHandle<Self>, seat: wl_seat::WlSeat, cap: Capability) {
        if cap == Capability::Keyboard && self.keyboard.is_none() {
            let repeat = Box::new(|app: &mut App, _: &wl_keyboard::WlKeyboard, e: KeyEvent| {
                if app.editing.is_some() {
                    app.key(e);
                }
            });
            match self.seat_state.get_keyboard_with_repeat(qh, &seat, None, self.handle.clone(), repeat) {
                Ok(k) => self.keyboard = Some(k),
                Err(e) => eprintln!("luneo-edit: keyboard: {e}"),
            }
        }
        if cap == Capability::Pointer
            && self.pointer.is_none()
            && let Ok(p) = self.seat_state.get_pointer(qh, &seat)
        {
            let shape = self.cursor_mgr.as_ref().map(|m| m.get_shape_device(&p, qh));
            self.pointer = Some((p, shape));
        }
    }
    fn remove_capability(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat, cap: Capability) {
        if cap == Capability::Keyboard
            && let Some(k) = self.keyboard.take()
        {
            k.release();
        }
        if cap == Capability::Pointer
            && let Some((p, shape)) = self.pointer.take()
        {
            if let Some(s) = shape {
                s.destroy();
            }
            p.release();
        }
    }
    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl ProvidesRegistryState for App {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    registry_handlers![OutputState, SeatState];
}

delegate_registry!(App);
delegate_dispatch2!(App);
