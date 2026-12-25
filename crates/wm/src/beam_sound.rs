//! Sound of a luneo-beam receiver (beam.rs): a PipeWire output named after it while it answers. What programs play there goes
//! to the TV set.
//!
//! - The output is a `pw-cat` that records and calls itself a sink: no PipeWire library in luneo-wm. It is never chosen as the
//!   default output on its own.
//! - The receiver plays in the clock of its picture, PipeWire in the computer's. They drift apart by some samples per second:
//!   the sound is resampled by that little, so that what waits here stays the same.
//! - The receiver reports the sample it plays; the next ones are sent `LEAD` before their turn.

use std::collections::VecDeque;
use std::f64::consts::PI;
use std::io::Read;
use std::net::UdpSocket;
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use luneo_beam_proto::{Audio, MAX_PACKET, SAMPLE_RATE};

use crate::beam::Link;

/// Samples per packet, 2 ms.
const PART: usize = 96;
/// Samples sent ahead of the receiver, 12 ms: 10 are enough on a quiet network.
const LEAD: u32 = 576;
/// What PipeWire hands over at once.
const QUANTUM: usize = 128;
/// Samples that wait here on average.
const FILL: f64 = 256.0;
/// Nothing played for this long: the stream is over.
const QUIET: Duration = Duration::from_millis(60);

