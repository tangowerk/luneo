//! The recording: Wayland capture session (ext-image-copy-capture into own dmabufs), frame
//! pacing, conversion + encoding, audio pumping and the MP4 fragments.
//!
//! Pacing: frames are requested shortly before the next 1/fps slot is due; the compositor
//! answers on its next damaged frame, so a still screen produces no frames (variable frame
//! rate) and a 100 Hz output yields ~60 fps without wasted copies.

use std::fs::File;
use std::os::fd::AsFd;
use std::sync::Arc;
use std::time::Duration;

use wayland_client::{
    Connection, Dispatch, Proxy, QueueHandle, WEnum,
    protocol::{wl_buffer, wl_output, wl_registry},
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
use wayland_protocols::wp::linux_dmabuf::zv1::client::{
    zwp_linux_buffer_params_v1::{self, ZwpLinuxBufferParamsV1},
    zwp_linux_dmabuf_v1::{self, ZwpLinuxDmabufV1},
};

use crate::audio::{self, Audio, Clock};
use crate::cam::{self, Cam};
use crate::encode::{AnyEnc, Backend, Codec, Encoder};
use crate::ffenc::{self, FfEnc};
use crate::gpu::{self, CaptureImage, Gpu, Nv12};
use crate::mp4::{self, Mp4, Sample};

/// What to record.
#[derive(Clone, Debug)]
pub enum Source {
    Output { name: String, crop: Option<[u32; 4]> },
    Window(String),
}

pub struct Opts {
    pub source: Source,
    pub path: std::path::PathBuf,
    pub fps: u32,
    pub qp: i32,
    /// Video codec (H.265 falls back to H.264 where the GPU can't encode it).
    pub codec: crate::encode::Codec,
    /// Constant frame rate: every slot gets a frame (a still screen repeats the last one) and
    /// timestamps sit on the 1/fps grid.
    pub cfr: bool,
    /// Encoder choice (auto: Vulkan Video, else ffmpeg with VA-API, else libx264).
    pub backend: Backend,
    pub cursor: bool,
    pub desktop: bool,
    pub mic: bool,
    pub max_secs: Option<u64>,
    /// Webcam device (path or name part, "auto"); None: no webcam support this run.
    pub camera: Option<String>,
    pub camera_on: bool,
    /// Webcam box as fractions of the frame: x, y, width (height follows 16:9).
    pub camera_rect: [f32; 3],
    /// Border colour of the webcam box.
    pub camera_border: [u8; 3],
    /// Stream mode (luneo-stream, B-183): frames go raw to this fd instead of a file.
    pub stream_fd: Option<i32>,
    /// Video size (the picture is fitted in, centred); None: the source's.
    pub size: Option<(u32, u32)>,
    /// Stream mode sound: Opus packets to this fd, from `audio_target`'s monitor.
    pub audio_fd: Option<i32>,
    pub audio_target: Option<String>,
    /// Desktop sound from this sink instead of the default one (`--desktop-sink`).
    pub desktop_sink: Option<String>,
    /// Milliseconds per audio packet (the device's choice).
    pub audio_ms: u32,
}

/// Stream mode: a frame is written at least this often (a still screen repeats).
const STREAM_KEEPALIVE_NS: u64 = 1_000_000_000;

/// Webcam frames are composed at most this often when the screen stands still.
const CAM_NS: u64 = 20_000_000;
/// Preview frames for luneod while paused: at most every 66 ms.
const PREVIEW_NS: u64 = 66_000_000;

/// Frames are grouped into fragments of about this length (each starts with an IDR).
const GOP_NS: u64 = 2_000_000_000;
/// Fragments are also written at least this often when the screen stands still.
const FLUSH_NS: u64 = 2_000_000_000;

struct Cap {
    img: CaptureImage,
    buf: wl_buffer::WlBuffer,
}

/// Session constraints as announced (applied on `done`).
#[derive(Default, Clone)]
struct Constraints {
    size: Option<(u32, u32)>,
    device: Option<u64>,
    formats: Vec<(u32, Vec<u64>)>,
}

#[derive(Default)]
struct Pending {
    present: Option<u64>,
    damaged: bool,
}

pub struct Rec {
    pub opts: Opts,
    qh: QueueHandle<Rec>,
    outputs: Vec<(wl_output::WlOutput, Option<String>)>,
    dmabuf: Option<ZwpLinuxDmabufV1>,
    copy: Option<ExtImageCopyCaptureManagerV1>,
    out_src: Option<ExtOutputImageCaptureSourceManagerV1>,
    top_src: Option<ExtForeignToplevelImageCaptureSourceManagerV1>,
    list: Option<ExtForeignToplevelListV1>,
    handles: Vec<(ExtForeignToplevelHandleV1, Option<String>)>,
    source: Option<ExtImageCaptureSourceV1>,
    session: Option<ExtImageCopyCaptureSessionV1>,
    building: Constraints,
    constraints: Option<Constraints>,
    /// New constraints arrived while recording (window resized).
    reconfigure: bool,
    pub gpu: Option<Gpu>,
    enc: Option<AnyEnc>,
    /// The file until the encoder's parameter sets are known (ffmpeg: after the first frame).
    file: Option<std::fs::File>,
    /// Stream mode's frame pipe.
    stream: Option<std::fs::File>,
    /// Stream mode: the next frame is an IDR (asked for by the device).
    pub want_idr: bool,
    nv12: Option<Nv12>,
    caps: Vec<Cap>,
    next_cap: usize,
    frame: Option<(ExtImageCopyCaptureFrameV1, usize)>,
    pending: Pending,
    /// The capture's modifier list (for re-creating images after a resize).
    modifiers: Vec<u64>,
    drm_format: u32,
    pub clock: Arc<Clock>,
    audio: Option<Audio>,
    mp4: Option<Mp4>,
    video: Vec<Sample>,
    audio_samples: Vec<Sample>,
    /// Encoded frame waiting for its duration: (rec ns, data, idr).
    held: Option<(u64, Vec<u8>, bool)>,
    /// An encoded video frame arrived (else `finish` removes the empty file).
    got_video: bool,
    /// Submitted frame: its rec time and submit instant.
    /// Submitted frames not collected yet (recording time, submit time), oldest first.
    in_flight: std::collections::VecDeque<(u64, std::time::Instant)>,
    last_idr: u64,
    last_flush: u64,
    /// Next frame slot (rec ns) and when to ask for it (monotonic ns).
    slot: u64,
    pub want_at: Option<u64>,
    pub w: u32,
    pub h: u32,
    pub stopped: Option<String>,
    pub done: bool,
    pub stats: Stats,
    pub events: Vec<serde_json::Value>,
    cam_dev: Option<cam::Device>,
    cam: Option<Cam>,
    pub cam_on: bool,
    /// Wakes the event loop when a webcam frame arrived.
    pub cam_ping: Option<calloop::ping::Ping>,
    last_preview_ns: u64,
    /// Capture image of the last encoded frame (re-encoded with new webcam frames).
    last_enc: Option<usize>,
    last_enc_ns: u64,
}

#[derive(Default, Debug, Clone, serde::Serialize)]
pub struct Stats {
    pub frames: u64,
    pub skipped_undamaged: u64,
    pub failed: u64,
    pub encode_ms_max: f64,
    pub encode_ms_sum: f64,
    pub max_gap_ms: f64,
    pub bytes: u64,
}

impl Rec {
    pub fn new(opts: Opts, qh: QueueHandle<Rec>) -> Rec {
        Rec {
            opts,
            qh,
            outputs: Vec::new(),
            dmabuf: None,
            copy: None,
            out_src: None,
            top_src: None,
            list: None,
            handles: Vec::new(),
            source: None,
            session: None,
            building: Constraints::default(),
            constraints: None,
            reconfigure: false,
            gpu: None,
            enc: None,
            file: None,
            stream: None,
            want_idr: false,
            nv12: None,
            caps: Vec::new(),
            next_cap: 0,
            frame: None,
            pending: Pending::default(),
            modifiers: Vec::new(),
            drm_format: 0,
            clock: Arc::new(Clock::default()),
            audio: None,
            mp4: None,
            video: Vec::new(),
            audio_samples: Vec::new(),
            held: None,
            got_video: false,
            in_flight: Default::default(),
            last_idr: 0,
            last_flush: 0,
            slot: 0,
            want_at: None,
            w: 0,
            h: 0,
            stopped: None,
            done: false,
            stats: Stats::default(),
            events: Vec::new(),
            cam_dev: None,
            cam: None,
            cam_on: false,
            cam_ping: None,
            last_preview_ns: 0,
            last_enc: None,
            last_enc_ns: 0,
        }
    }

    pub fn needs_list(&self) -> bool {
        matches!(self.opts.source, Source::Window(_))
    }

    pub fn bind_list(&mut self, globals: &[(u32, String, u32)], registry: &wl_registry::WlRegistry) {
        for (name, iface, version) in globals {
            if iface == ExtForeignToplevelListV1::interface().name {
                self.list = Some(registry.bind(*name, (*version).min(1), &self.qh, ()));
            }
        }
    }

    pub fn bind(&mut self, globals: &[(u32, String, u32)], registry: &wl_registry::WlRegistry) {
        let qh = self.qh.clone();
        for (name, iface, version) in globals {
            let (name, v) = (*name, *version);
            match iface.as_str() {
                "wl_output" => self.outputs.push((registry.bind(name, v.min(4), &qh, ()), None)),
                "zwp_linux_dmabuf_v1" => self.dmabuf = Some(registry.bind(name, v.min(4), &qh, ())),
                "ext_image_copy_capture_manager_v1" => self.copy = Some(registry.bind(name, 1, &qh, ())),
                "ext_output_image_capture_source_manager_v1" => self.out_src = Some(registry.bind(name, 1, &qh, ())),
                "ext_foreign_toplevel_image_capture_source_manager_v1" => {
                    self.top_src = Some(registry.bind(name, 1, &qh, ()))
                }
                _ => {}
            }
        }
    }

    /// Creates the capture session for the source.
    pub fn open(&mut self) -> Result<(), String> {
        let copy = self.copy.as_ref().ok_or("the compositor offers no ext-image-copy-capture")?;
        if self.dmabuf.is_none() {
            return Err("the compositor offers no linux-dmabuf".into());
        }
        let source = match &self.opts.source {
            Source::Output { name, .. } => {
                let mgr = self.out_src.as_ref().ok_or("no output capture sources")?;
                let out = self
                    .outputs
                    .iter()
                    .find(|(_, n)| n.as_deref() == Some(name))
                    .ok_or_else(|| format!("no output {name}"))?;
                mgr.create_source(&out.0, &self.qh, ())
            }
            Source::Window(id) => {
                let mgr = self.top_src.as_ref().ok_or("the compositor can't capture single windows")?;
                let h = self
                    .handles
                    .iter()
                    .find(|(_, i)| i.as_deref() == Some(id))
                    .ok_or_else(|| format!("no window {id}"))?;
                mgr.create_source(&h.0, &self.qh, ())
            }
        };
        let opts = if self.opts.cursor {
            ext_image_copy_capture_manager_v1::Options::PaintCursors
        } else {
            ext_image_copy_capture_manager_v1::Options::empty()
        };
        self.session = Some(copy.create_session(&source, opts, &self.qh, ()));
        self.source = Some(source);
        if let Some(l) = self.list.take() {
            for (h, _) in self.handles.drain(..) {
                h.destroy();
            }
            l.stop();
        }
        Ok(())
    }

    pub fn has_constraints(&self) -> bool {
        self.constraints.is_some()
    }

    /// Sets up the GPU, encoder, capture buffers, audio and the file.
    pub fn setup(&mut self) -> Result<(), String> {
        let c = self.constraints.clone().ok_or("no capture constraints")?;
        let (sw, sh) = c.size.ok_or("capture without a buffer size")?;
        // Video size: the crop, or the source; even numbers for 4:2:0.
        let (w, h) = match (&self.opts.source, self.opts.size) {
            (_, Some(s)) => s,
            (Source::Output { crop: Some(r), .. }, _) => (r[2], r[3]),
            _ => (sw, sh),
        };
        let (w, h) = ((w & !1).max(2), (h & !1).max(2));
        let (gpu, enc, nv12) = self.open_encoder(c.device, w, h)?;
        self.setup_with(gpu, enc, nv12, c, w, h)
    }

    /// The first encoder that works, in the order the backend allows: Vulkan Video with the
    /// codec asked for, with H.264, then ffmpeg (VA-API, libx264). A fallback is reported as a
    /// warning with the reason.
    fn open_encoder(&mut self, device: Option<u64>, w: u32, h: u32) -> Result<(Gpu, AnyEnc, crate::gpu::Nv12), String> {
        let want = self.opts.codec;
        let qp = self.opts.qp;
        let mut tried: Vec<String> = Vec::new();
        let b = self.opts.backend;
        if matches!(b, Backend::Auto | Backend::Vulkan) {
            let mut codecs = vec![want];
            if want != Codec::H264 {
                codecs.push(Codec::H264);
            }
            for codec in codecs {
                let r = Gpu::new(device, Some(codec)).and_then(|g| Encoder::new(&g, codec, w, h, qp).map(|(e, n)| (g, e, n)));
                match r {
                    Ok((g, e, n)) => {
                        if !tried.is_empty() {
                            self.warn(format!("{}; recording {}", tried.join("; "), codec.name()));
                        }
                        return Ok((g, AnyEnc::Vk(e), n));
                    }
                    Err(e) => tried.push(format!("vulkan {}: {e}", codec.name())),
                }
            }
        }
        let kinds: &[ffenc::Kind] = match b {
            Backend::Auto => &[ffenc::Kind::Vaapi, ffenc::Kind::X264],
            Backend::Vaapi => &[ffenc::Kind::Vaapi],
            Backend::X264 => &[ffenc::Kind::X264],
            Backend::Vulkan => &[],
        };
        let node = ffenc::render_node(device);
        let (aw, ah) = (w.next_multiple_of(16), h.next_multiple_of(16));
        for &kind in kinds {
            let codec = if kind == ffenc::Kind::X264 { Codec::H264 } else { want };
            let r = ffenc::available(kind, codec, &node).and_then(|_| {
                let g = Gpu::new(device, None)?;
                let n = g.nv12_host(aw, ah)?;
                let e = FfEnc::new(&g, kind, codec, &node, w, h, aw, ah, qp, self.opts.fps)?;
                Ok((g, e, n))
            });
            match r {
                Ok((g, e, n)) => {
                    let msg = if tried.is_empty() {
                        format!("recording with ffmpeg {}", kind.name())
                    } else {
                        format!("{}; recording with ffmpeg {}", tried.join("; "), kind.name())
                    };
                    self.warn(msg);
                    return Ok((g, AnyEnc::Ff(e), n));
                }
                Err(e) => tried.push(e),
            }
        }
        Err(format!("no video encoder: {}", tried.join("; ")))
    }

    fn warn(&mut self, message: String) {
        eprintln!("luneo-rec: {message}");
        self.event(serde_json::json!({"event": "warning", "message": message}));
    }

    fn setup_with(&mut self, gpu: Gpu, enc: AnyEnc, nv12: crate::gpu::Nv12, c: Constraints, w: u32, h: u32) -> Result<(), String> {
        self.w = w;
        self.h = h;
        let mut gpu = gpu;
        // Webcam texture size first: the capture images' descriptor sets bind it.
        if let Some(pref) = self.opts.camera.clone() {
            match cam::pick(Some(&pref)) {
                Some(dev) => match cam::probe(&dev, self.cam_want()) {
                    Ok((cw, ch)) => {
                        gpu.set_cam_size(cw, ch)?;
                        self.cam_dev = Some(dev);
                    }
                    Err(e) => self.event(serde_json::json!({"event": "warning", "message": format!("no webcam: {e}")})),
                },
                None => self.event(serde_json::json!({"event": "warning", "message": "no webcam found"})),
            }
        }
        self.gpu = Some(gpu);
        self.enc = Some(enc);
        self.nv12 = Some(nv12);
        self.make_buffers(&c)?;
        if let Some(fd) = self.opts.stream_fd {
            use std::os::fd::FromRawFd;
            // SAFETY: luneo-stream hands this fd over for our use alone.
            self.stream = Some(unsafe { std::fs::File::from_raw_fd(fd) });
            return Ok(());
        }

        let file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&self.opts.path)
            .map_err(|e| format!("{}: {e}", self.opts.path.display()))?;
        if self.opts.desktop || self.opts.mic {
            match Audio::start(self.clock.clone(), self.opts.desktop, self.opts.mic, self.opts.desktop_sink.clone()) {
                Ok(a) => self.audio = Some(a),
                Err(e) => self.event(serde_json::json!({"event": "warning", "message": format!("no audio: {e}")})),
            }
        }
        self.file = Some(file);
        self.open_mp4()
    }

    /// Writes the file header once the encoder's parameter sets are known.
    fn open_mp4(&mut self) -> Result<(), String> {
        if self.mp4.is_some() {
            return Ok(());
        }
        let Some(headers) = self.enc.as_ref().and_then(|e| e.headers()).cloned() else { return Ok(()) };
        let Some(file) = self.file.take() else { return Ok(()) };
        let mp4 = Mp4::create(file, self.w, self.h, &headers, self.audio.as_ref().map(|a| (2, a.pre_skip())))
            .map_err(|e| format!("{}: {e}", self.opts.path.display()))?;
        self.stats.bytes = mp4.bytes;
        self.mp4 = Some(mp4);
        Ok(())
    }

    /// Webcam texture width wanted: the box's width in frame pixels.
    fn cam_want(&self) -> u32 {
        ((self.w as f32 * self.opts.camera_rect[2]).round() as u32).clamp(320, 1280)
    }

    /// Switches the webcam on (opens the device) or off (closes it: the light goes off).
    pub fn set_camera(&mut self, on: bool) {
        if !on {
            if self.cam.take().is_some() || self.cam_on {
                self.cam_on = false;
                self.event(serde_json::json!({"event": "camera", "on": false}));
            }
            return;
        }
        if self.cam.is_some() {
            return;
        }
        let Some(dev) = self.cam_dev.clone() else {
            self.event(serde_json::json!({"event": "warning", "message": "no webcam available"}));
            return;
        };
        let want = self.cam_want();
        // luneod's preview helper may still hold the camera for a moment: retry while busy.
        let mut opened = Cam::open(&dev, want, self.cam_ping.clone());
        for _ in 0..10 {
            match &opened {
                Err(e) if e.contains("busy") => {
                    std::thread::sleep(Duration::from_millis(100));
                    opened = Cam::open(&dev, want, self.cam_ping.clone());
                }
                _ => break,
            }
        }
        match opened {
            Ok(c) if Some((c.w, c.h)) == self.gpu.as_ref().map(|g| g.cam_size()) => {
                self.event(serde_json::json!({"event": "camera", "on": true, "device": c.card, "w": c.w, "h": c.h}));
                self.cam = Some(c);
                self.cam_on = true;
            }
            Ok(_) => self.event(serde_json::json!({"event": "warning", "message": "webcam size changed"})),
            Err(e) => self.event(serde_json::json!({"event": "warning", "message": format!("webcam: {e}")})),
        }
    }

    /// Where the webcam goes in the frame.
    fn cam_draw(&self) -> Option<gpu::CamDraw> {
        let c = self.cam.as_ref().filter(|_| self.cam_on)?;
        let (fw, fh) = (self.w as f32, self.h as f32);
        let [rx, ry, rw] = self.opts.camera_rect;
        let w = (rw * fw).clamp(64.0, fw);
        let h = (w * 9.0 / 16.0).min(fh);
        let x = (rx * fw).clamp(0.0, fw - w);
        let y = (ry * fh).clamp(0.0, fh - h);
        // Cover: crop the camera picture to 16:9.
        let ca = c.w as f32 / c.h as f32;
        let ba = w / h;
        let uv = if ca > ba {
            let k = ba / ca;
            [(1.0 - k) / 2.0, 0.0, (1.0 + k) / 2.0, 1.0]
        } else {
            let k = ca / ba;
            [0.0, (1.0 - k) / 2.0, 1.0, (1.0 + k) / 2.0]
        };
        let b = self.opts.camera_border;
        let bw = (fw / 960.0).clamp(1.5, 4.0);
        Some(gpu::CamDraw {
            rect: [x, y, w, h],
            uv,
            radius: (h * 0.08).min(24.0),
            border: [b[0] as f32 / 255.0, b[1] as f32 / 255.0, b[2] as f32 / 255.0, bw],
        })
    }

    fn make_buffers(&mut self, c: &Constraints) -> Result<(), String> {
        let gpu = self.gpu.as_ref().expect("gpu");
        let (sw, sh) = c.size.ok_or("capture without a buffer size")?;
        for cap in self.caps.drain(..) {
            cap.buf.destroy();
            gpu.destroy_capture(cap.img);
        }
        let mut pick = None;
        for fmt in [gpu::DRM_XRGB8888, gpu::DRM_ARGB8888] {
            if let Some((_, mods)) = c.formats.iter().find(|(f, _)| *f == fmt) {
                let usable = gpu.usable_modifiers(mods, sw, sh);
                if !usable.is_empty() {
                    pick = Some((fmt, usable));
                    break;
                }
            }
        }
        let (fmt, mods) = pick.ok_or("no usable dmabuf format/modifier for the capture")?;
        let dmabuf = self.dmabuf.as_ref().expect("checked");
        let nv12 = self.nv12.as_ref().expect("nv12");
        for _ in 0..2 {
            let img = gpu.capture_image(sw, sh, &mods, nv12)?;
            let params = dmabuf.create_params(&self.qh, ());
            let fd = img.dmabuf.as_ref().expect("exported");
            for (i, (offset, stride)) in img.planes.iter().enumerate() {
                params.add(fd.as_fd(), i as u32, *offset, *stride, (img.modifier >> 32) as u32, img.modifier as u32);
            }
            let buf = params.create_immed(sw as i32, sh as i32, fmt, zwp_linux_buffer_params_v1::Flags::empty(), &self.qh, ());
            params.destroy();
            self.caps.push(Cap { img, buf });
        }
        self.modifiers = mods;
        self.drm_format = fmt;
        Ok(())
    }

    /// Starts: clock, first capture.
    pub fn start(&mut self) {
        let now = audio::now_ns();
        self.clock.start(now);
        self.want_at = Some(now);
        self.event(serde_json::json!({
            "event": "started", "path": self.opts.path, "w": self.w, "h": self.h,
            "encoder": self.enc.as_ref().map(AnyEnc::label),
            "audio": self.audio.is_some(),
            "camera": self.cam_dev.as_ref().map(|d| d.card.clone()),
        }));
    }

    pub fn event(&mut self, v: serde_json::Value) {
        self.events.push(v);
    }

    /// Asks for the next frame if it is due. Returns the time to wait otherwise.
    pub fn tick(&mut self) -> Option<Duration> {
        if self.done {
            return None;
        }
        if let Err(e) = self.collect(false) {
            self.stopped = Some(e);
        }
        let now = audio::now_ns();
        // Audio and fragments.
        if let Some(a) = self.audio.as_mut() {
            for p in a.pump(false) {
                self.audio_samples.push(Sample { data: p, duration: crate::opus::FRAME as u32, sync: true });
            }
            for e in a.take_errors() {
                self.events.push(serde_json::json!({"event": "warning", "message": e}));
            }
        }
        if let Some(rec) = self.clock.rec_ns(now) {
            if let Some(max) = self.opts.max_secs
                && rec >= max * 1_000_000_000
                && self.stopped.is_none()
            {
                self.stopped = Some("time limit".into());
            }
            if rec.saturating_sub(self.last_flush) >= FLUSH_NS && !self.clock.is_paused() {
                self.flush(rec);
            }
        }
        if self.stopped.is_some() {
            return None;
        }
        if self.clock.is_paused() {
            // Paused: luneod shows the camera picture where it goes (≤ 15 frames/s).
            if now.saturating_sub(self.last_preview_ns) >= PREVIEW_NS
                && let Some(c) = self.cam.as_mut().filter(|_| self.cam_on)
                && let Some(px) = c.take()
            {
                self.last_preview_ns = now;
                let (w, h) = (c.w, c.h);
                match cam::write_preview(&px, w, h) {
                    Ok(e) => self.event(e),
                    Err(e) => self.event(serde_json::json!({"event": "warning", "message": e})),
                }
            }
            return Some(Duration::from_millis(100));
        }
        if let Some(c) = &self.cam
            && let Some(e) = c.error()
        {
            self.event(serde_json::json!({"event": "warning", "message": e}));
            self.set_camera(false);
        }
        // Stream mode on a still screen (the compositor sends frames only after damage): the last
        // image again once a second, and at once when the device asks for an IDR.
        if self.stream.is_some()
            && let Some(i) = self.last_enc
            && self.frame.as_ref().is_none_or(|f| f.1 != i)
            && (self.want_idr || now.saturating_sub(self.last_enc_ns) >= STREAM_KEEPALIVE_NS)
            && let Some(rec) = self.clock.rec_ns(now)
            && let Err(e) = self.encode_frame(i, rec)
        {
            self.stopped = Some(e);
            return None;
        }
        // A new webcam frame on a still screen: the last screen image again with it.
        let cam_wait = if self.cam_on {
            if self.cam.as_ref().is_some_and(|c| c.has_new())
                && now.saturating_sub(self.last_enc_ns) >= CAM_NS
                && let Some(i) = self.last_enc
                && self.frame.as_ref().is_none_or(|f| f.1 != i)
                && let Some(rec) = self.clock.rec_ns(now)
                && let Err(e) = self.encode_frame(i, rec)
            {
                self.stopped = Some(e);
                return None;
            }
            // Not yet due: look again when it is (new frames wake the loop themselves).
            Some(Duration::from_nanos(CAM_NS.saturating_sub(now.saturating_sub(self.last_enc_ns)).max(1_000_000)))
        } else {
            None
        };
        let Some(at) = self.want_at else { return Some(cam_wait.unwrap_or(Duration::from_millis(50))) };
        if self.frame.is_none() && now >= at {
            self.want_at = None;
            self.request();
            return Some(cam_wait.unwrap_or(Duration::from_millis(50)));
        }
        Some(Duration::from_nanos(at.saturating_sub(now)).min(cam_wait.unwrap_or(Duration::from_millis(50))))
    }

    fn request(&mut self) {
        if self.reconfigure {
            self.reconfigure = false;
            if let Some(c) = self.constraints.clone()
                && let Err(e) = self.make_buffers(&c)
            {
                self.stopped = Some(e);
                return;
            }
        }
        let Some(session) = self.session.as_ref() else { return };
        let i = self.next_cap;
        let Some(cap) = self.caps.get(i) else { return };
        let frame = session.create_frame(&self.qh, ());
        frame.attach_buffer(&cap.buf);
        frame.damage_buffer(0, 0, cap.img.w as i32, cap.img.h as i32);
        frame.capture();
        self.frame = Some((frame, i));
        self.pending = Pending::default();
    }

    fn on_ready(&mut self) {
        let Some((frame, i)) = self.frame.take() else { return };
        frame.destroy();
        let now = audio::now_ns();
        let present = self.pending.present.filter(|&p| p > 0 && p <= now + 1_000_000_000).unwrap_or(now);
        let fps_ns = 1_000_000_000 / self.opts.fps.max(1) as u64;
        // Next request: 5 ms before the slot after this one.
        let rec = self.clock.rec_ns(present).unwrap_or(0);
        self.slot = if rec > self.slot + fps_ns { rec + fps_ns } else { self.slot + fps_ns };
        let wait = self.slot.saturating_sub(rec).saturating_sub(5_000_000);
        self.want_at = Some(now + wait.min(fps_ns));
        if self.clock.is_paused() {
            return;
        }
        // VFR skips frames without damage; CFR encodes every slot (the same picture again is a
        // nearly empty P frame).
        if !self.pending.damaged && self.stats.frames > 0 && !self.opts.cfr {
            self.stats.skipped_undamaged += 1;
            return;
        }
        self.next_cap = 1 - i;
        if let Err(e) = self.encode_frame(i, rec) {
            self.stopped = Some(e);
        }
    }

    fn encode_frame(&mut self, i: usize, rec: u64) -> Result<(), String> {
        // The previous frame must be out before the input image is reused.
        self.collect(true)?;
        // Frame times must grow (a webcam frame right after a screen frame).
        let rec = if self.opts.cfr {
            // On the 1/fps grid; a missed slot makes the previous frame last two.
            let slot = 1_000_000_000 / self.opts.fps.max(1) as u64;
            let q = (rec + slot / 2) / slot * slot;
            match &self.held {
                Some((prev, ..)) if q <= *prev => *prev + slot,
                _ => q,
            }
        } else {
            match &self.held {
                Some((prev, ..)) if rec <= *prev => *prev + 1_000_000,
                _ => rec,
            }
        };
        let cam_draw = self.cam_draw();
        if cam_draw.is_some()
            && let Some(px) = self.cam.as_mut().and_then(|c| c.take())
        {
            self.gpu.as_mut().expect("gpu").put_cam(&px);
        }
        self.last_enc = Some(i);
        self.last_enc_ns = audio::now_ns();
        let gpu = self.gpu.as_mut().expect("gpu");
        let enc = self.enc.as_mut().expect("enc");
        let nv12 = self.nv12.as_ref().expect("nv12");
        let cap = &mut self.caps[i];
        let (sw, sh) = (cap.img.w as f32, cap.img.h as f32);
        let (src, dst) = match &self.opts.source {
            Source::Output { crop: Some(r), .. } => {
                ([r[0] as f32, r[1] as f32, (r[0] + self.w) as f32, (r[1] + self.h) as f32], [0.0, 0.0, self.w as f32, self.h as f32])
            }
            _ => {
                // Fit (never upscale), centred.
                let s = (self.w as f32 / sw).min(self.h as f32 / sh).min(1.0);
                let (dw, dh) = ((sw * s).round(), (sh * s).round());
                let (dx, dy) = (((self.w as f32 - dw) / 2.0).floor(), ((self.h as f32 - dh) / 2.0).floor());
                ([0.0, 0.0, sw, sh], [dx, dy, dw, dh])
            }
        };
        let fence = cap.img.dmabuf.as_ref().and_then(gpu::export_sync_file);
        let v = enc.value() + 1;
        gpu.convert(&mut cap.img, src, dst, cam_draw, nv12, fence, enc.timeline(), v)?;
        enc.set_value(v);
        let idr = if self.stream.is_some() {
            self.stats.frames == 0 || std::mem::take(&mut self.want_idr)
        } else {
            self.stats.frames == 0 || rec.saturating_sub(self.last_idr) >= GOP_NS
        };
        enc.submit(gpu, nv12, idr)?;
        if idr {
            self.last_idr = rec;
        }
        self.stats.frames += 1;
        self.in_flight.push_back((rec, std::time::Instant::now()));
        Ok(())
    }

    /// Takes the finished frames' bitstreams (waits with `block`, see [`AnyEnc::collect`]).
    fn collect(&mut self, block: bool) -> Result<(), String> {
        while !self.in_flight.is_empty() {
            let (Some(gpu), Some(enc)) = (self.gpu.as_ref(), self.enc.as_mut()) else { return Ok(()) };
            let Some(e) = enc.collect(gpu, block)? else { return Ok(()) };
            let codec = enc.codec();
            let Some((rec, t)) = self.in_flight.pop_front() else { return Ok(()) };
            if self.stream.is_some() {
                let ms = t.elapsed().as_secs_f64() * 1000.0;
                self.stats.encode_ms_max = self.stats.encode_ms_max.max(ms);
                self.stats.encode_ms_sum += ms;
                let headers = if e.idr { enc.headers().cloned() } else { None };
                self.got_video = true;
                self.write_stream(rec, &e, headers)?;
                continue;
            }
            self.open_mp4()?;
            let ms = t.elapsed().as_secs_f64() * 1000.0;
            self.stats.encode_ms_max = self.stats.encode_ms_max.max(ms);
            self.stats.encode_ms_sum += ms;
            let data = mp4::sample(codec, &e.nals);
            if let Some((prev, d, sync)) = self.held.take() {
                let gap = rec.saturating_sub(prev);
                self.stats.max_gap_ms = self.stats.max_gap_ms.max(gap as f64 / 1e6);
                self.video.push(Sample { data: d, duration: span_ticks(prev, rec), sync });
            }
            // An IDR starts a new fragment: write what came before it.
            let flush = e.idr && !self.video.is_empty();
            // The first frame starts the track at 0, like the audio, which is anchored at recording
            // time 0: shown from the start, it keeps every later frame at its real time.
            let start = if self.got_video { rec } else { 0 };
            self.got_video = true;
            self.held = Some((start, data, e.idr));
            if flush {
                self.flush(rec);
            }
        }
        Ok(())
    }

    /// Stream mode: one access unit (Annex B, parameter sets before an IDR) with a header:
    /// u32 LE length, u8 flags (1: IDR), u64 LE capture time in µs.
    fn write_stream(&mut self, rec: u64, e: &crate::encode::Encoded, headers: Option<crate::encode::Headers>) -> Result<(), String> {
        use std::io::Write;
        let mut au = Vec::new();
        let mut put = |n: &[u8]| {
            au.extend_from_slice(&[0, 0, 0, 1]);
            au.extend_from_slice(n);
        };
        match &headers {
            Some(crate::encode::Headers::Avc { sps, pps }) => {
                put(sps);
                put(pps);
            }
            Some(crate::encode::Headers::Hevc { vps, sps, pps }) => {
                put(vps);
                put(sps);
                put(pps);
            }
            None => {}
        }
        for n in &e.nals {
            put(n);
        }
        let mut head = Vec::with_capacity(13);
        head.extend_from_slice(&(au.len() as u32).to_le_bytes());
        head.push(e.idr as u8);
        head.extend_from_slice(&(rec / 1000).to_le_bytes());
        let s = self.stream.as_mut().ok_or("no stream")?;
        s.write_all(&head).and_then(|()| s.write_all(&au)).map_err(|e| format!("stream: {e}"))?;
        self.stats.bytes += (head.len() + au.len()) as u64;
        Ok(())
    }

    /// Writes the finished samples as one fragment.
    fn flush(&mut self, rec: u64) {
        self.last_flush = rec;
        let Some(mp4) = self.mp4.as_mut() else { return };
        let v = std::mem::take(&mut self.video);
        let a = std::mem::take(&mut self.audio_samples);
        if let Err(e) = mp4.fragment(&v, &a) {
            self.stopped = Some(format!("write: {e}"));
        }
        self.stats.bytes = mp4.bytes;
    }

    pub fn pause(&mut self) {
        if self.clock.is_paused() || !self.clock.started() {
            return;
        }
        let now = audio::now_ns();
        self.clock.pause(now);
        self.event(serde_json::json!({"event": "paused", "t": self.clock.rec_ns(now).unwrap_or(0) as f64 / 1e9}));
    }

    pub fn resume(&mut self) {
        if !self.clock.is_paused() {
            return;
        }
        let now = audio::now_ns();
        // The held frame lasts until the pause started; time continues from there.
        self.clock.resume(now);
        self.want_at = Some(now);
        self.event(serde_json::json!({"event": "resumed", "t": self.clock.rec_ns(now).unwrap_or(0) as f64 / 1e9}));
    }

    /// Finishes the file. Safe to call once.
    pub fn finish(&mut self) {
        if self.done {
            return;
        }
        self.done = true;
        let now = audio::now_ns();
        let end = self.clock.rec_ns(now).unwrap_or(0);
        if let Some((frame, _)) = self.frame.take() {
            frame.destroy();
        }
        if let Some(e) = self.enc.as_mut() {
            e.close();
        }
        if let Err(e) = self.collect(true) {
            self.event(serde_json::json!({"event": "error", "message": e}));
        }
        if let Some(mut a) = self.audio.take() {
            for p in a.pump(true) {
                self.audio_samples.push(Sample { data: p, duration: crate::opus::FRAME as u32, sync: true });
            }
            a.stop();
        }
        if let Some((prev, d, sync)) = self.held.take() {
            let last = if self.opts.cfr { prev + 1_000_000_000 / self.opts.fps.max(1) as u64 } else { end.max(prev) };
            self.video.push(Sample { data: d, duration: span_ticks(prev, last), sync });
        }
        self.flush(end);
        let reason = self.stopped.clone().unwrap_or_else(|| "stopped".into());
        let mut ok = true;
        if !self.got_video {
            // Not a single frame: don't leave an empty or header-only file behind.
            ok = false;
            // Only a file this run created (create_new), never one that was there before.
            let ours = self.file.take().is_some() | self.mp4.take().is_some();
            if ours && self.opts.stream_fd.is_none() {
                let _ = std::fs::remove_file(&self.opts.path);
            }
            self.event(serde_json::json!({"event": "error", "message": "no frames recorded"}));
        }
        if let Some(mp4) = self.mp4.take() {
            self.stats.bytes = mp4.bytes;
            if let Err(e) = mp4.finish() {
                ok = false;
                self.event(serde_json::json!({"event": "error", "message": format!("finish: {e}")}));
            }
        }
        if let Some(s) = self.session.take() {
            s.destroy();
        }
        if let Some(s) = self.source.take() {
            s.destroy();
        }
        let gpu = self.gpu.take();
        if let Some(g) = gpu.as_ref() {
            g.wait_idle();
            for cap in self.caps.drain(..) {
                cap.buf.destroy();
                g.destroy_capture(cap.img);
            }
            if let Some(e) = self.enc.take() {
                e.destroy(g);
            }
            if let Some(n) = self.nv12.take() {
                g.destroy_nv12(n);
            }
        }
        drop(gpu);
        let stats = self.stats.clone();
        let fps = if end > 0 { stats.frames as f64 * 1e9 / end as f64 } else { 0.0 };
        self.event(serde_json::json!({
            "event": "stopped", "ok": ok, "reason": reason, "path": self.opts.path,
            "duration": end as f64 / 1e9, "fps": (fps * 10.0).round() / 10.0, "stats": stats,
            "encode_ms_avg": if stats.frames > 0 { stats.encode_ms_sum / stats.frames as f64 } else { 0.0 },
        }));
    }
}

