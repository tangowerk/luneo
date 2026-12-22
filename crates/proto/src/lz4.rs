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
        let literals = src.get(s..).and_then(|r| r.get(..n)).ok_or(Error::Truncated)?;
        dst[d..].get_mut(..n).ok_or(Error::Overflow)?.copy_from_slice(literals);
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
        // An overlapping match repeats its last `offset` bytes: each copy doubles what can be copied next.
        let start = d - offset;
        let end = d + n;
        while d < end {
            let step = (d - start).min(end - d);
            dst.copy_within(start..start + step, d);
            d += step;
        }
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
