//! The annotation document: objects in image pixel coordinates, an optional crop, undo history.
//! The same model is drawn on screen (GPU) and exported (CPU), and agents send it as JSON.

use luneo_render::Rgba;
use serde::Deserialize;

pub type Pt = (f32, f32);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    Select,
    Arrow,
    Rect,
    Pen,
    Text,
    Number,
    Pixelate,
    Highlight,
    Crop,
}

impl Tool {
    pub const ALL: [Tool; 9] =
        [Tool::Select, Tool::Arrow, Tool::Rect, Tool::Pen, Tool::Text, Tool::Number, Tool::Pixelate, Tool::Highlight, Tool::Crop];

    pub fn key(self) -> char {
        match self {
            Tool::Select => 'v',
            Tool::Arrow => 'a',
            Tool::Rect => 'r',
            Tool::Pen => 'p',
            Tool::Text => 't',
            Tool::Number => 'n',
            Tool::Pixelate => 'b',
            Tool::Highlight => 'h',
            Tool::Crop => 'c',
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Tool::Select => "Select",
            Tool::Arrow => "Arrow",
            Tool::Rect => "Rectangle",
            Tool::Pen => "Pen",
            Tool::Text => "Text",
            Tool::Number => "Number",
            Tool::Pixelate => "Pixelate",
            Tool::Highlight => "Highlighter",
            Tool::Crop => "Crop",
        }
    }

