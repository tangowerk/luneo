//! The DRM/KMS backend (W5): luneo-wm as the session on a TTY. libseat opens the devices,
//! libinput the input, the primary GPU's KMS device drives every connected output through
//! Smithay's DrmCompositor (GLES on GBM/EGL, direct scanout and the cursor plane where the
//! planes allow it). Frames are paced by the outputs' vblanks; nothing renders while nothing
//! changes.
//!
//! Per-output options come from luneo.toml's `[[output]]` (W8: mode, scale, VRR, enabled; the
//! position is screens.rs's), matched by connector or `desc:` (make, model and serial from the
//! EDID, edid.rs); a reload applies them live. `LUNEO_WM_OUTPUTS` overrides them for tests, e.g.
//! `DP-2:mode=3440x1440@100,vrr=fullscreen;eDP-1:scale=1.5,transform=90` (`vrr` off|on|fullscreen; `tearing=off`
//! forbids async flips there). Fullscreen games that ask for tearing get async flips (tear.rs, W10c).

use std::collections::HashMap;
use std::path::Path;
use std::time::{Duration, Instant};

use smithay::backend::allocator::Fourcc;
use smithay::backend::allocator::gbm::{GbmAllocator, GbmBufferFlags, GbmDevice};
use smithay::backend::drm::compositor::{FrameFlags, PrimaryPlaneElement};
use smithay::backend::renderer::element::{RenderElementPresentationState, RenderingReason};
use smithay::wayland::seat::WaylandFocus;
use smithay::backend::drm::exporter::gbm::GbmFramebufferExporter;
use smithay::backend::drm::output::{DrmOutput, DrmOutputManager, DrmOutputRenderElements};
use smithay::backend::drm::{DrmDevice, DrmDeviceFd, DrmEvent, DrmEventMetadata, DrmEventTime, DrmNode, VrrSupport};
use smithay::backend::egl::{EGLContext, EGLDevice, EGLDisplay};
use smithay::backend::input::InputEvent;
use smithay::backend::libinput::{LibinputInputBackend, LibinputSessionInterface};
use smithay::backend::renderer::element::memory::MemoryRenderBufferRenderElement;
use smithay::backend::renderer::element::surface::{WaylandSurfaceRenderElement, render_elements_from_surface_tree};
use smithay::backend::renderer::element::{Id, Kind};
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::backend::renderer::pixman::PixmanRenderer;
use smithay::backend::allocator::dumb::DumbAllocator;
use smithay::backend::allocator::dmabuf::AsDmabuf;
use smithay::backend::allocator::{Allocator as AllocatorT, Format as DrmFormat};
use smithay::backend::drm::exporter::ExportFramebuffer;
use smithay::backend::renderer::{ImportDma, ImportMemWl};
use smithay::backend::session::libseat::LibSeatSession;
use smithay::backend::session::{Event as SessionEvent, Session};
use smithay::backend::udev::{UdevBackend, UdevEvent, all_gpus, primary_gpu};
use smithay::desktop::utils::OutputPresentationFeedback;
use smithay::input::pointer::{CursorImageAttributes, CursorImageStatus};
use smithay::output::{Mode as WlMode, Output, PhysicalProperties, Scale, Subpixel};
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::reexports::calloop::{EventLoop, RegistrationToken};
use smithay::reexports::drm::control::{Device as _, ModeTypeFlags, connector, crtc};
use smithay::reexports::input::Libinput;
use smithay::reexports::rustix::fs::OFlags;
use smithay::reexports::wayland_server::backend::GlobalId;
use smithay::reexports::wayland_protocols::wp::presentation_time::server::wp_presentation_feedback;
use smithay::utils::{Clock, DeviceFd, Monotonic, Physical, Point, Time, Transform};
use smithay::wayland::presentation::Refresh;
use smithay::wayland::compositor::with_states;
use smithay::wayland::dmabuf::DmabufFeedbackBuilder;

use crate::backend::MapElement;
use smithay::backend::renderer::element::utils::RescaleRenderElement;
use crate::lock::Frame;
use crate::gfx::Gfx;
use crate::state::Wm;

const CLEAR: [f32; 4] = [0.02, 0.02, 0.03, 1.0];
/// Behind a full screen window.
const BLACK: [f32; 4] = [0.0, 0.0, 0.0, 1.0];

type Allocator = GbmAllocator<DrmDeviceFd>;
type Exporter = GbmFramebufferExporter<DrmDeviceFd>;

smithay::backend::renderer::element::render_elements! {
    pub DrmElement<R> where R: Gfx;
    Map=MapElement<R>,
    Zoomed=RescaleRenderElement<MapElement<R>>,
    Cursor=MemoryRenderBufferRenderElement<R>,
    CursorSurface=WaylandSurfaceRenderElement<R>,
    ZoomedCursor=RescaleRenderElement<MemoryRenderBufferRenderElement<R>>,
    ZoomedCursorSurface=RescaleRenderElement<WaylandSurfaceRenderElement<R>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Vrr {
    Off,
    On,
    /// Only while a fullscreen window is shown alone (games, video).
    Fullscreen,
}

/// What `LUNEO_WM_OUTPUTS` says about one output.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OutputCfg {
    pub mode: Option<(u16, u16, Option<u32>)>,
    pub scale: Option<f64>,
    pub vrr: Option<Vrr>,
    /// `transform=90` (the `[[output]]` names, B-154).
    pub transform: Option<luneo_wmconf::Transform>,
    /// `tearing=off`: no async flips on this output (tests; `[games] tearing` is the switch).
    pub tearing: Option<bool>,
}

/// smithay's transform for an `[[output]] transform`.
pub fn transform_of(t: luneo_wmconf::Transform) -> Transform {
    use luneo_wmconf::Transform as T;
    match t {
        T::Normal => Transform::Normal,
        T::R90 => Transform::_90,
        T::R180 => Transform::_180,
        T::R270 => Transform::_270,
        T::Flipped => Transform::Flipped,
        T::Flipped90 => Transform::Flipped90,
        T::Flipped180 => Transform::Flipped180,
        T::Flipped270 => Transform::Flipped270,
    }
}

/// Parses `NAME:key=value,…;NAME:…`.
pub fn parse_outputs(s: &str) -> HashMap<String, OutputCfg> {
    let mut out = HashMap::new();
    for part in s.split(';').map(str::trim).filter(|p| !p.is_empty()) {
        let (name, opts) = part.split_once(':').unwrap_or((part, ""));
        let mut c = OutputCfg::default();
        for kv in opts.split(',').map(str::trim).filter(|k| !k.is_empty()) {
            let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
            match k {
                "mode" => {
                    let (size, hz) = v.split_once('@').map_or((v, None), |(s, h)| (s, h.parse::<f64>().ok()));
                    if let Some((w, h)) = size.split_once('x').and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?))) {
                        c.mode = Some((w, h, hz.map(|h| (h * 1000.0).round() as u32)));
                    }
                }
                "scale" => c.scale = v.parse().ok().filter(|s: &f64| *s >= 0.5 && *s <= 4.0),
                "vrr" => {
                    c.vrr = match v {
                        "on" | "1" | "true" => Some(Vrr::On),
                        "fullscreen" => Some(Vrr::Fullscreen),
                        _ => Some(Vrr::Off),
                    }
                }
                "transform" => c.transform = luneo_wmconf::Transform::parse(v),
                "tearing" => c.tearing = Some(matches!(v, "on" | "1" | "true")),
                _ => eprintln!("luneo-wm: LUNEO_WM_OUTPUTS: unknown option {k:?} for {name}"),
            }
        }
        out.insert(name.to_string(), c);
    }
    out
}

/// What an output runs with: its `[[output]]` entry, `LUNEO_WM_OUTPUTS` on top.
#[derive(Clone, Debug, PartialEq)]
struct Want {
    /// (width, height, refresh in mHz; none: the highest at that size); none: the preferred mode.
    mode: Option<(u16, u16, Option<u32>)>,
    scale: f64,
    transform: luneo_wmconf::Transform,
    vrr: Vrr,
    /// VRR was asked for explicitly (an output that can't do it says so in the log).
    vrr_asked: bool,
    enabled: bool,
    /// Off by luneo.toml (`enabled = false`) / by luneod's disable_output: `enabled` is neither.
    config_off: bool,
    runtime_off: bool,
    /// Async flips allowed on this output (LUNEO_WM_OUTPUTS `tearing=off` forbids them).
    tearing: bool,
    /// `[[output]] mirror`: the output whose picture this one shows (mirror.rs).
    mirror: Option<String>,
}

fn want(wm: &Wm, env: &HashMap<String, OutputCfg>, name: &str, id: &crate::edid::Ident) -> Want {
    let c = wm.conf.cur.output_for(name, &id.make, &id.model, &id.serial);
    let mut w = Want {
        mode: c.and_then(|c| c.mode).map(|m| (m.width as u16, m.height as u16, m.refresh.map(|r| (r * 1000.0).round() as u32))),
        scale: c.and_then(|c| c.scale).unwrap_or(1.0),
        transform: c.map(|c| c.transform).unwrap_or_default(),
        vrr: match c.map(|c| c.vrr).unwrap_or_default() {
            luneo_wmconf::Vrr::Off => Vrr::Off,
            luneo_wmconf::Vrr::On => Vrr::On,
            luneo_wmconf::Vrr::Fullscreen => Vrr::Fullscreen,
        },
        vrr_asked: c.is_some(),
        // luneod's disable_output (A-08) counts like enabled = false, also over a reload.
        enabled: c.is_none_or(|c| c.enabled) && !wm.outputs.runtime_off(name),
        config_off: c.is_some_and(|c| !c.enabled),
        runtime_off: wm.outputs.runtime_off(name),
        tearing: true,
        mirror: c.and_then(|c| c.mirror.clone()).filter(|m| !m.is_empty() && m != "none"),
    };
    if let Some(e) = env.get(name) {
        w.mode = e.mode.or(w.mode);
        w.scale = e.scale.unwrap_or(w.scale);
        w.transform = e.transform.unwrap_or(w.transform);
        if let Some(v) = e.vrr {
            w.vrr = v;
            w.vrr_asked = true;
        }
        w.tearing = e.tearing.unwrap_or(w.tearing);
    }
    w
}

/// The connector's mode for `want`: that size at the refresh closest to the one asked for (none:
/// the highest), else the preferred one.
fn pick_mode(name: &str, modes: &[smithay::reexports::drm::control::Mode], want: Option<(u16, u16, Option<u32>)>) -> smithay::reexports::drm::control::Mode {
    let preferred = modes.iter().position(|m| m.mode_type().contains(ModeTypeFlags::PREFERRED)).unwrap_or(0);
    let Some((w, h, hz)) = want else { return modes[preferred] };
    let refresh = |m: &smithay::reexports::drm::control::Mode| WlMode::from(*m).refresh;
    let same = modes.iter().filter(|m| m.size() == (w, h));
    let found = match hz {
        Some(hz) => same.min_by_key(|m| (refresh(m) - hz as i32).unsigned_abs()),
        None => same.max_by_key(|m| refresh(m)),
    };
    match found {
        Some(m) => *m,
        None => {
            eprintln!("luneo-wm: {name}: no mode {w}x{h}; using the preferred one");
            modes[preferred]
        }
    }
}

/// The monitor's make, model and serial from the connector's EDID.
fn ident(dev: &impl smithay::reexports::drm::control::Device, c: connector::Handle) -> crate::edid::Ident {
    let blob = dev.get_properties(c).ok().and_then(|props| {
        let (ids, vals) = props.as_props_and_values();
        ids.iter().zip(vals).find_map(|(id, v)| {
            let info = dev.get_property(*id).ok()?;
            (info.name().to_str() == Ok("EDID")).then_some(*v)
        })
    });
    blob.filter(|b| *b != 0)
        .and_then(|b| dev.get_property_blob(b).ok())
        .and_then(|e| crate::edid::parse(&e))
        .unwrap_or_default()
}