/// Runs until the receiver is given up.
pub fn run(socket: &UdpSocket, session: u32, name: &str, link: &Link) {
    let _precedence = crate::priority::realtime();
    let mut told = false;
    while !link.stop.load(Ordering::Relaxed) {
        if !link.up.load(Ordering::Relaxed) {
            // No receiver: look again twice a second (the sound starts that much after the picture).
            std::thread::sleep(Duration::from_millis(500));
            continue;
        }
        match sink(name) {
            Ok((mut child, out)) => {
                pass_on(socket, session, link, out);
                let _ = child.kill();
                let _ = child.wait();
            }
            Err(e) if !told => {
                eprintln!("luneo-wm: beam {name}: no sound: pw-cat: {e}");
                told = true;
            }
            Err(_) => {}
        }
        // It ended by itself (PipeWire restarted): again, but not in a hurry.
        for _ in 0..20 {
            if link.stop.load(Ordering::Relaxed) || !link.up.load(Ordering::Relaxed) {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

fn sink(name: &str) -> std::io::Result<(Child, ChildStdout)> {
    let props = format!(
        "{{ media.class=Audio/Sink node.name=\"luneo-beam-{name}\" node.description=\"{name} (TV)\" node.virtual=true \
         priority.session=0 priority.driver=0 }}"
    );
    // Without stdbuf it collects 1024 samples, 21 ms, before it hands them over.
    let mut c = Command::new("stdbuf");
    c.args(["-o0", "pw-cat", "--record", "--raw", "--format", "s16", "--channels", "2", "--target", "0"])
        .args(["--rate", &SAMPLE_RATE.to_string(), "--latency", &QUANTUM.to_string(), "-P", &props, "-"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    crate::state::unblock_signals(&mut c);
    // SAFETY: only an async-signal-safe call between fork and exec.
    unsafe {
        c.pre_exec(|| {
            // Never outlives luneo-wm.
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
            Ok(())
        })
    };
    let mut child = c.spawn()?;
    let out = child.stdout.take().expect("piped");
    Ok((child, out))
}

/// From the sink to the receiver, until one of them is gone.
fn pass_on(socket: &UdpSocket, session: u32, link: &Link, mut out: ChildStdout) {
    let mut line = Line::new();
    let mut bytes = vec![0; 16384];
    let mut odd = 0;
    let mut last_in = Instant::now();
    let mut stream: Option<Stream> = None;
    let mut packet = [0; MAX_PACKET];
    while !link.stop.load(Ordering::Relaxed) && link.up.load(Ordering::Relaxed) {
        let mut fd = libc::pollfd { fd: out.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: one valid pollfd that lives through the call.
        let hit = unsafe { libc::poll(&mut fd, 1, if stream.is_some() { 1 } else { 50 }) };
        if hit > 0 {
            match out.read(&mut bytes[odd..]) {
                Ok(0) | Err(_) => return,
                Ok(n) => {
                    let n = odd + n;
                    let (samples, rest) = bytes[..n].as_chunks::<4>();
                    line.input.extend(samples.iter().map(|s| [i16::from_le_bytes([s[0], s[1]]), i16::from_le_bytes([s[2], s[3]])]));
                    odd = rest.len();
                    bytes.copy_within(n - odd..n, 0);
                    last_in = Instant::now();
                }
            }
        }
        if last_in.elapsed() > QUIET {
            stream = None;
            line.clear();
            continue;
        }
        let s = match &mut stream {
            Some(s) => s,
            None if line.input.len() as f64 >= FILL + QUANTUM as f64 / 2.0 => stream.insert(Stream { start: Instant::now(), sent: 0 }),
            None => continue,
        };
        // By the receiver's clock once it reports, until then by ours.
        let (position, since, ahead) = match *link.played.lock().unwrap() {
            Some((position, at)) if at > s.start => (position, at, LEAD),
            _ => (0, s.start, 0),
        };
        let wanted = position.wrapping_add((since.elapsed().as_secs_f64() * SAMPLE_RATE as f64) as u32).wrapping_add(ahead);
        // Too late for the receiver anyway: go on where it is.
        if wanted.wrapping_sub(s.sent) as i32 > (LEAD + 4 * PART as u32) as i32 {
            s.sent = wanted.wrapping_sub(PART as u32);
        }
        while wanted.wrapping_sub(s.sent) as i32 >= PART as i32 {
            let Some(data) = line.take() else { break };
            if let Ok(n) = (Audio { session, position: s.sent, lead: LEAD as u16, data: &data }).write(&mut packet) {
                let _ = socket.send(&packet[..n]);
            }
            s.sent = s.sent.wrapping_add(PART as u32);
        }
    }
}

struct Stream {
    start: Instant,
    /// Position of the next packet.
    sent: u32,
}

const TAPS: usize = 16;
const PHASES: usize = 64;

/// Samples that wait, resampled so that about `FILL` of them stay.
struct Line {
    input: VecDeque<[i16; 2]>,
    /// Between the first two samples in the middle of the filter.
    at: f64,
    /// Smoothed length of `input`.
    fill: f64,
    filter: Vec<[f32; TAPS]>,
}

impl Line {
    fn new() -> Line {
        // A windowed sinc for every phase, and one more to interpolate to.
        let filter = (0..=PHASES)
            .map(|p| {
                let mut row = [0f32; TAPS];
                for (i, w) in row.iter_mut().enumerate() {
                    let x = i as f64 - (TAPS / 2 - 1) as f64 - p as f64 / PHASES as f64;
                    let sinc = if x == 0.0 { 1.0 } else { (PI * x).sin() / (PI * x) };
                    let window = (PI * x / TAPS as f64).cos().max(0.0).powi(2);
                    *w = (sinc * window) as f32;
                }
                let sum: f32 = row.iter().sum();
                row.map(|w| w / sum)
            })
            .collect();
        Line { input: VecDeque::new(), at: 0.0, fill: FILL, filter }
    }

    fn clear(&mut self) {
        self.input.clear();
        (self.at, self.fill) = (0.0, FILL);
    }

    /// Input samples per output sample.
    fn ratio(&self) -> f64 {
        1.0 + ((self.fill - FILL) * 2e-5).clamp(-0.005, 0.005)
    }

    /// The next packet's data; None: not enough there.
    fn take(&mut self) -> Option<[u8; PART * 4]> {
        if self.input.len() < PART + TAPS + 2 {
            return None;
        }
        self.fill += (self.input.len() as f64 - self.fill) / 100.0;
        let ratio = self.ratio();
        let (input, _) = { self.input.make_contiguous(); self.input.as_slices() };
        let mut out = [0; PART * 4];
        let mut at = self.at;
        for o in out.as_chunks_mut::<4>().0 {
            let (first, phase) = (at as usize, at.fract() * PHASES as f64);
            let (row, part) = (phase as usize, phase.fract() as f32);
            let mut sum = [0f32; 2];
            for (i, s) in input[first..first + TAPS].iter().enumerate() {
                let w = self.filter[row][i] + (self.filter[row + 1][i] - self.filter[row][i]) * part;
                sum[0] += s[0] as f32 * w;
                sum[1] += s[1] as f32 * w;
            }
            let [l, r] = sum.map(|s| (s.round() as i16).to_le_bytes());
            *o = [l[0], l[1], r[0], r[1]];
            at += ratio;
        }
        self.input.drain(..at as usize);
        self.at = at.fract();
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Plays a tone at a computer whose clock runs `ppm` faster than the receiver's. Returns the output's left channel and the
    /// samples waiting at the end.
    fn play(hz: f64, ppm: f64, seconds: usize) -> (Vec<f64>, usize) {
        let mut line = Line::new();
        let (mut made, mut out, mut lacking) = (0usize, Vec::new(), 0);
        for packet in 0..seconds * SAMPLE_RATE as usize / PART {
            let due = (packet * PART) as f64 * (1.0 + ppm * 1e-6) + FILL + QUANTUM as f64 / 2.0;
            while made + QUANTUM <= due as usize + QUANTUM / 2 {
                line.input.extend((made..made + QUANTUM).map(|i| {
                    let s = ((i as f64 * hz / SAMPLE_RATE as f64 * 2.0 * PI).sin() * 16000.0).round() as i16;
                    [s, -s]
                }));
                made += QUANTUM;
            }
            match line.take() {
                Some(d) => out.extend(d.as_chunks::<4>().0.iter().map(|s| i16::from_le_bytes([s[0], s[1]]) as f64)),
                None => lacking += 1,
            }
        }
        assert!(lacking < 3, "{lacking} packets without samples");
        (out, line.input.len())
    }

    #[test]
    fn follows_the_receivers_clock() {
        for ppm in [-300.0, -30.0, 0.0, 30.0, 300.0] {
            let (_, left) = play(1000.0, ppm, 20);
            assert!((150..=420).contains(&left), "{ppm} ppm: {left} samples wait");
        }
    }

    #[test]
    fn keeps_the_sound_clean() {
        for (hz, want) in [(1000.0, 70.0), (10_000.0, 50.0)] {
            let (out, _) = play(hz, 50.0, 12);
            // The best sine of the shifted frequency in the last quarter second; the rest is noise.
            let part = &out[out.len() - 12_000..];
            let mut best = f64::MIN;
            for step in -40..=40 {
                let f = hz * (1.0 + 50e-6 + step as f64 * 2e-6);
                // Least squares fit of a sine and a cosine.
                let (mut s, mut c, mut ss, mut cc, mut sc) = (0.0, 0.0, 0.0, 0.0, 0.0);
                for (i, x) in part.iter().enumerate() {
                    let (a, b) = (i as f64 * f / SAMPLE_RATE as f64 * 2.0 * PI).sin_cos();
                    (s, c, ss, cc, sc) = (s + x * a, c + x * b, ss + a * a, cc + b * b, sc + a * b);
                }
                let signal = (s * s * cc - 2.0 * s * c * sc + c * c * ss) / (ss * cc - sc * sc);
                let total: f64 = part.iter().map(|x| x * x).sum();
                best = best.max(10.0 * (signal / (total - signal).max(1e-9)).log10());
            }
            println!("{hz} Hz: {best:.1} dB");
            assert!(best > want, "{hz} Hz: {best}");
        }
    }
}
