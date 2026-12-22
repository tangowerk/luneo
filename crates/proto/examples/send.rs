//! Sends a test picture to a receiver: a moving pattern, or a binary PPM file.
//!
//! cargo run --release --example send -- ADDRESS[:PORT] [--ppm FILE] [--size 720x480] [--fps 60] [--seconds 10]
//!     [--mode 720p60] [--rgb565] [--raw] [--lines 16] [--mbit 0] [--lock]
//!     [--shift X,Y] [--late] [--tone] [--audio FILE] [--lead 30]
//!
//! --mbit spreads the packets of a frame at that rate; 0 sends them at once.
//! --mode switches the display first and sets the size and the rate: 480p60, 576p50, 720p50, 720p60,
//! and over SCART 240p60, 288p50, 480i60, 576i50, with the pixels of consoles 240p60-256, 240p60-320, 240p60-384, 288p50-256, 288p50-320.
//! --shift moves the picture on the TV, in 1/720 of its width and in lines of a field.
//! --tone plays 1000 Hz on the left and 440 Hz on the right, --audio a file of raw samples, over and over
//! (ffmpeg -i MUSIC -f s16le -ar 48000 -ac 2 FILE); --lead is its delay in ms.
//! --lock draws and sends each frame when the receiver reports a vsync, and measures when it gets on the screen.
//! --late does so as late as the reserve allows.

