//! Variant: own GPU renderer on Vulkan, presenting own dmabufs with explicit sync.
//! Shapes are SDF quads, text is drawn from glyph outlines on the GPU (no glyph bitmaps).
//! `--floor`: clear only (the cost of Vulkan + dmabuf presentation without any content).

mod gpu;
mod text;

use std::time::Duration;

use cosmic_text::{Attrs, Buffer, Family, FontSystem, Metrics, Shaping, Weight, fontdb};
use gpu::{Buf, Gpu, Push, Target};
use spike_common::{
    Draw, Font, GpuFrame, GpuPainter, Model, NewImage, Painter, Rgba, Surf, Theme, paint_surface, palette,
};
use text::GlyphCache;

/// Same font set as the CPU variant.
const FONT_FILES: &[&str] = &[
    "/usr/share/fonts/TTF/JetBrainsMonoNerdFont-Regular.ttf",
    "/usr/share/fonts/TTF/JetBrainsMonoNerdFont-Bold.ttf",
    "/usr/share/fonts/Adwaita/AdwaitaSans-Regular.ttf",
];

#[repr(C)]
#[derive(Clone, Copy)]
struct Inst {
    rect: [f32; 4],
    color: [f32; 4],
    a: [f32; 4],
    b: [f32; 4],
}

/// Collects the instances of one frame; logical coordinates in, physical pixels out.
struct Canvas<'a> {
    out: &'a mut Vec<Inst>,
    s: f32,
    fonts: &'a mut FontSystem,
    glyphs: &'a mut GlyphCache,
    alpha: f32,
}

impl Canvas<'_> {
    fn color(&self, c: Rgba) -> [f32; 4] {
        let a = c.3 as f32 / 255.0 * self.alpha;
        [c.0 as f32 / 255.0 * a, c.1 as f32 / 255.0 * a, c.2 as f32 / 255.0 * a, a]
    }

    fn shape(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, bw: f32, c: Rgba) {
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        let s = self.s;
        let color = self.color(c);
        self.out.push(Inst { rect: [x * s, y * s, w * s, h * s], color, a: [0.0, r * s, bw * s, 0.0], b: [0.0; 4] });
    }

    fn layout(&mut self, text: &str, f: Font, wrap: Option<f32>, line_h: f32) -> Buffer {
        let s = self.s;
        let mut buf = Buffer::new(self.fonts, Metrics::new(f.size * s, f.size * line_h * s));
        buf.set_size(wrap.map(|w| w * s), None);
        let weight = if f.bold { Weight::BOLD } else { Weight::NORMAL };
        let attrs = Attrs::new().family(Family::Name(f.family)).weight(weight);
        buf.set_text(text, &attrs, Shaping::Advanced, None);
        buf.shape_until_scroll(self.fonts, false);
        buf
    }
}

impl Draw for Canvas<'_> {
    fn rect(&mut self, x: f32, y: f32, w: f32, h: f32, c: Rgba) {
        self.shape(x, y, w, h, 0.0, 0.0, c);
    }
    fn rrect(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, c: Rgba) {
        self.shape(x, y, w, h, r, 0.0, c);
    }
    fn rrect_border(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, bw: f32, c: Rgba) {
        self.shape(x, y, w, h, r, bw, c);
    }
    fn set_alpha(&mut self, a: f32) {
        self.alpha = a;
    }
    fn measure(&mut self, text: &str, f: Font) -> f32 {
        let buf = self.layout(text, f, None, 1.3);
        buf.layout_runs().map(|r| r.line_w).fold(0.0, f32::max) / self.s
    }
    fn text_at(&mut self, x: f32, top: f32, text: &str, f: Font, c: Rgba, wrap: Option<f32>, line_h: f32) -> (f32, f32) {
        let s = self.s;
        let buf = self.layout(text, f, wrap, line_h);
        let (ox, oy) = ((x * s).round(), (top * s).round());
        let color = self.color(c);
        let (mut wmax, mut hmax) = (0.0f32, 0.0f32);
        for run in buf.layout_runs() {
            wmax = wmax.max(run.line_w);
            hmax = run.line_top + run.line_height;
            for g in run.glyphs {
                let Some(info) = self.glyphs.get(self.fonts, g.font_id, g.glyph_id, g.font_weight) else { continue };
                // Same placement as the CPU variant: subpixel x, baseline snapped to whole pixels.
                let gx = ox + g.x + g.font_size * g.x_offset;
                let gy = (oy + run.line_y + g.y - g.font_size * g.y_offset).trunc();
                let ppe = g.font_size / info.upem;
                let [x0, y0, x1, y1] = info.bbox;
                let rect = [gx + x0 * ppe - 1.0, gy - y1 * ppe - 1.0, (x1 - x0) * ppe + 2.0, (y1 - y0) * ppe + 2.0];
                self.out.push(Inst { rect, color, a: [1.0, info.header as f32, ppe, 0.0], b: [gx, gy, 0.0, 0.0] });
            }
        }
        (wmax / s, hmax / s)
    }
}

struct Slot {
    id: u64,
    which: Surf,
    target: Target,
}

struct Vk {
    floor: bool,
    gpu: Option<Gpu>,
    fonts: FontSystem,
    glyphs: GlyphCache,
    /// Glyph data on the GPU and how much of `glyphs.data` it holds.
    glyph_buf: Option<Buf>,
    uploaded: usize,
    insts: Vec<Inst>,
    slots: Vec<Slot>,
    next_id: u64,
    freed: Vec<u64>,
}

