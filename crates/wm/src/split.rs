//! Two outputs in one host window (W5 test bed, `LUNEO_WM_SPLIT=2`): the nested window is
//! split into a left output LUNEO-1 and a right output LUNEO-2, side by side as on a desk.
//! Cameras, the pointer crossing over, windows sent across and hotplug (Super+Ctrl+Alt+O takes
//! LUNEO-2 away and brings it back) can be tested in the wm guest; the VM has one head only.

use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::element::utils::{CropRenderElement, Relocate, RelocateRenderElement};
use smithay::backend::renderer::element::Id;
use smithay::output::{Mode, Output, PhysicalProperties, Scale, Subpixel};
use smithay::reexports::wayland_server::backend::GlobalId;
use smithay::utils::{Physical, Rectangle, Size, Transform};

use crate::gfx::Gfx;
use crate::state::Wm;
use crate::udev::DrmElement;

pub const SECOND: &str = "LUNEO-2";

smithay::backend::renderer::element::render_elements! {
    pub SplitElement<R> where R: Gfx;
    Out=RelocateRenderElement<CropRenderElement<DrmElement<R>>>,
    Mirror=RelocateRenderElement<CropRenderElement<crate::mirror::MirrorElement<R>>>,
}

pub struct Split {
    pub damage: OutputDamageTracker,
    second: Output,
    global: Option<GlobalId>,
    fs_bg: [Id; 2],
    /// LUNEO-2 is plugged in (Super+Ctrl+Alt+O unplugs it); on only when also wanted (A-08:
    /// `[[output]] enabled`, disable_output).
    plugged: bool,
    /// LUNEO-2 mirrors LUNEO-1 (`[[output]] mirror`, B-156): plugged in, but not a screen.
    mirror: bool,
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
    // The whole window's size leaves LUNEO-1's mode list (A-09).
    if let Some(old) = first.current_mode().filter(|m| *m != mode) {
        first.delete_mode(old);
    }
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
    Split {
        damage: OutputDamageTracker::new(size, scale, Transform::Flipped180),
        second,
        global,
        fs_bg: [Id::new(), Id::new()],
        plugged: true,
        mirror: false,
    }
}

/// The host window changed size: both halves follow.
pub fn resized(wm: &mut Wm, size: Size<i32, Physical>, scale: f64) {
    let outputs: Vec<Output> = wm.screens.iter().map(|s| s.output.clone()).collect();
    let mode = Mode { size: half(size), refresh: 60_000 };
    for o in &outputs {
        crate::backend::nested_mode(o, mode, scale);
        smithay::desktop::layer_map_for_output(o).arrange();
    }
    if let Some(s) = wm.backend.as_mut().and_then(|b| b.split.as_mut()) {
        s.damage = OutputDamageTracker::new(size, scale, Transform::Flipped180);
        // An output that is off follows the window too (it comes back at the right size).
        if !outputs.contains(&s.second) {
            crate::backend::nested_mode(&s.second, mode, scale);
        }
    }
    // LUNEO-2 starts where LUNEO-1 now ends: wl_output/xdg_output positions follow (A-09).
    crate::screens::advertise(wm);
    publish(wm);
}

/// LUNEO-2 unplugged or plugged in again (Super+Ctrl+Alt+O in split mode).
pub fn toggle(wm: &mut Wm) {
    let Some(s) = wm.backend.as_mut().and_then(|b| b.split.as_mut()) else { return };
    s.plugged = !s.plugged;
    eprintln!("luneo-wm: {SECOND} {}", if s.plugged { "plugged in" } else { "unplugged" });
    apply(wm);
}

