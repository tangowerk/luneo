//! Mirroring (B-156, SPEC 2026-12-17): `[[output]] mirror = "<source>"` makes an output show
//! another output's picture. The mirroring output leaves the screens (its workspaces are guests on
//! the others, as when it is unplugged, and come home when the mirroring ends) and has no wl_output;
//! its head keeps drawing the source's elements, scaled to fit whole and centred (dark bars where
//! the shapes differ). Drawn anew at the mirror's own size, not a copy of the source's frame.

use smithay::backend::renderer::element::Id;
use smithay::backend::renderer::element::utils::{Relocate, RelocateRenderElement, RescaleRenderElement};
use smithay::output::Output;
use smithay::utils::{Physical, Point, Scale};

use crate::gfx::Gfx;
use crate::state::Wm;
use crate::udev::DrmElement;

smithay::backend::renderer::element::render_elements! {
    pub MirrorElement<R> where R: Gfx;
    Shown=RelocateRenderElement<RescaleRenderElement<DrmElement<R>>>,
}

/// An output's size in physical pixels as its elements see it (rotation applied).
fn physical(output: &Output) -> (f64, f64) {
    let (w, h) = crate::screens::size_of(output);
    let s = output.current_scale().fractional_scale();
    (w as f64 * s, h as f64 * s)
}

/// The factor and offset that fit a `src` picture whole and centred into `dst` (physical px).
pub fn fit(src: (f64, f64), dst: (f64, f64)) -> (f64, (i32, i32)) {
    if src.0 <= 0.0 || src.1 <= 0.0 || dst.0 <= 0.0 || dst.1 <= 0.0 {
        return (1.0, (0, 0));
    }
    let f = (dst.0 / src.0).min(dst.1 / src.1);
    let x = ((dst.0 - src.0 * f) / 2.0).round() as i32;
    let y = ((dst.1 - src.1 * f) / 2.0).round() as i32;
    (f, (x, y))
}

/// Which output `output` mirrors: the first other one its `sel` names that mirrors nothing
/// itself (`mirrors` says which of `all` want to mirror). None: it extends.
pub fn source_of(output: &Output, sel: Option<&str>, all: &[(Output, bool)]) -> Option<Output> {
    let sel = sel?;
    all.iter().find(|(o, mirrors)| o != output && !mirrors && crate::screens::output_named(o, sel)).map(|(o, _)| o.clone())
}

/// Where `src`'s picture lies in `target`: offset (physical) and factor (for blur.rs).
pub fn place(target: &Output, src: &Output) -> ((f64, f64), f64) {
    let (f, (x, y)) = fit(physical(src), physical(target));
    ((x as f64, y as f64), f)
}

/// What `target` shows of `src`: the source's picture (the lock or the desktop, with the pointer
/// while it is on the source), fitted into the target.
pub fn elements<R: Gfx>(wm: &mut Wm, renderer: &mut R, target: &Output, src: &Output, fs_bg: Id) -> Vec<MirrorElement<R>> {
    let active = wm.output.as_ref() == Some(src);
    let inner: Vec<DrmElement<R>> = if wm.lock.locked {
        let mut v = Vec::new();
        if active {
            v.extend(crate::udev::cursor_elements(wm, renderer, src.current_scale().fractional_scale(), 1.0));
        }
        v.extend(crate::lock::elements(wm, renderer, src).into_iter().map(DrmElement::from));
        v
    } else {
        crate::udev::elements(wm, renderer, src, active, fs_bg, true)
    };
    let (f, (x, y)) = fit(physical(src), physical(target));
    let at: Point<i32, Physical> = (x, y).into();
    inner
        .into_iter()
        .map(|e| {
            let scaled = RescaleRenderElement::from_element(e, Point::default(), Scale::from(f));
            MirrorElement::from(RelocateRenderElement::from_element(scaled, at, Relocate::Relative))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fits_whole_and_centred() {
        // A 16:10 laptop on a 16:9 beamer: full height, bars left and right.
        let (f, at) = fit((2880.0, 1800.0), (1920.0, 1080.0));
        assert!((f - 0.6).abs() < 1e-9);
        assert_eq!(at, (96, 0));
        // Same shape: fills it.
        assert_eq!(fit((1920.0, 1080.0), (3840.0, 2160.0)), (2.0, (0, 0)));
        // Ultrawide on 16:10: full width, bars top and bottom.
        let (f, at) = fit((3440.0, 1440.0), (1920.0, 1200.0));
        assert!((f - 1920.0 / 3440.0).abs() < 1e-9);
        assert_eq!(at, (0, 198));
        assert_eq!(fit((0.0, 0.0), (1920.0, 1080.0)), (1.0, (0, 0)));
    }
}