use luneo_beam_proto::{Audio, AudioReport, BlockInfo, Encoding, MAX_BLOCK, MAX_PACKET, Mode, PORT, Packet, Pacer, PixelFormat, RESERVE_US, SAMPLE_RATE, SetMode, Vsync, fragments};
use std::net::UdpSocket;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn main() -> Result<()> {
    let (mut address, mut ppm) = (None, None);
    let (mut width, mut height) = (720, 480);
    let (mut fps, mut seconds, mut lines) = (60.0, 10.0, 16);
    let mut mbit = 0.0f64;
    let (mut format, mut raw) = (PixelFormat::Rgb888, false);
    let (mut lock, mut late_start) = (false, false);
    let (mut mode, mut shift) = (None, None);
    let (mut music, mut lead): (Option<Vec<u8>>, f64) = (None, 30.0);
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = || args.next().ok_or(format!("{arg} needs a value"));
        match arg.as_str() {
            "--ppm" => ppm = Some(value()?),
            "--size" => {
                let size = value()?;
                let (w, h) = size.split_once('x').ok_or("--size needs WIDTHxHEIGHT")?;
                (width, height) = (w.parse()?, h.parse()?);
            }
            "--mode" => {
                let name = value()?;
                let m = Mode::from_name(&name).ok_or("unknown mode")?;
                (width, height, fps) = (m.width(), m.height(), 1e9 / m.period_ns() as f64);
                mode = Some(m);
            }
            "--fps" => fps = value()?.parse()?,
            "--seconds" => seconds = value()?.parse()?,
            "--lines" => lines = value()?.parse()?,
            "--mbit" => mbit = value()?.parse()?,
            "--rgb565" => format = PixelFormat::Rgb565,
            "--raw" => raw = true,
            "--tone" => music = Some(tone()),
            "--audio" => music = Some(std::fs::read(value()?)?),
            "--lead" => lead = value()?.parse()?,
            "--lock" => lock = true,
            "--late" => (lock, late_start) = (true, true),
            "--shift" => {
                let by = value()?;
                let (x, y) = by.split_once(',').ok_or("--shift needs X,Y")?;
                shift = Some((x.parse()?, y.parse()?));
            }
            _ if address.is_none() && !arg.starts_with('-') => address = Some(arg),
            _ => return Err(format!("unknown argument {arg}").into()),
        }
    }
    if let (Some((x, y)), Some(m)) = (shift, &mut mode) {
        let Mode::Scart(s) = m else { return Err("only SCART pictures can move".into()) };
        *s = s.shifted(x, y).ok_or("no room to move the picture that far")?;
    }
    let address = address.ok_or("needs the receiver's address")?;
    let address = if address.contains(':') { address } else { format!("{address}:{PORT}") };
    let still = match ppm {
        Some(path) => {
            let (w, h, pixels) = read_ppm(&std::fs::read(path)?)?;
            (width, height) = (w, h);
            Some(pixels)
        }
        None => None,
    };
    if lines == 0 || lines * width * format.bytes() > MAX_BLOCK || height > u16::MAX as usize {
        return Err("block or picture too large".into());
    }

    let socket = UdpSocket::bind("0.0.0.0:0")?;
    socket.connect(address)?;
    let session = std::process::id();
    if let Some(mode) = mode {
        switch(&socket, session, mode)?;
    }
    let period = Duration::from_secs_f64(1.0 / fps);
    let count = ((seconds * fps) as u32).max(1);
    let (mut bytes, mut late, mut packets) = (0u64, 0, 0u64);
    let mut clock = Clock { began: Some(Instant::now()), ..Clock::default() };
    if let Some(music) = music {
        // Of its own socket: the system then lets the sound in between the packets of a frame.
        let sound = UdpSocket::bind("0.0.0.0:0")?;
        sound.connect(socket.peer_addr()?)?;
        let played = clock.played.clone();
        std::thread::spawn(move || play(&sound, session, &music, (lead * SAMPLE_RATE as f64 / 1000.0) as u16, &played));
    }
    let start = Instant::now();
    let mut packet = [0; MAX_PACKET];
    for frame in 0..count {
        let due = start + period * frame;
        if late_start {
            clock.wait_late(&socket, session)?;
        } else if lock {
            clock.wait(&socket, session, frame)?;
        } else {
            match due.checked_duration_since(Instant::now()) {
                Some(wait) => std::thread::sleep(wait),
                None => late += (Instant::now() - due > period) as u32,
            }
        }
        let began = Instant::now();
        let mut frame_bytes = 0;
        let moving;
        let picture = match &still {
            Some(pixels) => pixels,
            None => {
                moving = pattern(width, height, frame as usize);
                &moving
            }
        };
        let drawn = Instant::now();
        let encoded = match format {
            PixelFormat::Rgb888 => picture.clone(),
            PixelFormat::Rgb565 => picture
                .as_chunks::<3>()
                .0
                .iter()
                .flat_map(|p| ((p[0] as u16 >> 3) << 11 | (p[1] as u16 >> 2) << 5 | p[2] as u16 >> 3).to_le_bytes())
                .collect(),
        };
        for (i, block) in encoded.chunks(lines * width * format.bytes()).enumerate() {
            let small = if raw { None } else { Some(lz4_flex::block::compress(block)).filter(|c| c.len() < block.len()) };
            let first_line = i * lines;
            let info = BlockInfo {
                session,
                frame,
                first_line: first_line as u16,
                lines: lines.min(height - first_line) as u16,
                format,
                encoding: if small.is_some() { Encoding::Lz4 } else { Encoding::Raw },
                odd_field: false,
                last_block: first_line + lines >= height,
                len: 0,
            };
            for fragment in fragments(info, small.as_deref().unwrap_or(block)) {
                let len = fragment.write(&mut packet).map_err(|e| format!("{e:?}"))?;
                socket.send(&packet[..len])?;
                bytes += len as u64;
                frame_bytes += len;
                if mbit > 0.0 {
                    let due = began + Duration::from_secs_f64(frame_bytes as f64 * 8e-6 / mbit);
                    let ahead = due.saturating_duration_since(Instant::now());
                    if ahead > Duration::from_micros(500) {
                        std::thread::sleep(ahead);
                    }
                }
                packets += 1;
            }
        }
        clock.drawing.push((drawn - began).as_micros() as u32);
        clock.sending.push(drawn.elapsed().as_micros() as u32);
    }
    let took = start.elapsed().as_secs_f64();
    println!("{count} frames, {packets} packets, {:.1} Mbit/s, {late} frames late", bytes as f64 * 8e-6 / took);
    if late_start {
        println!("frames begin {} us after the vsync", clock.pacer.0.delay_us());
    }
    if lock {
        clock.print();
    }
    Ok(())
}

fn switch(socket: &UdpSocket, session: u32, mode: Mode) -> Result<()> {
    let mut packet = [0; MAX_PACKET];
    let len = SetMode { session, mode }.write(&mut packet).map_err(|e| format!("{e:?}"))?;
    let start = Instant::now();
    socket.set_read_timeout(Some(Duration::from_millis(100)))?;
    while start.elapsed() < Duration::from_secs(5) {
        socket.send(&packet[..len])?;
        if receive(socket, session).is_some_and(|v| v.mode == mode) {
            println!("{} after {} ms", mode, start.elapsed().as_millis());
            return Ok(());
        }
    }
    Err(format!("the receiver did not switch to {mode}").into())
}

