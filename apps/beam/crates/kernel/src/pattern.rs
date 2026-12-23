//! Test pattern: a one pixel frame (shows overscan and cropping), colour bars, a grey ramp (shows banding) and
//! one pixel wide lines (show scaling).

use crate::fb::Framebuffer;

const BARS: [u32; 8] = [0xFFFFFF, 0xFFFF00, 0x00FFFF, 0x00FF00, 0xFF00FF, 0xFF0000, 0x0000FF, 0x000000];

pub fn draw(fb: &mut Framebuffer, page: usize) {
    let (w, h) = (fb.width, fb.height);
    for y in 0..h {
        for (x, p) in fb.line(page, y).iter_mut().enumerate() {
            *p = if x == 0 || y == 0 || x == w - 1 || y == h - 1 {
                0xFFFFFF
            } else if y < h * 5 / 8 {
                BARS[x * 8 / w]
            } else if y < h * 7 / 8 {
                (x * 256 / w) as u32 * 0x010101
            } else if x < w / 2 {
                (x as u32 & 1) * 0xFFFFFF
            } else {
                (y as u32 & 1) * 0xFFFFFF
            };
        }
    }
    fb.show_lines(page, 0, h);
}
