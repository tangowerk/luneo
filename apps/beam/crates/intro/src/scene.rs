//! The picture, line by line: a moon and stars, the name, the data, a landscape and a scroller.
//!
//! Drawn in large pixels, about 320x240 to 384x288 on every screen. All moves in whole pixels per frame, as anything else
//! judders, and nothing bright stays in its place: the screen may stay for days, and tubes burn in.

use crate::{VOICES, sine};
use core::fmt::{self, Write};

/// 8x8 pixels per character from the space to the tilde, the left pixel in the lowest bit. Public domain:
/// github.com/dhepper/font8x8.
static FONT: &[u8; 95 * 8] = include_bytes!("font8x8.bin");

const LETTERS: usize = 10;
/// LUNEO BEAM, 5x7 each, the left pixel in the highest bit.
static LOGO: [[u8; 7]; LETTERS] = [
    [0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b11111, 0b11111],
    [0b10001, 0b10001, 0b10001, 0b10001, 0b11011, 0b11111, 0b01110],
    [0b10001, 0b11001, 0b11101, 0b11111, 0b10111, 0b10011, 0b10001],
    [0b11111, 0b11111, 0b10000, 0b11110, 0b10000, 0b11111, 0b11111],
    [0b01110, 0b11111, 0b10001, 0b10001, 0b10001, 0b11111, 0b01110],
    [0; 7],
    [0b11110, 0b10011, 0b10011, 0b11110, 0b10011, 0b11111, 0b11110],
    [0b11111, 0b11111, 0b10000, 0b11110, 0b10000, 0b11111, 0b11111],
    [0b01110, 0b11111, 0b10001, 0b10001, 0b11111, 0b11111, 0b10001],
    [0b10001, 0b11011, 0b11111, 0b11111, 0b10101, 0b10001, 0b10001],
];
/// The space is narrower than the letters.
const SPACE: i32 = 3;
const LOGO_WIDTH: i32 = (LETTERS as i32 - 1) * 6 + SPACE - 1;

const SCROLLER: &[u8] = concat!(
    "HELLO!   THIS IS LUNEO-BEAM, AND THIS SCREEN IS FREE.   PICK IT IN LUNEO AND YOUR DESKTOP OR YOUR GAMES APPEAR RIGHT HERE",
    "   ***   NO OPERATING SYSTEM INSIDE, JUST BARE METAL RUST ON A RASPBERRY PI   ***   PICTURE: EVERY LINE DRAWN FRESH FOR ",
    "EVERY FRAME   ***   MUSIC: ",
    env!("MUSIC_CREDIT"),
    "   ***   GREETINGS TO EVERYONE WHO STILL OWNS A REAL TUBE   ***   STAY A WHILE, THE MOON IS NICE TONIGHT ...            ",
)
.as_bytes();

pub const COLUMNS: usize = 26;
pub const ROWS: usize = 9;
/// Lines from row to row.
const PITCH: i32 = 10;
/// Where the values begin.
const TAB: usize = 9;

const LABEL: u32 = 0x50_C8FF;
pub const VALUE: u32 = 0xFF_FFFF;
const STATE: u32 = 0xFF_E040;

const STARS: usize = 72;
/// The widest screen in large pixels: below twice 320.
const MAX_WIDTH: usize = 640;

/// Rows of text; what doesn't fit is cut off.
pub struct Panel {
    cells: [[u8; COLUMNS]; ROWS],
    row: usize,
    column: usize,
}

impl Panel {
    pub const fn new() -> Self {
        Self { cells: [[b' '; COLUMNS]; ROWS], row: 0, column: 0 }
    }
}

impl Default for Panel {
    fn default() -> Self {
        Self::new()
    }
}

impl Write for Panel {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for c in s.bytes() {
            if c == b'\n' {
                (self.row, self.column) = (self.row + 1, 0);
            } else if let Some(cell) = self.cells.get_mut(self.row).and_then(|r| r.get_mut(self.column)) {
                *cell = c;
                self.column += 1;
            }
        }
        Ok(())
    }
}

pub struct Info {
    /// Blinks above the panel.
    pub state: &'static str,
    pub panel: Panel,
}

struct Star {
    x: i32,
    y: i32,
    color: u32,
}

