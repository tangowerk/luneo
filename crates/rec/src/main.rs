//! luneo-rec: records an output, a region of it or a window into a fragmented MP4 (H.264 via
//! Vulkan Video, Opus audio), optionally with a webcam picture. Started by luneod; control on
//! stdin (`pause`, `resume`, `camera on|off|toggle`, `camera rect FX,FY,FW`, `stop`, one per
//! line), JSON events on stdout (`started`, `paused`, `resumed`, `camera`, `stopped`, `warning`,
//! `error`). SIGTERM/SIGINT stop cleanly. `--test FILE` encodes a test pattern.

mod audio;
mod cam;
mod encode;
mod ffenc;
mod gpu;
mod mp4;
mod opus;
mod rec;
mod streamaudio;

use std::fs::File;
use std::io::{BufRead, Write};
use std::os::fd::AsRawFd;
use std::time::Duration;

use calloop::generic::Generic;
use calloop::signals::{Signal, Signals};
use calloop::{EventLoop, Interest, Mode, PostAction};
use calloop_wayland_source::WaylandSource;
use wayland_client::{Connection, globals::registry_queue_init};

const USAGE: &str = "usage: luneo-rec (--output NAME [--crop X,Y,W,H] | --window ID) --out FILE \
[--fps N] [--quality low|medium|high|near-lossless] [--cursor on|off] [--desktop on|off] [--desktop-sink NODE] \
[--mic on|off] [--max-seconds N] [--camera DEV|auto] [--camera-on on|off] [--camera-rect FX,FY,FW] \
[--camera-border RRGGBB] [--codec h264|h265] [--cfr on|off] [--encoder auto|vulkan|vaapi|x264]
       luneo-rec --output NAME --stream-fd FD [--size WxH] [--fps N] [--codec h264|h265] (frames to FD, `idr` on stdin)
                 [--audio-fd FD --audio-target SINK [--audio-ms 5|10|20]] (Opus of SINK's monitor to FD)
       luneo-rec --preview [--camera DEV|auto]
       luneo-rec --test FILE [h264|h265] [vulkan|vaapi|x264]";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let r = match args.first().map(String::as_str) {
        Some("--test") => test_pattern(
            args.get(1).map(String::as_str).unwrap_or("/tmp/luneo-rec-test.mp4"),
            args.get(2).and_then(|c| encode::Codec::parse(c)).unwrap_or(encode::Codec::H264),
            args.get(3).and_then(|b| encode::Backend::parse(b)).unwrap_or(encode::Backend::Auto),
        ),
        Some("--preview") => preview(&args[1..]),
        Some("--help" | "-h") | None => {
            println!("{USAGE}");
            Ok(())
        }
        _ => parse(&args).and_then(record),
    };
    if let Err(e) = r {
        emit(&serde_json::json!({"event": "error", "message": e}));
        eprintln!("luneo-rec: {e}");
        std::process::exit(1);
    }
}

fn emit(v: &serde_json::Value) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{v}");
    let _ = out.flush();
}

fn on_off(v: Option<&String>, name: &str) -> Result<bool, String> {
    match v.map(String::as_str) {
        Some("on" | "1" | "true") => Ok(true),
        Some("off" | "0" | "false") => Ok(false),
        _ => Err(format!("{name} takes on or off")),
    }
}

