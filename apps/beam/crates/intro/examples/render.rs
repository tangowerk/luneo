//! Renders the start screen to `DIR/WIDTHxHEIGHT-FRAME.ppm` and the music to `DIR/tune.wav`: render DIR
use luneo_beam_intro::{Info, Music, Panel, Scene};
use std::fmt::Write;

fn main() -> std::io::Result<()> {
    let dir = std::env::args().nth(1).expect("render DIR");
    let mut panel = Panel::new();
    write!(panel, "Name     luneo-beam\nVersion  0.1.0\nAddress  192.0.2.17\nPort     24198\nLink     1000 Mbit/s\nMode     576i50\n\
                   Last     nobody yet\nBuild    2026-01-01 12:00\nRunning  0d 00:10:23, 54 C").unwrap();
    let info = Info { state: "READY - WAITING FOR LUNEO", panel };
    let start = std::time::Instant::now();
    let mut count = 0;
    for (width, height) in [(720, 576), (256, 240), (1280, 720)] {
        for frame in [100, 700, 1501] {
            let mut pixels = vec![0u32; width * height];
            Scene::new(&info, (width, height), frame, [200, 100, 200, 0]).draw(0, pixels.chunks_mut(width));
            let mut file = format!("P6\n{width} {height}\n255\n").into_bytes();
            file.extend(pixels.iter().flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, *p as u8]));
            std::fs::write(format!("{dir}/{width}x{height}-{frame}.ppm"), file)?;
            count += 1;
        }
    }
    println!("{} us per frame with writing", start.elapsed().as_micros() / count);

    let mut tune = Box::new(Music::new());
    tune.restart();
    let start = std::time::Instant::now();
    let samples: Vec<u8> = (0..48_000 * 180).flat_map(|_| tune.sample()).flat_map(i16::to_le_bytes).collect();
    println!("180 s of music in {} ms", start.elapsed().as_millis());
    let mut wav = Vec::new();
    wav.extend(b"RIFF");
    wav.extend((36 + samples.len() as u32).to_le_bytes());
    wav.extend(b"WAVEfmt \x10\0\0\0\x01\0\x02\0");
    wav.extend(48_000u32.to_le_bytes());
    wav.extend(192_000u32.to_le_bytes());
    wav.extend(b"\x04\0\x10\0data");
    wav.extend((samples.len() as u32).to_le_bytes());
    wav.extend(samples);
    std::fs::write(format!("{dir}/tune.wav"), wav)
}