/// One connected output.
struct Head<S: Stack> {
    /// The answered input the queued frame carries (latency.rs, B-197).
    answer: Option<crate::latency::Answered>,
    output: Output,
    ident: crate::edid::Ident,
    want: Want,
    connector: connector::Handle,
    crtc: crtc::Handle,
    drm: DrmOutput<S::A, S::F, OutputPresentationFeedback, DrmDeviceFd>,
    global: Option<GlobalId>,
    /// A frame is queued: the next render waits for its vblank.
    queued: bool,
    /// When the queued frame's render began and how long it took (LUNEO_WM_STATS: frames that went out late).
    queued_at: Option<(Instant, Duration)>,
    /// Something changed while a frame was queued.
    dirty: bool,
    /// Frame callbacks for an empty frame wait for this timer.
    frames_timer: bool,
    vrr: Vrr,
    vrr_on: bool,
    fs_bg: Id,
    refresh: Duration,
    last_vblank: Option<Instant>,
    /// The frame that just went out was rendered at the vblank before it (a flight, a video).
    chained: bool,
    /// Vblank intervals while frames came back to back (LUNEO_WM_STATS log).
    stats: FrameStats,
    stats_since: Instant,
    /// Switched off (wlr-output-power-management, W6): nothing renders until it is on again.
    off: bool,
    /// The CTM blob set on the CRTC (nightlight, W6).
    ctm_blob: Option<u64>,
    /// Per-surface dmabuf feedback with this output's scanout formats (scanfb.rs).
    feedback: Option<crate::scanfb::Feedback>,
    /// Async flips of a fullscreen game (W10c).
    tear: crate::tear::HeadTear,
    /// The presentation feedback of the async flip in flight.
    tear_feedback: Option<OutputPresentationFeedback>,
    /// The output this one mirrors (B-156): not a screen then, and without a wl_output.
    mirrors: Option<Output>,
}

fn stats_log() -> bool {
    static S: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *S.get_or_init(|| std::env::var_os("LUNEO_WM_STATS").is_some())
}

#[derive(Default, Clone, Copy, Debug)]
struct FrameStats {
    frames: u64,
    max_gap: Duration,
    late: u64,
    /// Frames that went out more than one and a half refreshes after their render began, alone or not, and the slowest.
    slow: u64,
    slow_max: Duration,
    /// Queued frames whose primary plane shows a client buffer (direct scanout, nothing composed).
    scanout: u64,
    /// Queued frames luneo-wm composed into its swapchain.
    composed: u64,
    /// Time spent building and submitting frames (CPU wall time; blocking on the GPU shows here).
    render_sum: Duration,
    render_max: Duration,
    rendered: u64,
    /// Why a shown fullscreen window was composed (Smithay's reason): its format isn't on a
    /// plane, the plane test failed, or it was no candidate at all (something above it, alpha).
    why_format: u64,
    why_failed: u64,
    why_none: u64,
    /// The composed fullscreen window's last buffer (format, modifier; None: not a dmabuf) and
    /// how many elements lay above it.
    fs_buf: Option<Option<(Fourcc, u64)>>,
    fs_above: usize,
    /// What lay above it in the last composed frame: kind, size and what Smithay did with it
    /// (z: zero-copy on a plane, r: composed, s: skipped).
    fs_above_what: [Option<(&'static str, i32, i32, char)>; 4],
}

/// What a GPU draws with (B-141): GLES on GBM buffers, or Pixman on dumb buffers.
pub trait Stack: Sized + 'static {
    type R: crate::gfx::Gfx;
    type A: AllocatorT<Buffer: AsDmabuf<Error: Send + Sync + 'static>, Error: Send + Sync + 'static> + Clone + std::fmt::Debug;
    type F: ExportFramebuffer<<Self::A as AllocatorT>::Buffer, Framebuffer: std::fmt::Debug + 'static, Error: Send + Sync + 'static>
        + Clone;
    fn gpu(u: &mut Udev) -> Option<&mut Gpu<Self>>;
    fn gpu_ref(u: &Udev) -> Option<&Gpu<Self>>;
    fn wrap(g: Gpu<Self>) -> AnyGpu;
}

pub struct GlesStack;
pub struct PixStack;

impl Stack for GlesStack {
    type R = GlesRenderer;
    type A = Allocator;
    type F = Exporter;
    fn gpu(u: &mut Udev) -> Option<&mut Gpu<Self>> {
        match u.gpu.as_mut()? {
            AnyGpu::Gles(g) => Some(g),
            AnyGpu::Pixman(_) => None,
        }
    }
    fn gpu_ref(u: &Udev) -> Option<&Gpu<Self>> {
        match u.gpu.as_ref()? {
            AnyGpu::Gles(g) => Some(g),
            AnyGpu::Pixman(_) => None,
        }
    }
    fn wrap(g: Gpu<Self>) -> AnyGpu {
        AnyGpu::Gles(g)
    }
}

impl Stack for PixStack {
    type R = PixmanRenderer;
    type A = std::sync::Arc<std::sync::Mutex<DumbAllocator>>;
    type F = DrmDeviceFd;
    fn gpu(u: &mut Udev) -> Option<&mut Gpu<Self>> {
        match u.gpu.as_mut()? {
            AnyGpu::Pixman(g) => Some(g),
            AnyGpu::Gles(_) => None,
        }
    }
    fn gpu_ref(u: &Udev) -> Option<&Gpu<Self>> {
        match u.gpu.as_ref()? {
            AnyGpu::Pixman(g) => Some(g),
            AnyGpu::Gles(_) => None,
        }
    }
    fn wrap(g: Gpu<Self>) -> AnyGpu {
        AnyGpu::Pixman(g)
    }
}

pub enum AnyGpu {
    Gles(Gpu<GlesStack>),
    Pixman(Gpu<PixStack>),
}

impl AnyGpu {
    fn node(&self) -> u64 {
        match self {
            AnyGpu::Gles(g) => g.node.dev_id(),
            AnyGpu::Pixman(g) => g.node.dev_id(),
        }
    }
}

/// Calls `f::<S>(args)` with the stack of the GPU luneo-wm runs on (`none` without one).
macro_rules! on_gpu {
    ($wm:expr, $f:ident($($a:expr),*), $none:expr) => {
        match $wm.udev.as_ref().and_then(|u| u.gpu.as_ref()) {
            Some(AnyGpu::Gles(_)) => $f::<GlesStack>($($a),*),
            Some(AnyGpu::Pixman(_)) => $f::<PixStack>($($a),*),
            None => $none,
        }
    };
}

pub struct Gpu<S: Stack> {
    node: DrmNode,
    /// Where clients render (the main device of every dmabuf feedback).
    render_node: DrmNode,
    token: RegistrationToken,
    renderer: S::R,
    /// The KMS device and GBM for async flips past the DrmCompositor (tear.rs; GLES only).
    fd: DrmDeviceFd,
    gbm: Option<GbmDevice<DrmDeviceFd>>,
    /// The device flips asynchronously in atomic commits.
    tear_cap: bool,
    manager: DrmOutputManager<S::A, S::F, OutputPresentationFeedback, DrmDeviceFd>,
    heads: Vec<Head<S>>,
}

pub struct Udev {
    session: LibSeatSession,
    libinput: Libinput,
    gpu: Option<AnyGpu>,
    cursors: crate::cursor::Cursors,
    active: bool,
    cfg: HashMap<String, OutputCfg>,
    no_scanout: bool,
    /// Pointer devices, configured from `[input]` (A-06).
    pub devices: crate::inputdev::Devices,
    /// An output brought up because none of the kept ones came up: kept on over later scans
    /// (no dark blink, no modeset each time) until a kept one comes up.
    rescued: Option<connector::Handle>,
}

impl Udev {
    /// The render node clients' dmabufs come from (None before a GPU is up).
    pub fn render_node(&self) -> Option<DrmNode> {
        match self.gpu.as_ref()? {
            AnyGpu::Gles(g) => Some(g.render_node),
            // Pixman: no render node, clients use shared memory.
            AnyGpu::Pixman(_) => None,
        }
    }

    pub fn renderer(&mut self) -> Option<crate::gfx::AnyRenderer<'_>> {
        match self.gpu.as_mut()? {
            AnyGpu::Gles(g) => Some(crate::gfx::AnyRenderer::Gles(&mut g.renderer)),
            AnyGpu::Pixman(g) => Some(crate::gfx::AnyRenderer::Pixman(&mut g.renderer)),
        }
    }

}

