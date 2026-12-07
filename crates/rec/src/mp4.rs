//! Fragmented MP4 writer: `ftyp` + `moov` (empty sample tables, `mvex`) up front, then one
//! `moof` + `mdat` per fragment. Everything flushed stays playable after a crash; a clean
//! finish patches the total duration into `mehd` and the track headers.
//!
//! Track 1: H.264 (`avc1`/`avcC`) or H.265 (`hvc1`/`hvcC`), timescale 90 kHz, variable frame
//! durations; parameter sets only in the sample entry.
//! Track 2 (optional): Opus (`Opus`/`dOps`, timescale 48 kHz, 20 ms packets).

use std::fs::File;
use std::io::{Seek, SeekFrom, Write};

use crate::encode::{Codec, Headers, nal_type};

pub const VIDEO_TS: u32 = 90_000;
pub const AUDIO_TS: u32 = 48_000;

pub struct Sample {
    pub data: Vec<u8>,
    pub duration: u32,
    pub sync: bool,
}

pub struct Mp4 {
    file: File,
    w: u32,
    h: u32,
    audio: Option<(u16, u16)>, // (channels, pre-skip)
    seq: u32,
    video_time: u64,
    audio_time: u64,
    /// File offsets of the duration fields to patch at the end: mehd, mvhd, tkhd×n, mdhd×n.
    patches: Vec<(u64, Patch)>,
    pub bytes: u64,
}

#[derive(Clone, Copy)]
enum Patch {
    Movie,
    Video,
    Audio,
    VideoMedia,
    AudioMedia,
}

/// A box under construction.
struct B(Vec<u8>);

impl B {
    fn new(kind: &[u8; 4]) -> B {
        let mut v = Vec::with_capacity(64);
        v.extend_from_slice(&[0, 0, 0, 0]);
        v.extend_from_slice(kind);
        B(v)
    }
    fn full(kind: &[u8; 4], version: u8, flags: u32) -> B {
        let mut b = B::new(kind);
        b.u32(((version as u32) << 24) | flags);
        b
    }
    fn u8(&mut self, v: u8) -> &mut Self {
        self.0.push(v);
        self
    }
    fn u16(&mut self, v: u16) -> &mut Self {
        self.0.extend_from_slice(&v.to_be_bytes());
        self
    }
    fn u32(&mut self, v: u32) -> &mut Self {
        self.0.extend_from_slice(&v.to_be_bytes());
        self
    }
    fn u64(&mut self, v: u64) -> &mut Self {
        self.0.extend_from_slice(&v.to_be_bytes());
        self
    }
    fn bytes(&mut self, v: &[u8]) -> &mut Self {
        self.0.extend_from_slice(v);
        self
    }
    fn zeros(&mut self, n: usize) -> &mut Self {
        self.0.resize(self.0.len() + n, 0);
        self
    }
    /// Appends a finished child; returns its offset within self.
    fn child(&mut self, c: B) -> usize {
        let at = self.0.len();
        self.0.extend_from_slice(&c.done());
        at
    }
    fn done(mut self) -> Vec<u8> {
        let n = self.0.len() as u32;
        self.0[..4].copy_from_slice(&n.to_be_bytes());
        self.0
    }
}

const MATRIX: [u32; 9] = [0x10000, 0, 0, 0, 0x10000, 0, 0, 0, 0x4000_0000];

impl Mp4 {
    /// Writes the header. `headers` are the codec's parameter sets; `audio` = (channels,
    /// pre-skip samples) for an Opus track.
    pub fn create(mut file: File, w: u32, h: u32, headers: &Headers, audio: Option<(u16, u16)>) -> std::io::Result<Mp4> {
        let mut out = Vec::new();
        let mut ftyp = B::new(b"ftyp");
        ftyp.bytes(b"isom").u32(0x200).bytes(b"isom").bytes(b"iso6").bytes(b"iso2").bytes(b"avc1").bytes(b"mp41");
        out.extend_from_slice(&ftyp.done());

        let mut patches = Vec::new();
        let mut moov = B::new(b"moov");
        let moov_at = out.len();
        let mut mvhd = B::full(b"mvhd", 1, 0);
        mvhd.u64(0).u64(0).u32(1000);
        let mvhd_dur = 8 + 4 + 16 + 4; // size+type, version/flags, times, timescale
        mvhd.u64(0).u32(0x10000).u16(0x100).zeros(10);
        for m in MATRIX {
            mvhd.u32(m);
        }
        mvhd.zeros(24).u32(if audio.is_some() { 3 } else { 2 });
        let at = moov.child(mvhd);
        patches.push(((moov_at + at + mvhd_dur) as u64, Patch::Movie));

        // Video track.
        let (trak, tk, md) = video_trak(w, h, headers);
        let at = moov.child_trak(trak);
        patches.push(((moov_at + at + tk) as u64, Patch::Video));
        patches.push(((moov_at + at + md) as u64, Patch::VideoMedia));
        if let Some((ch, pre)) = audio {
            let (trak, tk, md) = audio_trak(ch, pre);
            let at = moov.child_trak(trak);
            patches.push(((moov_at + at + tk) as u64, Patch::Audio));
            patches.push(((moov_at + at + md) as u64, Patch::AudioMedia));
        }
        let mut mvex = B::new(b"mvex");
        let mut mehd = B::full(b"mehd", 1, 0);
        mehd.u64(0);
        let mehd_at = mvex.child(mehd) + 12;
        for id in 1..=(1 + audio.is_some() as u32) {
            let mut trex = B::full(b"trex", 0, 0);
            trex.u32(id).u32(1).u32(0).u32(0).u32(0);
            mvex.child(trex);
        }
        let mvex_at = moov.child(mvex);
        patches.push(((moov_at + mvex_at + mehd_at) as u64, Patch::Movie));
        out.extend_from_slice(&moov.done());
        file.write_all(&out)?;
        file.sync_data()?;
        Ok(Mp4 { file, w, h, audio, seq: 0, video_time: 0, audio_time: 0, patches, bytes: out.len() as u64 })
    }

