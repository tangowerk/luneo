//! zwlr_virtual_pointer_v1: pointer input from clients (luneod's MCP mouse, `luneo-wm msg click`,
//! tests). It takes the same way as the real pointer, map and bindings included. luneod only
//! (the virtual keyboard's filter, `LUNEO_WM_VKBD_ANY=1` opens both); dropped while locked (W6).
//! A pointer created with a virtual output's wl_output moves that output's test seat instead
//! (A-14, tseat.rs): never the person's pointer, not their activity; dropped while locked too.

use smithay::backend::input::{Axis, AxisSource, ButtonState};
use smithay::input::pointer::AxisFrame;
use smithay::output::Output;
use smithay::reexports::wayland_protocols_wlr::virtual_pointer::v1::server::{
    zwlr_virtual_pointer_manager_v1::{self, ZwlrVirtualPointerManagerV1},
    zwlr_virtual_pointer_v1::{self, ZwlrVirtualPointerV1},
};
use smithay::reexports::wayland_server::protocol::wl_pointer;
use smithay::reexports::wayland_server::{Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, WEnum};
use smithay::utils::Point;

use crate::state::Wm;

pub fn init(dh: &DisplayHandle) {
    dh.create_global::<Wm, ZwlrVirtualPointerManagerV1, crate::privileged::Filter>(2, crate::privileged::Filter::luneod(dh));
}

/// One virtual pointer: its output and the axis frame being built.
pub struct Vptr {
    output: Option<Output>,
    frame: std::sync::Mutex<Option<AxisFrame>>,
}

impl GlobalDispatch<ZwlrVirtualPointerManagerV1, crate::privileged::Filter> for Wm {
    fn bind(
        _wm: &mut Wm,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<ZwlrVirtualPointerManagerV1>,
        _: &crate::privileged::Filter,
        init: &mut DataInit<'_, Wm>,
    ) {
        init.init(resource, ());
    }

    fn can_view(client: Client, filter: &crate::privileged::Filter) -> bool {
        filter.allows(&client)
    }
}

impl Dispatch<ZwlrVirtualPointerManagerV1, ()> for Wm {
    fn request(
        _wm: &mut Wm,
        _client: &Client,
        _resource: &ZwlrVirtualPointerManagerV1,
        request: zwlr_virtual_pointer_manager_v1::Request,
        _: &(),
        _dh: &DisplayHandle,
        init: &mut DataInit<'_, Wm>,
    ) {
        use zwlr_virtual_pointer_manager_v1::Request as R;
        match request {
            R::CreateVirtualPointer { id, .. } => {
                init.init(id, Vptr { output: None, frame: Default::default() });
            }
            R::CreateVirtualPointerWithOutput { id, output, .. } => {
                let output = output.as_ref().and_then(Output::from_resource);
                init.init(id, Vptr { output, frame: Default::default() });
            }
            R::Destroy => {}
            _ => {}
        }
    }
}

fn axis_of(a: WEnum<wl_pointer::Axis>) -> Axis {
    match a {
        WEnum::Value(wl_pointer::Axis::HorizontalScroll) => Axis::Horizontal,
        _ => Axis::Vertical,
    }
}

fn source_of(s: WEnum<wl_pointer::AxisSource>) -> AxisSource {
    match s {
        WEnum::Value(wl_pointer::AxisSource::Finger) => AxisSource::Finger,
        WEnum::Value(wl_pointer::AxisSource::Continuous) => AxisSource::Continuous,
        WEnum::Value(wl_pointer::AxisSource::WheelTilt) => AxisSource::WheelTilt,
        _ => AxisSource::Wheel,
    }
}