impl Vk {
    fn new(floor: bool) -> Self {
        let mut db = fontdb::Database::new();
        for f in FONT_FILES {
            db.load_font_file(f).ok();
        }
        Vk {
            floor,
            gpu: None,
            fonts: FontSystem::new_with_locale_and_db("en-US".into(), db),
            glyphs: GlyphCache::default(),
            glyph_buf: None,
            uploaded: 0,
            insts: Vec::new(),
            slots: Vec::new(),
            next_id: 0,
            freed: Vec::new(),
        }
    }

    /// Appends new glyph data; grows the buffer (after the GPU is idle) when full.
    fn upload_glyphs(&mut self) {
        let gpu = self.gpu.as_ref().unwrap();
        let need = self.glyphs.data.len().max(1) * 16;
        if self.glyph_buf.as_ref().is_none_or(|b| b.size < need) {
            if let Some(old) = self.glyph_buf.take() {
                gpu.wait_idle();
                gpu.destroy_buf(old);
            }
            self.glyph_buf = Some(gpu.create_buf(need.next_power_of_two().max(64 * 1024)).expect("glyph buffer"));
            self.uploaded = 0;
        }
        let b = self.glyph_buf.as_ref().unwrap();
        gpu.write_buf(b, self.uploaded, &self.glyphs.data[self.uploaded..]);
        self.uploaded = self.glyphs.data.len();
    }
}

impl Painter for Vk {
    fn gpu(&mut self) -> Option<&mut dyn GpuPainter> {
        Some(self)
    }
}

impl GpuPainter for Vk {
    fn init(&mut self, main_device: u64, modifiers: &[u64]) -> Result<(), String> {
        self.gpu = Some(Gpu::new(main_device, modifiers)?);
        Ok(())
    }

    fn render(&mut self, which: Surf, model: &Model, theme: Theme, w: u32, h: u32, scale: f64) -> GpuFrame {
        // Build the frame first (CPU), then pick a target.
        self.insts.clear();
        if !self.floor {
            let s = scale as f32;
            let p = palette(theme);
            let mut c = Canvas { out: &mut self.insts, s, fonts: &mut self.fonts, glyphs: &mut self.glyphs, alpha: 1.0 };
            let (lw, lh) = (w as f32 / s, h as f32 / s);
            paint_surface(&mut c, which, model, &p, lw, lh);
            self.upload_glyphs();
        }

        let gpu = self.gpu.as_ref().expect("init first");
        // Retire targets of this surface with a stale size once the compositor let go of them.
        let mut i = 0;
        while i < self.slots.len() {
            let s = &self.slots[i];
            if s.which == which && (s.target.w, s.target.h) != (w, h) && gpu.is_free(&s.target) {
                let s = self.slots.swap_remove(i);
                self.freed.push(s.id);
                gpu.destroy_target(s.target);
            } else {
                i += 1;
            }
        }
        // Reuse a released target of the right size, else create one (double buffering in practice).
        let fits = |s: &Slot| s.which == which && (s.target.w, s.target.h) == (w, h);
        let (idx, new) = match self.slots.iter().position(|s| fits(s) && gpu.is_free(&s.target)) {
            Some(i) => (i, None),
            None if self.slots.iter().filter(|s| fits(s)).count() >= 2 => {
                // Both busy: wait for the older one instead of growing.
                let i = self.slots.iter().position(fits).unwrap();
                gpu.wait_free(&self.slots[i].target, Duration::from_millis(100));
                (i, None)
            }
            None => {
                let (target, planes, timeline) = gpu.create_target(w, h).expect("render target");
                let new = NewImage { w, h, modifier: target.modifier, planes, timeline };
                self.next_id += 1;
                self.slots.push(Slot { id: self.next_id, which, target });
                (self.slots.len() - 1, Some(new))
            }
        };

        let slot = &mut self.slots[idx];
        let n = self.insts.len();
        if n > 0 {
            let need = n * std::mem::size_of::<Inst>();
            if slot.target.insts.as_ref().is_none_or(|b| b.size < need) {
                if let Some(old) = slot.target.insts.take() {
                    gpu.destroy_buf(old); // target is free: no frame uses it
                }
                slot.target.insts = Some(gpu.create_buf(need.next_power_of_two().max(4096)).expect("instance buffer"));
            }
            gpu.write_buf(slot.target.insts.as_ref().unwrap(), 0, &self.insts);
        }
        let push = Push {
            size: [w as f32, h as f32],
            insts: slot.target.insts.as_ref().map_or(0, |b| b.addr),
            glyphs: self.glyph_buf.as_ref().map_or(0, |b| b.addr),
        };
        let clear = if self.floor { [0.0, 0.0, 0.0, 1.0] } else { [0.0; 4] };
        let (acquire, release) = gpu.render(&mut slot.target, clear, |_, cmd| {
            if n > 0 {
                gpu.draw(cmd, w, h, &push, n as u32);
            }
        });
        GpuFrame { id: slot.id, new, acquire, release }
    }

    fn take_freed(&mut self) -> Vec<u64> {
        std::mem::take(&mut self.freed)
    }

    fn hide(&mut self) {
        let Some(gpu) = &self.gpu else { return };
        // The surfaces are already destroyed; give the compositor a moment to let go.
        for s in &self.slots {
            gpu.wait_free(&s.target, Duration::from_millis(50));
        }
        gpu.wait_idle();
        for s in self.slots.drain(..) {
            gpu.destroy_target(s.target);
        }
    }
}

fn main() {
    let floor = std::env::args().any(|a| a == "--floor");
    spike_common::run("vk", Vk::new(floor));
}