    /// Appends one fragment with the given samples (either list may be empty).
    pub fn fragment(&mut self, video: &[Sample], audio: &[Sample]) -> std::io::Result<()> {
        if video.is_empty() && audio.is_empty() {
            return Ok(());
        }
        self.seq += 1;
        let mut moof = B::new(b"moof");
        let mut mfhd = B::full(b"mfhd", 0, 0);
        mfhd.u32(self.seq);
        moof.child(mfhd);
        // trun data offsets are relative to the moof start; filled after sizing.
        let mut offsets = Vec::new();
        let tracks: Vec<(u32, &[Sample], u64)> = [(1u32, video, self.video_time), (2, audio, self.audio_time)]
            .into_iter()
            .filter(|(id, s, _)| !s.is_empty() && (*id == 1 || self.audio.is_some()))
            .collect();
        for (id, samples, base) in &tracks {
            let mut traf = B::new(b"traf");
            let mut tfhd = B::full(b"tfhd", 0, 0x020000); // default-base-is-moof
            tfhd.u32(*id);
            traf.child(tfhd);
            let mut tfdt = B::full(b"tfdt", 1, 0);
            tfdt.u64(*base);
            traf.child(tfdt);
            // data offset, duration, size, flags per sample
            let mut trun = B::full(b"trun", 0, 0x000001 | 0x000100 | 0x000200 | 0x000400);
            trun.u32(samples.len() as u32);
            let off_in_trun = trun.0.len();
            trun.u32(0);
            for s in samples.iter() {
                let flags = if *id == 2 || s.sync { 0x0200_0000 } else { 0x0101_0000 };
                trun.u32(s.duration).u32(s.data.len() as u32).u32(flags);
            }
            let trun_at = traf.child(trun);
            let traf_at = moof.child(traf);
            offsets.push(traf_at + trun_at + off_in_trun);
        }
        let mut moof = moof.done();
        let mdat_header = 8usize;
        let mut pos = moof.len() + mdat_header;
        for (k, (_, samples, _)) in tracks.iter().enumerate() {
            moof[offsets[k]..offsets[k] + 4].copy_from_slice(&(pos as u32).to_be_bytes());
            pos += samples.iter().map(|s| s.data.len()).sum::<usize>();
        }
        let mdat_len = pos - moof.len();
        let mut buf = moof;
        buf.reserve(mdat_len);
        buf.extend_from_slice(&(mdat_len as u32).to_be_bytes());
        buf.extend_from_slice(b"mdat");
        for (_, samples, _) in &tracks {
            for s in samples.iter() {
                buf.extend_from_slice(&s.data);
            }
        }
        self.file.write_all(&buf)?;
        self.bytes += buf.len() as u64;
        self.video_time += video.iter().map(|s| s.duration as u64).sum::<u64>();
        self.audio_time += audio.iter().map(|s| s.duration as u64).sum::<u64>();
        Ok(())
    }

    /// Patches the durations; the file stays a valid fragmented MP4 either way.
    pub fn finish(mut self) -> std::io::Result<()> {
        let vd = self.video_time;
        let ad = self.audio_time;
        let movie_ms = (vd * 1000 / VIDEO_TS as u64).max(ad * 1000 / AUDIO_TS as u64);
        for (at, p) in self.patches.clone() {
            let v = match p {
                Patch::Movie => movie_ms,
                Patch::Video | Patch::Audio => movie_ms,
                Patch::VideoMedia => vd,
                Patch::AudioMedia => ad,
            };
            self.file.seek(SeekFrom::Start(at))?;
            self.file.write_all(&v.to_be_bytes())?;
        }
        self.file.seek(SeekFrom::End(0))?;
        self.file.sync_all()?;
        let _ = (self.w, self.h);
        Ok(())
    }
}

