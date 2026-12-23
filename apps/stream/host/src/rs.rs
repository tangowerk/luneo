//! Reed-Solomon parity as Moonlight's FEC expects it (nanors with RS8_USE_GAMESTREAM,
//! notes/stream/protocol.md 9.1): GF(2^8) with polynomial 0x11D, a Cauchy parity matrix
//! `P[j][i] = inv((ps + i) XOR j)`, or a fixed matrix for audio. Only encoding.

struct Gf {
    exp: [u8; 512],
    log: [u8; 256],
}

fn gf() -> &'static Gf {
    static G: std::sync::OnceLock<Gf> = std::sync::OnceLock::new();
    G.get_or_init(|| {
        let mut exp = [0u8; 512];
        let mut log = [0u8; 256];
        let mut x: u16 = 1;
        for i in 0..255 {
            exp[i] = x as u8;
            log[x as usize] = i as u8;
            x <<= 1;
            if x & 0x100 != 0 {
                x ^= 0x11D;
            }
        }
        for i in 255..512 {
            exp[i] = exp[i - 255];
        }
        Gf { exp, log }
    })
}

#[cfg(test)]
pub fn mul(a: u8, b: u8) -> u8 {
    if a == 0 || b == 0 {
        return 0;
    }
    let g = gf();
    g.exp[g.log[a as usize] as usize + g.log[b as usize] as usize]
}

pub fn inv(a: u8) -> u8 {
    if a == 0 {
        return 0;
    }
    let g = gf();
    g.exp[255 - g.log[a as usize] as usize]
}

/// The parity matrix rows for `ds` data and `ps` parity shards (video).
pub fn cauchy(ds: usize, ps: usize) -> Vec<Vec<u8>> {
    (0..ps).map(|j| (0..ds).map(|i| inv(((ps + i) ^ j) as u8)).collect()).collect()
}

/// Audio's fixed 4+2 matrix.
pub const AUDIO: [[u8; 4]; 2] = [[0x77, 0x40, 0x38, 0x0e], [0xc7, 0xa7, 0x0d, 0x6c]];

/// Parity shards for `data` (all the same length) with `matrix` (one row per parity shard).
pub fn encode<R: AsRef<[u8]>>(matrix: &[R], data: &[&[u8]]) -> Vec<Vec<u8>> {
    let len = data.first().map_or(0, |d| d.len());
    let g = gf();
    matrix
        .iter()
        .map(|row| {
            let mut out = vec![0u8; len];
            for (c, shard) in row.as_ref().iter().zip(data) {
                match *c {
                    0 => {}
                    1 => out.iter_mut().zip(shard.iter()).for_each(|(o, s)| *o ^= s),
                    c => {
                        let lc = g.log[c as usize] as usize;
                        for (o, &s) in out.iter_mut().zip(shard.iter()) {
                            if s != 0 {
                                *o ^= g.exp[lc + g.log[s as usize] as usize];
                            }
                        }
                    }
                }
            }
            out
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn field_and_matrix() {
        assert_eq!(mul(2, 0x80), 0x1d);
        for a in 1..=255u8 {
            assert_eq!(mul(a, inv(a)), 1);
        }
        // protocol.md 9.1: Cauchy 4+2.
        assert_eq!(cauchy(4, 2), vec![vec![0x8e, 0xf4, 0x47, 0xa7], vec![0xf4, 0x8e, 0xa7, 0x47]]);
        // nanors' tables (deps/obl/gf2_8_tables.h) start 1, 2, 4 … 128, 29: polynomial 0x11D.
        assert_eq!(gf().exp[8], 29);
        let d: [&[u8]; 2] = [&[1, 2], &[3, 0]];
        assert_eq!(encode(&[[1u8, 1]], &d), vec![vec![2, 2]]);
    }

}
