//! Image files: decode PNG/JPEG, export the annotated image as PNG, resample for display.

use std::io::Write;
use std::path::Path;

use crate::cpu;
use crate::model::Doc;
use crate::paint::{self, Src, Xf};

/// Straight RGBA.
#[derive(Clone)]
pub struct Img {
    pub w: u32,
    pub h: u32,
    pub px: Vec<u8>,
}

impl Img {
    pub fn src(&self) -> Src<'_> {
        Src { w: self.w, h: self.h, px: &self.px }
    }
}

/// Largest image accepted (pixels): 16k × 16k would be 1 GiB RGBA.
const MAX_PIXELS: u64 = 80_000_000;

pub fn load(path: &Path) -> Result<Img, String> {
    let data = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    decode(&data).map_err(|e| format!("{}: {e}", path.display()))
}

pub fn decode(data: &[u8]) -> Result<Img, String> {
    if data.starts_with(b"\x89PNG") {
        let mut dec = png::Decoder::new(std::io::Cursor::new(data));
        dec.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
        let mut r = dec.read_info().map_err(|e| e.to_string())?;
        let (w, h) = (r.info().width, r.info().height);
        if w as u64 * h as u64 > MAX_PIXELS {
            return Err("image too large".into());
        }
        let mut buf = vec![0; r.output_buffer_size().ok_or("png too large")?];
        let info = r.next_frame(&mut buf).map_err(|e| e.to_string())?;
        let n = (w * h) as usize;
        let px: Vec<u8> = match info.color_type {
            png::ColorType::Rgb => buf[..n * 3].chunks_exact(3).flat_map(|p| [p[0], p[1], p[2], 255]).collect(),
            png::ColorType::Rgba => buf[..n * 4].to_vec(),
            png::ColorType::Grayscale => buf[..n].iter().flat_map(|&g| [g, g, g, 255]).collect(),
            png::ColorType::GrayscaleAlpha => buf[..n * 2].chunks_exact(2).flat_map(|p| [p[0], p[0], p[0], p[1]]).collect(),
            _ => return Err("unsupported png".into()),
        };
        Ok(Img { w, h, px })
    } else if data.starts_with(&[0xff, 0xd8]) {
        use zune_jpeg::zune_core::{bytestream::ZCursor, colorspace::ColorSpace, options::DecoderOptions};
        let opts = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGBA).set_max_width(16384).set_max_height(16384);
        let mut dec = zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(data), opts);
        let px = dec.decode().map_err(|e| format!("jpeg: {e:?}"))?;
        let (w, h) = dec.dimensions().ok_or("jpeg without size")?;
        Ok(Img { w: w as u32, h: h as u32, px })
    } else {
        Err("not a PNG or JPEG image".into())
    }
}

/// Crop rectangle clamped to the image, in whole pixels (x, y, w, h).
pub fn crop_box(img: &Img, crop: Option<[f32; 4]>) -> (u32, u32, u32, u32) {
    let Some(c) = crop else { return (0, 0, img.w, img.h) };
    let x0 = c[0].round().clamp(0.0, img.w as f32) as u32;
    let y0 = c[1].round().clamp(0.0, img.h as f32) as u32;
    let x1 = (c[0] + c[2]).round().clamp(0.0, img.w as f32) as u32;
    let y1 = (c[1] + c[3]).round().clamp(0.0, img.h as f32) as u32;
    if x1 <= x0 + 1 || y1 <= y0 + 1 {
        return (0, 0, img.w, img.h);
    }
    (x0, y0, x1 - x0, y1 - y0)
}

/// The annotated (and cropped) image as straight RGBA.
pub fn render(img: &Img, doc: &Doc, fonts: &mut cpu::Fonts, unit: f32) -> Result<Img, String> {
    let mut pm = tiny_skia::Pixmap::new(img.w, img.h).ok_or("image size")?;
    // Premultiply into the pixmap.
    for (o, i) in pm.data_mut().chunks_exact_mut(4).zip(img.px.chunks_exact(4)) {
        let a = i[3] as u32;
        o[0] = ((i[0] as u32 * a + 127) / 255) as u8;
        o[1] = ((i[1] as u32 * a + 127) / 255) as u8;
        o[2] = ((i[2] as u32 * a + 127) / 255) as u8;
        o[3] = i[3];
    }
    {
        let mut c = cpu::Canvas { px: &mut pm, fonts };
        paint::draw_doc(&mut c, &doc.objs, Xf { k: 1.0, ox: 0.0, oy: 0.0 }, &img.src(), unit, None);
    }
    let (cx, cy, cw, ch) = crop_box(img, doc.crop);
    let mut px = Vec::with_capacity((cw * ch * 4) as usize);
    let data = pm.data();
    for y in cy..cy + ch {
        let row = (y * img.w + cx) as usize * 4;
        for p in data[row..row + cw as usize * 4].chunks_exact(4) {
            let a = p[3] as u32;
            if a == 0 {
                px.extend_from_slice(&[0, 0, 0, 0]);
            } else {
                px.extend_from_slice(&[
                    ((p[0] as u32 * 255 + a / 2) / a).min(255) as u8,
                    ((p[1] as u32 * 255 + a / 2) / a).min(255) as u8,
                    ((p[2] as u32 * 255 + a / 2) / a).min(255) as u8,
                    p[3],
                ]);
            }
        }
    }
    Ok(Img { w: cw, h: ch, px })
}