/// LUNEO-2 on while plugged in and wanted (`[[output]] enabled`, disable_output; LUNEO-1 always
/// stays on: the test bed's "one output stays on"), then the outputs for luneod.
pub fn apply(wm: &mut Wm) {
    let Some(s) = wm.backend.as_ref().and_then(|b| b.split.as_ref()) else {
        publish(wm);
        return;
    };
    let second = s.second.clone();
    let conf = wm.conf.cur.output_for(SECOND, "luneo", "split", "");
    let wanted = s.plugged && conf.is_none_or(|c| c.enabled) && !wm.outputs.runtime_off(SECOND);
    let first = wm.screens.iter().find(|sc| sc.output.name() == crate::backend::OUTPUT_NAME).map(|sc| sc.output.clone());
    let all: Vec<(Output, bool)> = first.into_iter().map(|o| (o, false)).collect();
    let mirror = wanted && crate::mirror::source_of(&second, conf.and_then(|c| c.mirror.as_deref()), &all).is_some();
    if let Some(s) = wm.backend.as_mut().and_then(|b| b.split.as_mut()) {
        if s.mirror != mirror {
            eprintln!("luneo-wm: {SECOND} {}", if mirror { "mirrors LUNEO-1" } else { "stops mirroring" });
        }
        s.mirror = mirror;
    }
    let wanted = wanted && !mirror;
    let on = wm.screens.iter().any(|sc| sc.output == second);
    if on && !wanted {
        let global = wm.backend.as_mut().and_then(|b| b.split.as_mut()).and_then(|s| s.global.take());
        crate::screens::remove(wm, &second);
        if let Some(g) = global {
            wm.dh.remove_global::<Wm>(g);
        }
        eprintln!("luneo-wm: {SECOND} off");
    } else if !on && wanted {
        let global = second.create_global::<Wm>(&wm.dh);
        if let Some(s) = wm.backend.as_mut().and_then(|b| b.split.as_mut()) {
            s.global = Some(global);
        }
        crate::screens::add(wm, second);
        eprintln!("luneo-wm: {SECOND} on");
    }
    if crate::outputs::runtime_off_name(wm, crate::backend::OUTPUT_NAME) {
        eprintln!("luneo-wm: {} stays on (nested: the window's first output)", crate::backend::OUTPUT_NAME);
    }
    publish(wm);
    wm.schedule_redraw();
}

/// The nested outputs for luneod (v6): no EDID, the current size as the one mode.
pub fn publish(wm: &mut Wm) {
    let known = |o: &Output, enabled: bool| {
        let m = o.current_mode();
        crate::outputs::Known {
            name: o.name(),
            description: String::new(),
            modes: crate::outputs::modes_string([], m.map(|m| (m.size.w, m.size.h, m.refresh))),
            enabled,
        }
    };
    let mut now = Vec::new();
    let first = wm.screens.iter().find(|s| s.output.name() == crate::backend::OUTPUT_NAME).map(|s| s.output.clone());
    if let Some(o) = first {
        now.push(known(&o, true));
    }
    if let Some(s) = wm.backend.as_ref().and_then(|b| b.split.as_ref()).filter(|s| s.plugged) {
        let on = s.mirror || wm.screens.iter().any(|sc| sc.output == s.second);
        now.push(known(&s.second, on));
    }
    crate::outputs::set_all(wm, now);
}

/// Every output's picture, cut to its half and moved there (the host draws the cursor).
pub fn elements<R: crate::gfx::Gfx>(wm: &mut Wm, renderer: &mut R) -> Vec<SplitElement<R>> {
    let Some(s) = wm.backend.as_ref().and_then(|b| b.split.as_ref()) else { return Vec::new() };
    let fs_bg = s.fs_bg.clone();
    let second = s.second.clone();
    let mirror = s.mirror;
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
        let elems: Vec<crate::udev::DrmElement<R>> = if wm.lock.locked {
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
    // LUNEO-2 mirroring: LUNEO-1's picture fitted into the right half.
    if let Some(first) = outputs.iter().find(|o| o.name() == crate::backend::OUTPUT_NAME).filter(|_| mirror) {
        let scale = second.current_scale().fractional_scale();
        let (w, h) = crate::screens::size_of(&second);
        let size = Size::<f64, _>::from((w as f64, h as f64)).to_physical(scale).to_i32_round();
        let crop = Rectangle::new((0, 0).into(), size);
        let (fw, _) = crate::screens::size_of(first);
        let at = smithay::utils::Point::<f64, smithay::utils::Logical>::from((fw as f64, 0.0)).to_physical(scale).to_i32_round();
        for e in crate::mirror::elements(wm, renderer, &second, first, fs_bg[1].clone()) {
            if let Some(c) = CropRenderElement::from_element(e, scale, crop) {
                out.push(SplitElement::from(RelocateRenderElement::from_element(c, at, Relocate::Relative)));
            }
        }
    }
    out
}