/// Follows the receiver's vsync reports.
#[derive(Default)]
struct Clock {
    began: Option<Instant>,
    pacer: Pacing,
    last: Option<Vsync>,
    played: Played,
    audio: Option<AudioReport>,
    audio_missing: u32,
    /// Per frame: the vsync that started it.
    started: Vec<Option<u32>>,
    /// How many frames were on the screen after 0, 1, 2 ... vsyncs.
    delays: [u32; 8],
    lost_reports: u32,
    repeated: u32,
    torn: u32,
    timeouts: u32,
    /// Interlaced: reports whose field doesn't follow from the one before.
    wrong_fields: u32,
    ready: Vec<u32>,
    drawing: Vec<u32>,
    /// Encoding and handing over to the system, which waits when the network is busy.
    sending: Vec<u32>,
}

impl Clock {
    /// Returns when the next frame has to begin.
    fn wait_late(&mut self, socket: &UdpSocket, session: u32) -> Result<()> {
        let now = |c: &Self| c.began.map_or(0, |b| b.elapsed().as_micros() as u64);
        socket.set_nonblocking(true)?;
        let mut start = None;
        let end = now(self) + 100_000;
        loop {
            while let Some(v) = receive(socket, session) {
                self.pacer.0.report(&v, now(self));
                self.take(v);
            }
            let time = now(self);
            start = start.or_else(|| self.pacer.0.next(time));
            match start {
                Some(s) if s.at_us <= time => break,
                Some(s) => std::thread::sleep(Duration::from_micros((s.at_us - time).min(200))),
                None if time > end => {
                    // Reports only go to who sends.
                    self.timeouts += self.last.is_some() as u32;
                    break;
                }
                None => std::thread::sleep(Duration::from_micros(200)),
            }
        }
        socket.set_nonblocking(false)?;
        if let Some(s) = start {
            self.pacer.0.sent(s.seq, 0);
        }
        self.started.push(start.map(|s| s.seq));
        Ok(())
    }

    /// Returns at the next vsync, or after 100 ms without a report (as before the first frame).
    fn wait(&mut self, socket: &UdpSocket, session: u32, frame: u32) -> Result<()> {
        let mut seq = None;
        if frame > 0 {
            // Reports that came while the last frame was sent are late already: only the newest counts.
            socket.set_nonblocking(true)?;
            while let Some(v) = receive(socket, session) {
                self.take(v);
            }
            socket.set_nonblocking(false)?;
            socket.set_read_timeout(Some(Duration::from_millis(100)))?;
            match receive(socket, session) {
                Some(v) => {
                    self.take(v);
                    seq = Some(v.seq);
                }
                None => self.timeouts += 1,
            }
        }
        self.started.push(seq);
        Ok(())
    }

    fn take(&mut self, v: Vsync) {
        if let Some(last) = self.last {
            self.lost_reports += v.seq.wrapping_sub(last.seq).saturating_sub(1);
            let changed = v.lower_field != last.lower_field;
            self.wrong_fields += (v.mode.timing().interlaced && changed == v.seq.wrapping_sub(last.seq).is_multiple_of(2)) as u32;
            if v.ready_us == 0 {
                self.repeated += 1;
            }
        }
        if v.ready_us > 0 {
            self.ready.push(v.ready_us);
            self.torn += (v.missing_lines > 0) as u32;
            if let Some(Some(started)) = self.started.get(v.shown_frame as usize) {
                self.delays[(v.seq.wrapping_sub(*started) as usize).min(7)] += 1;
            }
        }
        if let Some(audio) = v.audio {
            if let Some(last) = self.audio {
                self.audio_missing += audio.missing.wrapping_sub(last.missing);
            }
            self.audio = Some(audio);
            *self.played.lock().unwrap() = Some((audio.position, Instant::now()));
        }
        self.last = Some(v);
    }

