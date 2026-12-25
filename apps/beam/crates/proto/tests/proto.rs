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
    let v = Vsync { session: 7, seq: 9, time_us: 0x0102_0304_0506_0708, period_ns: 16_683_333, shown_frame: 41, missing_lines: 3, mode: Mode::Hdmi720p50, lower_field: true, ready_us: 5000, audio: Some(AudioReport { position: 77, missing: 2 }) };
    let mut p = [0xff; VSYNC_LEN];
    assert_eq!(v.write(&mut p), Ok(64));
    assert_eq!(p[..12], [b'L', b'B', 0, 2, 7, 0, 0, 0, 9, 0, 0, 0]);
    assert_eq!(p[12..20], [8, 7, 6, 5, 4, 3, 2, 1]);
    assert_eq!(Packet::parse(&p), Ok(Packet::Vsync(v)));
    assert_eq!(p[28..32], [3, 0, 3, 0]);
    assert_eq!(p[44..], [2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    assert_eq!(p[36..44], [77, 0, 0, 0, 2, 0, 0, 0]);
    let silent = Vsync { audio: None, ..v };
    let mut q = [0xff; VSYNC_LEN];
    silent.write(&mut q).unwrap();
    assert_eq!(Packet::parse(&q), Ok(Packet::Vsync(silent)));
    assert_eq!(v.write(&mut [0; VSYNC_LEN - 1]), Err(Error::Size));
    p[44] = 99;
    assert_eq!(Packet::parse(&p), Err(Error::Field));
    // The pacer divides by the period: a report without one is refused.
    let mut z = [0; VSYNC_LEN];
    Vsync { period_ns: 0, ..v }.write(&mut z).unwrap();
    assert_eq!(Packet::parse(&z), Err(Error::Field));
}

fn scart(name: &str) -> Scart {
    match Mode::from_name(name) {
        Some(Mode::Scart(s)) => s,
        other => panic!("{other:?}"),
    }
}

#[test]
fn set_mode_layout_and_round_trip() {
    for (name, mode) in Mode::PRESETS {
        let mut p = [0xff; SET_MODE_LEN];
        assert_eq!(SetMode { session: 7, mode }.write(&mut p), Ok(28));
        assert_eq!(p[..8], [b'L', b'B', 0, 3, 7, 0, 0, 0]);
        assert_eq!(Packet::parse(&p), Ok(Packet::SetMode(SetMode { session: 7, mode })));
        assert_eq!(Packet::parse(&p[..27]), Err(Error::Size));
        assert_eq!((mode.name(), Mode::from_name(name)), (Some(name), Some(mode)));
        p[8] = 99;
        assert_eq!(Packet::parse(&p), Err(Error::Field));
    }
    let mut p = [0; SET_MODE_LEN];
    SetMode { session: 7, mode: Mode::SCART_576I50 }.write(&mut p).unwrap();
    assert_eq!(p[8..], [4, 4, 1, 0, 0xD0, 2, 0xDC, 2, 0x1B, 3, 0x60, 3, 0x20, 1, 0x22, 1, 0x25, 1, 0x38, 1]);
}

#[test]
fn modes_run_at_their_rate() {
    let mhz = |name| 1_000_000_000_000 / Mode::from_name(name).unwrap().period_ns();
    for (name, want) in [
        ("480p60", 60_000), ("576p50", 50_000), ("720p50", 50_000), ("720p60", 60_000), ("240p60", 60_054), ("288p50", 50_080),
        ("480i60", 59_940), ("576i50", 50_000), ("240p60-256", 60_089), ("288p50-256", 50_022), ("240p60-320", 59_914),
        ("288p50-320", 50_080), ("240p60-384", 60_089),
    ] {
        assert_eq!(mhz(name), want, "{name}");
    }
    for (name, mode) in Mode::PRESETS {
        assert!(mode.timing().h.is_sorted() && mode.timing().v.is_sorted() && mode.width() * 3 * 16 <= MAX_BLOCK, "{name}");
        assert!(!matches!(mode, Mode::Scart(s) if !s.is_safe()), "{name}");
    }
    assert_eq!((scart("240p60").v[0], Mode::SCART_576I50.height()), (240, 576));
    let custom = Mode::Scart(Scart { v: [224, 236, 239, 262], ..scart("240p60-256") });
    assert_eq!((custom.name(), custom.to_string().as_str()), (None, "256x224p at 60.089 Hz"));
}

#[test]
fn refuses_signals_that_could_harm_a_tv() {
    let good = scart("240p60-320");
    let bad = [
        Scart { divider: 4, ..good },                          // 31 kHz
        Scart { divider: 0, ..good },
        Scart { h: [320, 350, 382, 500], ..good },             // 13.5 kHz
        Scart { v: [240, 244, 247, 350], ..good },             // 45 Hz
        Scart { h: [320, 350, 351, 430], ..good },             // no sync to speak of
        Scart { h: [320, 350, 350, 430], ..good },
        Scart { h: [320, 382, 350, 430], ..good },
        Scart { h: [420, 422, 428, 430], ..good },             // no blanking
        Scart { v: [240, 244, 262, 262], ..good },
        Scart { v: [255, 256, 259, 262], ..good },
        Scart { h: [0; 4], v: [0; 4], ..good },
        Scart { h: [u16::MAX; 4], v: [u16::MAX; 4], divider: 255, ..good },
    ];
    for (i, s) in bad.into_iter().enumerate() {
        let mut p = [0; SET_MODE_LEN];
        SetMode { session: 1, mode: Mode::Scart(s) }.write(&mut p).unwrap();
        assert_eq!(Packet::parse(&p), Err(Error::Field), "{i} {s:?}");
    }
}

#[test]
fn the_picture_moves_within_its_raster() {
    for name in ["240p60", "576i50", "240p60-256", "288p50-320"] {
        let s = scart(name);
        let moved = s.shifted(8, -1).unwrap();
        assert!(s.same_raster(&moved) && Mode::Scart(s).period_ns() == Mode::Scart(moved).period_ns());
        assert_eq!((s.h[1] - moved.h[1], moved.v[1] - s.v[1]), (32 / s.divider as u16, 1));
        assert_eq!(moved.h[2] - moved.h[1], s.h[2] - s.h[1]);
        assert_eq!(s.shifted(0, 0), Some(s));
        for far in [(400, 0), (-400, 0), (0, 100), (0, -100), (i16::MIN, i16::MIN), (i16::MAX, i16::MAX)] {
            assert_eq!(s.shifted(far.0, far.1), None);
        }
    }
    assert!(!scart("240p60").same_raster(&scart("480i60")));
}

/// A receiver, a network with jitter and lost reports, and frames that take `work` to `work` + `spread` us.
/// Every hundredth takes `hiccup` more. Returns the delay at the end, late frames of the second half and the largest error of the predicted vsyncs.
fn pace(period_ns: u32, work: usize, spread: usize, lost_percent: usize, hiccup: usize) -> (u32, u32, u64) {
    let mut rng = Rng(7);
    let mut pacer = Pacer::new(RESERVE_US);
    // The receiver's clock is 20 ppm faster and began at another time.
    let local = |t: f64| (5_000_000.0 + t * (1.0 - 20e-6)) as u64;
    let period = period_ns as f64 / 1000.0;
    let count = 3000u32;
    // Per vsync: when its frame got ready, in the receiver's time.
    let mut ready = vec![None::<f64>; count as usize + 8];
    let (mut late, mut error) = (0, 0);
    let mut busy_until = 0;
    for seq in 1..count {
        let at = seq as f64 * period;
        let ready_us = match ready[seq as usize] {
            Some(r) if r <= at => (at - r).max(1.0) as u32,
            _ => 0,
        };
        if seq > count / 2 && ready_us == 0 {
            late += 1;
        }
        let v = Vsync {
            session: 1, seq, time_us: at as u64, period_ns, shown_frame: 0, missing_lines: 0,
            mode: Mode::Hdmi480p60, lower_field: false, ready_us, audio: None,
        };
        let arrival = local(at) + 100 + rng.below(60) as u64 + if rng.below(50) == 0 { 700 } else { 0 };
        if rng.below(100) >= lost_percent {
            pacer.report(&v, arrival);
        }
        let Some(start) = pacer.next(arrival.max(busy_until)) else { continue };
        if seq > 100 {
            let vsync = local(start.seq as f64 * period) + 100 + pacer.delay_us() as u64;
            error = error.max(start.at_us.abs_diff(vsync));
        }
        pacer.sent(start.seq, 0);
        let took = (work + rng.below(spread + 1) + if rng.below(100) == 0 { hiccup } else { 0 }) as u64;
        busy_until = start.at_us + took / 2; // the rest is the receiver's part
        let done = (start.at_us + took - 5_000_000) as f64 / (1.0 - 20e-6);
        let shown = (done / period).ceil() as usize;
        if shown < ready.len() && ready[shown].is_none_or(|r| done > r) {
            ready[shown] = Some(done);
        }
    }
    (pacer.delay_us(), late, error)
}

#[test]
fn frames_begin_as_late_as_possible() {
    for lost in [0, 10] {
        let (delay, late, error) = pace(16_651_555, 4000, 500, lost, 0);
        println!("lost {lost} %: delay {delay} us, late {late}, vsync predicted within {error} us");
        // 16651 - 4500 - 1500 would be the ideal.
        assert!((9000..=10_800).contains(&delay) && late <= 2, "{delay} {late}");
        assert!(error < 1000, "{error}");
    }
    let (delay, late, _) = pace(16_651_555, 4000, 500, 0, 2500);
    println!("with hiccups: delay {delay} us, late {late}");
    assert!((7000..=9500).contains(&delay) && late <= 1, "{delay} {late}");
    // Work that just fits begins at the vsync; work that takes longer gets a steady place before the vsync after.
    assert!(pace(16_651_555, 15_000, 300, 0, 0).0 < 400);
    assert_eq!(pace(16_651_555, 20_000, 300, 0, 0).1, 0);
}

/// An application that takes `app(frame)` us before 1000 us of work of ours. Returns the start at the end, and how far it
/// moved in the second half.
fn pace_app(app: impl Fn(u32) -> u32) -> (u32, u32) {
    pace_app_for(app, 4000)
}

fn pace_app_for(app: impl Fn(u32) -> u32, frames: u32) -> (u32, u32) {
    let period = 16_641u64;
    let mut pacer = Pacer::new(RESERVE_US);
    let mut ready = 0;
    let (mut low, mut high) = (u32::MAX, 0);
    for seq in 1..frames {
        let at = seq as u64 * period;
        let v = Vsync {
            session: 1, seq, time_us: at, period_ns: 16_641_000, shown_frame: 0, missing_lines: 0, mode: Mode::Hdmi480p60,
            lower_field: false, ready_us: ready, audio: None,
        };
        pacer.report(&v, at);
        let start = pacer.next(at).unwrap();
        let took = app(seq);
        pacer.sent(start.seq, took);
        ready = ((start.seq as u64 + 1) * period).saturating_sub(start.at_us + took as u64 + 1000) as u32;
        if seq > frames / 2 {
            (low, high) = (low.min(pacer.delay_us()), high.max(pacer.delay_us()));
        }
    }
    (pacer.delay_us(), high - low)
}

#[test]
fn pacer_knows_the_application() {
    // Ideal: 16641 - 1000 - 1500 = 14141, minus what the application always needs.
    let (start, moved) = pace_app(|_| 0);
    assert!((13_900..=14_141).contains(&start) && moved < 100, "{start} {moved}");
    let (start, moved) = pace_app(|_| 5000);
    assert!((8_800..=9_141).contains(&start) && moved < 100, "{start} {moved}");
    // Late now and then: the start stays.
    let (start, moved) = pace_app(|i| if i % 50 == 0 { 15_000 } else { 200 });
    assert!(start > 13_500 && moved < 200, "{start} {moved}");
    let (start, moved) = pace_app(|i| if i % 50 == 0 { 9_000 } else { 200 });
    assert!(start > 13_500 && moved < 200, "{start} {moved}");
    // A game that stutters while it starts: soon forgotten.
    let mut found = 0;
    for frames in [900, 1200] {
        let (start, _) = pace_app_for(|i| if i < 200 && i % 3 == 0 { 12_000 + i * 20 } else { 200 }, frames);
        println!("after {frames} frames with a bad start: {start}");
        found = start;
    }
    assert!(found > 12_500, "{found}");
    // Slower than a frame: begins at once.
    assert_eq!(pace_app(|_| 20_000).0, 0);
}

#[test]
fn pacer_is_silent_with_the_receiver() {
    let mut p = Pacer::new(RESERVE_US);
    assert_eq!(p.next(0), None);
    let v = Vsync {
        session: 1, seq: u32::MAX, time_us: 77, period_ns: 20_000_000, shown_frame: 0, missing_lines: 0, mode: Mode::Hdmi480p60,
        lower_field: false, ready_us: 0, audio: None,
    };
    p.report(&v, 1_000_000);
    assert_eq!(p.next(1_000_000), Some(Start { at_us: 1_000_000, seq: u32::MAX }));
    assert_eq!(p.next(1_005_000), Some(Start { at_us: 1_020_000, seq: 0 }));
    assert_eq!(p.next(1_100_000), Some(Start { at_us: 1_100_000, seq: 4 }));
    assert_eq!(p.next(1_300_000), None);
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