impl Dispatch<ZwlrVirtualPointerV1, Vptr> for Wm {
    fn request(
        wm: &mut Wm,
        _client: &Client,
        _resource: &ZwlrVirtualPointerV1,
        request: zwlr_virtual_pointer_v1::Request,
        data: &Vptr,
        _dh: &DisplayHandle,
        _init: &mut DataInit<'_, Wm>,
    ) {
        use zwlr_virtual_pointer_v1::Request as R;
        let with_frame = |time: u32, f: &mut dyn FnMut(AxisFrame) -> AxisFrame| {
            let mut g = data.frame.lock().unwrap();
            let cur = g.take().unwrap_or_else(|| AxisFrame::new(time));
            *g = Some(f(cur));
        };
        // Nothing synthetic while the session is locked (test seats too, A-14 review).
        let dropped = !matches!(request, R::Destroy) && crate::lock::drops_virtual_input(wm);
        if let Some(o) = data.output.as_ref().filter(|o| crate::tseat::is_vout(wm, o)) {
            if dropped {
                return;
            }
            let o = o.clone();
            match request {
                R::Motion { time, dx, dy } => crate::tseat::motion_by(wm, &o, dx, dy, time),
                R::MotionAbsolute { time, x, y, x_extent, y_extent } => {
                    let fx = x as f64 / x_extent.max(1) as f64;
                    let fy = y as f64 / y_extent.max(1) as f64;
                    crate::tseat::motion_to(wm, &o, fx, fy, time);
                }
                R::Button { time, button, state } => {
                    let state = match state {
                        WEnum::Value(wl_pointer::ButtonState::Pressed) => ButtonState::Pressed,
                        _ => ButtonState::Released,
                    };
                    crate::tseat::button(wm, &o, button, state, time);
                }
                R::Axis { time, axis, value } => with_frame(time, &mut |f| f.value(axis_of(axis), value)),
                R::AxisSource { axis_source } => with_frame(0, &mut |f| f.source(source_of(axis_source))),
                R::AxisStop { time, axis } => with_frame(time, &mut |f| f.stop(axis_of(axis))),
                R::AxisDiscrete { time, axis, value, discrete } => {
                    with_frame(time, &mut |f| f.value(axis_of(axis), value).v120(axis_of(axis), discrete * 120))
                }
                R::Frame => {
                    let frame = data.frame.lock().unwrap().take();
                    if let Some(f) = frame {
                        crate::tseat::axis(wm, &o, f);
                    }
                }
                _ => {}
            }
            return;
        }
        // Bound to an output that is no screen (a removed or seatless virtual output): dropped,
        // never the whole layout (A-14 review).
        if data.output.as_ref().is_some_and(|o| !wm.screens.iter().any(|s| &s.output == o)) {
            return;
        }
        // Nothing synthetic reaches the lock screen (no wake, no idle reset either).
        if dropped {
            return;
        }
        // Counts as input for idle, as on Hyprland (luneod tells its own echo by time, idle.rs).
        if !matches!(request, R::Destroy) {
            crate::idle::activity(wm);
        }
        match request {
            R::Motion { time, dx, dy } => {
                // Like a mouse: relative-pointer events, held by pointer constraints (A-06).
                let d = Point::from((dx, dy));
                crate::constraints::motion(wm, d, d, time as u64 * 1000, time);
            }
            R::MotionAbsolute { time, x, y, x_extent, y_extent } => {
                // Within the bound output, else within the whole screen layout (W5).
                let fx = x as f64 / x_extent.max(1) as f64;
                let fy = y as f64 / y_extent.max(1) as f64;
                let (rects, b) = crate::screens::layout(wm);
                let bound = data.output.as_ref().and_then(|o| wm.screens.iter().position(|s| &s.output == o));
                let r = bound.and_then(|i| rects.get(i).copied()).unwrap_or(b);
                let p = Point::from((r.loc.x as f64 + fx * r.size.w as f64, r.loc.y as f64 + fy * r.size.h as f64));
                crate::screens::pointer_to_global(wm, p, time);
            }
            R::Button { time, button, state } => {
                let state = match state {
                    WEnum::Value(wl_pointer::ButtonState::Pressed) => ButtonState::Pressed,
                    _ => ButtonState::Released,
                };
                crate::activation::by_user(wm, |wm| crate::input::pointer_button(wm, button, state, time));
            }
            R::Axis { time, axis, value } => {
                with_frame(time, &mut |f| f.value(axis_of(axis), value));
            }
            R::AxisSource { axis_source } => {
                with_frame(0, &mut |f| f.source(source_of(axis_source)));
            }
            R::AxisStop { time, axis } => {
                with_frame(time, &mut |f| f.stop(axis_of(axis)));
            }
            R::AxisDiscrete { time, axis, value, discrete } => {
                with_frame(time, &mut |f| f.value(axis_of(axis), value).v120(axis_of(axis), discrete * 120));
            }
            R::Frame => {
                let frame = data.frame.lock().unwrap().take();
                if let Some(f) = frame {
                    crate::input::pointer_axis(wm, f);
                }
            }
            R::Destroy => {}
            _ => {}
        }
    }
}