    fn print(&mut self) {
        for (name, times) in [("drawing", &mut self.drawing), ("sending", &mut self.sending)] {
            times.sort_unstable();
            let at = |part: usize| times[(times.len() - 1) * part / 100];
            println!("{name}: median {} us, 99 % {} us, most {} us", at(50), at(99), at(100));
        }
        if let Some(audio) = self.audio {
            println!("audio: at sample {}, {} missing", audio.position, self.audio_missing);
        }
        self.ready.sort_unstable();
        let at = |part: usize| self.ready.get(self.ready.len() * part / 100).copied().unwrap_or(0);
        if self.last.is_some_and(|v| v.mode.timing().interlaced) {
            println!("fields out of order: {}", self.wrong_fields);
        }
        println!("frames on the screen after 0, 1, 2 ... vsyncs: {:?}", self.delays);
        println!("ready before the vsync: least {} us, 1 % {} us, median {} us", at(0), at(1), at(50));
        println!(
            "vsyncs without a new frame {}, reports lost {}, timeouts {}, frames with missing lines {}, period {} ns",
            self.repeated, self.lost_reports, self.timeouts, self.torn, self.last.map_or(0, |v| v.period_ns)
        );
    }
}

fn receive(socket: &UdpSocket, session: u32) -> Option<Vsync> {
    let mut packet = [0; MAX_PACKET];
    let len = socket.recv(&mut packet).ok()?;
    match Packet::parse(&packet[..len]) {
        Ok(Packet::Vsync(v)) if v.session == session => Some(v),
        _ => None,
    }
}

struct Pacing(Pacer);

impl Default for Pacing {
    fn default() -> Self {
        Self(Pacer::new(RESERVE_US))
    }
}

/// Sample that came out of the receiver, and when.
type Played = Arc<Mutex<Option<(u32, Instant)>>>;

/// Sends the samples 2 ms at a time, always `lead` before the receiver needs them.
fn play(socket: &UdpSocket, session: u32, music: &[u8], lead: u16, played: &Played) {
    const PART: usize = 96;
    let samples = music.len() / 4;
    let start = Instant::now();
    let (mut sent, mut packet) = (0u32, [0; MAX_PACKET]);
    if samples == 0 {
        return;
    }
    loop {
        // By the receiver's clock once it reports, until then by ours.
        let (position, since, ahead) = match *played.lock().unwrap() {
            Some((position, at)) => (position, at, lead as u32),
            None => (0, start, 0),
        };
        let since = (since.elapsed().as_secs_f64() * SAMPLE_RATE as f64) as u32;
        let wanted = position.wrapping_add(since).wrapping_add(ahead);
        while (wanted.wrapping_sub(sent) as i32) >= PART as i32 {
            let data: Vec<u8> = (0..PART).flat_map(|i| &music[(sent as usize + i) % samples * 4..][..4]).copied().collect();
            let len = Audio { session, position: sent, lead, data: &data }.write(&mut packet).expect("it fits");
            // A receiver that is gone is the picture's problem.
            let _ = socket.send(&packet[..len]);
            sent = sent.wrapping_add(PART as u32);
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// One second, which fits a whole number of both waves.
fn tone() -> Vec<u8> {
    let wave = |hz: f64, i: u32| ((i as f64 * hz / SAMPLE_RATE as f64 * std::f64::consts::TAU).sin() * 8000.0) as i16;
    (0..SAMPLE_RATE).flat_map(|i| [wave(1000.0, i), wave(440.0, i)]).flat_map(i16::to_le_bytes).collect()
}

/// A gradient with a bright bar that moves 4 pixels per frame.
fn pattern(width: usize, height: usize, frame: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(width * height * 3);
    for y in 0..height {
        for x in 0..width {
            let bar = (x + width - frame * 4 % width) % width < 16;
            out.extend(if bar { [255; 3] } else { [(x * 255 / width) as u8, (y * 255 / height) as u8, 96] });
        }
    }
    out
}

fn read_ppm(file: &[u8]) -> Result<(usize, usize, Vec<u8>)> {
    let mut parts = file.splitn(4, |b| b.is_ascii_whitespace());
    let mut next = || parts.next().ok_or("not a P6 file");
    if next()? != b"P6" {
        return Err("not a P6 file".into());
    }
    let (w, h) = (std::str::from_utf8(next()?)?.parse()?, std::str::from_utf8(next()?)?.parse()?);
    let pixels = next()?.strip_prefix(b"255\n").ok_or("only 8 bit files without comments")?;
    if pixels.len() != w * h * 3 {
        return Err("wrong length".into());
    }
    Ok((w, h, pixels.to_vec()))
}