fn parse(args: &[String]) -> Result<rec::Opts, String> {
    let mut output = None;
    let mut window = None;
    let mut crop = None;
    let mut path = None;
    let mut opts = rec::Opts {
        source: rec::Source::Window(String::new()),
        path: Default::default(),
        fps: 60,
        qp: 22,
        codec: encode::Codec::H264,
        cfr: false,
        backend: encode::Backend::Auto,
        cursor: true,
        desktop: true,
        mic: false,
        max_secs: None,
        camera: None,
        camera_on: false,
        camera_rect: [0.76, 0.72, 0.2],
        camera_border: [255, 255, 255],
        stream_fd: None,
        size: None,
        audio_fd: None,
        audio_target: None,
        desktop_sink: None,
        audio_ms: 5,
    };
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let v = it.next();
        let need = |v: Option<&String>| v.cloned().ok_or_else(|| format!("{a} needs a value"));
        match a.as_str() {
            "--output" => output = Some(need(v)?),
            "--window" => window = Some(need(v)?),
            "--crop" => {
                let s = need(v)?;
                let n: Vec<u32> = s.split(',').filter_map(|x| x.trim().parse().ok()).collect();
                if n.len() != 4 || n[2] < 2 || n[3] < 2 {
                    return Err("--crop takes X,Y,W,H".into());
                }
                crop = Some([n[0], n[1], n[2], n[3]]);
            }
            "--out" => path = Some(need(v)?),
            "--fps" => opts.fps = need(v)?.parse::<u32>().map_err(|_| "--fps takes a number")?.clamp(1, 240),
            "--quality" => {
                opts.qp = match need(v)?.as_str() {
                    "low" => 30,
                    "medium" => 26,
                    "high" => 22,
                    "near-lossless" => 14,
                    q => return Err(format!("unknown quality {q}")),
                }
            }
            "--codec" => {
                let c = need(v)?;
                opts.codec = encode::Codec::parse(&c).ok_or_else(|| format!("unknown codec {c} (h264, h265)"))?;
            }
            "--cfr" => opts.cfr = on_off(v, "--cfr")?,
            "--encoder" => {
                let b = need(v)?;
                opts.backend = encode::Backend::parse(&b).ok_or_else(|| format!("unknown encoder {b} (auto, vulkan, vaapi, x264)"))?;
            }
            "--cursor" => opts.cursor = on_off(v, "--cursor")?,
            "--desktop" => opts.desktop = on_off(v, "--desktop")?,
            "--mic" => opts.mic = on_off(v, "--mic")?,
            "--camera" => opts.camera = Some(need(v)?),
            "--camera-on" => opts.camera_on = on_off(v, "--camera-on")?,
            "--camera-rect" => {
                let s = need(v)?;
                let n: Vec<f32> = s.split(',').filter_map(|x| x.trim().parse().ok()).collect();
                if n.len() != 3 || n.iter().any(|x| !(0.0..=1.0).contains(x)) || n[2] < 0.05 {
                    return Err("--camera-rect takes FX,FY,FW (fractions of the frame)".into());
                }
                opts.camera_rect = [n[0], n[1], n[2]];
            }
            "--camera-border" => {
                let s = need(v)?;
                let x = u32::from_str_radix(s.trim_start_matches('#'), 16).map_err(|_| "--camera-border takes RRGGBB")?;
                opts.camera_border = [(x >> 16) as u8, (x >> 8) as u8, x as u8];
            }
            "--stream-fd" => {
                opts.stream_fd = Some(need(v)?.parse().map_err(|_| "--stream-fd takes a number")?);
                opts.desktop = false;
            }
            "--size" => {
                let s = need(v)?;
                let (w, h) = s.split_once('x').ok_or("--size takes WxH")?;
                let (w, h): (u32, u32) = (w.parse().map_err(|_| "--size takes WxH")?, h.parse().map_err(|_| "--size takes WxH")?);
                if !(64..=8192).contains(&w) || !(64..=8192).contains(&h) {
                    return Err("--size out of 64..8192".into());
                }
                opts.size = Some((w & !1, h & !1));
            }
            "--audio-fd" => opts.audio_fd = Some(need(v)?.parse().map_err(|_| "--audio-fd takes a number")?),
            "--audio-target" => opts.audio_target = Some(need(v)?),
            "--desktop-sink" => opts.desktop_sink = Some(need(v)?),
            "--audio-ms" => opts.audio_ms = need(v)?.parse().map_err(|_| "--audio-ms takes a number")?,
            "--max-seconds" => opts.max_secs = Some(need(v)?.parse().map_err(|_| "--max-seconds takes a number")?),
            _ => return Err(format!("unknown argument {a}\n{USAGE}")),
        }
    }
    opts.source = match (output, window) {
        (Some(name), None) => rec::Source::Output { name, crop },
        (None, Some(id)) if crop.is_none() => rec::Source::Window(id),
        _ => return Err(USAGE.into()),
    };
    opts.path = match (path, opts.stream_fd) {
        (Some(p), _) => p.into(),
        (None, Some(_)) => "stream".into(),
        (None, None) => return Err(USAGE.into()),
    };
    Ok(opts)
}