/// Opens the session, the primary GPU and the input devices.
pub fn init(wm: &mut Wm, event_loop: &mut EventLoop<'static, Wm>) -> Result<(), String> {
    let (session, notifier) = LibSeatSession::new().map_err(|e| format!("libseat session: {e} (see docs/system-requirements.md)"))?;
    let seat = session.seat();
    let path = match std::env::var_os("LUNEO_WM_DRM_DEVICE") {
        Some(p) => std::path::PathBuf::from(p),
        None => primary_gpu(&seat)
            .ok()
            .flatten()
            .or_else(|| all_gpus(&seat).ok().and_then(|g| g.into_iter().next()))
            .ok_or("no GPU found")?,
    };
    let udev = UdevBackend::new(&seat).map_err(|e| format!("udev: {e}"))?;

    let mut libinput = Libinput::new_with_udev::<LibinputSessionInterface<LibSeatSession>>(session.clone().into());
    libinput.udev_assign_seat(&seat).map_err(|_| "libinput: cannot assign the seat")?;
    let input = LibinputInputBackend::new(libinput.clone());

    let cfg = parse_outputs(&std::env::var("LUNEO_WM_OUTPUTS").unwrap_or_default());
    wm.udev = Some(Udev {
        session,
        libinput,
        gpu: None,
        cursors: crate::cursor::Cursors::new(),
        active: true,
        cfg,
        no_scanout: std::env::var_os("LUNEO_WM_NO_SCANOUT").is_some(),
        devices: Default::default(),
        rescued: None,
    });

    let handle = event_loop.handle();
    handle
        .insert_source(input, |event, _, wm| {
            match &event {
                InputEvent::DeviceAdded { device } => {
                    let conf = wm.conf.cur.input.clone();
                    if let Some(u) = wm.udev.as_mut() {
                        u.devices.added(device.clone(), &conf);
                    }
                }
                InputEvent::DeviceRemoved { device } => {
                    if let Some(u) = wm.udev.as_mut() {
                        u.devices.removed(device);
                    }
                    // A keyboard unplugged with a hold key down never sends its release.
                    if device.has_capability(smithay::reexports::input::DeviceCapability::Keyboard) {
                        crate::input::release_device(wm, &smithay::backend::input::Device::id(device));
                    }
                }
                _ => {}
            }
            crate::input::handle(wm, event)
        })
        .map_err(|e| format!("libinput source: {e}"))?;
    handle
        .insert_source(notifier, |event, _, wm| match event {
            SessionEvent::PauseSession => pause(wm),
            SessionEvent::ActivateSession => resume(wm),
        })
        .map_err(|e| format!("session source: {e}"))?;

    let node = DrmNode::from_path(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    gpu_added(wm, node, &path)?;
    handle
        .insert_source(udev, move |event, _, wm| match event {
            UdevEvent::Changed { device_id } => {
                if wm.udev.as_ref().and_then(|u| u.gpu.as_ref()).is_some_and(|g| g.node() == device_id) {
                    scan(wm);
                }
            }
            UdevEvent::Added { device_id, path } => {
                // A GPU that comes back (driver reload): the one luneo-wm runs on only.
                let ours = wm.udev.as_ref().is_some_and(|u| u.gpu.is_none());
                if ours && DrmNode::from_dev_id(device_id).is_ok_and(|n| n.dev_id() == node.dev_id()) {
                    if let Err(e) = gpu_added(wm, node, &path) {
                        eprintln!("luneo-wm: {e}");
                    }
                }
            }
            UdevEvent::Removed { device_id } => {
                if wm.udev.as_ref().and_then(|u| u.gpu.as_ref()).is_some_and(|g| g.node() == device_id) {
                    gpu_removed(wm);
                }
            }
        })
        .map_err(|e| format!("udev source: {e}"))?;
    Ok(())
}

/// Opens the GPU: DRM device, then GLES on GBM/EGL, or Pixman on dumb buffers (`[render]
/// backend`, B-141; "auto" falls back to Pixman when EGL fails or only offers a software
/// rasteriser), the dmabuf global, then its outputs.
fn gpu_added(wm: &mut Wm, node: DrmNode, path: &Path) -> Result<(), String> {
    let Some(u) = wm.udev.as_mut() else { return Ok(()) };
    let flags = OFlags::RDWR | OFlags::CLOEXEC | OFlags::NOCTTY | OFlags::NONBLOCK;
    let fd = u.session.open(path, flags).map_err(|e| format!("open {}: {e}", path.display()))?;
    let fd = DrmDeviceFd::new(DeviceFd::from(fd));
    let (drm, notifier) = DrmDevice::new(fd.clone(), true).map_err(|e| format!("drm device: {e}"))?;
    let want = crate::gfx::Choice::pick(&wm.conf.cur.render.backend);
    let gles = match want {
        crate::gfx::Choice::Pixman => Err("pixman asked for ([render] backend)".to_string()),
        _ => gles_parts(&fd, node),
    };
    let gles = match gles {
        Ok(p) if want == crate::gfx::Choice::Auto && p.software.is_some() => {
            Err(format!("only a software rasteriser ({})", p.software.unwrap_or_default()))
        }
        r => r,
    };
    match gles {
        Ok(p) => {
            let render_formats = p.renderer.egl_context().dmabuf_render_formats().clone();
            let allocator = GbmAllocator::new(p.gbm.clone(), GbmBufferFlags::RENDERING | GbmBufferFlags::SCANOUT);
            let exporter = GbmFramebufferExporter::new(p.gbm.clone(), Some(p.render_node));
            let manager = DrmOutputManager::new(
                drm,
                allocator,
                exporter,
                Some(p.gbm.clone()),
                // Opaque formats first: the primary plane takes a client buffer only in the swapchain's
                // format, and fullscreen games (Xwayland depth 24, most Vulkan swapchains) are XRGB.
                [Fourcc::Xrgb8888, Fourcc::Argb8888, Fourcc::Xbgr8888, Fourcc::Abgr8888],
                render_formats,
            );
            let tear_cap = crate::tear::supported(&fd);
            eprintln!("luneo-wm: async page flips (tearing) {}", if tear_cap { "supported" } else { "not supported" });
            let parts = Parts { node, render_node: p.render_node, fd, gbm: Some(p.gbm), tear_cap, notifier, dmabuf: true };
            crate::gfx::report("gles", &p.name);
            install::<GlesStack>(wm, parts, p.renderer, manager, path)
        }
        Err(why) => {
            if want == crate::gfx::Choice::Gles {
                return Err(format!("GLES: {why} ([render] backend = \"gles\")"));
            }
            eprintln!("luneo-wm: drawing on the CPU (Pixman): {why}");
            crate::gfx::report("pixman", &why);
            let renderer = PixmanRenderer::new().map_err(|e| format!("pixman: {e}"))?;
            let formats: Vec<DrmFormat> = [Fourcc::Xrgb8888, Fourcc::Argb8888]
                .into_iter()
                .map(|code| DrmFormat { code, modifier: smithay::backend::allocator::Modifier::Linear })
                .collect();
            let manager =
                DrmOutputManager::new(drm, std::sync::Arc::new(std::sync::Mutex::new(DumbAllocator::new(fd.clone()))), fd.clone(), None, [Fourcc::Xrgb8888, Fourcc::Argb8888], formats);
            let parts = Parts { node, render_node: node, fd, gbm: None, tear_cap: false, notifier, dmabuf: false };
            install::<PixStack>(wm, parts, renderer, manager, path)
        }
    }
}

/// GBM, EGL and GLES on a KMS device, and the GL renderer's name when it rasterises in software.
struct GlesParts {
    gbm: GbmDevice<DrmDeviceFd>,
    renderer: GlesRenderer,
    render_node: DrmNode,
    software: Option<String>,
    /// GL_RENDERER.
    name: String,
}

fn gles_parts(fd: &DrmDeviceFd, node: DrmNode) -> Result<GlesParts, String> {
    let gbm = GbmDevice::new(fd.clone()).map_err(|e| format!("gbm: {e}"))?;
    // SAFETY: the display lives as long as the renderer that owns its context.
    let display = unsafe { EGLDisplay::new(gbm.clone()) }.map_err(|e| format!("egl display: {e}"))?;
    let render_node = EGLDevice::device_for_display(&display)
        .ok()
        .and_then(|d| d.try_get_render_node().ok().flatten())
        .unwrap_or(node);
    let context = EGLContext::new(&display).map_err(|e| format!("egl context: {e}"))?;
    // SAFETY: the context is current only on this thread.
    let mut renderer = unsafe { GlesRenderer::new(context) }.map_err(|e| format!("gles: {e}"))?;
    let name = crate::gfx::gl_renderer_name(&mut renderer);
    let software = crate::gfx::is_software(&name).then(|| name.clone());
    Ok(GlesParts { gbm, renderer, render_node, software, name })
}

/// What a GPU brings besides its renderer and output manager.
struct Parts {
    node: DrmNode,
    render_node: DrmNode,
    fd: DrmDeviceFd,
    gbm: Option<GbmDevice<DrmDeviceFd>>,
    tear_cap: bool,
    notifier: smithay::backend::drm::DrmDeviceNotifier,
    /// linux-dmabuf for clients (GLES; on the CPU they send shared memory).
    dmabuf: bool,
}

/// The GPU is up: the dmabuf global, the vblank source, then its outputs.
fn install<S: Stack>(
    wm: &mut Wm,
    p: Parts,
    renderer: S::R,
    manager: DrmOutputManager<S::A, S::F, OutputPresentationFeedback, DrmDeviceFd>,
    path: &Path,
) -> Result<(), String> {
    // Clients render on the same GPU (luneod picks its Vulkan device from the feedback).
    if p.dmabuf {
        let formats = renderer.dmabuf_formats();
        if wm.dmabuf_global.is_none() {
            match DmabufFeedbackBuilder::new(p.render_node.dev_id(), formats.clone()).build() {
                Ok(fb) => wm.dmabuf_global = Some(wm.dmabuf_state.create_global_with_default_feedback::<Wm>(&wm.dh, &fb)),
                Err(_) => wm.dmabuf_global = Some(wm.dmabuf_state.create_global::<Wm>(&wm.dh, formats)),
            }
        }
        crate::syncobj::init(wm, &p.fd);
    }
    wm.shm_state.update_formats(renderer.shm_formats());
    wm.look.cpu = !<S::R as crate::gfx::Gfx>::EFFECTS;
    let token = wm
        .handle
        .insert_source(p.notifier, move |event, meta, wm| match event {
            DrmEvent::VBlank(crtc) => vblank_s::<S>(wm, crtc, meta.as_ref()),
            DrmEvent::Error(e) => eprintln!("luneo-wm: drm: {e}"),
        })
        .map_err(|e| format!("drm source: {e}"))?;
    eprintln!("luneo-wm: GPU {} (render node {}, {})", path.display(), p.render_node, <S::R as crate::gfx::Gfx>::NAME);
    let Some(u) = wm.udev.as_mut() else { return Ok(()) };
    let (node, render_node, fd, gbm, tear_cap) = (p.node, p.render_node, p.fd, p.gbm, p.tear_cap);
    u.gpu = Some(S::wrap(Gpu::<S> { node, render_node, token, renderer, fd, gbm, tear_cap, manager, heads: Vec::new() }));
    scan_s::<S>(wm);
    Ok(())
}

fn gpu_removed(wm: &mut Wm) {
    crate::outputs::set_all(wm, Vec::new());
    let outputs: Vec<Output> = wm
        .udev
        .as_ref()
        .and_then(|u| u.gpu.as_ref())
        .map(|g| match g {
            AnyGpu::Gles(g) => g.heads.iter().map(|h| h.output.clone()).collect(),
            AnyGpu::Pixman(g) => g.heads.iter().map(|h| h.output.clone()).collect(),
        })
        .unwrap_or_default();
    for o in &outputs {
        crate::screens::remove(wm, o);
    }
    let Some(u) = wm.udev.as_mut() else { return };
    let (token, globals): (RegistrationToken, Vec<GlobalId>) = match u.gpu.take() {
        Some(AnyGpu::Gles(g)) => (g.token, g.heads.into_iter().filter_map(|h| h.global).collect()),
        Some(AnyGpu::Pixman(g)) => (g.token, g.heads.into_iter().filter_map(|h| h.global).collect()),
        None => return,
    };
    wm.handle.remove(token);
    for g in globals {
        wm.dh.remove_global::<Wm>(g);
    }
}

fn scan(wm: &mut Wm) {
    on_gpu!(wm, scan_s(wm), ())
}

/// luneo.toml's `[[output]]` changed: outputs turned on or off, then mode, scale and VRR of the
/// others, live.
pub fn outputs_changed(wm: &mut Wm) {
    on_gpu!(wm, outputs_changed_s(wm), ())
}

fn pause(wm: &mut Wm) {
    on_gpu!(wm, pause_s(wm), pause_s::<GlesStack>(wm))
}

fn resume(wm: &mut Wm) {
    on_gpu!(wm, resume_s(wm), resume_s::<GlesStack>(wm))
}

/// Renders every output that has something new (called from `Wm::schedule_redraw`).
pub fn render(wm: &mut Wm) {
    on_gpu!(wm, render_s(wm), ())
}

/// One output ("" = all) renders again at the next redraw.
pub fn mark_dirty(wm: &mut Wm, name: &str) {
    on_gpu!(wm, mark_dirty_s(wm, name), ())
}

/// Rendering is possible now (the session is active and has an output).
pub fn can_render(wm: &Wm) -> bool {
    on_gpu!(wm, can_render_s(wm), false)
}

/// Switches an output's display on or off (DPMS, W6).
pub fn set_power(wm: &mut Wm, output: &Output, on: bool) -> bool {
    on_gpu!(wm, set_power_s(wm, output, on), false)
}

/// Sets a colour matrix on an output's CRTC.
pub fn set_ctm(wm: &mut Wm, output: &Output, m: Option<[f64; 9]>) -> Result<(), String> {
    on_gpu!(wm, set_ctm_s(wm, output, m), Err("no GPU".into()))
}

/// Connected connectors with a free CRTC each; outputs that went away (or that luneo.toml turned
/// off) are dropped (their windows stay in the world), new ones get a camera.
fn scan_s<S: Stack>(wm: &mut Wm) {
    let Some(gpu) = wm.udev.as_mut().and_then(|u| S::gpu(u)) else { return };
    let dev = gpu.manager.device();
    let Ok(res) = dev.resource_handles() else { return };
    let mut connected = Vec::new();
    for &c in res.connectors() {
        let Ok(info) = dev.get_connector(c, true) else { continue };
        if info.state() == connector::State::Connected && !info.modes().is_empty() {
            let id = ident(dev, c);
            connected.push((info, id));
        }
    }
    let env = wm.udev.as_ref().map(|u| u.cfg.clone()).unwrap_or_default();
    let name = |info: &connector::Info| format!("{}-{}", info.interface().as_str(), info.interface_id());
    // Turned off in luneo.toml: not used (unless it is the only one: a screen stays on).
    let wanted: Vec<(connector::Info, crate::edid::Ident, Want)> =
        connected.into_iter().map(|(info, id)| (want(wm, &env, &name(&info), &id), info, id)).map(|(w, i, id)| (i, id, w)).collect();
    // What luneod hears about every connected output (v6; `enabled` filled in at the end).
    let mut known: Vec<(connector::Handle, crate::outputs::Known)> = wanted
        .iter()
        .map(|(info, id, _)| {
            let mode = |m: &smithay::reexports::drm::control::Mode| {
                let w = WlMode::from(*m);
                (w.size.w, w.size.h, w.refresh)
            };
            let preferred = info.modes().iter().find(|m| m.mode_type().contains(ModeTypeFlags::PREFERRED)).map(mode);
            let k = crate::outputs::Known {
                name: name(info),
                description: luneo_wmconf::description(&id.make, &id.model, &id.serial),
                modes: crate::outputs::modes_string(info.modes().iter().map(mode), preferred),
                enabled: false,
            };
            (info.handle(), k)
        })
        .collect();
    // Every output off (luneo.toml, disable_output): one stays on, one only luneod turned off first.
    let flags: Vec<(bool, bool)> = wanted.iter().map(|(_, _, w)| (w.config_off, w.runtime_off)).collect();
    let any_enabled = wanted.iter().any(|(_, _, w)| w.enabled);
    let fallback = if any_enabled { None } else { fallback_output(&flags) };
    let rescued = wm.udev.as_ref().and_then(|u| u.rescued);
    let rescued_i = wanted.iter().position(|(c, _, _)| Some(c.handle()) == rescued);
    let enabled: Vec<bool> = wanted.iter().map(|(_, _, w)| w.enabled).collect();
    let kept = keep_set(&enabled, fallback, rescued_i);
    let keep = |_: &Want, i: usize| kept[i];
    let Some(gpu) = wm.udev.as_mut().and_then(|u| S::gpu(u)) else { return };
    // Gone first (frees their CRTCs).
    let gone: Vec<Output> = gpu
        .heads
        .iter()
        .filter(|h| !wanted.iter().enumerate().any(|(i, (c, _, w))| c.handle() == h.connector && keep(w, i)))
        .map(|h| h.output.clone())
        .collect();
    for o in gone {
        if wanted.iter().any(|(c, _, _)| name(c) == o.name()) {
            eprintln!("luneo-wm: output {} turned off (luneo.toml or disable_output)", o.name());
            // Still connected: dark before it goes.
            if let Some(h) = wm.udev.as_mut().and_then(|u| S::gpu(u)).and_then(|g| g.heads.iter_mut().find(|h| h.output == o)) {
                let _ = h.drm.with_compositor(|c| c.clear());
            }
        }
        head_removed_s::<S>(wm, &o);
    }
    if let Some(i) = fallback.filter(|_| wanted.len() > 1) {
        eprintln!("luneo-wm: every output is turned off; keeping {} on", name(&wanted[i].0));
    }
    let mut tried = Vec::new();
    let mut kept_up = false;
    for (i, (info, id, w)) in wanted.iter().enumerate() {
        if keep(w, i) {
            tried.push(i);
            let up = add_head_s::<S>(wm, info, id, w);
            kept_up |= up && Some(i) != rescued_i;
        }
    }
    // The rescue is over once a kept output came up (or its connector is gone).
    if let Some(u) = wm.udev.as_mut() {
        if rescued_i.is_none() || kept_up {
            u.rescued = None;
        }
    }
    if let Some(i) = rescued_i.filter(|&i| kept_up && !enabled[i] && fallback != Some(i)) {
        let o = wm.udev.as_ref().and_then(|u| S::gpu_ref(u)).and_then(|g| {
            g.heads.iter().find(|h| h.connector == wanted[i].0.handle()).map(|h| h.output.clone())
        });
        if let Some(o) = o {
            eprintln!("luneo-wm: a kept output came up; {} off again", o.name());
            head_removed_s::<S>(wm, &o);
        }
    }
    // No head came up (a mode or CRTC refused): any other connected output rather than all dark.
    if !wanted.is_empty() && wm.udev.as_ref().and_then(|u| S::gpu_ref(u)).is_some_and(|g| g.heads.is_empty()) {
        for i in rescue_order(&flags).into_iter().filter(|i| !tried.contains(i)) {
            let (info, id, w) = &wanted[i];
            eprintln!("luneo-wm: no output came up; trying {}", name(info));
            if add_head_s::<S>(wm, info, id, w) {
                if let Some(u) = wm.udev.as_mut() {
                    u.rescued = Some(info.handle());
                }
                break;
            }
        }
    }
    let heads: Vec<connector::Handle> =
        wm.udev.as_ref().and_then(|u| S::gpu_ref(u)).map(|g| g.heads.iter().map(|h| h.connector).collect()).unwrap_or_default();
    for (c, k) in &mut known {
        k.enabled = heads.contains(c);
    }
    crate::outputs::set_all(wm, known.into_iter().map(|(_, k)| k).collect());
    sync_mirrors_s::<S>(wm);
}

/// Every head mirrors what its `[[output]] mirror` names now (B-156): one that starts leaves the
/// screens and loses its wl_output (its workspaces go to the others), one that stops comes back.
/// A source that went away ends the mirroring.
fn sync_mirrors_s<S: Stack>(wm: &mut Wm) {
    let Some(gpu) = wm.udev.as_ref().and_then(|u| S::gpu_ref(u)) else { return };
    let wants: Vec<(Output, Option<String>, Option<Output>)> =
        gpu.heads.iter().map(|h| (h.output.clone(), h.want.mirror.clone(), h.mirrors.clone())).collect();
    // Who may be a source: heads that don't ask to mirror anything that is there.
    let asks: Vec<(Output, bool)> = wants
        .iter()
        .map(|(o, sel, _)| {
            let plain: Vec<(Output, bool)> = wants.iter().map(|(x, _, _)| (x.clone(), false)).collect();
            (o.clone(), crate::mirror::source_of(o, sel.as_deref(), &plain).is_some())
        })
        .collect();
    for (output, sel, was) in wants {
        let now = crate::mirror::source_of(&output, sel.as_deref(), &asks);
        if now == was {
            continue;
        }
        match (&was, &now) {
            (None, Some(src)) => {
                eprintln!("luneo-wm: {} mirrors {}", output.name(), src.name());
                crate::screens::remove(wm, &output);
                let global = wm.udev.as_mut().and_then(|u| S::gpu(u)).and_then(|g| g.heads.iter_mut().find(|h| h.output == output)).and_then(|h| h.global.take());
                if let Some(g) = global {
                    wm.dh.disable_global::<Wm>(g.clone());
                    let dh = wm.dh.clone();
                    let _ = wm.handle.insert_source(Timer::from_duration(Duration::from_secs(5)), move |_, _, _| {
                        dh.remove_global::<Wm>(g.clone());
                        TimeoutAction::Drop
                    });
                }
            }
            (Some(_), None) => {
                eprintln!("luneo-wm: {} stops mirroring", output.name());
                let global = output.create_global::<Wm>(&wm.dh);
                if let Some(h) = wm.udev.as_mut().and_then(|u| S::gpu(u)).and_then(|g| g.heads.iter_mut().find(|h| h.output == output)) {
                    h.global = Some(global);
                }
            }
            _ => eprintln!("luneo-wm: {} mirrors {}", output.name(), now.as_ref().map_or(String::new(), |o| o.name())),
        }
        if let Some(h) = wm.udev.as_mut().and_then(|u| S::gpu(u)).and_then(|g| g.heads.iter_mut().find(|h| h.output == output)) {
            h.mirrors = now.clone();
            h.dirty = true;
            h.drm.reset_buffers();
        }
        if was.is_some() && now.is_none() {
            crate::screens::add(wm, output.clone());
        }
    }
    wm.schedule_redraw();
}

/// A connected output gets a head (unless it has one): the CRTC its encoder drives now (no modeset
/// flicker), else any free one it can use. Whether it has a head afterwards.
fn add_head_s<S: Stack>(wm: &mut Wm, info: &connector::Info, id: &crate::edid::Ident, w: &Want) -> bool {
    let name = format!("{}-{}", info.interface().as_str(), info.interface_id());
    let Some(gpu) = wm.udev.as_mut().and_then(|u| S::gpu(u)) else { return false };
    if gpu.heads.iter().any(|h| h.connector == info.handle()) {
        return true;
    }
    let dev = gpu.manager.device();
    let Ok(res) = dev.resource_handles() else { return false };
    let used: Vec<crtc::Handle> = gpu.heads.iter().map(|h| h.crtc).collect();
    let current = info.current_encoder().and_then(|e| dev.get_encoder(e).ok()).and_then(|e| e.crtc());
    let crtc = current.filter(|c| !used.contains(c)).or_else(|| {
        info.encoders().iter().filter_map(|e| dev.get_encoder(*e).ok()).find_map(|e| {
            res.filter_crtcs(e.possible_crtcs()).into_iter().find(|c| !used.contains(c))
        })
    });
    let Some(crtc) = crtc else {
        eprintln!("luneo-wm: no free CRTC for {name}");
        return false;
    };
    head_added_s::<S>(wm, info.clone(), crtc, id.clone(), w.clone());
    wm.udev.as_ref().and_then(|u| S::gpu_ref(u)).is_some_and(|g| g.heads.iter().any(|h| h.connector == info.handle()))
}

/// The output that stays on when every connected one is turned off (flags: luneo.toml off,
/// disable_output off): the first one only luneod turned off, else the first.
fn fallback_output(flags: &[(bool, bool)]) -> Option<usize> {
    flags.iter().position(|(config_off, _)| !config_off).or((!flags.is_empty()).then_some(0))
}

/// Which connected outputs get a head: the enabled ones, the fallback when all are off, and one
/// rescued earlier (kept while the reason lasts: no blink and modeset on every scan).
fn keep_set(enabled: &[bool], fallback: Option<usize>, rescued: Option<usize>) -> Vec<bool> {
    (0..enabled.len()).map(|i| enabled[i] || fallback == Some(i) || rescued == Some(i)).collect()
}

/// The order to try outputs in when none came up: not turned off at runtime, then on in
/// luneo.toml but off at runtime, then the rest.
fn rescue_order(flags: &[(bool, bool)]) -> Vec<usize> {
    let mut order: Vec<usize> = (0..flags.len()).collect();
    order.sort_by_key(|&i| match flags[i] {
        (_, false) => 0,
        (false, true) => 1,
        (true, true) => 2,
    });
    order
}

/// VRR as wanted, as far as the connector can.
fn vrr_for(name: &str, want: &Want, support: VrrSupport) -> Vrr {
    match (want.vrr, support) {
        (v, VrrSupport::Supported) => v,
        (Vrr::Off, _) => Vrr::Off,
        (v, s) => {
            if want.vrr_asked {
                eprintln!("luneo-wm: {name}: VRR {v:?} asked for, but the output says {s:?}: off");
            }
            Vrr::Off
        }
    }
}

fn head_added_s<S: Stack>(wm: &mut Wm, info: connector::Info, crtc: crtc::Handle, id: crate::edid::Ident, cfg: Want) {
    let name = format!("{}-{}", info.interface().as_str(), info.interface_id());
    let Some(u) = wm.udev.as_mut() else { return };
    let Some(gpu) = S::gpu(u) else { return };
    let mode = pick_mode(&name, info.modes(), cfg.mode);
    let wl_mode = WlMode::from(mode);
    let (pw, ph) = info.size().unwrap_or((0, 0));
    // Make and model as the EDID says (clients and `desc:` see the same); none: the connector.
    let output = Output::new(
        name.clone(),
        PhysicalProperties {
            size: (pw as i32, ph as i32).into(),
            subpixel: Subpixel::Unknown,
            make: if id.make.is_empty() { "luneo".into() } else { id.make.clone() },
            model: if id.model.is_empty() { name.clone() } else { id.model.clone() },
        },
    );
    crate::screens::set_serial(&output, &id.serial);
    let scale = cfg.scale;
    output.change_current_state(Some(wl_mode), Some(transform_of(cfg.transform)), Some(Scale::Fractional(scale)), None);
    output.set_preferred(wl_mode);
    let planes = gpu.manager.device().planes(&crtc).ok();
    let feedback = planes.as_ref().and_then(|p| {
        crate::scanfb::build(gpu.render_node, gpu.node.dev_id(), &gpu.renderer.dmabuf_formats(), p)
    });
    let drm = match gpu.manager.initialize_output::<_, DrmElement<S::R>>(
        crtc,
        mode,
        &[info.handle()],
        &output,
        planes,
        &mut gpu.renderer,
        &DrmOutputRenderElements::default(),
    ) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("luneo-wm: output {name}: {e}");
            return;
        }
    };
    let vrr_support =
        drm.with_compositor(|c| c.vrr_supported(info.handle())).unwrap_or(VrrSupport::NotSupported);
    let vrr = vrr_for(&name, &cfg, vrr_support);
    if !cfg.tearing {
        eprintln!("luneo-wm: {name}: no tearing (LUNEO_WM_OUTPUTS)");
    }
    let all: Vec<(Output, bool)> = gpu.heads.iter().map(|h| (h.output.clone(), h.mirrors.is_some())).collect();
    let mirrors = crate::mirror::source_of(&output, cfg.mirror.as_deref(), &all);
    let global = mirrors.is_none().then(|| output.create_global::<Wm>(&wm.dh));
    let refresh = Duration::from_secs_f64(1000.0 / wl_mode.refresh.max(1) as f64);
    eprintln!(
        "luneo-wm: output {name} ({}) {}x{}@{:.2} scale {scale} vrr {vrr:?} ({vrr_support:?})",
        luneo_wmconf::description(&id.make, &id.model, &id.serial),
        wl_mode.size.w,
        wl_mode.size.h,
        wl_mode.refresh as f64 / 1000.0
    );
    gpu.heads.push(Head {
        output: output.clone(),
        ident: id,
        want: cfg,
        connector: info.handle(),
        crtc,
        drm,
        global,
        queued: false,
        queued_at: None,
        dirty: true,
        frames_timer: false,
        vrr,
        vrr_on: false,
        fs_bg: Id::new(),
        refresh,
        last_vblank: None,
        answer: None,
        chained: false,
        stats: FrameStats::default(),
        stats_since: Instant::now(),
        off: false,
        ctm_blob: None,
        feedback,
        tear: Default::default(),
        tear_feedback: None,
        mirrors: mirrors.clone(),
    });
    if vrr == Vrr::On {
        if let Some(h) = gpu.heads.last_mut() {
            h.vrr_on = h.drm.with_compositor(|c| c.use_vrr(true)).is_ok();
        }
    }
    match &mirrors {
        Some(src) => eprintln!("luneo-wm: {name} mirrors {}", src.name()),
        None => crate::screens::add(wm, output.clone()),
    }
    // The nightlight's matrix for an output that comes back.
    crate::ctm::reapply(wm, &output);
    wm.schedule_redraw();
}

