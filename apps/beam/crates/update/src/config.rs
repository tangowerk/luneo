//! The part of config.txt that decides which kernel the firmware starts (there are two; an update goes to the other one),
//! and our own settings, comments to the firmware.

use crate::MAX_CONFIG;

pub const KERNELS: [&str; 2] = ["kernel8.img", "kernelb.img"];
const KERNEL: &[u8] = b"kernel=";
const BUILD: &[u8] = b"# build ";
const START: &[u8] = b"# start ";

fn lines(config: &[u8]) -> impl Iterator<Item = &[u8]> {
    config.split(|&b| b == b'\n').map(<[u8]>::trim_ascii)
}

/// Which of `KERNELS` this config starts.
pub fn kernel(config: &[u8]) -> Option<usize> {
    let name = lines(config).find_map(|l| l.strip_prefix(KERNEL))?;
    KERNELS.iter().position(|k| k.as_bytes() == name)
}

/// The build that `make` noted, 0 if none.
pub fn build(config: &[u8]) -> u64 {
    lines(config)
        .find_map(|l| l.strip_prefix(BUILD))
        .and_then(|l| core::str::from_utf8(l).ok()?.parse().ok())
        .unwrap_or(0)
}

/// Name of the mode after power on, if one is set.
pub fn start(config: &[u8]) -> Option<&str> {
    lines(config).find_map(|l| l.strip_prefix(START)).and_then(|l| core::str::from_utf8(l).ok())
}

/// Copies a config, with another kernel and build, and with another mode after power on if `start` is given. Leaves out
/// comments if it would get too long otherwise. `None` if that isn't enough, or without a line for the kernel.
pub fn make(from: &[u8], kernel: usize, build: u64, start: Option<&str>, out: &mut [u8; MAX_CONFIG]) -> Option<usize> {
    self::kernel(from)?;
    copy(from, kernel, build, start, true, out).or_else(|| copy(from, kernel, build, start, false, out))
}

fn copy(from: &[u8], kernel: usize, build: u64, start: Option<&str>, comments: bool, out: &mut [u8; MAX_CONFIG]) -> Option<usize> {
    let mut len = 0;
    let mut add = |part: &[u8]| {
        out.get_mut(len..len + part.len())?.copy_from_slice(part);
        len += part.len();
        Some(())
    };
    for line in from.trim_ascii_end().split(|&b| b == b'\n').map(<[u8]>::trim_ascii) {
        if line.starts_with(BUILD) || start.is_some() && line.starts_with(START) {
            continue;
        }
        if !comments && (line.is_empty() || line.starts_with(b"#") && !line.starts_with(START)) {
            continue;
        }
        if line.starts_with(KERNEL) {
            add(KERNEL)?;
            add(KERNELS[kernel].as_bytes())?;
        } else {
            add(line)?;
        }
        add(b"\n")?;
    }
    if let Some(start) = start {
        add(START)?;
        add(start.as_bytes())?;
        add(b"\n")?;
    }
    add(BUILD)?;
    let (mut digits, mut at, mut rest) = ([0; 20], 20, build);
    loop {
        at -= 1;
        digits[at] = b'0' + (rest % 10) as u8;
        rest /= 10;
        if rest == 0 {
            break;
        }
    }
    add(&digits[at..])?;
    add(b"\n")?;
    Some(len)
}