fn record(opts: rec::Opts) -> Result<(), String> {
    // Before any thread exists (Vulkan, PipeWire): the mask only covers the calling thread.
    let signals = Signals::new(&[Signal::SIGTERM, Signal::SIGINT, Signal::SIGHUP]).map_err(|e| e.to_string())?;
    let conn = Connection::connect_to_env().map_err(|e| format!("wayland: {e}"))?;
    let (globals, mut queue) = registry_queue_init::<rec::Rec>(&conn).map_err(|e| format!("wayland: {e}"))?;
    let qh = queue.handle();
    let mut rec = rec::Rec::new(opts, qh);
    let list: Vec<(u32, String, u32)> =
        globals.contents().clone_list().into_iter().map(|g| (g.name, g.interface, g.version)).collect();
    rec.bind(&list, globals.registry());
    if rec.needs_list() {
        rec.bind_list(&list, globals.registry());
    }
    // Output names, toplevel identifiers.
    queue.roundtrip(&mut rec).map_err(|e| e.to_string())?;
    queue.roundtrip(&mut rec).map_err(|e| e.to_string())?;
    rec.open()?;
    let t = std::time::Instant::now();
    while !rec.has_constraints() {
        if t.elapsed() > Duration::from_secs(5) {
            return Err("the compositor sent no capture constraints".into());
        }
        queue.blocking_dispatch(&mut rec).map_err(|e| e.to_string())?;
        if let Some(e) = rec.stopped.take() {
            return Err(e);
        }
    }
    rec.setup()?;
    rec.start();
    // Stream mode sound: its own PipeWire thread, kept until the end.
    let _audio = match (rec.opts.audio_fd, rec.opts.audio_target.clone()) {
        (Some(fd), Some(target)) => Some(streamaudio::StreamAudio::start(fd, target, rec.opts.audio_ms)?),
        _ => None,
    };

    let mut ev: EventLoop<rec::Rec> = EventLoop::try_new().map_err(|e| e.to_string())?;
    let handle = ev.handle();
    WaylandSource::new(conn, queue).insert(handle.clone()).map_err(|e| e.to_string())?;
    // Webcam frames wake the loop (no polling).
    let (ping, ping_src) = calloop::ping::make_ping().map_err(|e| e.to_string())?;
    handle.insert_source(ping_src, |_, _, _: &mut rec::Rec| {}).map_err(|e| e.to_string())?;
    rec.cam_ping = Some(ping);
    if rec.opts.camera_on {
        rec.set_camera(true);
    }
    handle
        .insert_source(signals, |_, _, rec: &mut rec::Rec| {
            if rec.stopped.is_none() {
                rec.stopped = Some("signal".into());
            }
        })
        .map_err(|e| e.to_string())?;
    // stdin commands (optional: epoll can't watch /dev/null or files).
    let stdin = std::io::stdin();
    let fd = stdin.as_raw_fd();
    // SAFETY: stdin stays open for the life of the process.
    let src = Generic::new(unsafe { std::os::fd::BorrowedFd::borrow_raw(fd) }, Interest::READ, Mode::Level);
    let mut lines = std::io::BufReader::new(File::from(stdin.as_fd_owned()));
    let _ = handle.insert_source(src, move |_, _, rec: &mut rec::Rec| {
        // One wakeup may bring several lines: handle every complete line the reader holds (the fd
        // doesn't wake us for data already moved into its buffer). Only the first read touches the
        // fd, which is readable then.
        let mut first = true;
        while first || lines.buffer().contains(&b'\n') {
            first = false;
            let mut line = String::new();
            match lines.read_line(&mut line) {
                Ok(0) | Err(_) => {
                    // luneod went away: finish the file.
                    if rec.stopped.is_none() {
                        rec.stopped = Some("controller gone".into());
                    }
                    return Ok(PostAction::Remove);
                }
                Ok(_) => command(rec, line.trim()),
            }
        }
        Ok(PostAction::Continue)
    });

    loop {
        let wait = rec.tick();
        for e in std::mem::take(&mut rec.events) {
            emit(&e);
        }
        if rec.stopped.is_some() {
            break;
        }
        ev.dispatch(wait, &mut rec).map_err(|e| e.to_string())?;
    }
    rec.finish();
    for e in std::mem::take(&mut rec.events) {
        emit(&e);
    }
    let _ = std::fs::remove_file(cam::preview_path());
    Ok(())
}