/// Rounded 90 kHz ticks of a recording time.
fn ticks(ns: u64) -> u64 {
    ((ns as u128 * mp4::VIDEO_TS as u128 + 500_000_000) / 1_000_000_000) as u64
}

/// Duration of a frame from `from` to `to` (ns) in ticks. Taken from the absolute times, so the
/// durations add up to the recording time exactly (truncating each one lost ~0.5 tick per frame,
/// 0.2 s against the audio after 10 min at 60 fps).
fn span_ticks(from: u64, to: u64) -> u32 {
    (ticks(to).saturating_sub(ticks(from)) as u32).max(1)
}

// -------------------------------------------------------------------------------------------
// Dispatch

impl Dispatch<wl_registry::WlRegistry, wayland_client::globals::GlobalListContents> for Rec {
    fn event(
        _: &mut Rec,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &wayland_client::globals::GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Rec>,
    ) {
    }
}

impl Dispatch<wl_output::WlOutput, ()> for Rec {
    fn event(state: &mut Rec, o: &wl_output::WlOutput, ev: wl_output::Event, _: &(), _: &Connection, _: &QueueHandle<Rec>) {
        if let wl_output::Event::Name { name } = ev
            && let Some(e) = state.outputs.iter_mut().find(|(x, _)| x == o)
        {
            e.1 = Some(name);
        }
    }
}

