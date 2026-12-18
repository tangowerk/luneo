//! Stream mode audio (luneo-stream, B-183): a sink's monitor through PipeWire, encoded at once
//! into CBR Opus packets of the device's packet duration (low delay, no mixing clock), written to
//! a pipe as `u16 LE length` + packet. A full pipe drops packets: audio never waits.

use std::io::Write;
use std::os::fd::FromRawFd;

use pipewire as pw;
use pw::{properties::properties, spa};

use crate::opus;

const RATE: u32 = 48_000;
const CH: usize = 2;
/// Stereo bitrate (Sunshine's normal quality).
const BITRATE: i32 = 96_000;

pub struct StreamAudio {
    quit: pw::channel::Sender<()>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl StreamAudio {
    /// Captures `target` (a sink's node name; its monitor is taken) into `fd`, `ms` ms per packet.
    pub fn start(fd: i32, target: String, ms: u32) -> Result<StreamAudio, String> {
        if !matches!(ms, 5 | 10 | 20) {
            return Err(format!("audio packets of {ms} ms (5, 10 or 20)"));
        }
        // SAFETY: luneo-stream hands this fd over for our use alone.
        let out = unsafe { std::fs::File::from_raw_fd(fd) };
        // SAFETY: fcntl on the fd we own now.
        unsafe {
            let fl = libc::fcntl(fd, libc::F_GETFL);
            libc::fcntl(fd, libc::F_SETFL, fl | libc::O_NONBLOCK);
        }
        let frame = (RATE / 1000 * ms) as usize;
        let enc = opus::Encoder::low_delay_cbr(CH, BITRATE)?;
        let (tx, rx) = pw::channel::channel::<()>();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("luneo-rec-stream-audio".into())
            .spawn(move || {
                if let Err(e) = run(out, target, frame, enc, rx, &ready_tx) {
                    let _ = ready_tx.send(Err(e));
                }
            })
            .map_err(|e| e.to_string())?;
        match ready_rx.recv_timeout(std::time::Duration::from_secs(3)) {
            Ok(Ok(())) => Ok(StreamAudio { quit: tx, thread: Some(thread) }),
            Ok(Err(e)) => Err(e),
            Err(_) => Err("PipeWire did not answer".into()),
        }
    }
}

impl Drop for StreamAudio {
    fn drop(&mut self) {
        let _ = self.quit.send(());
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn run(
    mut out: std::fs::File,
    target: String,
    frame: usize,
    mut enc: opus::Encoder,
    quit: pw::channel::Receiver<()>,
    ready: &std::sync::mpsc::Sender<Result<(), String>>,
) -> Result<(), String> {
    let e = |e: pw::Error| e.to_string();
    pw::init();
    let mainloop = pw::main_loop::MainLoopRc::new(None).map_err(e)?;
    let context = pw::context::ContextRc::new(&mainloop, None).map_err(e)?;
    let core = context.connect_rc(None).map_err(e)?;
    let ml = mainloop.clone();
    let _quit = quit.attach(mainloop.loop_(), move |_| ml.quit());
    let props = properties! {
        *pw::keys::MEDIA_TYPE => "Audio",
        *pw::keys::MEDIA_CATEGORY => "Capture",
        *pw::keys::MEDIA_ROLE => "Screen",
        *pw::keys::NODE_NAME => "luneo-stream-audio",
        *pw::keys::APP_NAME => "luneo",
        *pw::keys::STREAM_CAPTURE_SINK => "true",
        "target.object" => target.as_str(),
        // Only this sink: never the default one instead (that would send the user's sound away).
        "node.dont-fallback" => "true",
        *pw::keys::NODE_LATENCY => format!("{frame}/{RATE}").as_str(),
    };
    let stream = pw::stream::StreamRc::new(core.clone(), "luneo stream audio", props).map_err(e)?;
    let mut pcm: Vec<f32> = Vec::with_capacity(frame * CH * 4);
    let mut dropped = 0u64;
    let listener = stream
        .add_local_listener_with_user_data(())
        .process(move |stream, _| {
            let Some(mut buffer) = stream.dequeue_buffer() else { return };
            let datas = buffer.datas_mut();
            let Some(d) = datas.first_mut() else { return };
            let size = d.chunk().size() as usize;
            let Some(bytes) = d.data() else { return };
            let bytes = &bytes[..size.min(bytes.len())];
            pcm.extend(bytes.chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]).clamp(-1.0, 1.0)));
            while pcm.len() >= frame * CH {
                let Ok(p) = enc.encode_frame(&pcm[..frame * CH], frame) else {
                    pcm.drain(..frame * CH);
                    continue;
                };
                pcm.drain(..frame * CH);
                let mut msg = (p.len() as u16).to_le_bytes().to_vec();
                msg.extend_from_slice(&p);
                // One write per packet (well below PIPE_BUF: whole or not at all).
                if out.write(&msg).is_err() {
                    dropped += 1;
                    if dropped.is_power_of_two() {
                        eprintln!("luneo-rec: {dropped} audio packets dropped (luneo-stream is behind)");
                    }
                }
            }
        })
        .register()
        .map_err(e)?;
    let mut info = spa::param::audio::AudioInfoRaw::new();
    info.set_format(spa::param::audio::AudioFormat::F32LE);
    info.set_rate(RATE);
    info.set_channels(CH as u32);
    let mut pos = [0u32; spa::param::audio::MAX_CHANNELS];
    pos[0] = pw::spa::sys::SPA_AUDIO_CHANNEL_FL;
    pos[1] = pw::spa::sys::SPA_AUDIO_CHANNEL_FR;
    info.set_position(pos);
    let obj = spa::pod::Object {
        type_: spa::utils::SpaTypes::ObjectParamFormat.as_raw(),
        id: spa::param::ParamType::EnumFormat.as_raw(),
        properties: info.into(),
    };
    let values: Vec<u8> = spa::pod::serialize::PodSerializer::serialize(std::io::Cursor::new(Vec::new()), &spa::pod::Value::Object(obj))
        .map_err(|e| format!("{e:?}"))?
        .0
        .into_inner();
    let mut params = [spa::pod::Pod::from_bytes(&values).ok_or("format pod")?];
    stream
        .connect(
            spa::utils::Direction::Input,
            None,
            pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS | pw::stream::StreamFlags::RT_PROCESS,
            &mut params,
        )
        .map_err(e)?;
    let _ = ready.send(Ok(()));
    mainloop.run();
    let _ = stream.disconnect();
    drop(listener);
    Ok(())
}