/// luneo.toml's `[[output]]` changed: outputs turned on or off, then mode, scale and VRR of the
/// others, live (the position is read by screens.rs each time).
pub fn outputs_changed_s<S: Stack>(wm: &mut Wm) {
    scan_s::<S>(wm);
    let env = wm.udev.as_ref().map(|u| u.cfg.clone()).unwrap_or_default();
    let heads: Vec<(Output, crate::edid::Ident, Want)> = wm
        .udev
        .as_ref()
        .and_then(|u| S::gpu_ref(u))
        .map(|g| g.heads.iter().map(|h| (h.output.clone(), h.ident.clone(), h.want.clone())).collect())
        .unwrap_or_default();
    for (output, id, old) in heads {
        let name = output.name();
        let new = want(wm, &env, &name, &id);
        if new == old {
            continue;
        }
        let Some(u) = wm.udev.as_mut() else { return };
        let active = u.active;
        let Some(gpu) = S::gpu(u) else { return };
        let Some(h) = gpu.heads.iter_mut().find(|h| h.output == output) else { continue };
        h.want = new.clone();
        let mut size_changed = false;
        if new.mode != old.mode {
            let modes = gpu.manager.device().get_connector(h.connector, false).map(|i| i.modes().to_vec()).unwrap_or_default();
            if !modes.is_empty() {
                let mode = pick_mode(&name, &modes, new.mode);
                let wl_mode = WlMode::from(mode);
                if output.current_mode() != Some(wl_mode) {
                    if !active {
                        eprintln!("luneo-wm: {name}: mode change while the session is paused; at the next plug-in");
                    } else {
                        match h.drm.use_mode(mode, &mut gpu.renderer, &DrmOutputRenderElements::<S::R, DrmElement<S::R>>::default()) {
                            Ok(()) => {
                                output.change_current_state(Some(wl_mode), None, None, None);
                                output.set_preferred(wl_mode);
                                h.refresh = Duration::from_secs_f64(1000.0 / wl_mode.refresh.max(1) as f64);
                                h.queued = false;
                                h.dirty = true;
                                h.drm.reset_buffers();
                                size_changed = true;
                                eprintln!("luneo-wm: {name}: mode {}x{}@{:.2}", wl_mode.size.w, wl_mode.size.h, wl_mode.refresh as f64 / 1000.0);
                            }
                            Err(e) => eprintln!("luneo-wm: {name}: mode change refused ({e}); applies at the next plug-in"),
                        }
                    }
                }
            }
        }
        if (new.scale - old.scale).abs() > 1e-9 {
            output.change_current_state(None, None, Some(Scale::Fractional(new.scale)), None);
            size_changed = true;
            eprintln!("luneo-wm: {name}: scale {}", new.scale);
        }
        if new.transform != old.transform {
            output.change_current_state(None, Some(transform_of(new.transform)), None, None);
            h.dirty = true;
            h.drm.reset_buffers();
            size_changed = true;
            eprintln!("luneo-wm: {name}: transform {}", new.transform.name());
        }
        if (new.vrr, new.vrr_asked) != (old.vrr, old.vrr_asked) {
            let support = h.drm.with_compositor(|c| c.vrr_supported(h.connector)).unwrap_or(VrrSupport::NotSupported);
            h.vrr = vrr_for(&name, &new, support);
            let on = h.vrr == Vrr::On;
            if h.vrr_on != on && h.vrr != Vrr::Fullscreen {
                h.vrr_on = h.drm.with_compositor(|c| c.use_vrr(on)).is_ok() && on;
            }
            eprintln!("luneo-wm: {name}: vrr {:?}", h.vrr);
        }
        h.dirty = true;
        if size_changed {
            crate::screens::output_resized(wm, &output);
        }
    }
    sync_mirrors_s::<S>(wm);
    wm.schedule_redraw();
}