    /// Nerd Font icon.
    pub fn icon(self) -> &'static str {
        match self {
            Tool::Select => "\u{f0485}",    // cursor-default-outline
            Tool::Arrow => "\u{f005c}",     // arrow-top-right
            Tool::Rect => "\u{f0e5f}",      // rectangle-outline
            Tool::Pen => "\u{f03eb}",       // pencil
            Tool::Text => "\u{f0284}",      // format-text
            Tool::Number => "\u{f0ca0}",    // numeric-1-circle
            Tool::Pixelate => "\u{f00b5}",  // blur
            Tool::Highlight => "\u{f0652}", // marker
            Tool::Crop => "\u{f019e}",      // crop
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Shape {
    Arrow { from: Pt, to: Pt },
    Rect { r: [f32; 4] },
    Pen { pts: Vec<Pt> },
    Text { at: Pt, text: String },
    Number { at: Pt, n: u32 },
    Pixelate { r: [f32; 4] },
    Highlight { from: Pt, to: Pt },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Obj {
    pub shape: Shape,
    pub color: Rgba,
    /// Stroke width in image pixels (text: font size = `width` × TEXT_PER_WIDTH).
    pub width: f32,
}

/// Font size per stroke width unit for text; marker radius per stroke width.
pub const TEXT_PER_WIDTH: f32 = 5.5;
pub const MARKER_PER_WIDTH: f32 = 3.6;
/// Highlighter stroke per stroke width.
pub const HIGHLIGHT_PER_WIDTH: f32 = 4.5;

/// Rect with positive size from two corners.
pub fn norm(a: Pt, b: Pt) -> [f32; 4] {
    [a.0.min(b.0), a.1.min(b.1), (a.0 - b.0).abs(), (a.1 - b.1).abs()]
}

fn dist_seg(p: Pt, a: Pt, b: Pt) -> f32 {
    let (bx, by) = (b.0 - a.0, b.1 - a.1);
    let (px, py) = (p.0 - a.0, p.1 - a.1);
    let l = bx * bx + by * by;
    let t = if l > 0.0 { ((px * bx + py * by) / l).clamp(0.0, 1.0) } else { 0.0 };
    ((px - bx * t).powi(2) + (py - by * t).powi(2)).sqrt()
}

fn in_rect(p: Pt, r: [f32; 4], m: f32) -> bool {
    p.0 >= r[0] - m && p.0 <= r[0] + r[2] + m && p.1 >= r[1] - m && p.1 <= r[1] + r[3] + m
}

impl Obj {
    /// Whether `p` (image px) touches the object; `tol` in image px. `text_box`: measured text size.
    pub fn hit(&self, p: Pt, tol: f32, text_box: Option<(f32, f32)>) -> bool {
        let w = self.width / 2.0 + tol;
        match &self.shape {
            Shape::Arrow { from, to } => dist_seg(p, *from, *to) <= w + self.width,
            Shape::Highlight { from, to } => dist_seg(p, *from, *to) <= self.width * HIGHLIGHT_PER_WIDTH / 2.0 + tol,
            Shape::Rect { r } => {
                in_rect(p, *r, w) && !in_rect(p, [r[0] + w, r[1] + w, r[2] - 2.0 * w, r[3] - 2.0 * w], 0.0)
            }
            Shape::Pixelate { r } => in_rect(p, *r, tol),
            Shape::Pen { pts } => {
                pts.windows(2).any(|s| dist_seg(p, s[0], s[1]) <= w) || pts.first().is_some_and(|a| dist_seg(p, *a, *a) <= w)
            }
            Shape::Text { at, .. } => {
                let (tw, th) = text_box.unwrap_or((self.width * TEXT_PER_WIDTH, self.width * TEXT_PER_WIDTH));
                in_rect(p, [at.0, at.1, tw, th], tol)
            }
            Shape::Number { at, .. } => dist_seg(p, *at, *at) <= self.width * MARKER_PER_WIDTH + tol,
        }
    }

    pub fn translate(&mut self, dx: f32, dy: f32) {
        let mv = |p: &mut Pt| {
            p.0 += dx;
            p.1 += dy;
        };
        match &mut self.shape {
            Shape::Arrow { from, to } | Shape::Highlight { from, to } => {
                mv(from);
                mv(to);
            }
            Shape::Rect { r } | Shape::Pixelate { r } => {
                r[0] += dx;
                r[1] += dy;
            }
            Shape::Pen { pts } => pts.iter_mut().for_each(mv),
            Shape::Text { at, .. } | Shape::Number { at, .. } => mv(at),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Doc {
    pub objs: Vec<Obj>,
    /// Crop rectangle in image px (export size).
    pub crop: Option<[f32; 4]>,
}

impl Doc {
    pub fn next_number(&self) -> u32 {
        self.objs.iter().filter_map(|o| if let Shape::Number { n, .. } = o.shape { Some(n) } else { None }).max().unwrap_or(0) + 1
    }
}

/// Undo/redo over whole document states (documents are small).
#[derive(Default)]
pub struct History {
    undo: Vec<Doc>,
    redo: Vec<Doc>,
}

impl History {
    /// Call before changing `doc`.
    pub fn push(&mut self, doc: &Doc) {
        self.undo.push(doc.clone());
        self.redo.clear();
        if self.undo.len() > 200 {
            self.undo.remove(0);
        }
    }
    pub fn undo(&mut self, doc: &mut Doc) -> bool {
        let Some(d) = self.undo.pop() else { return false };
        self.redo.push(std::mem::replace(doc, d));
        true
    }
    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }
    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }
    /// Drops the last change without a redo entry (an empty text object that was never kept).
    pub fn discard(&mut self, doc: &mut Doc) {
        if let Some(d) = self.undo.pop() {
            *doc = d;
        }
    }
    pub fn redo(&mut self, doc: &mut Doc) -> bool {
        let Some(d) = self.redo.pop() else { return false };
        self.undo.push(std::mem::replace(doc, d));
        true
    }
}

/// Stroke width unit for an image: thin lines stay visible on large screenshots.
pub fn unit(w: u32, h: u32) -> f32 {
    (w.max(h) as f32 / 1200.0).clamp(1.0, 4.0)
}

/// Stroke widths S/M/L in image px.
pub fn widths(u: f32) -> [f32; 3] {
    [2.0 * u, 3.5 * u, 6.0 * u]
}

/// Palette: theme accent first.
pub fn colors(accent: Rgba) -> [Rgba; 6] {
    [accent, Rgba::hex(0xe5484d), Rgba::hex(0xf5c400), Rgba::hex(0x30a46c), Rgba::hex(0x3e8ef7), Rgba::hex(0xffffff)]
}

// ---- JSON (agents, --objects) ----

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct JsonDoc {
    pub objects: Vec<JsonObj>,
    pub crop: Option<[f32; 4]>,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "lowercase", deny_unknown_fields)]
pub enum JsonShape {
    Arrow { from: Pt, to: Pt },
    Rect { rect: [f32; 4] },
    Pen { points: Vec<Pt> },
    Text { at: Pt, text: String },
    Number { at: Pt, n: Option<u32> },
    Pixelate { rect: [f32; 4] },
    Highlight { from: Pt, to: Pt },
}

#[derive(Deserialize)]
pub struct JsonObj {
    #[serde(flatten)]
    pub shape: JsonShape,
    /// Name (accent, red, yellow, green, blue, white, black) or `#rrggbb`.
    #[serde(default)]
    pub color: Option<String>,
    /// `s`, `m`, `l` or image pixels.
    #[serde(default)]
    pub width: Option<serde_json::Value>,
}

pub fn parse_color(s: &str, accent: Rgba) -> Result<Rgba, String> {
    Ok(match s.trim().to_ascii_lowercase().as_str() {
        "accent" => accent,
        "red" => Rgba::hex(0xe5484d),
        "yellow" => Rgba::hex(0xf5c400),
        "green" => Rgba::hex(0x30a46c),
        "blue" => Rgba::hex(0x3e8ef7),
        "white" => Rgba::hex(0xffffff),
        "black" => Rgba::hex(0x000000),
        h => {
            let h = h.trim_start_matches('#');
            let v = u32::from_str_radix(h, 16).ok().filter(|_| h.len() == 6).ok_or_else(|| format!("bad colour {s:?}"))?;
            Rgba::hex(v)
        }
    })
}

impl JsonDoc {
    pub fn into_doc(self, iw: u32, ih: u32, accent: Rgba) -> Result<Doc, String> {
        let ws = widths(unit(iw, ih));
        let mut doc = Doc { objs: Vec::new(), crop: self.crop };
        for o in self.objects {
            let color = match &o.color {
                Some(c) => parse_color(c, accent)?,
                None => Rgba::hex(0xe5484d),
            };
            let width = match &o.width {
                None => ws[1],
                Some(serde_json::Value::String(s)) => match s.as_str() {
                    "s" => ws[0],
                    "m" => ws[1],
                    "l" => ws[2],
                    _ => return Err(format!("bad width {s:?} (s, m, l or pixels)")),
                },
                Some(v) => v.as_f64().filter(|w| *w > 0.0 && *w <= 200.0).ok_or("bad width (s, m, l or pixels)")? as f32,
            };
            let shape = match o.shape {
                JsonShape::Arrow { from, to } => Shape::Arrow { from, to },
                JsonShape::Rect { rect } => Shape::Rect { r: norm((rect[0], rect[1]), (rect[0] + rect[2], rect[1] + rect[3])) },
                JsonShape::Pen { points } => Shape::Pen { pts: points },
                JsonShape::Text { at, text } => Shape::Text { at, text },
                JsonShape::Number { at, n } => Shape::Number { at, n: n.unwrap_or_else(|| doc.next_number()) },
                JsonShape::Pixelate { rect } => {
                    Shape::Pixelate { r: norm((rect[0], rect[1]), (rect[0] + rect[2], rect[1] + rect[3])) }
                }
                JsonShape::Highlight { from, to } => Shape::Highlight { from, to },
            };
            let color = if matches!(shape, Shape::Highlight { .. }) && o.color.is_none() { Rgba::hex(0xf5c400) } else { color };
            doc.objs.push(Obj { shape, color, width });
        }
        Ok(doc)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_parses() {
        let j = r##"{"objects":[{"type":"arrow","from":[1,2],"to":[30,40],"color":"blue"},
            {"type":"number","at":[5,5]},{"type":"number","at":[9,9]},{"type":"rect","rect":[10,10,-5,20],"width":"l"},
            {"type":"text","at":[0,0],"text":"hi","color":"#00ff00","width":3}], "crop":[0,0,50,50]}"##;
        let d: JsonDoc = serde_json::from_str(j).unwrap();
        let doc = d.into_doc(100, 100, Rgba::hex(0xff8800)).unwrap();
        assert_eq!(doc.objs.len(), 5);
        assert_eq!(doc.objs[2].shape, Shape::Number { at: (9.0, 9.0), n: 2 });
        assert_eq!(doc.objs[3].shape, Shape::Rect { r: [5.0, 10.0, 5.0, 20.0] });
        assert_eq!(doc.objs[4].color, Rgba::hex(0x00ff00));
        assert!(serde_json::from_str::<JsonDoc>(r#"{"objects":[{"type":"circle"}]}"#).is_err());
    }

    #[test]
    fn history() {
        let mut h = History::default();
        let mut d = Doc::default();
        h.push(&d);
        d.crop = Some([0.0; 4]);
        assert!(h.undo(&mut d));
        assert_eq!(d.crop, None);
        assert!(h.redo(&mut d));
        assert!(d.crop.is_some());
    }
}
