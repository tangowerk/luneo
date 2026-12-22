use luneo_beam_proto::*;

/// xorshift, so failures repeat.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 8) as usize
    }
    fn below(&mut self, n: usize) -> usize {
        self.next() % n
    }
    /// Bytes with runs and repeats, like desktop content; `noise` of 0 gives long runs.
    fn bytes(&mut self, len: usize, noise: usize) -> Vec<u8> {
        let mut v = Vec::with_capacity(len);
        while v.len() < len {
            let run = 1 + self.below(40usize.checked_div(noise).map_or(2000, |n| n + 1));
            let period = 1 + self.below(6);
            let unit: Vec<u8> = (0..period).map(|_| self.next() as u8).collect();
            v.extend(unit.iter().cycle().take(run));
        }
        v.truncate(len);
        v
    }
}

fn info(frame: u32, first_line: u16) -> BlockInfo {
    BlockInfo {
        session: 0x1234_5678,
        frame,
        first_line,
        lines: 16,
        format: PixelFormat::Rgb888,
        encoding: Encoding::Raw,
        odd_field: true,
        last_block: false,
        len: 0,
    }
}

fn packets(info: BlockInfo, data: &[u8]) -> Vec<Vec<u8>> {
    fragments(info, data)
        .map(|f| {
            let mut p = vec![0; MAX_PACKET];
            let n = f.write(&mut p).unwrap();
            p.truncate(n);
            p
        })
        .collect()
}

fn lines(p: &[u8]) -> Lines<'_> {
    match Packet::parse(p).unwrap() {
        Packet::Lines(l) => l,
        other => panic!("{other:?}"),
    }
}

#[test]
fn vsync_layout_and_round_trip() {
    let v = Vsync { session: 7, seq: 9, time_us: 0x0102_0304_0506_0708, period_ns: 16_683_333, shown_frame: 41, missing_lines: 3, mode: Mode::Hdmi720p50, ready_us: 5000, audio: Some(AudioReport { position: 77, missing: 2 }) };
    let mut p = [0xff; VSYNC_LEN];
    assert_eq!(v.write(&mut p), Ok(44));
    assert_eq!(p[..12], [b'L', b'B', 0, 2, 7, 0, 0, 0, 9, 0, 0, 0]);
    assert_eq!(p[12..20], [8, 7, 6, 5, 4, 3, 2, 1]);
    assert_eq!(Packet::parse(&p), Ok(Packet::Vsync(v)));
    assert_eq!(p[28..32], [3, 0, 2, 1]);
    assert_eq!(p[36..], [77, 0, 0, 0, 2, 0, 0, 0]);
    let silent = Vsync { audio: None, ..v };
    let mut q = [0xff; VSYNC_LEN];
    silent.write(&mut q).unwrap();
    assert_eq!(Packet::parse(&q), Ok(Packet::Vsync(silent)));
    assert_eq!(v.write(&mut [0; VSYNC_LEN - 1]), Err(Error::Size));
    p[30] = 99;
    assert_eq!(Packet::parse(&p), Err(Error::Field));
}

#[test]
fn set_mode_layout_and_round_trip() {
    for (number, mode) in Mode::ALL.into_iter().enumerate() {
        let mut p = [0xff; SET_MODE_LEN];
        assert_eq!(SetMode { session: 7, mode }.write(&mut p), Ok(9));
        assert_eq!(p, [b'L', b'B', 0, 3, 7, 0, 0, 0, number as u8]);
        assert_eq!(Packet::parse(&p), Ok(Packet::SetMode(SetMode { session: 7, mode })));
        assert_eq!(Packet::parse(&p[..8]), Err(Error::Size));
        p[8] = 99;
        assert_eq!(Packet::parse(&p), Err(Error::Field));
    }
}

#[test]
fn modes_run_at_their_exact_rate() {
    for mode in Mode::ALL {
        let t = mode.timing();
        let exact = 1_000_000_000 / t.hz as u64;
        // SCART as TV sets know it: 262 and 312 whole lines, 59.94 Hz interlaced.
        let tolerance = if mode.is_scart() { exact / 500 } else { 1 };
        assert!(t.period_ns().abs_diff(exact) <= tolerance, "{} {}", mode.name(), t.period_ns());
        assert!(t.h.is_sorted() && t.v.is_sorted());
        assert!(mode.width() * 3 * 16 <= MAX_BLOCK);
    }
    assert_eq!(Mode::Scart480i60.timing().period_ns(), 16_683_333);
    assert_eq!(Mode::Scart576i50.timing().period_ns(), 20_000_000);
    assert_eq!((Mode::Scart240p60.height(), Mode::Scart576i50.height()), (240, 576));
}