fn head_removed_s<S: Stack>(wm: &mut Wm, output: &Output) {
    crate::screens::remove(wm, output);
    crate::power::output_removed(wm, output);
    let Some(gpu) = wm.udev.as_mut().and_then(|u| S::gpu(u)) else { return };
    let Some(i) = gpu.heads.iter().position(|h| &h.output == output) else { return };
    let h = gpu.heads.remove(i);
    eprintln!("luneo-wm: output {} gone", output.name());
    if let Some(g) = h.global {
        wm.dh.disable_global::<Wm>(g.clone());
        // Removed a little later, so clients bound to it see it go first.
        let dh = wm.dh.clone();
        let _ = wm.handle.insert_source(Timer::from_duration(Duration::from_secs(5)), move |_, _, _| {
            dh.remove_global::<Wm>(g.clone());
            TimeoutAction::Drop
        });
    }
}

/// Another VT (Ctrl+Alt+Fn).
pub fn change_vt(wm: &mut Wm, vt: i32) {
    let Some(u) = wm.udev.as_mut() else { return };
    if let Err(e) = u.session.change_vt(vt) {
        eprintln!("luneo-wm: change to VT {vt}: {e}");
    }
}

/// Our VT is left: stop input and scanout until it comes back.
fn pause_s<S: Stack>(wm: &mut Wm) {
    eprintln!("luneo-wm: session paused");
    // Keys held now go up on another VT: hold-key clients hear the release now.
    crate::input::release_held(wm);
    let Some(u) = wm.udev.as_mut() else { return };
    u.active = false;
    u.libinput.suspend();
    if let Some(gpu) = S::gpu(u) {
        gpu.manager.pause();
    }
}

fn resume_s<S: Stack>(wm: &mut Wm) {
    eprintln!("luneo-wm: session active");
    let Some(u) = wm.udev.as_mut() else { return };
    u.active = true;
    if u.libinput.resume().is_err() {
        eprintln!("luneo-wm: libinput did not resume");
    }
    if let Some(gpu) = S::gpu(u) {
        // While locked the CRTCs go dark first (connectors off): the framebuffer from before
        // the switch may still show windows; the next locked frame brings the outputs back.
        let locked = wm.lock.locked;
        if let Err(e) = gpu.manager.activate(locked) {
            eprintln!("luneo-wm: drm activate: {e}");
            if locked {
                // Dark CRTCs failed: activate plainly, then switch every head off one by one
                // before anything renders (the locked frame turns each one on again).
                if let Err(e) = gpu.manager.activate(false) {
                    eprintln!("luneo-wm: drm activate (plain): {e}");
                }
                for h in &mut gpu.heads {
                    if let Err(e) = h.drm.with_compositor(|c| c.clear()) {
                        eprintln!("luneo-wm: {}: clear while locked: {e}", h.output.name());
                    }
                }
            }
        }
        for h in &mut gpu.heads {
            h.queued = false;
            h.dirty = true;
            h.drm.reset_buffers();
            h.tear.forget();
            h.tear_feedback = None;
        }
    }
    crate::lock::forget_frames(wm);
    // Outputs may have changed while away.
    scan_s::<S>(wm);
    // Another DRM master may have changed the colour state meanwhile.
    let outputs: Vec<Output> = wm.screens.iter().map(|s| s.output.clone()).collect();
    for o in &outputs {
        crate::ctm::reapply(wm, o);
    }
    // Keys held when we left (Ctrl+Alt of Ctrl+Alt+Fn) are up by now: release them, so no
    // modifier sticks (to the focus as well, which saw them go down).
    let keyboard = wm.seat.get_keyboard().expect("seat keyboard");
    let time = wm.start.elapsed().as_millis() as u32;
    for k in keyboard.pressed_keys() {
        crate::input::key(wm, k.raw(), smithay::backend::input::KeyState::Released, time, None);
    }
    wm.suppressed.clear();
    wm.schedule_redraw();
}

