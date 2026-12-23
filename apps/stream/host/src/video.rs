//! Video packets (notes/stream/protocol.md 4): an encoded frame becomes RTP datagrams of
//! `packet_size + 16` bytes in up to four FEC blocks with Reed-Solomon parity, as Sunshine's
//! video broadcast does (stream.cpp).

/// RTP (12) + reserved (4) + NV_VIDEO_PACKET (16).
const HEADER: usize = 32;
const FLAG_CONTAINS_PIC_DATA: u8 = 0x1;
const FLAG_EOF: u8 = 0x2;
const FLAG_SOF: u8 = 0x4;
const MAX_FEC_BLOCKS: usize = 4;

/// Frame numbering and RTP sequence across frames.
pub struct Packetizer {
    /// Payload size per packet from ANNOUNCE (datagrams are 16 bytes more).
    pub packet_size: usize,
    pub fec_percent: usize,
    pub min_parity: usize,
    pub frame_index: u32,
    seq: u16,
}

impl Packetizer {
    pub fn new(packet_size: usize, fec_percent: usize, min_parity: usize) -> Packetizer {
        Packetizer { packet_size, fec_percent, min_parity, frame_index: 0, seq: 0 }
    }

    fn blocksize(&self) -> usize {
        self.packet_size + 16
    }

    /// The datagrams of one frame (`au`: Annex B access unit), `ts90k`: RTP timestamp,
    /// `latency`: host processing time in 0.1 ms.
    pub fn frame(&mut self, au: &[u8], idr: bool, ts90k: u32, latency: u16) -> Vec<Vec<u8>> {
        self.frame_index = self.frame_index.wrapping_add(1);
        let bs = self.blocksize();
        let chunk = bs - HEADER;
        // Short frame header (8 bytes) + access unit.
        let mut body = Vec::with_capacity(au.len() + 8);
        body.push(0x01);
        body.extend_from_slice(&latency.to_le_bytes());
        body.push(if idr { 2 } else { 1 });
        let mut last = ((au.len() + 8) % (self.packet_size - 16)) as u16;
        if last == 0 {
            last = (self.packet_size - 16) as u16;
        }
        body.extend_from_slice(&last.to_le_bytes());
        body.extend_from_slice(&[0, 0]);
        body.extend_from_slice(au);
        // Room for a header before every chunk.
        let mut payload = Vec::with_capacity(body.len() / chunk * bs + bs);
        for c in body.chunks(chunk) {
            payload.extend_from_slice(&[0u8; HEADER]);
            payload.extend_from_slice(c);
        }
        let mut pct = self.fec_percent;
        let max_data = 255 * 100 / (100 + pct);
        let mut blocks = payload.len().div_ceil(max_data * bs);
        if blocks > MAX_FEC_BLOCKS {
            pct = 0;
            blocks = MAX_FEC_BLOCKS;
        }
        let aligned = (payload.len() / blocks).div_ceil(bs) * bs;
        let mut out = Vec::new();
        for b in 0..blocks {
            let start = b * aligned;
            let end = if b == blocks - 1 { payload.len() } else { ((b + 1) * aligned).min(payload.len()) };
            if start >= end {
                continue;
            }
            out.extend(self.block(&payload[start..end], b, blocks, pct, idr, ts90k));
        }
        out
    }

    fn block(&mut self, part: &[u8], index: usize, blocks: usize, pct: usize, _idr: bool, ts: u32) -> Vec<Vec<u8>> {
        let bs = self.blocksize();
        let data = part.len().div_ceil(bs);
        let mut shards: Vec<Vec<u8>> = part
            .chunks(bs)
            .map(|c| {
                let mut v = c.to_vec();
                v.resize(bs, 0);
                v
            })
            .collect();
        let multi = ((index << 4) | ((blocks - 1) << 6)) as u8;
        let low = self.seq;
        for (x, s) in shards.iter_mut().enumerate() {
            s[16..20].copy_from_slice(&((low.wrapping_add(x as u16) as u32) << 8).to_le_bytes());
            s[20..24].copy_from_slice(&self.frame_index.to_le_bytes());
            let mut f = FLAG_CONTAINS_PIC_DATA;
            if x == 0 {
                f |= FLAG_SOF;
            }
            if x == data - 1 {
                f |= FLAG_EOF;
            }
            s[24] = f;
            s[25] = 0;
            s[26] = 0x10;
            s[27] = multi;
        }
        let (mut parity, mut pct) = (if pct == 0 { 0 } else { (data * pct + 99) / 100 }, pct);
        if parity < self.min_parity && pct != 0 {
            parity = self.min_parity;
            pct = 100 * parity / data;
        }
        if data + parity > 255 {
            parity = 255usize.saturating_sub(data);
        }
        if parity > 0 {
            let refs: Vec<&[u8]> = shards.iter().map(|s| s.as_slice()).collect();
            let p = crate::rs::encode(&crate::rs::cauchy(data, parity), &refs);
            shards.extend(p);
        }
        for (x, s) in shards.iter_mut().enumerate() {
            let fec = ((x as u32) << 12) | ((data as u32) << 22) | ((pct as u32) << 4);
            s[28..32].copy_from_slice(&fec.to_le_bytes());
            s[0] = 0x90;
            s[1] = 0;
            s[2..4].copy_from_slice(&low.wrapping_add(x as u16).to_be_bytes());
            s[4..8].copy_from_slice(&ts.to_be_bytes());
            s[8..16].fill(0);
            s[27] = multi;
            s[20..24].copy_from_slice(&self.frame_index.to_le_bytes());
        }
        self.seq = low.wrapping_add(shards.len() as u16);
        shards
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_a_frame_into_shards() {
        let mut p = Packetizer::new(1024, 20, 2);
        let au = vec![7u8; 5000];
        let pk = p.frame(&au, true, 900, 0);
        let bs = 1040;
        assert!(pk.iter().all(|x| x.len() == bs));
        // 5008 bytes in 1008-byte chunks: 5 data shards, 20 % → 1, raised to 2 parity.
        assert_eq!(pk.len(), 7);
        let fec = u32::from_le_bytes(pk[0][28..32].try_into().unwrap());
        assert_eq!((fec >> 22, (fec >> 4) & 0xff, (fec >> 12) & 0x3ff), (5, 40, 0));
        assert_eq!(pk[0][24], FLAG_CONTAINS_PIC_DATA | FLAG_SOF);
        assert_eq!(pk[4][24], FLAG_CONTAINS_PIC_DATA | FLAG_EOF);
        assert_eq!(&pk[0][32..36], &[1, 0, 0, 2]);
        assert_eq!(u16::from_be_bytes([pk[6][2], pk[6][3]]), 6);
        assert_eq!(u32::from_le_bytes(pk[3][16..20].try_into().unwrap()), 3 << 8);
        // The next frame goes on with the sequence.
        let pk2 = p.frame(&[1, 2, 3], false, 1800, 0);
        assert_eq!(u16::from_be_bytes([pk2[0][2], pk2[0][3]]), 7);
        assert_eq!(u32::from_le_bytes(pk2[0][20..24].try_into().unwrap()), 2);
    }

    #[test]
    fn big_frames_use_several_blocks() {
        let mut p = Packetizer::new(1392, 20, 2);
        let pk = p.frame(&vec![1u8; 400_000], true, 0, 0);
        let blocks: std::collections::BTreeSet<u8> = pk.iter().map(|x| x[27]).collect();
        assert_eq!(blocks.len(), 2, "{blocks:?}");
        assert!(blocks.iter().all(|b| b >> 6 == 1));
    }
}