impl B {
    /// Appends a trak and returns its offset (duration offsets inside are relative to it).
    fn child_trak(&mut self, trak: Vec<u8>) -> usize {
        let at = self.0.len();
        self.0.extend_from_slice(&trak);
        at
    }
}

/// tkhd (v1) duration field offset from the tkhd start.
const TKHD_DUR: usize = 12 + 8 + 8 + 4 + 4;
/// mdhd (v1) duration field offset from the mdhd start.
const MDHD_DUR: usize = 12 + 8 + 8 + 4;

fn tkhd(id: u32, audio: bool, w: u32, h: u32) -> B {
    let mut t = B::full(b"tkhd", 1, 0x3);
    t.u64(0).u64(0).u32(id).u32(0).u64(0).zeros(8).u16(0).u16(audio as u16).u16(if audio { 0x100 } else { 0 }).u16(0);
    for m in MATRIX {
        t.u32(m);
    }
    t.u32(w << 16).u32(h << 16);
    t
}

fn mdhd(ts: u32) -> B {
    let mut m = B::full(b"mdhd", 1, 0);
    m.u64(0).u64(0).u32(ts).u64(0).u16(0x55c4).u16(0); // language "und"
    m
}

fn hdlr(kind: &[u8; 4], name: &str) -> B {
    let mut h = B::full(b"hdlr", 0, 0);
    h.u32(0).bytes(kind).zeros(12).bytes(name.as_bytes()).u8(0);
    h
}

fn dinf() -> B {
    let mut dinf = B::new(b"dinf");
    let mut dref = B::full(b"dref", 0, 0);
    dref.u32(1);
    dref.child(B::full(b"url ", 0, 1));
    dinf.child(dref);
    dinf
}

fn empty_tables(stbl: &mut B, entry: B) {
    let mut stsd = B::full(b"stsd", 0, 0);
    stsd.u32(1);
    stsd.child(entry);
    stbl.child(stsd);
    let mut stts = B::full(b"stts", 0, 0);
    stts.u32(0);
    stbl.child(stts);
    let mut stsc = B::full(b"stsc", 0, 0);
    stsc.u32(0);
    stbl.child(stsc);
    let mut stsz = B::full(b"stsz", 0, 0);
    stsz.u32(0).u32(0);
    stbl.child(stsz);
    let mut stco = B::full(b"stco", 0, 0);
    stco.u32(0);
    stbl.child(stco);
}

/// Returns the trak bytes and the offsets of the tkhd and mdhd duration fields in it.
fn video_trak(w: u32, h: u32, headers: &Headers) -> (Vec<u8>, usize, usize) {
    let mut trak = B::new(b"trak");
    let tk_at = trak.child(tkhd(1, false, w, h));
    let mut mdia = B::new(b"mdia");
    let md_at = mdia.child(mdhd(VIDEO_TS));
    mdia.child(hdlr(b"vide", "luneo video"));
    let mut minf = B::new(b"minf");
    let mut vmhd = B::full(b"vmhd", 0, 1);
    vmhd.zeros(8);
    minf.child(vmhd);
    minf.child(dinf());
    let mut stbl = B::new(b"stbl");
    let mut entry = B::new(match headers {
        Headers::Avc { .. } => b"avc1",
        Headers::Hevc { .. } => b"hvc1",
    });
    entry.zeros(6).u16(1).zeros(16).u16(w as u16).u16(h as u16).u32(0x480000).u32(0x480000).u32(0).u16(1).zeros(32).u16(0x18).u16(0xffff);
    match headers {
        Headers::Avc { sps, pps } => {
            let mut avcc = B::new(b"avcC");
            avcc.u8(1).u8(sps[1]).u8(sps[2]).u8(sps[3]).u8(0xff).u8(0xe1).u16(sps.len() as u16).bytes(sps).u8(1).u16(pps.len() as u16).bytes(pps);
            // High profile: chroma format, bit depths, no SPS extensions.
            if matches!(sps[1], 100 | 110 | 122 | 144) {
                avcc.u8(0xfc | 1).u8(0xf8).u8(0xf8).u8(0);
            }
            entry.child(avcc);
        }
        Headers::Hevc { vps, sps, pps } => {
            entry.child(hvcc(vps, sps, pps));
        }
    }
    let mut colr = B::new(b"colr");
    colr.bytes(b"nclx").u16(1).u16(1).u16(1).u8(0);
    entry.child(colr);
    empty_tables(&mut stbl, entry);
    minf.child(stbl);
    mdia.child(minf);
    let mdia_at = trak.child(mdia);
    (trak.done(), tk_at + TKHD_DUR, mdia_at + md_at + MDHD_DUR)
}

