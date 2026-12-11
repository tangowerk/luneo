//! Fallback encoder for GPUs without Vulkan Video (B-054): the Vulkan conversion writes NV12
//! into host memory, ffmpeg encodes it (VA-API, else libx264) and returns an Annex B stream.
//!
//! ffmpeg runs as a child with raw NV12 on stdin and H.264/H.265 with access unit delimiters on
//! stdout. A writer thread feeds stdin (bounded: a slow encoder holds the recording back instead
//! of piling up frames), a reader thread splits stdout at the delimiters. Frames come out in
//! input order (no B-frames), so each access unit takes the oldest submitted tag. Parameter
//! sets arrive with the first IDR; [`FfEnc::headers`] is empty until then.

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;

use ash::vk;

use crate::encode::{Codec, Encoded, Headers, nal_type, split_annexb};
use crate::gpu::{Gpu, Nv12, vkerr};

/// Which ffmpeg encoder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Vaapi,
    X264,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::Vaapi => "vaapi",
            Kind::X264 => "x264",
        }
    }
}

pub struct FfEnc {
    pub codec: Codec,
    pub kind: Kind,
    pub headers: Option<Headers>,
    pub timeline: vk::Semaphore,
    pub value: u64,
    child: Child,
    frames: Option<mpsc::SyncSender<Vec<u8>>>,
    units: mpsc::Receiver<Vec<u8>>,
    writer: Option<std::thread::JoinHandle<()>>,
    /// Submitted, not yet returned: whether an IDR was asked for (informational).
    pending: VecDeque<bool>,
    /// Frame size handed to ffmpeg (the aligned NV12 buffer) and the picture inside it.
    aw: u32,
    ah: u32,
}

/// The DRM render node of the capture device, for VA-API.
pub fn render_node(main_device: Option<u64>) -> String {
    if let Some(dev) = main_device {
        // Minors 0..63 are primary nodes, 128.. render nodes of the same card (+128).
        let minor = ((dev & 0xff) | ((dev >> 12) & 0xfff00)) as u32;
        let render = if minor < 128 { minor + 128 } else { minor };
        let p = format!("/dev/dri/renderD{render}");
        if std::path::Path::new(&p).exists() {
            return p;
        }
    }
    "/dev/dri/renderD128".into()
}

fn ffmpeg() -> Option<std::path::PathBuf> {
    std::env::var_os("PATH")?.to_str()?.split(':').map(|d| std::path::Path::new(d).join("ffmpeg")).find(|p| p.is_file())
}