/// One stdin command line (trimmed).
fn command(rec: &mut rec::Rec, line: &str) {
    match line {
        "pause" => rec.pause(),
        "idr" => rec.want_idr = true,
        "resume" => rec.resume(),
        "toggle" => {
            if rec.clock.is_paused() {
                rec.resume()
            } else {
                rec.pause()
            }
        }
        "camera on" => rec.set_camera(true),
        "camera off" => rec.set_camera(false),
        "camera" | "camera toggle" => {
            let on = !rec.cam_on;
            rec.set_camera(on)
        }
        l if l.starts_with("camera rect ") => {
            let n: Vec<f32> = l[12..].split(',').filter_map(|x| x.trim().parse().ok()).collect();
            if n.len() == 3 && n.iter().all(|v| (0.0..=1.0).contains(v)) {
                rec.opts.camera_rect = [n[0], n[1], n[2]];
            } else {
                rec.event(serde_json::json!({"event": "warning", "message": "camera rect takes FX,FY,FW"}));
            }
        }
        "stop" => {
            if rec.stopped.is_none() {
                rec.stopped = Some("stopped".into());
            }
        }
        "" => {}
        other => rec.event(serde_json::json!({"event": "warning", "message": format!("unknown command {other}")})),
    }
}

/// `--preview`: only the webcam, for luneod's overlay while the user places the box. Writes
/// preview frames (≤ 15/s) and prints `preview` events until stdin says `stop` or closes.
fn preview(args: &[String]) -> Result<(), String> {
    let pref = match args {
        [] => "auto".to_string(),
        [a, v] if a == "--camera" => v.clone(),
        _ => return Err(USAGE.into()),
    };
    let dev = cam::pick(Some(&pref)).ok_or("no webcam found")?;
    let mut c = cam::Cam::open(&dev, 640, None)?;
    emit(&serde_json::json!({"event": "camera", "on": true, "device": c.card, "w": c.w, "h": c.h}));
    let mut last: Option<std::time::Instant> = None;
    let r = loop {
        let mut pfd = libc::pollfd { fd: 0, events: libc::POLLIN, revents: 0 };
        // SAFETY: one pollfd on stdin.
        if unsafe { libc::poll(&mut pfd, 1, 33) } > 0 {
            let mut buf = [0u8; 256];
            // SAFETY: read into a local buffer.
            let n = unsafe { libc::read(0, buf.as_mut_ptr() as *mut _, buf.len()) };
            if n <= 0 || String::from_utf8_lossy(&buf[..n as usize]).contains("stop") {
                break Ok(());
            }
        }
        if let Some(e) = c.error() {
            break Err(e);
        }
        if last.is_none_or(|t| t.elapsed() >= Duration::from_millis(66))
            && let Some(px) = c.take()
        {
            last = Some(std::time::Instant::now());
            match cam::write_preview(&px, c.w, c.h) {
                Ok(e) => emit(&e),
                Err(e) => break Err(e),
            }
        }
    };
    drop(c);
    let _ = std::fs::remove_file(cam::preview_path());
    r
}

trait OwnedStdin {
    fn as_fd_owned(&self) -> std::os::fd::OwnedFd;
}

impl OwnedStdin for std::io::Stdin {
    fn as_fd_owned(&self) -> std::os::fd::OwnedFd {
        use std::os::fd::AsFd;
        self.as_fd().try_clone_to_owned().expect("dup stdin")
    }
}

