//! Audio packets (notes/stream/protocol.md 5): Opus packets from luneo-rec as RTP (type 97,
//! timestamp in ms), AES-128-CBC when the device asked for it, and per four data packets two
//! Reed-Solomon parity packets (type 127) with Moonlight's fixed audio matrix.

use openssl::symm::{Cipher, encrypt};

/// Builds the datagrams of one audio stream.
pub struct Packer {
    ms: u32,
    /// AES key and `rikeyid` when audio is encrypted.
    crypt: Option<([u8; 16], u32)>,
    seq: u16,
    ts: u32,
    /// Payloads of the current FEC block (base seq, base timestamp, payloads).
    block: Vec<Vec<u8>>,
    base: (u16, u32),
}

impl Packer {
    pub fn new(ms: u32, crypt: Option<([u8; 16], u32)>) -> Packer {
        Packer { ms, crypt, seq: 0, ts: 0, block: Vec::new(), base: (0, 0) }
    }

    fn rtp(kind: u8, seq: u16, ts: u32) -> Vec<u8> {
        let mut h = vec![0x80, kind];
        h.extend_from_slice(&seq.to_be_bytes());
        h.extend_from_slice(&ts.to_be_bytes());
        h.extend_from_slice(&0u32.to_be_bytes());
        h
    }

    /// The datagrams for one Opus packet: the data packet, after every fourth the two parity ones.
    pub fn packet(&mut self, opus: &[u8]) -> Result<Vec<Vec<u8>>, String> {
        let payload = match self.crypt {
            Some((key, id)) => {
                let mut iv = [0u8; 16];
                iv[..4].copy_from_slice(&id.wrapping_add(self.seq as u32).to_be_bytes());
                encrypt(Cipher::aes_128_cbc(), &key, Some(&iv), opus).map_err(|e| e.to_string())?
            }
            None => opus.to_vec(),
        };
        if self.seq % 4 == 0 {
            self.block.clear();
            self.base = (self.seq, self.ts);
        }
        let mut out = Vec::with_capacity(3);
        let mut p = Self::rtp(97, self.seq, self.ts);
        p.extend_from_slice(&payload);
        out.push(p);
        self.block.push(payload);
        let last = self.seq;
        self.seq = self.seq.wrapping_add(1);
        self.ts = self.ts.wrapping_add(self.ms);
        // Equal sizes only (CBR): a block with an odd packet gets no parity.
        if self.block.len() == 4 && self.block.iter().all(|b| b.len() == self.block[0].len()) {
            let data: Vec<&[u8]> = self.block.iter().map(Vec::as_slice).collect();
            for (x, parity) in crate::rs::encode(&crate::rs::AUDIO, &data).into_iter().enumerate() {
                let mut f = Self::rtp(127, last.wrapping_add(1 + x as u16), 0);
                f.push(x as u8);
                f.push(97);
                f.extend_from_slice(&self.base.0.to_be_bytes());
                f.extend_from_slice(&self.base.1.to_be_bytes());
                f.extend_from_slice(&0u32.to_be_bytes());
                f.extend_from_slice(&parity);
                out.push(f);
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_then_parity_every_four() {
        let mut p = Packer::new(5, None);
        let mut kinds = Vec::new();
        for i in 0..8u8 {
            for d in p.packet(&[i; 10]).unwrap() {
                kinds.push((d[1], u16::from_be_bytes([d[2], d[3]]), u32::from_be_bytes([d[4], d[5], d[6], d[7]])));
            }
        }
        assert_eq!(&kinds[..6], &[(97, 0, 0), (97, 1, 5), (97, 2, 10), (97, 3, 15), (127, 4, 0), (127, 5, 0)]);
        assert_eq!(kinds[6], (97, 4, 20));
        assert_eq!(kinds.len(), 12);
    }

    #[test]
    fn parity_recovers_a_lost_packet() {
        let mut p = Packer::new(5, None);
        let data: Vec<Vec<u8>> = (0..4u8).map(|i| (0..12).map(|j| i * 31 + j * 7).collect()).collect();
        let mut out = Vec::new();
        for d in &data {
            out.extend(p.packet(d).unwrap());
        }
        let fec0 = &out[4];
        assert_eq!((fec0[12], fec0[13], u16::from_be_bytes([fec0[14], fec0[15]])), (0, 97, 0));
        // Parity row 0 is sum(AUDIO[0][i] * d_i): dropping d_2 and solving for it gives it back.
        let par = &fec0[24..];
        let g = |i: usize, k: usize| crate::rs::mul(crate::rs::AUDIO[0][i], data[i][k]);
        let rec: Vec<u8> = (0..12).map(|k| crate::rs::mul(par[k] ^ g(0, k) ^ g(1, k) ^ g(3, k), crate::rs::inv(crate::rs::AUDIO[0][2]))).collect();
        assert_eq!(rec, data[2]);
    }

    #[test]
    fn encrypted_payload_decrypts_with_the_seq_iv() {
        let key = [7u8; 16];
        let mut p = Packer::new(5, Some((key, 1000)));
        p.packet(&[1; 20]).unwrap();
        let d = p.packet(&[2; 20]).unwrap().remove(0);
        let mut iv = [0u8; 16];
        iv[..4].copy_from_slice(&1001u32.to_be_bytes());
        let plain = openssl::symm::decrypt(Cipher::aes_128_cbc(), &key, Some(&iv), &d[12..]).unwrap();
        assert_eq!(plain, vec![2; 20]);
        assert_eq!(d.len() - 12, 32, "PKCS#7 pads 20 bytes to 32");
    }
}