#[test]
fn blocks_survive_shuffling_and_duplicates() {
    let mut rng = Rng(1);
    let mut a = Assembler::<4, 40_000>::new();
    for round in 0..200u32 {
        let blocks: Vec<_> = (0..4u16)
            .map(|b| {
                let len = 1 + rng.below(40_000);
                (info(round, b * 16), rng.bytes(len, 3))
            })
            .collect();
        let mut all: Vec<_> = blocks.iter().flat_map(|(i, d)| packets(*i, d)).collect();
        for i in (1..all.len()).rev() {
            all.swap(i, rng.below(i + 1));
        }
        let mut done = 0;
        for p in &all {
            assert!(p.len() <= MAX_PACKET);
            if let Some(b) = a.push(&lines(p)) {
                let (i, d) = &blocks[b.info.first_line as usize / 16];
                assert_eq!(b.info, BlockInfo { len: d.len() as u32, ..*i });
                assert_eq!(b.data, d);
                done += 1;
            } else if done < 4 && rng.below(4) == 0 {
                assert_eq!(a.push(&lines(p)), None, "a duplicate completes nothing");
            }
        }
        assert_eq!(done, 4);
    }
    assert_eq!(a.dropped, 0);
}

#[test]
fn a_lost_packet_costs_only_its_block() {
    let mut a = Assembler::<2, 40_000>::new();
    let data = vec![5; 720 * 3 * 16];
    let mut done = vec![];
    for b in 0..10u16 {
        for (n, p) in packets(info(1, b * 16), &data).iter().enumerate() {
            if (b, n) != (3, 7) {
                done.extend(a.push(&lines(p)).map(|b| b.info.first_line / 16));
            }
        }
    }
    assert_eq!(done, [0, 1, 2, 4, 5, 6, 7, 8, 9]);
    // The incomplete block goes when both slots are needed.
    for l in [200, 216] {
        a.push(&lines(&packets(info(1, l), &data)[0]));
    }
    assert_eq!(a.dropped, 1);
}

#[test]
fn oversized_blocks_are_ignored() {
    let mut a = Assembler::<1, 1000>::new();
    assert_eq!(a.push(&lines(&packets(info(1, 0), &[0; 1001])[0])), None);
    assert!(a.push(&lines(&packets(info(1, 0), &[0; 1000])[0])).is_some());
}

#[test]
fn bad_packets_are_refused() {
    let good = packets(info(1, 0), &[1; 3000]);
    let with = |at: usize, v: u8| {
        let mut p = good[1].clone();
        p[at] = v;
        Packet::parse(&p).map(|_| ())
    };
    assert_eq!(Packet::parse(&[]), Err(Error::Size));
    assert_eq!(with(0, 0), Err(Error::Magic));
    assert_eq!(with(2, 9), Err(Error::Version(9)));
    assert_eq!(with(3, 77), Err(Error::Type(77)));
    assert_eq!(with(16, 2), Err(Error::Field));
    assert_eq!(with(17, 2), Err(Error::Field));
    assert_eq!(with(24, 1), Err(Error::Field), "offset between fragments");
    assert_eq!(with(27, 255), Err(Error::Field), "offset behind the block");
    assert_eq!(Packet::parse(&good[1][..100]), Err(Error::Size));
}

#[test]
fn random_input_never_panics() {
    let mut rng = Rng(2);
    let mut a = Assembler::<2, 5000>::new();
    let good = packets(info(1, 0), &rng.bytes(4000, 2));
    let mut out = vec![0; 3000];
    for _ in 0..200_000 {
        let mut p = good[rng.below(good.len())].clone();
        for _ in 0..1 + rng.below(3) {
            // Mostly the header, which decides everything.
            let range = if rng.below(4) == 0 { p.len() } else { LINES_HEADER };
            let at = rng.below(range);
            p[at] = rng.next() as u8;
        }
        p.truncate(rng.below(2 * p.len()).max(1));
        if let Ok(Packet::Lines(l)) = Packet::parse(&p) {
            a.push(&l);
        }
        let len = rng.below(60);
        let _ = lz4::decode(&rng.bytes(len, 9), &mut out);
    }
}