/// A frame reached the screen: clients may draw the next one; the output renders again when
/// something changed meanwhile (or a flight goes on).
fn vblank_s<S: Stack>(wm: &mut Wm, crtc: crtc::Handle, meta: Option<&DrmEventMetadata>) {
    let active_output = wm.output.clone();
    let flying = wm.camera.flying();
    // Asked before the tick: a fade that ends here needs one more frame, without it (else its last faint
    // step stayed on screen until something else drew, os-tester 0.8.0 G1).
    let fading = crate::look::animating(wm);
    crate::look::tick(wm);
    if fading && !crate::look::animating(wm) {
        // The other outputs may show it too.
        wm.schedule_redraw();
    }
    let Some(gpu) = wm.udev.as_mut().and_then(|u| S::gpu(u)) else { return };
    let Some(h) = gpu.heads.iter_mut().find(|h| h.crtc == crtc) else { return };
    // The frame is on screen: its surfaces hear when (the vblank's time and sequence).
    let time: Time<Monotonic> = match meta.map(|m| m.time) {
        Some(DrmEventTime::Monotonic(t)) if !t.is_zero() => t.into(),
        _ => Clock::<Monotonic>::new().now(),
    };
    let refresh = if h.vrr_on { Refresh::variable(h.refresh) } else { Refresh::fixed(h.refresh) };
    let seq = meta.map_or(0, |m| m.sequence as u64);
    use wp_presentation_feedback::Kind;
    if h.tear.pending.is_some() {
        // Our async flip (tear.rs): the DrmCompositor queued nothing, it is not told.
        h.tear.async_shown();
        if let Some(mut fb) = h.tear_feedback.take() {
            fb.presented(time, refresh, seq, Kind::HwClock | Kind::HwCompletion);
        }
    } else {
        match h.drm.frame_submitted() {
            Ok(Some(mut fb)) => fb.presented(time, refresh, seq, Kind::Vsync | Kind::HwClock | Kind::HwCompletion),
            Ok(None) => {}
            Err(e) => eprintln!("luneo-wm: frame_submitted: {e}"),
        }
        h.tear.vsync_shown();
    }
    let now = Instant::now();
    // Frames rendered back to back (one per vblank): how evenly they reach the screen.
    let mut late = false;
    if let Some(l) = h.last_vblank.filter(|_| h.chained) {
        let gap = now - l;
        h.stats.max_gap = h.stats.max_gap.max(gap);
        if gap > h.refresh + h.refresh / 2 {
            h.stats.late += 1;
            late = true;
        }
    }
    if let Some((at, render)) = h.queued_at.take().filter(|_| stats_log()) {
        let took = now - at;
        if took > h.refresh + h.refresh / 2 {
            // The first few of each ten seconds one by one: what else happened then?
            if h.stats.slow < 5 {
                eprintln!(
                    "luneo-wm: slow frame {}: out {:.1} ms after its render began, which took {:.1} ms (chained {})",
                    h.output.name(),
                    took.as_secs_f64() * 1000.0,
                    render.as_secs_f64() * 1000.0,
                    h.chained
                );
            }
            h.stats.slow += 1;
            h.stats.slow_max = h.stats.slow_max.max(took);
        }
    }
    // B-197: always counted (latency.rs), the hardware's time of the flip.
    wm.lat.frame(late);
    if let Some(a) = h.answer.take() {
        wm.lat.shown(a, time.into());
    }
    h.stats.frames += 1;
    h.last_vblank = Some(now);
    h.queued = false;
    let output = h.output.clone();
    let again = h.dirty || (flying && active_output.as_ref() == Some(&output)) || fading;
    h.dirty = false;
    h.chained = again;
    // LUNEO_WM_STATS=1: every 10 s with frames, what each output did (measurements).
    if stats_log() && h.stats_since.elapsed() >= Duration::from_secs(10) {
        let s = std::mem::take(&mut h.stats);
        eprintln!(
            "luneo-wm: stats {} frames={} max_gap_ms={:.1} late={} slow={} slow_max_ms={:.1} refresh_ms={:.2} vrr={} scanout={} composed={} \
             tear={} render_avg_ms={:.2} render_max_ms={:.1} fs_composed_why=format:{}/failed:{}/none:{} fs_buf={} fs_above={} above=[{}]",
            output.name(),
            s.frames,
            s.max_gap.as_secs_f64() * 1000.0,
            s.late,
            s.slow,
            s.slow_max.as_secs_f64() * 1000.0,
            h.refresh.as_secs_f64() * 1000.0,
            h.vrr_on,
            s.scanout,
            s.composed,
            std::mem::take(&mut h.tear.count),
            s.render_sum.as_secs_f64() * 1000.0 / s.rendered.max(1) as f64,
            s.render_max.as_secs_f64() * 1000.0,
            s.why_format,
            s.why_failed,
            s.why_none,
            match s.fs_buf {
                Some(Some((f, m))) => format!("{f}:{m:#x}"),
                Some(None) => "shm".into(),
                None => "-".into(),
            },
            s.fs_above,
            s.fs_above_what.iter().flatten().map(|(k, w, h, st)| format!("{k}:{w}x{h}:{st}")).collect::<Vec<_>>().join(",")
        );
        h.stats_since = now;
    }
    crate::screens::send_frames(wm, &output);
    crate::lock::send_frames(wm, &output);
    if again {
        render_output_s::<S>(wm, &output);
        if crate::audit::on() {
            crate::audit::end(wm);
        }
    }
}

/// Renders every output that has something new (called from `Wm::schedule_redraw`).
pub fn render_s<S: Stack>(wm: &mut Wm) {
    crate::look::tick(wm);
    crate::look::update_dimmed(wm);
    let outputs: Vec<Output> =
        wm.udev.as_ref().and_then(|u| S::gpu_ref(u)).map(|g| g.heads.iter().map(|h| h.output.clone()).collect()).unwrap_or_default();
    for o in outputs {
        render_output_s::<S>(wm, &o);
    }
}

fn render_output_s<S: Stack>(wm: &mut Wm, output: &Output) {
    let Some(u) = wm.udev.as_mut() else { return };
    let active = u.active;
    let no_scanout = u.no_scanout;
    let Some(gpu) = S::gpu(u) else { return };
    let Some(h) = gpu.heads.iter_mut().find(|h| &h.output == output) else { return };
    if !active || h.queued {
        h.dirty = true;
        return;
    }
    if wm.lock.locked && !crate::lock::may_try(wm, Some(output)) {
        // A failed locked frame waits out its backoff (lock::retry renders it then).
        if let Some(h) = wm.udev.as_mut().and_then(|u| S::gpu(u)).and_then(|g| g.heads.iter_mut().find(|h| &h.output == output)) {
            h.dirty = true;
        }
        return;
    }
    let Some(gpu) = wm.udev.as_mut().and_then(|u| S::gpu(u)) else { return };
    let Some(h) = gpu.heads.iter_mut().find(|h| &h.output == output) else { return };
    if h.off {
        // Switched off: shows nothing (a lock counts as shown there).
        h.dirty = true;
        crate::lock::rendered(wm, Some(output));
        return;
    }
    if let Some(src) = h.mirrors.clone() {
        render_mirror_s::<S>(wm, output, &src);
        return;
    }
    let fs_bg = h.fs_bg.clone();
    let renderer: *mut S::R = &mut gpu.renderer;
    // SAFETY: the renderer lives in wm.udev, which building the elements doesn't touch (the
    // same split as backend::render).
    let renderer = unsafe { &mut *renderer };
    let is_active = wm.output.as_ref() == Some(output);
    if is_active && wm.camera.flying() {
        wm.camera_frame();
    }
    let locked = wm.lock.locked;
    let started = Instant::now();
    let mut elements = if locked {
        // Only the lock surface (or black) and the pointer.
        let scale = output.current_scale().fractional_scale();
        let mut v = if is_active { cursor_elements(wm, renderer, scale, 1.0) } else { Vec::new() };
        v.extend(crate::lock::elements(wm, renderer, output).into_iter().map(DrmElement::from));
        v
    } else {
        elements(wm, renderer, output, is_active, fs_bg.clone(), true)
    };
    let clear = backdrop_as_clear(&mut elements, &fs_bg);
    let fullscreen = is_active && wm.fullscreen_shown().is_some();
    // The shown fullscreen window's surface: why it was composed goes into the stats.
    let fs_id = fullscreen
        .then(|| wm.fullscreen_shown().and_then(|w| WaylandFocus::wl_surface(&w.window).map(|s| Id::from_wayland_resource(&*s))))
        .flatten();
    let fs_buf = if fs_id.is_some() && stats_log() {
        fs_buffer(wm.fullscreen_shown().and_then(|w| WaylandFocus::wl_surface(&w.window)))
    } else {
        None
    };
    if crate::backend::debug() {
        eprintln!("luneo-wm: render {} +{} ms ({} elements)", output.name(), wm.start.elapsed().as_millis(), elements.len());
    }
    // A fullscreen game that asks for tearing: its buffer and the frame as tear.rs compares it.
    let tear = fs_id.as_ref().and_then(|fs| tear_input_s::<S>(wm, output, fs, &elements));
    if let Some(t) = &tear {
        if try_async_s::<S>(wm, output, t) {
            return;
        }
    }
    let Some(gpu) = wm.udev.as_mut().and_then(|u| S::gpu(u)) else { return };
    let Some(h) = gpu.heads.iter_mut().find(|h| &h.output == output) else { return };
    if h.tear.need_full {
        // Async frames went past the DrmCompositor: it commits every plane again (tear.rs).
        if let Err(e) = h.drm.with_compositor(|c| c.reset_state()) {
            eprintln!("luneo-wm: reset after tearing {}: {e}", output.name());
        }
    }
    if h.vrr == Vrr::Fullscreen && h.vrr_on != fullscreen {
        h.vrr_on = h.drm.with_compositor(|c| c.use_vrr(fullscreen)).is_ok() && fullscreen;
    }
    let flags = if no_scanout { FrameFlags::empty() } else { scanout_flags(wm.conf.cur.render.overlay_planes) };
    let mut scanout = false;
    let mut primary: Option<Id> = None;
    let mut why: Option<Option<RenderingReason>> = None;
    let res = h.drm.render_frame(renderer, &elements, clear, flags).map(|r| {
        if let PrimaryPlaneElement::Element(e) = &r.primary_element {
            use smithay::backend::renderer::element::Element as _;
            scanout = true;
            primary = Some(e.id().clone());
        }
        if let Some(id) = &fs_id {
            if let Some(RenderElementPresentationState::Rendering { reason }) =
                r.states.element_render_state(id.clone()).map(|s| s.presentation_state)
            {
                why = Some(reason);
            }
        }
        (!r.is_empty).then(|| r.states.clone())
    });
    match why {
        Some(Some(RenderingReason::FormatUnsupported)) => h.stats.why_format += 1,
        Some(Some(RenderingReason::ScanoutFailed)) => h.stats.why_failed += 1,
        Some(None) => h.stats.why_none += 1,
        None => {}
    }
    if why.is_some() && stats_log() {
        use smithay::backend::renderer::element::Element as _;
        h.stats.fs_buf = Some(fs_buf);
        h.stats.fs_above = fs_id.as_ref().and_then(|id| elements.iter().position(|e| e.id() == id)).unwrap_or(0);
        h.stats.fs_above_what = [None; 4];
        if let Ok(Some(states)) = &res {
            for (slot, e) in h.stats.fs_above_what.iter_mut().zip(&elements[..h.stats.fs_above]) {
                let state = match states.element_render_state(e.id().clone()).map(|s| s.presentation_state) {
                    Some(RenderElementPresentationState::ZeroCopy) => 'z',
                    Some(RenderElementPresentationState::Rendering { .. }) => 'r',
                    Some(RenderElementPresentationState::Skipped) => 's',
                    None => '?',
                };
                let g = e.geometry(output.current_scale().fractional_scale().into());
                *slot = Some((element_kind(e), g.size.w, g.size.h, state));
            }
        }
    }
    // The head lends its feedback while the windows hear it (they need `wm`).
    let fb = if matches!(res, Ok(Some(_))) { h.feedback.take() } else { None };
    if let (Ok(Some(states)), Some(fb)) = (&res, fb) {
        crate::scanfb::send(wm, output, states, &fb);
        if let Some(h) = wm.udev.as_mut().and_then(|u| S::gpu(u)).and_then(|g| g.heads.iter_mut().find(|h| &h.output == output)) {
            h.feedback = Some(fb);
        }
    }
    // What the frame drew answers its presentation feedback at the vblank (present.rs).
    let feedback = match &res {
        Ok(Some(states)) => Some(crate::present::take(wm, output, states)),
        _ => None,
    };
    let Some(gpu) = wm.udev.as_mut().and_then(|u| S::gpu(u)) else { return };
    let Some(h) = gpu.heads.iter_mut().find(|h| &h.output == output) else { return };
    let outcome = match res {
        Ok(Some(_)) => match h.drm.queue_frame(feedback.expect("feedback")) {
            Ok(()) => Frame::Queued,
            Err(e) => {
                eprintln!("luneo-wm: queue_frame {}: {e}", output.name());
                Frame::Failed
            }
        },
        Ok(_) => Frame::Unchanged,
        Err(e) => {
            eprintln!("luneo-wm: render {}: {e}", output.name());
            Frame::Failed
        }
    };
    let queued = outcome == Frame::Queued;
    if crate::audit::on() {
        crate::audit::output_frame(queued);
    }
    h.queued = queued;
    h.queued_at = queued.then(|| (started, started.elapsed()));
    if queued && h.answer.is_none() {
        // An answered input rides on this frame to its page flip (latency.rs).
        h.answer = wm.lat.take_answered();
    }
    let mirrored = queued && gpu.heads.iter().any(|m| m.mirrors.as_ref() == Some(output));
    let Some(h) = gpu.heads.iter_mut().find(|h| &h.output == output) else { return };
    if queued {
        // The base the next async frames compare to: this frame, if it scanned the game out.
        let base = tear.filter(|t| primary.as_ref() == Some(&t.fs)).map(|t| (t.fs, t.snaps, t.kind, t.allowed));
        h.tear.vsynced(base);
    }
    let took = started.elapsed();
    h.stats.render_sum += took;
    h.stats.render_max = h.stats.render_max.max(took);
    h.stats.rendered += 1;
    if queued {
        if scanout {
            h.stats.scanout += 1;
        } else {
            h.stats.composed += 1;
        }
    }
    if !queued {
        // No vblank follows: the next frame isn't back to back (stats).
        h.chained = false;
    }
    if outcome == Frame::Failed {
        // The next render must not count as "unchanged" against a frame that never showed.
        h.drm.reset_buffers();
        h.dirty = true;
    }
    if locked {
        crate::lock::frame(wm, Some(output), outcome);
    }
    if mirrored {
        // Outputs mirroring this one show the new picture too.
        let mirrors: Vec<Output> = wm
            .udev
            .as_ref()
            .and_then(|u| S::gpu_ref(u))
            .map(|g| g.heads.iter().filter(|m| m.mirrors.as_ref() == Some(output)).map(|m| m.output.clone()).collect())
            .unwrap_or_default();
        for m in mirrors {
            render_output_s::<S>(wm, &m);
        }
    }
    let Some(h) = wm.udev.as_mut().and_then(|u| S::gpu(u)).and_then(|g| g.heads.iter_mut().find(|h| &h.output == output))
    else {
        return;
    };
    if queued {
        return;
    }
    // Nothing new on screen: clients still get their frame callbacks, once per refresh. A
    // flight or fade whose frame moved nothing (its first frame, a pixel-rounded step) has no
    // vblank to go on from: it renders again after one refresh, else it stood still until the
    // next commit or input (a kitty cursor blink: ~0.5 s stalls when Super+Tab was spammed).
    if h.frames_timer {
        return;
    }
    h.frames_timer = true;
    let wait = h.refresh;
    let output = output.clone();
    let _ = wm.handle.insert_source(Timer::from_duration(wait), move |_, _, wm| {
        if let Some(h) = wm.udev.as_mut().and_then(|u| S::gpu(u)).and_then(|g| g.heads.iter_mut().find(|h| h.output == output)) {
            h.frames_timer = false;
        }
        crate::screens::send_frames(wm, &output);
        crate::lock::send_frames(wm, &output);
        let moving = (wm.camera.flying() && wm.output.as_ref() == Some(&output)) || crate::look::animating(wm);
        if moving {
            render_output_s::<S>(wm, &output);
        }
        TimeoutAction::Drop
    });
}