/// One frame.
pub struct Scene<'a> {
    info: &'a Info,
    frame: u32,
    levels: [u8; VOICES],
    /// Large pixels: size in real ones, and how many.
    scale: (usize, usize),
    width: i32,
    /// Lines that taller screens have more, above everything.
    top: i32,
}

impl<'a> Scene<'a> {
    /// `levels`: how loud the voices of the tune are now.
    pub fn new(info: &'a Info, (width, height): (usize, usize), frame: u32, levels: [u8; VOICES]) -> Self {
        // Console modes have wide pixels, 720x240 narrow ones: about the same size on every screen.
        let scale = ((width / 320).max(1), (height / 240).max(1));
        let (width, height) = ((width / scale.0).min(MAX_WIDTH) as i32, (height / scale.1) as i32);
        // Room for multiples; the jump every 51 days at 60 Hz doesn't matter.
        let frame = frame % (1 << 28);
        Self { info, frame, levels, scale, width, top: (height - 240) / 2 }
    }

    /// Draws the lines from `first` on, as many as `lines` yields.
    pub fn draw<'l>(&self, first: usize, lines: impl Iterator<Item = &'l mut [u32]>) {
        let mut large = [0; MAX_WIDTH];
        let large = &mut large[..self.width as usize];
        let mut drawn = None;
        for (i, line) in lines.enumerate() {
            let y = (first + i) / self.scale.1;
            if drawn != Some(y) {
                self.line(y as i32, large);
                drawn = Some(y);
            }
            line.fill(0);
            for (to, &color) in line.chunks_mut(self.scale.0).zip(&*large) {
                to.fill(color);
            }
        }
    }

    fn line(&self, y: i32, line: &mut [u32]) {
        line.fill(0);
        let y = y - self.top;
        let horizon = 184 + sine(self.frame / 37, 2);
        if y < horizon {
            self.stars(y, line);
            self.moon(y, line);
            self.logo(y, line);
            self.panel(y, line);
            self.state(y, line);
        } else {
            self.ground(y - horizon, line);
        }
        self.scroller(y, line);
    }

    /// Three layers, the near ones faster and brighter.
    fn stars(&self, y: i32, line: &mut [u32]) {
        for i in 0..STARS as u32 {
            let star = self.star(i);
            if star.y == y
                && let Some(p) = line.get_mut(star.x as usize)
            {
                *p = star.color;
            }
        }
    }

    fn star(&self, i: u32) -> Star {
        // Knuth's multiplicative hash: scattered, the same in every frame.
        let hash = (i + 1).wrapping_mul(2_654_435_761);
        let layer = i % 3;
        let way = [self.frame / 4, self.frame / 2, self.frame][layer as usize];
        let width = self.width as u32;
        let x = width - 1 - (hash >> 16).wrapping_add(way) % width;
        let y = (hash & 0xFFFF) as i32 * (180 + self.top) / 0x1_0000 - self.top;
        Star { x: x as i32, y, color: [0x50_5078, 0x80_80B0, 0xC0_C0E0][layer as usize] }
    }

    fn moon(&self, y: i32, line: &mut [u32]) {
        let radius = 31;
        let (cx, cy) = (self.width / 2 + sine(self.frame / 9, 40), 40 + sine(self.frame / 7, 3));
        let dy = y - cy;
        // Gaps that widen towards the bottom.
        if dy.abs() > radius || (dy > 2 && (dy - 2) % 7 < 1 + dy / 8) {
            return;
        }
        let color = mix(0x90_F0FF, 0x50_30D0, dy + radius, 2 * radius);
        for dx in -radius..=radius {
            if dx * dx + dy * dy <= radius * radius {
                let crater = |x: i32, y: i32, r: i32| (dx - x) * (dx - x) + (dy - y) * (dy - y) <= r * r;
                let dark = crater(-12, -14, 5) || crater(9, -20, 3) || crater(16, -5, 4);
                put(line, cx + dx, if dark { mix(color, 0, 1, 4) } else { color });
            }
        }
    }

    fn logo(&self, y: i32, line: &mut [u32]) {
        let size = (self.width * 7 / 8 / LOGO_WIDTH).clamp(1, 4);
        // The whole name floats, and the drum makes it hop.
        let y0 = 28 + sine(self.frame, 4) - self.levels[3] as i32 / 80;
        let x0 = (self.width - LOGO_WIDTH * size) / 2 + sine(self.frame * 2 / 3, 6);
        for (dx, dy, shadow) in [(2, 2, true), (0, 0, false)] {
            let row = y - y0 - dy;
            if !(0..7 * size).contains(&row) {
                continue;
            }
            // Rainbow colours run down through the letters.
            let color = if shadow { 0x18_0830 } else { sunset(row * 256 / (7 * size) - self.frame as i32 * 2) };
            let mut x = x0 + dx;
            for letter in &LOGO {
                let bits = letter[(row / size) as usize];
                let columns = if letter == &[0; 7] { SPACE } else { 6 };
                for column in (0..columns.min(5)).filter(|c| bits >> (4 - c) & 1 == 1) {
                    for i in 0..size {
                        put(line, x + column * size + i, color);
                    }
                }
                x += columns * size;
            }
        }
    }

    fn state(&self, y: i32, line: &mut [u32]) {
        if self.frame % 64 < 44 {
            let x = (self.width - self.info.state.len() as i32 * 8) / 2 + self.drift();
            text(line, x, y - 72, self.info.state.as_bytes(), |_| STATE);
        }
    }

    fn panel(&self, y: i32, line: &mut [u32]) {
        let y = y - 87 - sine(self.frame / 23, 2);
        let x = (self.width - COLUMNS as i32 * 8) / 2 + self.drift();
        // Two lines whose colours run, as on a C64.
        if y == -4 || y == ROWS as i32 * PITCH {
            for i in 0..COLUMNS as i32 * 8 {
                let direction = if y < 0 { 3 } else { -3 };
                put(line, x + i, sunset(i * 2 + self.frame as i32 * direction));
            }
        }
        if let Some(row) = usize::try_from(y / PITCH).ok().filter(|&r| y >= 0 && r < ROWS) {
            // No stars behind the text.
            for i in -4..COLUMNS as i32 * 8 + 4 {
                put(line, x + i, 0);
            }
            text(line, x, y % PITCH, &self.info.panel.cells[row], |column| if column < TAB { LABEL } else { VALUE });
        }
    }

    /// Slowly to and fro.
    fn drift(&self) -> i32 {
        sine(self.frame / 31, (self.width / 2 - COLUMNS as i32 * 4 - self.width / 16).clamp(0, 16))
    }

    /// A grid that comes closer; it lights up with the bass.
    fn ground(&self, y: i32, line: &mut [u32]) {
        let depth = y + 1;
        if y == 0 {
            line.fill(0xFF_60C0);
            return;
        }
        let far = |depth: i32| (1800 / depth + (self.frame / 2 % 32) as i32) / 32;
        let level = 40 + depth * 5 + self.levels[2] as i32 / 4;
        let color = mix(0x18_0030, 0xF0_38E0, level.min(255), 255);
        let sky = mix(0x20_0838, 0x08_0010, depth.min(60), 60);
        let across = far(depth) != far(depth + 1);
        let column = |x: i32| ((x - self.width / 2) * 12).div_euclid(depth + 6);
        for (x, p) in line.iter_mut().enumerate() {
            let along = column(x as i32) / 8 != column(x as i32 + 1) / 8;
            *p = if across || along { color } else { sky };
        }
    }

    fn scroller(&self, y: i32, line: &mut [u32]) {
        const SIZE: i32 = 2;
        let base = 197;
        if !(base - 8..base + 8 * SIZE + 8).contains(&y) {
            return;
        }
        let length = SCROLLER.len() as u32 * 8 * SIZE as u32;
        // Begins at the right edge.
        let start = self.frame % (length + self.width as u32);
        for x in 0..self.width {
            let row = y - base - sine(x as u32 + self.frame * 3, 6);
            let at = start as i32 - self.width + x;
            if !(0..8 * SIZE + 1).contains(&row) || !(0..length as i32).contains(&at) {
                continue;
            }
            let lit = |row: i32, at: i32| {
                let (character, column) = (at / SIZE / 8, at / SIZE % 8);
                (0..8 * SIZE).contains(&row) && at >= 0 && glyph(SCROLLER[character as usize], row / SIZE) >> column & 1 == 1
            };
            if lit(row, at) {
                line[x as usize] = mix(0xFF_FF90, 0xFF_7030, row, 8 * SIZE);
            } else if lit(row - 1, at - 1) {
                line[x as usize] = 0;
            }
        }
    }
}

