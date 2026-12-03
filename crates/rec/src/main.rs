//! luneo-rec: records an output, a region of it or a window into a fragmented MP4 (H.264 via
//! Vulkan Video, Opus audio). Started by luneod; control on stdin (`pause`, `resume`,
//! `stop`, one per line), JSON events on stdout (`started`, `paused`, `resumed`, `stopped`,
//! `warning`, `error`). SIGTERM/SIGINT stop cleanly. `--test FILE` encodes a test pattern.

mod audio;
mod encode;
mod gpu;
mod mp4;
mod opus;
mod rec;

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
[--fps N] [--quality low|medium|high|near-lossless] [--cursor on|off] [--desktop on|off] \
[--mic on|off] [--max-seconds N]
       luneo-rec --test FILE";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let r = match args.first().map(String::as_str) {
        Some("--test") => test_pattern(args.get(1).map(String::as_str).unwrap_or("/tmp/luneo-rec-test.mp4")),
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
        cursor: true,
        desktop: true,
        mic: false,
        max_secs: None,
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
            "--cursor" => opts.cursor = on_off(v, "--cursor")?,
            "--desktop" => opts.desktop = on_off(v, "--desktop")?,
            "--mic" => opts.mic = on_off(v, "--mic")?,
            "--max-seconds" => opts.max_secs = Some(need(v)?.parse().map_err(|_| "--max-seconds takes a number")?),
            _ => return Err(format!("unknown argument {a}\n{USAGE}")),
        }
    }
    opts.source = match (output, window) {
        (Some(name), None) => rec::Source::Output { name, crop },
        (None, Some(id)) if crop.is_none() => rec::Source::Window(id),
        _ => return Err(USAGE.into()),
    };
    opts.path = path.ok_or(USAGE)?.into();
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

    let mut ev: EventLoop<rec::Rec> = EventLoop::try_new().map_err(|e| e.to_string())?;
    let handle = ev.handle();
    WaylandSource::new(conn, queue).insert(handle.clone()).map_err(|e| e.to_string())?;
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
        let mut line = String::new();
        match lines.read_line(&mut line) {
            Ok(0) | Err(_) => {
                // luneod went away: finish the file.
                if rec.stopped.is_none() {
                    rec.stopped = Some("controller gone".into());
                }
                return Ok(PostAction::Remove);
            }
            Ok(_) => {}
        }
        match line.trim() {
            "pause" => rec.pause(),
            "resume" => rec.resume(),
            "toggle" => {
                if rec.clock.is_paused() {
                    rec.resume()
                } else {
                    rec.pause()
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
    Ok(())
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

/// 4 s of a moving box at 60 fps plus a 440 Hz tone.
fn test_pattern(path: &str) -> Result<(), String> {
    let (w, h) = (1278u32, 718u32);
    let gpu = gpu::Gpu::new(None)?;
    let (mut enc, nv12) = encode::Encoder::new(&gpu, w, h, 22)?;
    eprintln!("caps: {}", enc.caps_text);
    let mut cap = gpu.capture_image(w, h, &[], &nv12)?;
    let mut opus = opus::Encoder::new(2, 128_000)?;
    let file = File::create(path).map_err(|e| e.to_string())?;
    let mut mp4 = mp4::Mp4::create(file, w, h, &enc.sps, &enc.pps, Some((2, opus.pre_skip))).map_err(|e| e.to_string())?;
    let mut px = vec![0u8; (w * h * 4) as usize];
    let mut video = Vec::new();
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
        let v = enc.value + 1;
        gpu.convert(&mut cap, [0.0, 0.0, w as f32, h as f32], [0.0, 0.0, w as f32, h as f32], &nv12, None, enc.timeline, v)?;
        enc.value = v;
        let e = enc.encode(&gpu, &nv12, i % 120 == 0)?;
        if e.idr && !video.is_empty() {
            let a: Vec<mp4::Sample> = std::mem::take(&mut audio);
            mp4.fragment(&video, &a).map_err(|e| e.to_string())?;
            video.clear();
        }
        video.push(mp4::Sample { data: mp4::avc_sample(&e.nals), duration: mp4::VIDEO_TS / 60, sync: e.idr });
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
    mp4.fragment(&video, &audio).map_err(|e| e.to_string())?;
    mp4.finish().map_err(|e| e.to_string())?;
    eprintln!("encoded 240 frames in {:?}", t0.elapsed());
    gpu.destroy_capture(cap);
    enc.destroy(&gpu);
    gpu.destroy_nv12(nv12);
    Ok(())
}