/// The black behind a full screen window becomes the clear colour instead of an element: then the window is the last
/// one, and the primary plane may show its buffer itself (scaled by the display engine), also when it leaves bars
/// (squeeze.rs). Where the hardware can't, the frame is composed as before.
fn backdrop_as_clear<E: smithay::backend::renderer::element::Element>(elements: &mut Vec<E>, backdrop: &Id) -> [f32; 4] {
    if elements.last().is_some_and(|e| e.id() == backdrop) {
        elements.pop();
        return BLACK;
    }
    CLEAR
}

/// Planes a frame may use: primary (fullscreen games) and cursor always, overlay planes only with
/// `[render] overlay_planes` (on amdgpu a window could vanish for a frame with them).
fn scanout_flags(overlay: bool) -> FrameFlags {
    if overlay { FrameFlags::DEFAULT } else { FrameFlags::DEFAULT - FrameFlags::ALLOW_OVERLAY_PLANE_SCANOUT }
}

/// A mirroring output's frame (B-156): the source's picture, fitted (mirror.rs). No tearing, no
/// per-surface feedback; the surfaces hear their frames from the source.
fn render_mirror_s<S: Stack>(wm: &mut Wm, output: &Output, src: &Output) {
    let Some(gpu) = wm.udev.as_mut().and_then(|u| S::gpu(u)) else { return };
    let Some(h) = gpu.heads.iter_mut().find(|h| &h.output == output) else { return };
    let fs_bg = h.fs_bg.clone();
    let renderer: *mut S::R = &mut gpu.renderer;
    // SAFETY: as in render_output_s.
    let renderer = unsafe { &mut *renderer };
    let started = Instant::now();
    let elements = crate::mirror::elements(wm, renderer, output, src, fs_bg);
    let Some(gpu) = wm.udev.as_mut().and_then(|u| S::gpu(u)) else { return };
    let Some(h) = gpu.heads.iter_mut().find(|h| &h.output == output) else { return };
    let (at, k) = crate::mirror::place(output, src);
    let flags = scanout_flags(wm.conf.cur.render.overlay_planes);
    let res = crate::blur::placed(at, k, || h.drm.render_frame(renderer, &elements, CLEAR, flags))
        .map(|r| (!r.is_empty).then(|| r.states.clone()));
    let feedback = match &res {
        Ok(Some(states)) => Some(crate::present::take(wm, output, states)),
        _ => None,
    };
    let Some(h) = wm.udev.as_mut().and_then(|u| S::gpu(u)).and_then(|g| g.heads.iter_mut().find(|h| &h.output == output)) else { return };
    let outcome = match res {
        Ok(Some(_)) => match h.drm.queue_frame(feedback.expect("feedback")) {
            Ok(()) => Frame::Queued,
            Err(e) => {
                eprintln!("luneo-wm: queue_frame {}: {e}", output.name());
                Frame::Failed
            }
        },
        Ok(_) => Frame::Unchanged,
        Err(e) => {
            eprintln!("luneo-wm: render {} (mirror): {e}", output.name());
            Frame::Failed
        }
    };
    h.queued = outcome == Frame::Queued;
    if !h.queued {
        h.chained = false;
    }
    if outcome == Frame::Failed {
        h.drm.reset_buffers();
        h.dirty = true;
    }
    let took = started.elapsed();
    h.stats.render_sum += took;
    h.stats.render_max = h.stats.render_max.max(took);
    h.stats.rendered += 1;
    if h.queued {
        h.stats.composed += 1;
    }
}

/// What tear.rs needs of a frame that shows a fullscreen window asking for tearing.
struct TearInput {
    fs: Id,
    buffer: smithay::backend::renderer::utils::Buffer,
    kind: crate::tear::BufKind,
    snaps: Vec<crate::tear::Snap>,
    /// Config, window rule and output allow it.
    allowed: bool,
}

fn tear_input_s<S: Stack>(wm: &Wm, output: &Output, fs: &Id, elements: &[DrmElement<S::R>]) -> Option<TearInput> {
    use smithay::backend::renderer::element::Element as _;
    let gpu = S::gpu_ref(wm.udev.as_ref()?)?;
    let h = gpu.heads.iter().find(|h| &h.output == output)?;
    // A rotated output scans out through plane rotation (or composites): no async flips there.
    if !gpu.tear_cap || !h.want.tearing || !h.want.transform.is_normal() || !wm.conf.cur.games.tearing || wm.lock.locked {
        return None;
    }
    let w = wm.fullscreen_shown()?;
    let surface = WaylandFocus::wl_surface(&w.window)?;
    if !crate::present::wants_tearing(&surface) {
        return None;
    }
    let (buffer, kind) = crate::tear::surface_buffer(&surface)?;
    let scale = output.current_scale().fractional_scale().into();
    let snaps = elements
        .iter()
        .map(|e| crate::tear::Snap { id: e.id().clone(), commit: e.current_commit(), geo: e.geometry(scale), src: e.src() })
        .collect();
    let allowed = crate::rules::effects(&wm.conf.cur, &w.app_id, &w.title).tearing.unwrap_or(true);
    Some(TearInput { fs: fs.clone(), buffer, kind, snaps, allowed })
}

/// Shows a pure game frame with an async flip (tear.rs). False: it goes the vsynced way.
fn try_async_s<S: Stack>(wm: &mut Wm, output: &Output, t: &TearInput) -> bool {
    let Some(gpu) = wm.udev.as_mut().and_then(|u| S::gpu(u)) else { return false };
    let Some(h) = gpu.heads.iter_mut().find(|h| &h.output == output) else { return false };
    if h.off || h.vrr == Vrr::Fullscreen && !h.vrr_on || !h.tear.may(&t.fs, &t.snaps, &t.kind) {
        return false;
    }
    let Some(gbm) = gpu.gbm.as_ref() else { return false };
    let plane = h.drm.with_compositor(|c| c.plane());
    match h.tear.flip(&gpu.fd, gbm, plane, &t.fs, t.buffer.clone(), t.snaps.clone()) {
        Ok(true) => {}
        Ok(false) => return false,
        Err(e) => {
            eprintln!("luneo-wm: tearing {}: {e}", output.name());
            return false;
        }
    }
    h.queued = true;
    h.chained = true;
    h.stats.scanout += 1;
    // The game's presentation feedback answers at the flip's event (zero copy, no vsync).
    let mut states = smithay::backend::renderer::element::RenderElementStates { states: Default::default() };
    states.states.insert(
        t.fs.clone(),
        smithay::backend::renderer::element::RenderElementState {
            visible_area: (t.kind.w * t.kind.h).max(1) as usize,
            presentation_state: RenderElementPresentationState::ZeroCopy,
        },
    );
    let fb = crate::present::take(wm, output, &states);
    if let Some(h) = wm.udev.as_mut().and_then(|u| S::gpu(u)).and_then(|g| g.heads.iter_mut().find(|h| &h.output == output)) {
        h.tear_feedback = Some(fb);
    }
    true
}

/// One output ("" = all) renders again at the next redraw.
pub fn mark_dirty_s<S: Stack>(wm: &mut Wm, name: &str) {
    if let Some(gpu) = wm.udev.as_mut().and_then(|u| S::gpu(u)) {
        for h in gpu.heads.iter_mut().filter(|h| name.is_empty() || h.output.name() == name) {
            h.dirty = true;
        }
    }
}

/// Rendering is possible now (the session is active and has an output).
pub fn can_render_s<S: Stack>(wm: &Wm) -> bool {
    wm.udev.as_ref().is_some_and(|u| u.active && S::gpu_ref(u).is_some_and(|g| !g.heads.is_empty()))
}