fn glyph(c: u8, row: i32) -> u8 {
    c.checked_sub(b' ').and_then(|c| FONT.get(c as usize * 8 + row as usize)).copied().unwrap_or(0)
}

/// The line `row` of a text, which begins at `x`.
fn text(line: &mut [u32], x: i32, row: i32, text: &[u8], color: impl Fn(usize) -> u32) {
    if !(0..8).contains(&row) {
        return;
    }
    for (column, &c) in text.iter().enumerate() {
        let bits = glyph(c, row);
        for i in (0..8).filter(|i| bits >> i & 1 == 1) {
            put(line, x + column as i32 * 8 + i, color(column));
        }
    }
}

fn put(line: &mut [u32], x: i32, color: u32) {
    if let Some(p) = usize::try_from(x).ok().and_then(|x| line.get_mut(x)) {
        *p = color;
    }
}

/// From `a` to `b` by `part`/`of`.
fn mix(a: u32, b: u32, part: i32, of: i32) -> u32 {
    [16, 8, 0].iter().fold(0, |color, shift| {
        let (a, b) = ((a >> shift & 255) as i32, (b >> shift & 255) as i32);
        color | ((a + (b - a) * part / of) as u32) << shift
    })
}

/// A round of warm colours, 256 steps.
fn sunset(at: i32) -> u32 {
    const COLORS: [u32; 4] = [0xFF_F060, 0xFF_8020, 0xF0_2080, 0xB0_50FF];
    let at = at & 255;
    let i = at as usize / 64;
    mix(COLORS[i], COLORS[(i + 1) % 4], at % 64, 64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info() -> Info {
        let mut panel = Panel::new();
        for i in 0..ROWS + 2 {
            writeln!(panel, "Label    value {i} and much more than fits").unwrap();
        }
        Info { state: "WAITING FOR AN ADDRESS", panel }
    }

    /// Any screen at any time, also after months and with sizes nobody has.
    #[test]
    fn draws_every_size() {
        let info = info();
        for (width, height) in [(720, 480), (720, 576), (1280, 720), (256, 240), (384, 288), (720, 240), (1920, 1080), (100, 60), (639, 240)] {
            for frame in [0, 1, 77, 1000, 12_345, 1 << 31, u32::MAX] {
                let mut pixels = vec![1; width * height];
                Scene::new(&info, (width, height), frame, [255; VOICES]).draw(0, pixels.chunks_mut(width));
                assert!(pixels.iter().all(|&p| p != 1 && p <= 0xFF_FFFF));
            }
        }
    }

    #[test]
    fn slices_join() {
        let info = info();
        let (width, height) = (720, 576);
        let scene = Scene::new(&info, (width, height), 500, [100; VOICES]);
        let mut whole = vec![0; width * height];
        scene.draw(0, whole.chunks_mut(width));
        let mut parts = vec![0; width * height];
        for (i, part) in parts.chunks_mut(width * 7).enumerate() {
            scene.draw(i * 7, part.chunks_mut(width));
        }
        assert!(whole == parts);
    }

    /// No pixel stays bright: that would burn in.
    #[test]
    fn nothing_stays() {
        let info = info();
        let (width, height) = (360, 288);
        let frames: Vec<u32> = (0..60).map(|i| i * 397).collect();
        let mut sum = vec![0; width * height];
        for &frame in &frames {
            let mut pixels = vec![0; width * height];
            Scene::new(&info, (width, height), frame, [0; VOICES]).draw(0, pixels.chunks_mut(width));
            for (sum, p) in sum.iter_mut().zip(pixels) {
                *sum += p >> 8 & 255;
            }
        }
        let (at, most) = sum.iter().enumerate().max_by_key(|(_, s)| **s).unwrap();
        let most = most / frames.len() as u32;
        assert!(most < 190, "{most} on average at {},{}", at % width, at / width);
    }
}
