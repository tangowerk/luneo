//! The firmware's framebuffer, 32 bits per pixel.

use crate::mailbox::{self, Error, Message};
use crate::mmu;

const SET_PHYSICAL_SIZE: u32 = 0x0004_8003;
const SET_VIRTUAL_SIZE: u32 = 0x0004_8004;
const SET_DEPTH: u32 = 0x0004_8005;
const SET_PIXEL_ORDER: u32 = 0x0004_8006;
const ALLOCATE: u32 = 0x0004_0001;
const GET_PITCH: u32 = 0x0004_0008;
/// First byte of a pixel is blue: 0x00RRGGBB as a little endian word.
const BGR: u32 = 0;

pub struct Framebuffer {
    pub width: usize,
    pub height: usize,
    /// Bytes from line to line.
    pub pitch: usize,
    pixels: &'static mut [u32],
}

impl Framebuffer {
    /// Allocates the framebuffer. Call once: a second call would invalidate the first one's memory.
    pub fn new(width: u32, height: u32) -> Result<Self, Error> {
        // One message, so the firmware sets everything up together.
        let request = [
            0, 0,
            SET_PHYSICAL_SIZE, 8, 0, width, height,
            SET_VIRTUAL_SIZE, 8, 0, width, height,
            SET_DEPTH, 4, 0, 32,
            SET_PIXEL_ORDER, 4, 0, BGR,
            ALLOCATE, 8, 0, 4096, 0,
            GET_PITCH, 4, 0, 0,
            0,
        ];
        let mut m = Message([0; 48]);
        m.0[..request.len()].copy_from_slice(&request);
        m.0[0] = request.len() as u32 * 4;
        mailbox::call(&mut m)?;

        let (got_width, got_height, depth) = (m.0[5], m.0[6], m.0[15]);
        let (address, size, pitch) = ((m.0[23] & 0x3FFF_FFFF) as usize, m.0[24] as usize, m.0[28] as usize);
        let fits = pitch >= width as usize * 4 && pitch.is_multiple_of(4) && size >= pitch * height as usize;
        if (got_width, got_height, depth) != (width, height, 32) || address == 0 || !fits {
            return Err(Error::NoAnswer);
        }
        // SAFETY: the firmware gave us this memory, outside of ours.
        let pixels = unsafe {
            mmu::uncached(address, size);
            core::slice::from_raw_parts_mut(address as *mut u32, size / 4)
        };
        Ok(Self { width: width as usize, height: height as usize, pitch, pixels })
    }

    pub fn address(&self) -> usize {
        self.pixels.as_ptr() as usize
    }

    pub fn line(&mut self, y: usize) -> &mut [u32] {
        let start = y * self.pitch / 4;
        &mut self.pixels[start..start + self.width]
    }
}