/// Switches an output's display on or off (DPMS, W6). Off: the CRTC goes inactive, nothing
/// renders; on: the next frame re-enables it. Returns whether it is in the asked state.
pub fn set_power_s<S: Stack>(wm: &mut Wm, output: &Output, on: bool) -> bool {
    let Some(u) = wm.udev.as_mut() else { return false };
    let active = u.active;
    let Some(gpu) = S::gpu(u) else { return false };
    let Some(h) = gpu.heads.iter_mut().find(|h| &h.output == output) else { return false };
    if h.off == !on {
        return true;
    }
    if on {
        h.off = false;
        h.queued = false;
        h.dirty = true;
        // A full frame: the next queue_frame turns the CRTC on again.
        h.drm.reset_buffers();
        eprintln!("luneo-wm: {} on", output.name());
        wm.schedule_redraw();
        return true;
    }
    if !active {
        // Paused (another VT): off once we are back, by the next request.
        return false;
    }
    match h.drm.with_compositor(|c| c.clear()) {
        Ok(()) => {
            h.off = true;
            h.queued = false;
            eprintln!("luneo-wm: {} off", output.name());
            true
        }
        Err(e) => {
            eprintln!("luneo-wm: {} off: {e}", output.name());
            false
        }
    }
}

/// Sets a colour matrix on an output's CRTC (row-major 3×3, None: identity): the CRTC's CTM
/// property where the driver has one, else a gamma ramp with the diagonal (the nightlight's
/// matrices are diagonal). Err: neither works.
pub fn set_ctm_s<S: Stack>(wm: &mut Wm, output: &Output, m: Option<[f64; 9]>) -> Result<(), String> {
    use smithay::reexports::drm::control::property;
    let Some(gpu) = wm.udev.as_mut().and_then(|u| S::gpu(u)) else { return Err("no GPU".into()) };
    let Some(h) = gpu.heads.iter_mut().find(|h| &h.output == output) else { return Err("no such output".into()) };
    let dev = gpu.manager.device();
    let props = dev.get_properties(h.crtc).map_err(|e| e.to_string())?;
    let ctm_prop = props
        .as_hashmap(dev)
        .map_err(|e| e.to_string())?
        .get("CTM")
        .map(|i| i.handle());
    if let Some(prop) = ctm_prop {
        let value = match m {
            None => 0,
            Some(m) => {
                let blob = CtmBlob { matrix: m.map(s31_32) };
                match dev.create_property_blob(&blob).map_err(|e| format!("CTM blob: {e}"))? {
                    property::Value::Blob(id) => id,
                    _ => return Err("CTM blob: unexpected value".into()),
                }
            }
        };
        dev.set_property(h.crtc, prop, value).map_err(|e| format!("CTM: {e}"))?;
        if let Some(old) = std::mem::replace(&mut h.ctm_blob, (value != 0).then_some(value)) {
            let _ = dev.destroy_property_blob(old);
        }
        return Ok(());
    }
    // No CTM: the legacy gamma ramp (atomic drivers map it onto GAMMA_LUT).
    let len = dev.get_crtc(h.crtc).map_err(|e| e.to_string())?.gamma_length() as usize;
    if len < 2 {
        return Err("the CRTC has neither CTM nor a gamma ramp".into());
    }
    let gains = m.map_or([1.0; 3], |m| [m[0], m[4], m[8]]);
    let ramp = |g: f64| -> Vec<u16> {
        (0..len).map(|i| ((i as f64 / (len - 1) as f64) * g.clamp(0.0, 1.0) * 65535.0).round() as u16).collect()
    };
    let (r, g, b) = (ramp(gains[0]), ramp(gains[1]), ramp(gains[2]));
    dev.set_gamma(h.crtc, &r, &g, &b).map_err(|e| format!("gamma: {e}"))
}

/// struct drm_color_ctm.
#[repr(C)]
struct CtmBlob {
    matrix: [u64; 9],
}

/// A coefficient in the S31.32 sign-magnitude format of drm_color_ctm.
fn s31_32(v: f64) -> u64 {
    let mag = (v.abs() * (1u64 << 32) as f64).round().min((1u64 << 63) as f64 - 1.0) as u64;
    if v < 0.0 { mag | (1 << 63) } else { mag }
}

/// What an output shows, front to back: the cursor (active output), then the map, a fullscreen
/// window alone, or the space (windows and layers) where its camera looks.
pub fn elements<R: crate::gfx::Gfx>(
    wm: &mut Wm,
    renderer: &mut R,
    output: &Output,
    active: bool,
    fs_bg: Id,
    cursor: bool,
) -> Vec<DrmElement<R>> {
    let mut out: Vec<DrmElement<R>> = Vec::new();
    let scale = output.current_scale().fractional_scale();
    if crate::audit::on() {
        crate::audit::windows(wm, output);
    }
    if active && cursor {
        // Zoomed, the pointer grows with the picture.
        let zoom = crate::zoom::factor(wm, output);
        out.extend(cursor_elements(wm, renderer, scale, zoom));
    }
    let shown = if active && wm.fullscreen_shown().is_some() {
        crate::backend::fullscreen_elements(wm, renderer, fs_bg)
    } else {
        // Windows through look.rs (corners, dimming, fades), world surfaces when luneod has some.
        crate::backend::world_elements(wm, renderer, output)
    };
    // Desktop zoom (set_zoom, A-12): everything but the pointer, scaled around the pointer.
    match crate::zoom::wrap(wm, output, shown) {
        Ok(z) => out.extend(z.into_iter().map(DrmElement::from)),
        Err(plain) => out.extend(plain.into_iter().map(DrmElement::from)),
    }
    out
}

/// A short name of a frame element's kind (stats).
fn element_kind<R: crate::gfx::Gfx>(e: &DrmElement<R>) -> &'static str {
    match e {
        DrmElement::Map(MapElement::Surface(_)) => "surface",
        DrmElement::Map(MapElement::Solid(_)) => "solid",
        DrmElement::Map(_) => "map",
        DrmElement::Zoomed(_) => "zoomed",
        DrmElement::Cursor(_) => "cursor",
        DrmElement::CursorSurface(_) => "cursor-surface",
        DrmElement::ZoomedCursor(_) | DrmElement::ZoomedCursorSurface(_) => "zoomed-cursor",
        _ => "other",
    }
}

/// The format and modifier of the dmabuf `surface` shows (None: shm or no buffer): stats.
fn fs_buffer(surface: Option<std::borrow::Cow<'_, smithay::reexports::wayland_server::protocol::wl_surface::WlSurface>>) -> Option<(Fourcc, u64)> {
    use smithay::backend::allocator::Buffer as _;
    let surface = surface?;
    let buf = smithay::backend::renderer::utils::with_renderer_surface_state(&surface, |s| s.buffer().cloned()).flatten()?;
    let d = smithay::wayland::dmabuf::get_dmabuf(&buf).ok()?;
    Some((d.format().code, d.format().modifier.into()))
}

/// The pointer's image at the pointer; `zoom` > 1 (desktop zoom, A-12) scales it around its
/// hotspot, a named cursor loaded at that size (sharp). A cursor that big leaves the cursor plane
/// and is composited while the zoom lasts.
pub fn cursor_elements<R: crate::gfx::Gfx>(wm: &mut Wm, renderer: &mut R, scale: f64, zoom: f64) -> Vec<DrmElement<R>> {
    let pos = wm.pointer_screen;
    let origin: Point<i32, Physical> = pos.to_physical(scale).to_i32_round();
    let zoomed = zoom > 1.0;
    let mut status = wm.cursor.clone();
    if let CursorImageStatus::Surface(s) = &status {
        if !smithay::utils::IsAlive::alive(s) {
            status = CursorImageStatus::default_named();
            wm.cursor = status.clone();
        }
    }
    match status {
        CursorImageStatus::Hidden => Vec::new(),
        CursorImageStatus::Named(icon) => {
            let Some(u) = wm.udev.as_mut() else { return Vec::new() };
            let img = u.cursors.get(icon, scale * zoom);
            let at = (pos - img.hotspot.to_f64()).to_physical(scale);
            MemoryRenderBufferRenderElement::from_buffer(renderer, at, &img.buffer, None, None, None, Kind::Cursor)
                .map(|e| match zoomed {
                    true => vec![DrmElement::from(RescaleRenderElement::from_element(e, origin, zoom))],
                    false => vec![DrmElement::from(e)],
                })
                .unwrap_or_default()
        }
        CursorImageStatus::Surface(surface) => {
            let hotspot = with_states(&surface, |s| {
                s.data_map.get::<std::sync::Mutex<CursorImageAttributes>>().map(|a| a.lock().unwrap().hotspot)
            })
            .unwrap_or_default();
            let at: Point<i32, Physical> = (pos - hotspot.to_f64()).to_physical(scale).to_i32_round();
            render_elements_from_surface_tree::<_, WaylandSurfaceRenderElement<R>>(
                renderer,
                &surface,
                at,
                scale,
                1.0,
                Kind::Cursor,
            )
            .into_iter()
            .map(|e| match zoomed {
                true => DrmElement::from(RescaleRenderElement::from_element(e, origin, zoom)),
                false => DrmElement::from(e),
            })
            .collect()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn black_behind_full_screen_is_the_clear_colour() {
        use smithay::backend::renderer::element::Kind;
        use smithay::backend::renderer::element::solid::SolidColorRenderElement;
        use smithay::backend::renderer::utils::CommitCounter;
        let solid = |id: &Id| {
            let r = smithay::utils::Rectangle::from_size((8, 8).into());
            SolidColorRenderElement::new(id.clone(), r, CommitCounter::default(), BLACK, Kind::Unspecified)
        };
        let (game, bg) = (Id::new(), Id::new());
        let mut v = vec![solid(&game), solid(&bg)];
        assert_eq!(backdrop_as_clear(&mut v, &bg), BLACK);
        assert_eq!(v.len(), 1);
        // The desktop has none.
        assert_eq!(backdrop_as_clear(&mut v, &bg), CLEAR);
        assert_eq!(v.len(), 1);
    }

    #[test]
    fn one_output_stays_on() {
        // (luneo.toml off, disable_output off)
        assert_eq!(fallback_output(&[(true, false), (false, true)]), Some(1), "runtime off before config off");
        assert_eq!(fallback_output(&[(true, false), (true, true)]), Some(0));
        assert_eq!(fallback_output(&[]), None);
        assert_eq!(rescue_order(&[(true, true), (false, true), (true, false), (false, false)]), [2, 3, 1, 0]);
    }

    #[test]
    fn a_rescued_output_stays_kept_over_later_scans() {
        // DP-2 (0) is enabled but never comes up; eDP-1 (1) is off at runtime and was rescued.
        let enabled = [true, false];
        assert_eq!(keep_set(&enabled, None, None), [true, false], "before the rescue");
        assert_eq!(keep_set(&enabled, None, Some(1)), [true, true], "the next scan keeps the rescued head");
        assert_eq!(keep_set(&[false, false], Some(0), Some(1)), [true, true]);
    }

    #[test]
    fn ctm_fixed_point() {
        assert_eq!(s31_32(1.0), 1 << 32);
        assert_eq!(s31_32(0.5), 1 << 31);
        assert_eq!(s31_32(-1.0), (1 << 32) | (1 << 63));
        assert_eq!(s31_32(0.0), 0);
    }

    #[test]
    fn outputs_cfg() {
        let c = parse_outputs("DP-2:mode=3440x1440@100,vrr=fullscreen; eDP-1:scale=1.5,tearing=on;X");
        assert_eq!(c["DP-2"].mode, Some((3440, 1440, Some(100_000))));
        assert_eq!(c["DP-2"].vrr, Some(Vrr::Fullscreen));
        assert_eq!(c["eDP-1"].scale, Some(1.5));
        assert_eq!(c["eDP-1"].tearing, Some(true));
        assert_eq!(c["X"], OutputCfg::default());
        assert!(parse_outputs("").is_empty());
    }
}
