//! Puts the fragments of blocks back together, in any order, without allocation.

use crate::{BlockInfo, Encoding, FRAGMENT, Lines, PixelFormat};

const WORDS: usize = 4;
const MAX_FRAGMENTS: usize = WORDS * 64;

/// All zero, as the whole assembler at the start: a static one then takes no space in the program file.
const NO_INFO: BlockInfo = BlockInfo {
    session: 0,
    frame: 0,
    first_line: 0,
    lines: 0,
    format: PixelFormat::Rgb888,
    encoding: Encoding::Raw,
    odd_field: false,
    last_block: false,
    len: 0,
};

struct Slot<const N: usize> {
    used: bool,
    info: BlockInfo,
    /// When the block began, to replace the oldest one.
    began: u64,
    seen: [u64; WORDS],
    missing: usize,
    data: [u8; N],
}

/// A complete, still encoded block.
#[derive(Debug, PartialEq, Eq)]
pub struct Block<'a> {
    pub info: BlockInfo,
    pub data: &'a [u8],
}

/// Collects up to `SLOTS` blocks of up to `N` encoded bytes at the same time. A new block replaces the oldest
/// incomplete one. Large: put it in a static.
pub struct Assembler<const SLOTS: usize, const N: usize> {
    slots: [Slot<N>; SLOTS],
    clock: u64,
    /// Blocks given up incomplete.
    pub dropped: u64,
}

impl<const SLOTS: usize, const N: usize> Default for Assembler<SLOTS, N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const SLOTS: usize, const N: usize> Assembler<SLOTS, N> {
    pub const fn new() -> Self {
        assert!(SLOTS > 0 && N <= MAX_FRAGMENTS * FRAGMENT);
        Self {
            slots: [const { Slot { used: false, info: NO_INFO, began: 0, seen: [0; WORDS], missing: 0, data: [0; N] } }; SLOTS],
            clock: 0,
            dropped: 0,
        }
    }

    /// Takes a parsed fragment; returns the block when this was its last missing one. Blocks larger than `N` are
    /// ignored.
    pub fn push(&mut self, f: &Lines) -> Option<Block<'_>> {
        let len = f.info.len as usize;
        let offset = f.offset as usize;
        if len > N || offset + f.data.len() > len {
            return None;
        }
        let i = match self.slots.iter().position(|s| s.used && s.info == f.info) {
            Some(i) => i,
            None => self.begin(f.info),
        };
        let slot = &mut self.slots[i];
        let (word, bit) = (offset / FRAGMENT / 64, 1u64 << (offset / FRAGMENT % 64));
        if slot.seen[word] & bit != 0 {
            return None;
        }
        slot.seen[word] |= bit;
        slot.missing -= 1;
        slot.data[offset..offset + f.data.len()].copy_from_slice(f.data);
        if slot.missing > 0 {
            return None;
        }
        slot.used = false;
        Some(Block { info: f.info, data: &slot.data[..len] })
    }

    fn begin(&mut self, info: BlockInfo) -> usize {
        let mut at = 0;
        for (i, s) in self.slots.iter().enumerate() {
            if !s.used {
                at = i;
                break;
            }
            if s.began < self.slots[at].began {
                at = i;
            }
        }
        self.clock += 1;
        let slot = &mut self.slots[at];
        self.dropped += slot.used as u64;
        slot.used = true;
        slot.info = info;
        slot.began = self.clock;
        slot.seen = [0; WORDS];
        slot.missing = (info.len as usize).div_ceil(FRAGMENT);
        at
    }
}
