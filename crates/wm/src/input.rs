//! Input from the backend: pointer focus and buttons, keyboard to the focused surface.

use smithay::backend::input::{
    AbsolutePositionEvent, Axis, AxisSource, ButtonState, Event, InputBackend, InputEvent, KeyState,
    KeyboardKeyEvent, PointerAxisEvent, PointerButtonEvent,
};
use smithay::desktop::{WindowSurfaceType, layer_map_for_output};
use smithay::input::keyboard::{FilterResult, XkbConfig, keysyms};
use smithay::input::pointer::{AxisFrame, ButtonEvent, MotionEvent};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point, SERIAL_COUNTER};
use smithay::wayland::shell::wlr_layer::{KeyboardInteractivity, Layer};

use crate::state::Wm;

/// The keymap comes from libxkbcommon's defaults, so XKB_DEFAULT_LAYOUT/VARIANT/OPTIONS apply.
pub fn xkb_config() -> XkbConfig<'static> {
    XkbConfig::default()
}

/// A surface under the pointer and where its origin lies in global coordinates.
type Under = (WlSurface, Point<f64, Logical>);

impl Wm {
    /// The surface at `pos`: overlay and top layers, then windows, then bottom and background.
    pub fn surface_under(&self, pos: Point<f64, Logical>) -> Option<Under> {
        let output = self.output.as_ref()?;
        let out_loc = self.space.output_geometry(output)?.loc;
        let map = layer_map_for_output(output);
        let in_layer = |layer: Layer| {
            let l = map.layer_under(layer, pos - out_loc.to_f64())?;
            let geo = map.layer_geometry(l)?;
            l.surface_under(pos - out_loc.to_f64() - geo.loc.to_f64(), WindowSurfaceType::ALL)
                .map(|(s, loc)| (s, (loc + geo.loc + out_loc).to_f64()))
        };
        in_layer(Layer::Overlay).or_else(|| in_layer(Layer::Top)).or_else(|| {
            self.space
                .element_under(pos)
                .and_then(|(w, loc)| {
                    w.surface_under(pos - loc.to_f64(), WindowSurfaceType::ALL).map(|(s, l)| (s, (l + loc).to_f64()))
                })
                .or_else(|| in_layer(Layer::Bottom))
                .or_else(|| in_layer(Layer::Background))
        })
    }
}

pub fn handle<B: InputBackend>(wm: &mut Wm, event: InputEvent<B>) {
    match event {
        InputEvent::Keyboard { event } => {
            let serial = SERIAL_COUNTER.next_serial();
            let time = Event::time_msec(&event);
            let keyboard = wm.seat.get_keyboard().expect("seat keyboard");
            let action = keyboard.input::<Action, _>(wm, event.key_code(), event.state(), serial, time, |_, mods, sym| {
                // Compositor keys (W1: only a way to open a terminal for tests); everything else
                // goes to the focused client.
                if event.state() == KeyState::Pressed
                    && mods.ctrl
                    && mods.alt
                    && sym.modified_sym().raw() == keysyms::KEY_Return
                {
                    return FilterResult::Intercept(Action::Terminal);
                }
                FilterResult::Forward
            });
            if let Some(Action::Terminal) = action {
                let term = std::env::var("LUNEO_WM_TERMINAL").unwrap_or_else(|_| "kitty".into());
                crate::state::spawn(&wm.socket, &term);
            }
        }
        InputEvent::PointerMotionAbsolute { event } => {
            let Some(output) = wm.output.clone() else { return };
            let geo = wm.space.output_geometry(&output).unwrap_or_default();
            let pos = event.position_transformed(geo.size) + geo.loc.to_f64();
            let under = wm.surface_under(pos);
            let pointer = wm.seat.get_pointer().expect("seat pointer");
            let serial = SERIAL_COUNTER.next_serial();
            pointer.motion(wm, under, &MotionEvent { location: pos, serial, time: event.time_msec() });
            pointer.frame(wm);
        }
        InputEvent::PointerButton { event } => {
            let pointer = wm.seat.get_pointer().expect("seat pointer");
            let serial = SERIAL_COUNTER.next_serial();
            let state = event.state();
            if state == ButtonState::Pressed && !pointer.is_grabbed() {
                click_focus(wm, pointer.current_location(), serial);
            }
            pointer.button(wm, &ButtonEvent { button: event.button_code(), state, serial, time: event.time_msec() });
            pointer.frame(wm);
        }
        InputEvent::PointerAxis { event } => {
            let source = event.source();
            let mut frame = AxisFrame::new(event.time_msec()).source(source);
            for axis in [Axis::Horizontal, Axis::Vertical] {
                let amount = event.amount(axis).unwrap_or_else(|| event.amount_v120(axis).unwrap_or(0.0) * 15.0 / 120.0);
                if amount != 0.0 {
                    frame = frame.value(axis, amount);
                    if let Some(v120) = event.amount_v120(axis) {
                        frame = frame.v120(axis, v120 as i32);
                    }
                } else if source == AxisSource::Finger {
                    frame = frame.stop(axis);
                }
            }
            let pointer = wm.seat.get_pointer().expect("seat pointer");
            pointer.axis(wm, frame);
            pointer.frame(wm);
        }
        _ => {}
    }
}

enum Action {
    Terminal,
}

/// A click gives the keyboard to what it hits: a layer surface that takes the keyboard, or a
/// window (raised).
fn click_focus(wm: &mut Wm, pos: Point<f64, Logical>, serial: smithay::utils::Serial) {
    let Some(output) = wm.output.clone() else { return };
    let out_loc = wm.space.output_geometry(&output).unwrap_or_default().loc.to_f64();
    let layer_hit = {
        let map = layer_map_for_output(&output);
        [Layer::Overlay, Layer::Top, Layer::Bottom, Layer::Background].into_iter().find_map(|layer| {
            let l = map.layer_under(layer, pos - out_loc)?;
            Some((l.wl_surface().clone(), l.cached_state().keyboard_interactivity, layer))
        })
    };
    if let Some((surface, interactivity, layer)) = &layer_hit {
        if matches!(layer, Layer::Overlay | Layer::Top) {
            if *interactivity != KeyboardInteractivity::None {
                wm.focus_layer(surface, serial);
            }
            return;
        }
    }
    if let Some((window, _)) = wm.space.element_under(pos).map(|(w, l)| (w.clone(), l)) {
        if wm.exclusive_layer() {
            return;
        }
        wm.focus_window(Some(window), serial);
        return;
    }
    if let Some((surface, interactivity, _)) = layer_hit {
        if interactivity != KeyboardInteractivity::None {
            wm.focus_layer(&surface, serial);
        }
    }
}