#[test]
fn lz4_decodes_what_the_sender_encodes() {
    let mut rng = Rng(3);
    for i in 0..3000 {
        let len = rng.below(1 << (4 + i % 13));
        let data = rng.bytes(len, i % 5);
        let packed = lz4_flex::block::compress(&data);
        let mut out = vec![0; len];
        assert_eq!(lz4::decode(&packed, &mut out), Ok(len));
        assert_eq!(out, data);
        if len > 0 {
            assert_eq!(lz4::decode(&packed, &mut out[..len - 1]), Err(lz4::Error::Overflow));
            let cut = rng.below(packed.len());
            assert_ne!(lz4::decode(&packed[..cut], &mut out), Ok(len));
        }
    }
}

#[test]
fn lz4_refuses_bad_offsets() {
    let mut out = [0; 64];
    assert_eq!(lz4::decode(&[], &mut out), Err(lz4::Error::Truncated));
    assert_eq!(lz4::decode(&[0x10, b'a', 0, 0, 0], &mut out), Err(lz4::Error::Offset));
    assert_eq!(lz4::decode(&[0x10, b'a', 2, 0, 0], &mut out), Err(lz4::Error::Offset));
}

#[test]
fn dithering_keeps_the_brightness() {
    for interlaced in [false, true] {
        for v in 0..=255u32 {
            // Two pixels of every line, as a 6 bit output shows them; lines of one field.
            let step = 1 + interlaced as usize;
            for field in 0..step {
                let mut sums = [0; 3];
                for y in [field, field + step] {
                    let mut line = [v * 0x01_0101; 2];
                    dither(&mut line, y, interlaced);
                    for p in line {
                        assert_eq!(p >> 24, 0);
                        for (c, sum) in sums.iter_mut().enumerate() {
                            *sum += (p >> (8 * c) & 0xFF) >> 2;
                        }
                    }
                }
                // Four samples in steps of 4: the sum is the 8 bit value again, white from 252 on.
                assert_eq!(sums, [v.min(252); 3], "{v}");
            }
        }
    }
    let mut odd = [0x00FF_0001; 721];
    dither(&mut odd, 0, false);
    assert!(odd.iter().all(|p| p >> 16 == 0xFF));
}

#[test]
fn audio_layout_and_round_trip() {
    let data = [1, 2, 3, 4, 5, 6, 7, 8];
    let a = Audio { session: 7, position: 0x0102_0304, lead: 960, data: &data };
    let mut p = [0xff; 24];
    assert_eq!(a.write(&mut p), Ok(24));
    assert_eq!(p[..16], [b'L', b'B', 0, 4, 7, 0, 0, 0, 4, 3, 2, 1, 0xC0, 3, 0, 0]);
    assert_eq!(Packet::parse(&p), Ok(Packet::Audio(a)));
    for len in [15, 16, 18, 23] {
        assert_eq!(Packet::parse(&p[..len]), Err(Error::Size), "{len}");
    }
    let mut largest = [0; MAX_PACKET];
    let len = Audio { data: &[0; MAX_AUDIO * 4], ..a }.write(&mut largest).unwrap();
    assert!(Packet::parse(&largest[..len]).is_ok() && len > MAX_PACKET - 4);
}

fn samples(from: u32, count: u32) -> Vec<u8> {
    (from..from + count).flat_map(|n| [(n % 1000 + 1) as i16; 2]).flat_map(i16::to_le_bytes).collect()
}

#[test]
fn audio_comes_out_in_order_after_the_lead() {
    // Also across the end of the positions.
    for start in [0u32, 5000, u32::MAX - 700] {
        let mut b = AudioBuffer::<4096>::new();
        assert_eq!((b.pop(), b.position()), ([0; 2], None));
        let part = |n: u32| (0..240).flat_map(|i| [(n * 240 + i) as i16 + 1; 2]).flat_map(i16::to_le_bytes).collect::<Vec<_>>();
        for n in [0, 2, 1, 1, 3, 4, 6, 5] {
            b.push(start.wrapping_add(n * 240), 480, &part(n));
        }
        for _ in 0..480 {
            assert_eq!(b.pop(), [0; 2]);
        }
        for i in 0..7 * 240 {
            assert_eq!(b.position(), Some(start.wrapping_add(i)));
            assert_eq!(b.pop(), [i as i16 + 1; 2]);
        }
        assert_eq!(b.missing(), 0);
    }
}