pub fn png_bytes(img: &Img) -> Result<Vec<u8>, String> {
    let opaque = img.px.chunks_exact(4).all(|p| p[3] == 255);
    let mut out = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut out, img.w, img.h);
        enc.set_color(if opaque { png::ColorType::Rgb } else { png::ColorType::Rgba });
        enc.set_depth(png::BitDepth::Eight);
        enc.set_compression(png::Compression::Fast);
        let mut w = enc.write_header().map_err(|e| e.to_string())?;
        if opaque {
            let rgb: Vec<u8> = img.px.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]).collect();
            w.write_image_data(&rgb).map_err(|e| e.to_string())?;
        } else {
            w.write_image_data(&img.px).map_err(|e| e.to_string())?;
        }
    }
    Ok(out)
}

/// Writes atomically (temp file + rename), so a reader never sees half a PNG.
pub fn write_png(img: &Img, path: &Path) -> Result<(), String> {
    let data = png_bytes(img)?;
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
    }
    let tmp = path.with_extension("png.part");
    let mut f = std::fs::File::create(&tmp).map_err(|e| format!("{}: {e}", tmp.display()))?;
    f.write_all(&data).map_err(|e| format!("{}: {e}", tmp.display()))?;
    drop(f);
    std::fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))
}

/// Part (`sx`, `sy`, `sw`, `sh` in source px, may reach outside) of `img` at `dw`×`dh` pixels, as
/// premultiplied RGBA: box average when shrinking, nearest pixel when enlarging (pixels stay
/// sharp for precise work). Outside the image is transparent.
pub fn view(img: &Img, sx: f64, sy: f64, sw: f64, sh: f64, dw: u32, dh: u32) -> Vec<u8> {
    let mut out = vec![0u8; (dw * dh * 4) as usize];
    let fx = sw / dw as f64;
    let fy = sh / dh as f64;
    let (iw, ih) = (img.w as i64, img.h as i64);
    for y in 0..dh as usize {
        let y0 = sy + y as f64 * fy;
        let y1 = y0 + fy;
        let (ya, yb) = (y0.floor() as i64, (y1.ceil() as i64).max(y0.floor() as i64 + 1));
        for x in 0..dw as usize {
            let x0 = sx + x as f64 * fx;
            let x1 = x0 + fx;
            let (xa, xb) = (x0.floor() as i64, (x1.ceil() as i64).max(x0.floor() as i64 + 1));
            let o = (y * dw as usize + x) * 4;
            if fx <= 1.0 && fy <= 1.0 {
                let (px, py) = (((x0 + x1) / 2.0).floor() as i64, ((y0 + y1) / 2.0).floor() as i64);
                if px < 0 || py < 0 || px >= iw || py >= ih {
                    continue;
                }
                let i = ((py * iw + px) * 4) as usize;
                let a = img.px[i + 3] as u32;
                out[o] = ((img.px[i] as u32 * a + 127) / 255) as u8;
                out[o + 1] = ((img.px[i + 1] as u32 * a + 127) / 255) as u8;
                out[o + 2] = ((img.px[i + 2] as u32 * a + 127) / 255) as u8;
                out[o + 3] = a as u8;
                continue;
            }
            let mut acc = [0u32; 4];
            let mut n = 0u32;
            for py in ya.max(0)..yb.min(ih) {
                let row = (py * iw) as usize * 4;
                for px in xa.max(0)..xb.min(iw) {
                    let i = row + px as usize * 4;
                    let a = img.px[i + 3] as u32;
                    acc[0] += img.px[i] as u32 * a / 255;
                    acc[1] += img.px[i + 1] as u32 * a / 255;
                    acc[2] += img.px[i + 2] as u32 * a / 255;
                    acc[3] += a;
                    n += 1;
                }
            }
            let total = ((xb - xa) * (yb - ya)).max(1) as u32;
            if n > 0 {
                for c in 0..4 {
                    out[o + c] = (acc[c] / total) as u8;
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn view_shrinks_and_grows() {
        let img = Img { w: 4, h: 2, px: [[255, 0, 0, 255], [0, 0, 255, 255]].repeat(4).concat() };
        let v = view(&img, 0.0, 0.0, 4.0, 2.0, 2, 1);
        assert_eq!(&v[..4], &[127, 0, 127, 255]);
        let v = view(&img, 0.0, 0.0, 2.0, 1.0, 4, 2);
        assert_eq!(&v[..8], &[255, 0, 0, 255, 255, 0, 0, 255]);
        // Outside the image: transparent.
        let v = view(&img, -4.0, 0.0, 4.0, 2.0, 2, 1);
        assert_eq!(&v[..4], &[0, 0, 0, 0]);
    }

    #[test]
    fn crop_clamps() {
        let img = Img { w: 10, h: 10, px: vec![0; 400] };
        assert_eq!(crop_box(&img, Some([-5.0, 2.0, 8.0, 50.0])), (0, 2, 3, 8));
        assert_eq!(crop_box(&img, Some([5.0, 5.0, 0.5, 0.5])), (0, 0, 10, 10));
    }
}