impl Dispatch<ExtForeignToplevelListV1, ()> for Rec {
    fn event(
        state: &mut Rec,
        _: &ExtForeignToplevelListV1,
        ev: ext_foreign_toplevel_list_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Rec>,
    ) {
        if let ext_foreign_toplevel_list_v1::Event::Toplevel { toplevel } = ev {
            state.handles.push((toplevel, None));
        }
    }

    wayland_client::event_created_child!(Rec, ExtForeignToplevelListV1, [
        ext_foreign_toplevel_list_v1::EVT_TOPLEVEL_OPCODE => (ExtForeignToplevelHandleV1, ()),
    ]);
}

impl Dispatch<ExtForeignToplevelHandleV1, ()> for Rec {
    fn event(
        state: &mut Rec,
        h: &ExtForeignToplevelHandleV1,
        ev: ext_foreign_toplevel_handle_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Rec>,
    ) {
        match ev {
            ext_foreign_toplevel_handle_v1::Event::Identifier { identifier } => {
                if let Some(e) = state.handles.iter_mut().find(|(x, _)| x == h) {
                    e.1 = Some(identifier);
                }
            }
            ext_foreign_toplevel_handle_v1::Event::Closed => {
                state.handles.retain(|(x, _)| x != h);
                h.destroy();
            }
            _ => {}
        }
    }
}