fn audio_trak(channels: u16, pre_skip: u16) -> (Vec<u8>, usize, usize) {
    let mut trak = B::new(b"trak");
    let tk_at = trak.child(tkhd(2, true, 0, 0));
    let mut mdia = B::new(b"mdia");
    let md_at = mdia.child(mdhd(AUDIO_TS));
    mdia.child(hdlr(b"soun", "luneo audio"));
    let mut minf = B::new(b"minf");
    let mut smhd = B::full(b"smhd", 0, 0);
    smhd.u32(0);
    minf.child(smhd);
    minf.child(dinf());
    let mut stbl = B::new(b"stbl");
    let mut opus = B::new(b"Opus");
    opus.zeros(6).u16(1).zeros(8).u16(channels).u16(16).u32(0).u32(AUDIO_TS << 16);
    let mut dops = B::new(b"dOps");
    dops.u8(0).u8(channels as u8).u16(pre_skip).u32(AUDIO_TS).u16(0).u8(0);
    opus.child(dops);
    empty_tables(&mut stbl, opus);
    minf.child(stbl);
    mdia.child(minf);
    let mdia_at = trak.child(mdia);
    (trak.done(), tk_at + TKHD_DUR, mdia_at + md_at + MDHD_DUR)
}

/// `hvcC` (ISO/IEC 14496-15 8.3.3): the general profile/tier/level bytes are copied from the
/// SPS; 4:2:0, 8 bit, 4-byte NAL lengths, one temporal layer.
fn hvcc(vps: &[u8], sps: &[u8], pps: &[u8]) -> B {
    let rbsp = unescape(sps);
    // 2 bytes NAL header, 1 byte vps id / max sub layers / nesting, then 12 bytes of
    // general_profile_tier_level: space+tier+idc, 32 compat flags, 48 constraint bits, level.
    let mut ptl = [0u8; 12];
    if rbsp.len() >= 15 {
        ptl.copy_from_slice(&rbsp[3..15]);
    }
    let mut c = B::new(b"hvcC");
    c.u8(1).bytes(&ptl[..11]).u8(ptl[11]);
    c.u16(0xf000).u8(0xfc).u8(0xfc | 1).u8(0xf8).u8(0xf8).u16(0);
    // constantFrameRate 0, numTemporalLayers 1, temporalIdNested 1, lengthSizeMinusOne 3
    c.u8((1 << 3) | (1 << 2) | 3);
    c.u8(3);
    for (t, n) in [(32u8, vps), (33, sps), (34, pps)] {
        c.u8(0x80 | t).u16(1).u16(n.len() as u16).bytes(n);
    }
    c
}

/// Removes emulation prevention bytes (00 00 03 → 00 00).
fn unescape(nal: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(nal.len());
    let mut zeros = 0;
    for &b in nal {
        if zeros >= 2 && b == 3 {
            zeros = 0;
            continue;
        }
        zeros = if b == 0 { zeros + 1 } else { 0 };
        out.push(b);
    }
    out
}

/// Converts NAL units to one MP4 sample (4-byte big-endian lengths).
pub fn sample(codec: Codec, nals: &[Vec<u8>]) -> Vec<u8> {
    let mut v = Vec::with_capacity(nals.iter().map(|n| n.len() + 4).sum());
    for n in nals {
        // Parameter sets live in the sample entry; access unit delimiters the driver may add
        // are harmless but skipped.
        let skip = match (codec, nal_type(codec, n)) {
            (Codec::H264, Some(7 | 8 | 9)) => true,
            (Codec::H265, Some(32..=35)) => true,
            _ => false,
        };
        if skip {
            continue;
        }
        v.extend_from_slice(&(n.len() as u32).to_be_bytes());
        v.extend_from_slice(n);
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unescapes_emulation_prevention() {
        assert_eq!(unescape(&[0, 0, 3, 1, 0, 0, 3, 0, 5]), vec![0, 0, 1, 0, 0, 0, 5]);
    }

    #[test]
    fn hvcc_copies_profile() {
        // NAL header 0x42 0x01, vps/sub layers byte, PTL: Main (0x01), compat 0x60000000,
        // progressive + frame only (0x90 …), level 150 (5.0).
        let sps = [0x42, 0x01, 0x01, 0x01, 0x60, 0, 0, 0, 0x90, 0, 0, 0, 0, 0, 150, 0xa0];
        let b = hvcc(&[0x40, 0x01], &sps, &[0x44, 0x01]).done();
        assert_eq!(&b[4..8], b"hvcC");
        assert_eq!(b[8], 1);
        assert_eq!(&b[9..21], &sps[3..15]);
    }
}