#[test]
fn lost_audio_fades_and_is_counted() {
    let mut b = AudioBuffer::<4096>::new();
    b.push(0, 0, &samples(0, 240));
    b.push(480, 0, &samples(480, 240));
    let out: Vec<i16> = (0..720).map(|_| b.pop()[0]).collect();
    assert_eq!((out[239], out[480]), (240, 481));
    assert!(out[240..480].windows(2).all(|w| w[1] <= w[0]) && out[479] < 32);
    assert_eq!(b.missing(), 240);
    // Late samples are gone, the end of the stream is no loss, and another one can start anywhere.
    b.push(300, 0, &samples(300, 100));
    for _ in 0..SAMPLE_RATE {
        b.pop();
    }
    assert_eq!((b.position(), b.missing(), b.pop()[0]), (None, 240, 0));
    b.push(9_000_000, 10, &samples(9_000_000, 240));
    assert_eq!(b.position(), Some(8_999_990));
    // The first packet was held up: the next ones show it.
    b.push(9_010_000, 10, &samples(9_010_000, 240));
    assert_eq!(b.position(), Some(9_009_990));
}

/// Strength of a frequency in a signal, amplitude.
fn strength(signal: &[f64], frequency: f64, rate: f64) -> f64 {
    let (mut re, mut im) = (0.0, 0.0);
    let n = signal.len() as f64;
    for (i, s) in signal.iter().enumerate() {
        // Hann window, as the signal doesn't end where it began.
        let w = 1.0 - (std::f64::consts::TAU * i as f64 / n).cos();
        let phase = std::f64::consts::TAU * frequency * i as f64 / rate;
        re += s * w * phase.cos();
        im += s * w * phase.sin();
    }
    2.0 * re.hypot(im) / n
}

#[test]
fn modulated_audio_is_clean() {
    let rate = (SAMPLE_RATE as usize * OVERSAMPLING) as f64;
    assert_eq!(PWM_CLOCK, 150_000_000);
    for (amplitude, tone, wanted_db) in [(32767.0, 1000.0, 70.0), (32767.0, 10_000.0, 68.0), (327.0, 1000.0, 30.0)] {
        let mut m = Modulator::default();
        let mut left = vec![];
        for i in 0..4800 {
            let s = (amplitude * (std::f64::consts::TAU * tone * i as f64 / SAMPLE_RATE as f64).sin()) as i16;
            for [l, r] in m.push([s, 0]) {
                assert!(l <= PWM_RANGE && (308..=317).contains(&r));
                left.push(l as f64 - PWM_RANGE as f64 / 2.0);
            }
        }
        let left = &left[4320..];
        let signal = strength(left, tone, rate);
        assert!((signal / (280.0 * amplitude / 32768.0) - 1.0).abs() < 0.05, "{tone} Hz: {signal}");
        // All else up to 20 kHz, in steps of the resolution. The window spreads noise over 1.5 steps.
        let step = rate / left.len() as f64;
        let noise = (2..(20_000.0 / step) as usize)
            .map(|n| n as f64 * step)
            .filter(|f| (f - tone).abs() > 3.0 * step)
            .map(|f| strength(left, f, rate).powi(2) / 1.5)
            .sum::<f64>()
            .sqrt();
        let db = 20.0 * (signal / noise).log10();
        println!("{tone} Hz at {amplitude}: {db:.1} dB over noise and distortion");
        assert!(db > wanted_db, "{db}");
    }
}

#[test]
fn full_scale_square_waves_stay_stable() {
    let mut m = Modulator::default();
    for i in 0..48_000 {
        m.push(if i / 24 % 2 == 0 { [i16::MAX, i16::MIN] } else { [i16::MIN, i16::MAX] });
    }
    for _ in 0..100 {
        m.push([0; 2]);
    }
    let quiet: Vec<_> = (0..100).flat_map(|_| m.push([0; 2])).collect();
    let mean = quiet.iter().map(|q| q[0] as f64).sum::<f64>() / quiet.len() as f64;
    assert!((mean - 312.5).abs() < 0.05 && quiet.iter().all(|q| (308..=317).contains(&q[0])), "{mean}");
}
