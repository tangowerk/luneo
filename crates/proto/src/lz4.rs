//! LZ4 block decoder. Never reads or writes outside its slices, whatever the input.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// The input ends inside a sequence.
    Truncated,
    /// More output than `dst` holds.
    Overflow,
    /// A match points before the start of the output.
    Offset,
}

/// Decodes the block `src` into `dst` and returns the decoded length.
pub fn decode(src: &[u8], dst: &mut [u8]) -> Result<usize, Error> {
    let (mut s, mut d) = (0, 0);
    loop {
        let token = *src.get(s).ok_or(Error::Truncated)?;
        s += 1;

        let n = length(src, &mut s, token >> 4)?;
        if n <= WIDE && src.len() - s >= WIDE && dst.len() - d >= WIDE {
            // Copies too much, which the next sequence overwrites.
            dst[d..d + WIDE].copy_from_slice(&wide(src, s));
        } else {
            let literals = src.get(s..).and_then(|r| r.get(..n)).ok_or(Error::Truncated)?;
            dst[d..].get_mut(..n).ok_or(Error::Overflow)?.copy_from_slice(literals);
        }
        s += n;
        d += n;
        if s == src.len() {
            return Ok(d);
        }

        let offset = match src.get(s..s + 2) {
            Some(b) => u16::from_le_bytes([b[0], b[1]]) as usize,
            None => return Err(Error::Truncated),
        };
        s += 2;
        if offset == 0 || offset > d {
            return Err(Error::Offset);
        }
        let n = length(src, &mut s, token & 15)? + 4;
        if n > dst.len() - d {
            return Err(Error::Overflow);
        }
        repeat(dst, d, offset, n);
        d += n;
    }
}

/// Copies this long compile to two instructions; most matches and literals are short.
const WIDE: usize = 16;

fn wide(from: &[u8], at: usize) -> [u8; WIDE] {
    let mut bytes = [0; WIDE];
    bytes.copy_from_slice(&from[at..at + WIDE]);
    bytes
}

/// Appends `n` bytes at `d` that repeat what is `offset` before them; the two may overlap. May write more than `n`
/// inside `dst`.
fn repeat(dst: &mut [u8], mut d: usize, offset: usize, n: usize) {
    let end = d + n;
    let mut distance = offset;
    if distance < WIDE {
        // A short pattern also repeats at every multiple of its length.
        distance = WIDE.next_multiple_of(offset);
        let head = end.min(d + distance);
        while d < head {
            dst[d] = dst[d - offset];
            d += 1;
        }
    }
    while d < end && dst.len() - d >= WIDE {
        let bytes = wide(dst, d - distance);
        dst[d..d + WIDE].copy_from_slice(&bytes);
        d += WIDE;
    }
    while d < end {
        dst[d] = dst[d - distance];
        d += 1;
    }
}

fn length(src: &[u8], s: &mut usize, nibble: u8) -> Result<usize, Error> {
    let mut n = nibble as usize;
    if nibble == 15 {
        loop {
            let b = *src.get(*s).ok_or(Error::Truncated)?;
            *s += 1;
            n += b as usize;
            if b != 255 {
                break;
            }
        }
    }
    Ok(n)
}
