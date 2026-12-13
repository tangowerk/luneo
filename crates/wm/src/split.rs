//! Two outputs in one host window (W5 test bed, `LUNEO_WM_SPLIT=2`): the nested window is
//! split into a left output LUNEO-1 and a right output LUNEO-2, side by side as on a desk.
//! Cameras, the pointer crossing over, windows sent across and hotplug (Super+Ctrl+Alt+O takes
//! LUNEO-2 away and brings it back) can be tested in the wm guest; the VM has one head only.

use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::element::utils::{CropRenderElement, Relocate, RelocateRenderElement};
use smithay::backend::renderer::element::Id;
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::output::{Mode, Output, PhysicalProperties, Scale, Subpixel};
use smithay::reexports::wayland_server::backend::GlobalId;
use smithay::utils::{Physical, Rectangle, Size, Transform};

use crate::state::Wm;
use crate::udev::DrmElement;

pub const SECOND: &str = "LUNEO-2";

smithay::backend::renderer::element::render_elements! {
    pub SplitElement<=GlesRenderer>;
    Out=RelocateRenderElement<CropRenderElement<DrmElement>>,
}

pub struct Split {
    pub damage: OutputDamageTracker,
    second: Output,
    global: Option<GlobalId>,
    fs_bg: [Id; 2],
}

/// Whether the split test bed is asked for.
pub fn wanted() -> bool {
    std::env::var("LUNEO_WM_SPLIT").is_ok_and(|v| v == "2")
}

/// The half of the window each output gets.
fn half(size: Size<i32, Physical>) -> Size<i32, Physical> {
    Size::from((size.w / 2, size.h))
}

/// Sets the first output to the left half and adds the second one.
pub fn init(wm: &mut Wm, first: &Output, size: Size<i32, Physical>, scale: f64) -> Split {
    let mode = Mode { size: half(size), refresh: 60_000 };
    first.change_current_state(Some(mode), Some(Transform::Normal), Some(Scale::Fractional(scale)), None);
    first.set_preferred(mode);
    let second = Output::new(
        SECOND.into(),
        PhysicalProperties { size: (0, 0).into(), subpixel: Subpixel::Unknown, make: "luneo".into(), model: "split".into() },
    );
    second.change_current_state(Some(mode), Some(Transform::Normal), Some(Scale::Fractional(scale)), None);
    second.set_preferred(mode);
    let global = Some(second.create_global::<Wm>(&wm.dh));
    crate::screens::add(wm, second.clone());
    Split { damage: OutputDamageTracker::new(size, scale, Transform::Flipped180), second, global, fs_bg: [Id::new(), Id::new()] }
}

/// The host window changed size: both halves follow.
pub fn resized(wm: &mut Wm, size: Size<i32, Physical>, scale: f64) {
    let outputs: Vec<Output> = wm.screens.iter().map(|s| s.output.clone()).collect();
    let mode = Mode { size: half(size), refresh: 60_000 };
    for o in &outputs {
        o.change_current_state(Some(mode), None, Some(Scale::Fractional(scale)), None);
        o.set_preferred(mode);
        smithay::desktop::layer_map_for_output(o).arrange();
    }
    if let Some(s) = wm.backend.as_mut().and_then(|b| b.split.as_mut()) {
        s.damage = OutputDamageTracker::new(size, scale, Transform::Flipped180);
    }
}

/// LUNEO-2 unplugged or plugged in again (Super+Ctrl+Alt+O in split mode).
pub fn toggle(wm: &mut Wm) {
    let Some(s) = wm.backend.as_mut().and_then(|b| b.split.as_mut()) else { return };
    let second = s.second.clone();
    if wm.screens.iter().any(|sc| sc.output == second) {
        let global = s.global.take();
        crate::screens::remove(wm, &second);
        if let Some(g) = global {
            wm.dh.remove_global::<Wm>(g);
        }
        eprintln!("luneo-wm: {SECOND} unplugged");
    } else {
        s.global = Some(second.create_global::<Wm>(&wm.dh));
        crate::screens::add(wm, second);
        eprintln!("luneo-wm: {SECOND} plugged in");
    }
    wm.schedule_redraw();
}

/// Every output's picture, cut to its half and moved there (the host draws the cursor).
pub fn elements(wm: &mut Wm, renderer: &mut GlesRenderer) -> Vec<SplitElement> {
    let Some(s) = wm.backend.as_ref().and_then(|b| b.split.as_ref()) else { return Vec::new() };
    let fs_bg = s.fs_bg.clone();
    let second = s.second.clone();
    let (lefts, _) = crate::screens::window_lefts(wm);
    let outputs: Vec<Output> = wm.screens.iter().map(|s| s.output.clone()).collect();
    let mut out = Vec::new();
    for (i, o) in outputs.iter().enumerate() {
        let active = wm.output.as_ref() == Some(o);
        let bg = fs_bg[usize::from(*o == second)].clone();
        let scale = o.current_scale().fractional_scale();
        let (w, h) = crate::screens::size_of(o);
        let size = Size::<f64, _>::from((w as f64, h as f64)).to_physical(scale).to_i32_round();
        let crop = Rectangle::new((0, 0).into(), size);
        let at = smithay::utils::Point::<f64, smithay::utils::Logical>::from((lefts[i] as f64, 0.0))
            .to_physical(scale)
            .to_i32_round();
        let elems: Vec<crate::udev::DrmElement> = if wm.lock.locked {
            crate::lock::elements(wm, renderer, o).into_iter().map(crate::udev::DrmElement::from).collect()
        } else {
            crate::udev::elements(wm, renderer, o, active, bg, false)
        };
        for e in elems {
            if let Some(c) = CropRenderElement::from_element(e, scale, crop) {
                out.push(SplitElement::from(RelocateRenderElement::from_element(c, at, Relocate::Relative)));
            }
        }
    }
    out
}