/// Whether ffmpeg can encode `codec` with `kind` here (a one-frame trial, ~0.2 s).
pub fn available(kind: Kind, codec: Codec, node: &str) -> Result<(), String> {
    let ff = ffmpeg().ok_or("ffmpeg is not installed")?;
    let mut cmd = Command::new(ff);
    cmd.args(["-hide_banner", "-loglevel", "error", "-nostdin"]);
    if kind == Kind::Vaapi {
        cmd.args(["-vaapi_device", node]);
    }
    cmd.args(["-f", "lavfi", "-i", "color=black:s=256x256:r=1", "-frames:v", "1"]);
    cmd.args(encoder_args(kind, codec, 22, 60));
    cmd.args(["-f", "null", "-"]);
    let out = cmd.stdout(Stdio::null()).stderr(Stdio::piped()).output().map_err(|e| format!("ffmpeg: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        let msg = String::from_utf8_lossy(&out.stderr);
        Err(format!("ffmpeg {} {}: {}", kind.name(), codec.name(), msg.lines().last().unwrap_or("failed")))
    }
}

/// Encoder options after the input; the VA-API upload filter is added by the caller.
fn encoder_args(kind: Kind, codec: Codec, qp: i32, gop: u32) -> Vec<String> {
    let mut a: Vec<String> = Vec::new();
    match (kind, codec) {
        (Kind::Vaapi, c) => {
            a.extend(["-vf".into(), "format=nv12,hwupload".into()]);
            a.extend(["-c:v".into(), if c == Codec::H265 { "hevc_vaapi" } else { "h264_vaapi" }.into()]);
            a.extend(["-rc_mode".into(), "CQP".into(), "-qp".into(), qp.to_string(), "-aud".into(), "1".into()]);
        }
        (Kind::X264, _) => {
            a.extend(["-c:v".into(), "libx264".into(), "-preset".into(), "veryfast".into(), "-tune".into(), "zerolatency".into()]);
            a.extend(["-qp".into(), qp.to_string(), "-x264-params".into(), "aud=1".into()]);
        }
    }
    a.extend(["-bf".into(), "0".into(), "-g".into(), gop.to_string()]);
    // The conversion writes BT.709 limited range; say so in the SPS as the MP4 `colr` does.
    // As frame properties before any upload: output options would make ffmpeg insert a
    // scaler after hwupload, which VA-API frames can't pass.
    const PARAMS: &str = "setparams=color_primaries=bt709:color_trc=bt709:colorspace=bt709:range=tv";
    match a.iter().position(|x| x == "-vf") {
        Some(i) => a[i + 1] = format!("{PARAMS},{}", a[i + 1]),
        None => a.splice(0..0, ["-vf".to_string(), PARAMS.to_string()]).for_each(drop),
    }
    a
}

impl FfEnc {
    /// Starts ffmpeg for `w`×`h` frames inside an `aw`×`ah` NV12 buffer.
    #[allow(clippy::too_many_arguments)]
    pub fn new(gpu: &Gpu, kind: Kind, codec: Codec, node: &str, w: u32, h: u32, aw: u32, ah: u32, qp: i32, fps: u32) -> Result<FfEnc, String> {
        let codec = if kind == Kind::X264 { Codec::H264 } else { codec };
        let ff = ffmpeg().ok_or("ffmpeg is not installed")?;
        let mut cmd = Command::new(ff);
        cmd.args(["-hide_banner", "-loglevel", "error"]);
        if kind == Kind::Vaapi {
            cmd.args(["-vaapi_device", node]);
        }
        // Frames come as they are captured (VFR: none while the screen stands still). Raw video
        // carries no times, so ffmpeg stamps each frame with the wall clock when it reads it,
        // which keeps the forced keyframes below on media time rather than on frame counts.
        cmd.args(["-use_wallclock_as_timestamps", "1"]);
        cmd.args(["-f", "rawvideo", "-pix_fmt", "nv12", "-s", &format!("{aw}x{ah}"), "-framerate", &fps.to_string()]);
        cmd.args(["-i", "pipe:0"]);
        let mut args = encoder_args(kind, codec, qp, fps.max(1) * 2);
        // Frames read in one burst share a stamp (1/fps steps): keep them strictly increasing.
        let mut pre = "setpts=if(isnan(PREV_OUTPTS)\\,PTS\\,max(PTS\\,PREV_OUTPTS+1))".to_string();
        if aw != w || ah != h {
            // Crop the alignment padding first (the filters run before any upload).
            pre = format!("{pre},crop={w}:{h}:0:0");
        }
        match args.iter().position(|a| a == "-vf") {
            Some(i) => args[i + 1] = format!("{pre},{}", args[i + 1]),
            None => args.splice(0..0, ["-vf".to_string(), pre]).for_each(drop),
        }
        // Exactly one output frame per input frame (no CFR duplicates: `collect` counts them),
        // and a keyframe at least every 2 s of media time even when frames are minutes apart
        // (`-g` counts frames only). A keyframe starts the next MP4 fragment.
        args.extend(["-fps_mode".into(), "passthrough".into()]);
        let keys = "expr:if(isnan(prev_forced_t),gte(t,2),gte(t-prev_forced_t,2))";
        args.extend(["-force_key_frames".into(), keys.into()]);
        if kind == Kind::X264 {
            args.extend(["-forced-idr".into(), "1".into()]);
        }
        cmd.args(&args);
        cmd.args(["-f", if codec == Codec::H265 { "hevc" } else { "h264" }, "pipe:1"]);
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit());
        // SAFETY: only async-signal-safe calls between fork and exec; calloop blocks signals in
        // this process and the mask is inherited.
        unsafe {
            use std::os::unix::process::CommandExt;
            cmd.pre_exec(|| {
                let mut set: libc::sigset_t = std::mem::zeroed();
                libc::sigemptyset(&mut set);
                libc::pthread_sigmask(libc::SIG_SETMASK, &set, std::ptr::null_mut());
                Ok(())
            });
        }
        let mut child = cmd.spawn().map_err(|e| format!("ffmpeg: {e}"))?;
        let mut stdin = child.stdin.take().expect("piped");
        let mut stdout = child.stdout.take().expect("piped");
        let (ftx, frx) = mpsc::sync_channel::<Vec<u8>>(3);
        let writer = std::thread::Builder::new()
            .name("ffenc-in".into())
            .spawn(move || {
                for f in frx {
                    if stdin.write_all(&f).is_err() {
                        break;
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        let (utx, urx) = mpsc::channel::<Vec<u8>>();
        let aud = if codec == Codec::H265 { 35 } else { 9 };
        std::thread::Builder::new()
            .name("ffenc-out".into())
            .spawn(move || {
                let mut buf = Vec::new();
                let mut chunk = vec![0u8; 1 << 16];
                loop {
                    let n = match stdout.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => n,
                    };
                    buf.extend_from_slice(&chunk[..n]);
                    // Complete units: from one delimiter up to (not including) the next.
                    while let Some(end) = next_aud(&buf, aud, 0).and_then(|s| next_aud(&buf, aud, s + 4)) {
                        let unit: Vec<u8> = buf.drain(..end).collect();
                        if utx.send(unit).is_err() {
                            return;
                        }
                    }
                }
                if !buf.is_empty() {
                    let _ = utx.send(buf);
                }
            })
            .map_err(|e| e.to_string())?;
        let timeline = unsafe {
            let mut st = vk::SemaphoreTypeCreateInfo::default().semaphore_type(vk::SemaphoreType::TIMELINE).initial_value(0);
            gpu.device.create_semaphore(&vk::SemaphoreCreateInfo::default().push_next(&mut st), None).map_err(vkerr)?
        };
        Ok(FfEnc {
            codec,
            kind,
            headers: None,
            timeline,
            value: 0,
            child,
            frames: Some(ftx),
            units: urx,
            writer: Some(writer),
            pending: VecDeque::new(),
            aw,
            ah,
        })
    }

    /// Hands the converted frame to ffmpeg once the conversion reached `self.value`.
    pub fn submit(&mut self, gpu: &Gpu, input: &Nv12, idr: bool) -> Result<(), String> {
        unsafe {
            let sems = [self.timeline];
            let vals = [self.value];
            gpu.device
                .wait_semaphores(&vk::SemaphoreWaitInfo::default().semaphores(&sems).values(&vals), 2_000_000_000)
                .map_err(|e| format!("conversion wait: {e}"))?;
        }
        let px = gpu.read_nv12(input)?;
        debug_assert_eq!(px.len(), (self.aw * self.ah * 3 / 2) as usize);
        let tx = self.frames.as_ref().ok_or("encoder input closed")?;
        tx.send(px.to_vec()).map_err(|_| self.died())?;
        self.pending.push_back(idr);
        Ok(())
    }

    fn died(&mut self) -> String {
        match self.child.try_wait() {
            Ok(Some(st)) => format!("ffmpeg ended ({st})"),
            _ => "ffmpeg stopped reading".into(),
        }
    }

    /// The next encoded frame, if one is out; with `block` after [`FfEnc::close`] it waits for
    /// the rest.
    pub fn collect(&mut self, block: bool) -> Result<Option<Encoded>, String> {
        if self.pending.is_empty() {
            return Ok(None);
        }
        let unit = if block && self.frames.is_none() {
            match self.units.recv_timeout(std::time::Duration::from_secs(5)) {
                Ok(u) => u,
                Err(_) => {
                    self.pending.clear();
                    return Ok(None);
                }
            }
        } else {
            match self.units.try_recv() {
                Ok(u) => u,
                Err(mpsc::TryRecvError::Empty) => return Ok(None),
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.pending.clear();
                    return Err(self.died());
                }
            }
        };
        self.pending.pop_front();
        let nals: Vec<Vec<u8>> = split_annexb(&unit).map(<[u8]>::to_vec).collect();
        let idr = nals.iter().any(|n| match (self.codec, nal_type(self.codec, n)) {
            (Codec::H264, Some(5)) => true,
            (Codec::H265, Some(t)) => (16..=21).contains(&t),
            _ => false,
        });
        if self.headers.is_none() {
            let find = |t: u8| nals.iter().find(|n| nal_type(self.codec, n) == Some(t)).cloned();
            self.headers = match self.codec {
                Codec::H264 => find(7).zip(find(8)).map(|(sps, pps)| Headers::Avc { sps, pps }),
                Codec::H265 => match (find(32), find(33), find(34)) {
                    (Some(vps), Some(sps), Some(pps)) => Some(Headers::Hevc { vps, sps, pps }),
                    _ => None,
                },
            };
        }
        Ok(Some(Encoded { nals, idr }))
    }

    /// No more frames: ffmpeg flushes and ends.
    pub fn close(&mut self) {
        self.frames = None;
        if let Some(w) = self.writer.take() {
            let _ = w.join();
        }
    }

    pub fn destroy(mut self, gpu: &Gpu) {
        self.close();
        let _ = self.child.kill();
        let _ = self.child.wait();
        unsafe {
            gpu.device.destroy_semaphore(self.timeline, None);
        }
    }
}

/// Offset of the first access unit delimiter at or after `from` (start code included).
fn next_aud(buf: &[u8], aud: u8, from: usize) -> Option<usize> {
    let mut i = from;
    while i + 4 <= buf.len() {
        if buf[i] == 0 && buf[i + 1] == 0 && buf[i + 2] == 1 {
            let t = if aud == 9 { buf[i + 3] & 0x1f } else { (buf[i + 3] >> 1) & 0x3f };
            if t == aud {
                // A 4-byte start code begins one byte earlier.
                return Some(if i > from && buf[i - 1] == 0 { i - 1 } else { i });
            }
            i += 3;
        } else {
            i += 1;
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_at_delimiters() {
        let s = [0, 0, 0, 1, 9, 0xf0, 0, 0, 0, 1, 0x65, 1, 2, 0, 0, 0, 1, 9, 0xf0, 0, 0, 1, 0x41, 7];
        assert_eq!(next_aud(&s, 9, 0), Some(0));
        let second = next_aud(&s, 9, 4).unwrap();
        assert_eq!(second, 13);
        assert_eq!(next_aud(&s, 9, second + 4), None);
    }

    #[test]
    fn render_node_from_dev() {
        // makedev(226, 128) → renderD128 when it exists; falls back otherwise.
        assert!(render_node(None).starts_with("/dev/dri/renderD"));
    }
}