/// 4 s of a moving box at 60 fps plus a 440 Hz tone, through `backend` (auto: Vulkan Video).
fn test_pattern(path: &str, codec: encode::Codec, backend: encode::Backend) -> Result<(), String> {
    use encode::{AnyEnc, Backend};
    let (w, h) = (1278u32, 718u32);
    let (aw, ah) = (w.next_multiple_of(16), h.next_multiple_of(16));
    let kind = match backend {
        Backend::Vaapi => Some(ffenc::Kind::Vaapi),
        Backend::X264 => Some(ffenc::Kind::X264),
        Backend::Auto | Backend::Vulkan => None,
    };
    let (mut gpu, mut enc, nv12) = match kind {
        None => {
            let gpu = gpu::Gpu::new(None, Some(codec))?;
            let (enc, nv12) = encode::Encoder::new(&gpu, codec, w, h, 22)?;
            eprintln!("caps: {}", enc.caps_text);
            (gpu, AnyEnc::Vk(enc), nv12)
        }
        Some(kind) => {
            let node = ffenc::render_node(None);
            ffenc::available(kind, codec, &node)?;
            let gpu = gpu::Gpu::new(None, None)?;
            let nv12 = gpu.nv12_host(aw, ah)?;
            let enc = ffenc::FfEnc::new(&gpu, kind, codec, &node, w, h, aw, ah, 22, 60)?;
            (gpu, AnyEnc::Ff(enc), nv12)
        }
    };
    let codec = enc.codec();
    let mut cap = gpu.capture_image(w, h, &[], &nv12)?;
    let mut opus = opus::Encoder::new(2, 128_000)?;
    let mut px = vec![0u8; (w * h * 4) as usize];
    let mut frames: Vec<encode::Encoded> = Vec::new();
    let mut audio = Vec::new();
    let mut phase = 0f32;
    let t0 = std::time::Instant::now();
    for i in 0..240u32 {
        for y in 0..h {
            for x in 0..w {
                let o = ((y * w + x) * 4) as usize;
                let inbox = x.wrapping_sub(i * 4) < 120 && y.wrapping_sub(200) < 120;
                let (r, g, b) = if inbox { (255, 140, 0) } else { ((x * 255 / w) as u8, (y * 255 / h) as u8, 60) };
                px[o..o + 4].copy_from_slice(&[b, g, r, 255]);
            }
        }
        gpu.upload(&mut cap, &px)?;
        let v = enc.value() + 1;
        gpu.convert(&mut cap, [0.0, 0.0, w as f32, h as f32], [0.0, 0.0, w as f32, h as f32], None, &nv12, None, enc.timeline(), v)?;
        enc.set_value(v);
        enc.submit(&gpu, &nv12, i % 120 == 0)?;
        while let Some(e) = enc.collect(&gpu, matches!(enc, AnyEnc::Vk(_)))? {
            frames.push(e);
        }
        // 1/60 s of audio = 800 samples; emit 20 ms packets as they fill.
        if i % 3 == 2 {
            for _ in 0..(if i % 6 == 5 { 3 } else { 2 }) {
                let mut pcm = vec![0f32; opus::FRAME * 2];
                for k in 0..opus::FRAME {
                    let s = (phase * std::f32::consts::TAU).sin() * 0.2;
                    phase = (phase + 440.0 / 48_000.0) % 1.0;
                    pcm[2 * k] = s;
                    pcm[2 * k + 1] = s;
                }
                audio.push(mp4::Sample { data: opus.encode(&pcm)?, duration: opus::FRAME as u32, sync: true });
            }
        }
    }
    enc.close();
    while let Some(e) = enc.collect(&gpu, true)? {
        frames.push(e);
    }
    let headers = enc.headers().cloned().ok_or("encoder returned no parameter sets")?;
    let file = File::create(path).map_err(|e| e.to_string())?;
    let mut mp4 = mp4::Mp4::create(file, w, h, &headers, Some((2, opus.pre_skip))).map_err(|e| e.to_string())?;
    let mut video = Vec::new();
    for e in &frames {
        if e.idr && !video.is_empty() {
            mp4.fragment(&std::mem::take(&mut video), &[]).map_err(|e| e.to_string())?;
        }
        video.push(mp4::Sample { data: mp4::sample(codec, &e.nals), duration: mp4::VIDEO_TS / 60, sync: e.idr });
    }
    mp4.fragment(&video, &audio).map_err(|e| e.to_string())?;
    mp4.finish().map_err(|e| e.to_string())?;
    eprintln!("encoded {} frames in {:?}", frames.len(), t0.elapsed());
    gpu.destroy_capture(cap);
    enc.destroy(&gpu);
    gpu.destroy_nv12(nv12);
    Ok(())
}