impl Dispatch<ExtImageCopyCaptureSessionV1, ()> for Rec {
    fn event(
        state: &mut Rec,
        _: &ExtImageCopyCaptureSessionV1,
        ev: ext_image_copy_capture_session_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Rec>,
    ) {
        use ext_image_copy_capture_session_v1::Event as E;
        match ev {
            E::BufferSize { width, height } => state.building.size = Some((width, height)),
            E::DmabufDevice { device } => {
                if device.len() >= 8 {
                    state.building.device = Some(u64::from_ne_bytes(device[..8].try_into().expect("8 bytes")));
                }
            }
            E::DmabufFormat { format, modifiers } => {
                let mods = modifiers.chunks_exact(8).map(|c| u64::from_ne_bytes(c.try_into().expect("8 bytes"))).collect();
                state.building.formats.push((format, mods));
            }
            E::Done => {
                let c = std::mem::take(&mut state.building);
                let changed = state.constraints.as_ref().is_some_and(|old| old.size != c.size);
                state.constraints = Some(c);
                if changed && state.gpu.is_some() {
                    state.reconfigure = true;
                }
            }
            E::Stopped => {
                if state.stopped.is_none() {
                    state.stopped = Some("source gone".into());
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<ExtImageCopyCaptureFrameV1, ()> for Rec {
    fn event(
        state: &mut Rec,
        _: &ExtImageCopyCaptureFrameV1,
        ev: ext_image_copy_capture_frame_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Rec>,
    ) {
        use ext_image_copy_capture_frame_v1::Event as E;
        match ev {
            E::Damage { width, height, .. } => {
                if width > 0 && height > 0 {
                    state.pending.damaged = true;
                }
            }
            E::PresentationTime { tv_sec_hi, tv_sec_lo, tv_nsec } => {
                let s = ((tv_sec_hi as u64) << 32) | tv_sec_lo as u64;
                state.pending.present = Some(s * 1_000_000_000 + tv_nsec as u64);
            }
            E::Ready => state.on_ready(),
            E::Failed { reason } => {
                if let Some((f, _)) = state.frame.take() {
                    f.destroy();
                }
                state.stats.failed += 1;
                match reason {
                    WEnum::Value(ext_image_copy_capture_frame_v1::FailureReason::BufferConstraints) => {
                        state.reconfigure = true;
                        state.want_at = Some(audio::now_ns());
                    }
                    WEnum::Value(ext_image_copy_capture_frame_v1::FailureReason::Stopped) => {
                        if state.stopped.is_none() {
                            state.stopped = Some("source gone".into());
                        }
                    }
                    _ => {
                        if state.stats.failed > 50 && state.stats.frames == 0 {
                            state.stopped = Some("capture keeps failing".into());
                        }
                        state.want_at = Some(audio::now_ns() + 10_000_000);
                    }
                }
            }
            _ => {}
        }
    }
}

macro_rules! ignore {
    ($($t:ty),* $(,)?) => {$(
        impl Dispatch<$t, ()> for Rec {
            fn event(_: &mut Rec, _: &$t, _: <$t as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Rec>) {}
        }
    )*};
}

ignore!(
    ZwpLinuxDmabufV1,
    ZwpLinuxBufferParamsV1,
    wl_buffer::WlBuffer,
    ExtImageCopyCaptureManagerV1,
    ExtOutputImageCaptureSourceManagerV1,
    ExtForeignToplevelImageCaptureSourceManagerV1,
    ExtImageCaptureSourceV1,
);

#[allow(dead_code)]
fn _unused(_: zwp_linux_dmabuf_v1::Event, _: File) {}
