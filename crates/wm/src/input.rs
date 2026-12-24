//! Input from the backend: pointer focus and buttons, keyboard to the focused surface.

use smithay::backend::input::{
    AbsolutePositionEvent, Axis, AxisSource, ButtonState, Event, InputBackend, InputEvent, KeyState,
    KeyboardKeyEvent, PointerAxisEvent, PointerButtonEvent, PointerMotionEvent, Switch, SwitchState, SwitchToggleEvent,
};

use crate::proto::{Bind, MOD_ALT, MOD_CTRL, MOD_SHIFT, MOD_SUPER};
use smithay::desktop::{WindowSurfaceType, layer_map_for_output};
use smithay::input::keyboard::{FilterResult, XkbConfig, keysyms};
use smithay::input::pointer::{AxisFrame, ButtonEvent, MotionEvent};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point, SERIAL_COUNTER};
use smithay::wayland::shell::wlr_layer::{KeyboardInteractivity, Layer};

use crate::state::Wm;

/// The keymap of luneo.toml's `[input]` (W8): empty values are left to libxkbcommon, so
/// XKB_DEFAULT_LAYOUT/VARIANT/OPTIONS/MODEL still apply (options: only when none are set).
pub fn xkb_config(i: &luneo_wmconf::Input) -> XkbConfig<'_> {
    // A NUL ends xkbcommon's binding in a panic, and the session with it: such a value counts as empty.
    let clean = |s| if str::contains(s, '\0') { "" } else { s };
    XkbConfig {
        rules: "",
        model: clean(&i.kb_model),
        layout: clean(&i.kb_layout),
        variant: clean(&i.kb_variant),
        options: Some(clean(&i.kb_options)).filter(|s| !s.is_empty()).map(String::from),
    }
}

/// The seat's keyboard with the config's keymap and repeat; a keymap libxkbcommon refuses (an
/// unknown layout) falls back to its defaults.
pub fn add_keyboard(seat: &mut smithay::input::Seat<Wm>, i: &luneo_wmconf::Input) {
    let (delay, rate) = (i.repeat_delay as i32, i.repeat_rate as i32);
    if let Err(e) = seat.add_keyboard(xkb_config(i), delay, rate) {
        eprintln!("luneo-wm: keymap {}: {e:?}; using libxkbcommon's default", describe(i));
        seat.add_keyboard(XkbConfig::default(), delay, rate).expect("keyboard with the default keymap");
    }
}

fn describe(i: &luneo_wmconf::Input) -> String {
    format!("layout {:?} variant {:?} options {:?} model {:?}", i.kb_layout, i.kb_variant, i.kb_options, i.kb_model)
}

/// `[input]` changed (reload): a new keymap for every client, new repeat values.
pub fn config_changed(wm: &mut Wm, old: &luneo_wmconf::Input) {
    let new = wm.conf.cur.input.clone();
    let keyboard = wm.seat.get_keyboard().expect("seat keyboard");
    let keymap = |i: &luneo_wmconf::Input| (i.kb_layout.clone(), i.kb_variant.clone(), i.kb_options.clone(), i.kb_model.clone());
    if keymap(old) != keymap(&new) {
        match keyboard.set_xkb_config(wm, xkb_config(&new)) {
            Ok(()) => {
                // Smithay sent the new keymap to every wl_keyboard: none holds a virtual one now.
                crate::vkbd::seat_keymap_changed(wm);
                eprintln!("luneo-wm: keymap {}", describe(&new));
            }
            Err(e) => eprintln!("luneo-wm: keymap {}: {e:?}; keeping the old one", describe(&new)),
        }
    }
    if (old.repeat_rate, old.repeat_delay) != (new.repeat_rate, new.repeat_delay) {
        keyboard.change_repeat_info(new.repeat_rate as i32, new.repeat_delay as i32);
    }
    if let Some(u) = wm.udev.as_mut() {
        u.devices.apply_all(&new);
    }
}

/// A surface under the pointer and where its origin lies in global coordinates.
type Under = (WlSurface, Point<f64, Logical>);

impl Wm {
    /// The surface at `pos`: overlay and top layers, then windows, then bottom and background.
    pub fn surface_under(&self, pos: Point<f64, Logical>) -> Option<Under> {
        if self.lock.locked {
            return crate::lock::surface_under(self, pos);
        }
        let output = self.output.as_ref()?;
        let out_loc = self.space.output_geometry(output)?.loc;
        // Before the layer map, which is a lock: it takes that too.
        let full = self.fullscreen_shown().map(|w| (w, self.squeeze(w)));
        let map = layer_map_for_output(output);
        let in_layer = |layer: Layer| {
            let l = crate::layers::under(&map, layer, pos - out_loc.to_f64(), &self.mapped_layers)?;
            let geo = map.layer_geometry(&l)?;
            l.surface_under(pos - out_loc.to_f64() - geo.loc.to_f64(), WindowSurfaceType::ALL)
                .map(|(s, loc)| (s, (loc + geo.loc + out_loc).to_f64()))
        };
        // A fullscreen window on screen covers everything but overlay layers.
        if let Some((w, squeeze)) = full {
            let loc = self.space.element_location(&w.window)? - w.window.geometry().loc;
            let ors = || {
                crate::xwm::ors_over(self, &w.window).into_iter().find_map(|(o, at)| {
                    o.surface_under(pos - at.to_f64(), WindowSurfaceType::ALL).map(|(s, l)| (s, (l + at).to_f64()))
                })
            };
            return in_layer(Layer::Overlay).or_else(ors).or_else(|| {
                // Squeezed (squeeze.rs), the picture's points lie elsewhere in the window.
                let at = squeeze.map_or(pos, |q| q.to_window_inside(pos));
                w.window
                    .surface_under(at - loc.to_f64(), WindowSurfaceType::ALL)
                    .map(|(s, l)| (s, (l + loc).to_f64() + (pos - at)))
            });
        }
        in_layer(Layer::Overlay).or_else(|| in_layer(Layer::Top)).or_else(|| {
            crate::worldsurf::under(self, pos, true)
                .or_else(|| match self.window_under(pos)? {
                    (_, _, Some((header, at))) => {
                        smithay::desktop::utils::under_from_surface_tree(&header, pos, at, WindowSurfaceType::ALL)
                            .map(|(s, l)| (s, l.to_f64()))
                    }
                    (w, loc, None) => {
                        w.surface_under(pos - loc.to_f64(), WindowSurfaceType::ALL).map(|(s, l)| (s, (l + loc).to_f64()))
                    }
                })
                .or_else(|| crate::worldsurf::under(self, pos, false))
                .or_else(|| in_layer(Layer::Bottom))
                .or_else(|| in_layer(Layer::Background))
        })
    }
}

pub fn handle<B: InputBackend>(wm: &mut Wm, event: InputEvent<B>) {
    // A focus move by a key or a click voids older activation tokens (activation.rs).
    crate::activation::by_user(wm, |wm| handle_event(wm, event));
}

/// The client under the pointer (a click or scroll goes there; latency.rs).
fn pointer_client(wm: &Wm) -> Option<smithay::reexports::wayland_server::backend::ClientId> {
    let s = wm.seat.get_pointer()?.current_focus()?;
    smithay::reexports::wayland_server::Resource::client(&s).map(|c| c.id())
}

fn handle_event<B: InputBackend>(wm: &mut Wm, event: InputEvent<B>) {
    // Any event of a person at the desk (touch, gestures, tablets too) is activity; not a switch:
    // closing the lid must not wake the displays (logind tells luneod about the lid).
    if !matches!(
        event,
        InputEvent::DeviceAdded { .. } | InputEvent::DeviceRemoved { .. } | InputEvent::SwitchToggle { .. }
    ) {
        crate::idle::activity(wm);
    }
    match event {
        InputEvent::Keyboard { event } => {
            if event.state() == smithay::backend::input::KeyState::Pressed {
                let to = wm.seat.get_keyboard().and_then(|k| k.current_focus()).and_then(|f| smithay::reexports::wayland_server::Resource::client(&f)).map(|c| c.id());
                wm.lat.input(to);
            }
            let device = smithay::backend::input::Device::id(&event.device());
            key(wm, event.key_code().raw(), event.state(), Event::time_msec(&event), Some(device));
        }
        InputEvent::PointerMotionAbsolute { event } => {
            wm.pointer_moved = Some(std::time::Instant::now());
            // Nested: the host window shows the outputs side by side. DRM (tablets, touchscreens):
            // over the whole screen layout.
            let p = if wm.udev.is_none() {
                crate::screens::window_point(wm, |(w, h)| event.position_transformed((w, h).into()))
            } else {
                let (_, b) = crate::screens::layout(wm);
                event.position_transformed(b.size) + b.loc.to_f64()
            };
            crate::screens::pointer_to_global(wm, p, event.time_msec());
        }
        InputEvent::PointerMotion { event } => {
            wm.pointer_moved = Some(std::time::Instant::now());
            crate::constraints::motion(wm, event.delta(), event.delta_unaccel(), event.time(), event.time_msec());
        }
        InputEvent::PointerButton { event } => {
            if event.state() == ButtonState::Pressed {
                wm.lat.input(pointer_client(wm));
            }
            pointer_button(wm, event.button_code(), event.state(), event.time_msec());
        }
        InputEvent::PointerAxis { event } => {
            wm.lat.input(pointer_client(wm));
            let source = event.source();
            // Touchpads and trackpoints scroll by `scroll_factor`; wheels keep whole notches.
            let factor = match source {
                AxisSource::Finger | AxisSource::Continuous => wm.conf.cur.input.scroll_factor,
                _ => 1.0,
            };
            let mut frame = AxisFrame::new(event.time_msec()).source(source);
            for axis in [Axis::Horizontal, Axis::Vertical] {
                let amount = event.amount(axis).map(|a| a * factor);
                let amount = amount.unwrap_or_else(|| event.amount_v120(axis).unwrap_or(0.0) * 15.0 / 120.0);
                if amount != 0.0 {
                    frame = frame.value(axis, amount);
                    if let Some(v120) = event.amount_v120(axis) {
                        frame = frame.v120(axis, v120 as i32);
                    }
                } else if source == AxisSource::Finger {
                    frame = frame.stop(axis);
                }
            }
            pointer_axis(wm, frame);
        }
        InputEvent::SwitchToggle { event } => {
            // The lid: luneod reads logind's LidClosed and turns the internal panel off (A-06:
            // no protocol event); logged for hardware checks.
            if event.switch() == Some(Switch::Lid) {
                let closed = event.state() == SwitchState::On;
                eprintln!("luneo-wm: lid {}", if closed { "closed" } else { "open" });
            }
        }
        _ => {}
    }
}

/// A key from any keyboard: compositor keys and client bindings first, the rest to the focus.
pub fn key(wm: &mut Wm, code: u32, state: KeyState, time: u32, device: Option<String>) {
    // Clients a virtual keyboard typed into read this key with the seat's keymap again.
    crate::vkbd::seat_keymap_back(wm);
    let serial = SERIAL_COUNTER.next_serial();
    let keyboard = wm.seat.get_keyboard().expect("seat keyboard");
    let binds: Vec<(usize, Bind)> =
        wm.proto.clients.iter().enumerate().flat_map(|(i, c)| c.binds.iter().map(move |b| (i, *b))).collect();
    let locked = wm.lock.locked;
    // Read before the filter runs (it holds the keyboard).
    let on_layer = wm.keyboard_on_layer();
    let inhibit = crate::constraints::inhibit(wm);
    let mut tapped = None;
    let action = keyboard.input::<Action, _>(wm, code.into(), state, serial, time, |wm, mods, sym| {
        if state == KeyState::Released {
            // Super went up alone, soon enough: its binding runs (the release still reaches clients).
            if let Some((c, client, id, at)) = wm.super_tap.take() {
                if c == code && at.elapsed() < TAP {
                    tapped = Some(Action::Bind(client, id));
                }
            }
            // A hold-to-talk binding: its client hears the key go up (whatever came between).
            if let Some(i) = wm.held_binds.iter().position(|h| h.code == code) {
                let h = wm.held_binds.remove(i);
                crate::proto::bind_released(&h.res, h.id);
            }
            if let Some(i) = wm.suppressed.iter().position(|k| *k == code) {
                wm.suppressed.remove(i);
                return FilterResult::Intercept(Action::None);
            }
            return FilterResult::Forward;
        }
        let m = (mods.shift as u32 * MOD_SHIFT)
            | (mods.ctrl as u32 * MOD_CTRL)
            | (mods.alt as u32 * MOD_ALT)
            | (mods.logo as u32 * MOD_SUPER);
        let raw = sym.modified_sym().raw();
        let base = sym.raw_latin_sym_or_raw_current_sym().map_or(raw, |k| k.raw());
        // A binding on Super itself waits for its release (`super_tap`); any other key drops it.
        wm.super_tap = None;
        if !locked && (raw == keysyms::KEY_Super_L || raw == keysyms::KEY_Super_R) && m & !MOD_SUPER == 0 && !held_back(inhibit, m) {
            wm.super_tap = tap_bind(&binds, raw).map(|(c, id)| (code, c, id, std::time::Instant::now()));
            return FilterResult::Forward;
        }
        // Ctrl+Alt+Fn: another virtual terminal (DRM session only).
        if (keysyms::KEY_XF86Switch_VT_1..=keysyms::KEY_XF86Switch_VT_12).contains(&raw) {
            wm.suppressed.push(code);
            return FilterResult::Intercept(Action::Vt((raw - keysyms::KEY_XF86Switch_VT_1 + 1) as i32));
        }
        // capture_next_key (v8): the combination goes to luneod, not to a window or a binding.
        if !locked && crate::keycap::key(wm, m, base, code) {
            wm.suppressed.push(code);
            return FilterResult::Intercept(Action::None);
        }
        // Esc hides headers shown on demand (headers.rs) and goes no further; a layer that holds
        // the keyboard (the panel) keeps its Esc.
        if !locked && m == 0 && raw == keysyms::KEY_Escape && crate::headers::open(wm) && !on_layer {
            wm.suppressed.push(code);
            return FilterResult::Intercept(Action::HideHeaders);
        }
        let action = if locked {
            // Only volume, brightness and media keys reach their bindings (binds marked `locked`);
            // everything else goes to the lock surface.
            lookup_locked(&binds, m, base, raw, code)
        } else if held_back(inhibit, m) {
            lookup_inhibited(&binds, m, base, raw, code)
        } else {
            lookup(&binds, m, base, raw, code)
        };
        match action {
            Some(a) => {
                wm.suppressed.push(code);
                if let Action::Bind(c, id) = a {
                    hold(wm, code, c, id, device.clone());
                }
                FilterResult::Intercept(a)
            }
            None => FilterResult::Forward,
        }
    });
    let m = keyboard.modifier_state();
    let held = (m.shift as u32 * MOD_SHIFT) | (m.ctrl as u32 * MOD_CTRL) | (m.alt as u32 * MOD_ALT) | (m.logo as u32 * MOD_SUPER);
    crate::proto::mods_held(wm, held | wm.test_mods);
    run(wm, action.or(tapped));
}

/// Super+wheel (B-199 T9): the next / previous app in the list, one notch (15) a step; the scroll
/// goes to no client. Not while locked or while the focus inhibits Super combinations.
fn super_wheel(wm: &mut Wm, frame: &AxisFrame) -> bool {
    let inhibit = crate::constraints::inhibit(wm);
    if wm.lock.locked || wm.mods_held != MOD_SUPER || held_back(inhibit, MOD_SUPER) {
        wm.super_wheel = 0.0;
        return false;
    }
    let v = frame.axis.1;
    if v == 0.0 {
        return true;
    }
    wm.super_wheel += v;
    while wm.super_wheel.abs() >= 15.0 {
        let down = wm.super_wheel > 0.0;
        wm.super_wheel -= 15f64.copysign(wm.super_wheel);
        wm.go(if down { "next" } else { "prev" });
    }
    true
}

/// How long Super may be held for a tap.
const TAP: std::time::Duration = std::time::Duration::from_millis(600);

/// A client's binding on the Super key itself (with or without the Super modifier).
fn tap_bind(binds: &[(usize, Bind)], raw: u32) -> Option<(usize, u32)> {
    binds.iter().find(|(_, b)| b.keysym == raw && b.mods & !MOD_SUPER == 0).map(|(c, b)| (*c, b.id))
}

/// A pressed binding flagged release: its key, the client that bound it, the binding's id and the
/// keyboard it came from (None: not a device, e.g. keys released on a VT return).
pub struct HeldBind<R> {
    pub code: u32,
    pub res: R,
    pub id: u32,
    pub device: Option<String>,
}

pub type Held = HeldBind<crate::proto::server::luneo_wm_v1::LuneoWmV1>;

/// Every held release-binding goes up (VT switch away): its client hears it.
pub fn release_held(wm: &mut Wm) {
    for h in std::mem::take(&mut wm.held_binds) {
        crate::proto::bind_released(&h.res, h.id);
    }
}

/// A keyboard was unplugged: the bindings held with its keys go up (another keyboard's stay).
pub fn release_device(wm: &mut Wm, device: &str) {
    for h in take_device(&mut wm.held_binds, device) {
        crate::proto::bind_released(&h.res, h.id);
    }
}

fn take_device<R>(held: &mut Vec<HeldBind<R>>, device: &str) -> Vec<HeldBind<R>> {
    let (gone, keep) = std::mem::take(held).into_iter().partition(|h| h.device.as_deref() == Some(device));
    *held = keep;
    gone
}

/// A binding flagged release went down with this key: its release is the client's to hear.
fn hold(wm: &mut Wm, code: u32, client: usize, id: u32, device: Option<String>) {
    if !crate::proto::wants_release(wm, client, id) {
        return;
    }
    let res = wm.proto.clients[client].res.clone();
    wm.held_binds.retain(|h| h.code != code);
    wm.held_binds.push(HeldBind { code, res, id, device });
}

/// The binding for a key: luneo-wm's own keys first, then the clients' bindings.
fn lookup(binds: &[(usize, Bind)], m: u32, base: u32, raw: u32, code: u32) -> Option<Action> {
    builtin(m, base, code).or_else(|| client_bind(binds, m, base, raw, code))
}

fn client_bind(binds: &[(usize, Bind)], m: u32, base: u32, raw: u32, code: u32) -> Option<Action> {
    binds
        .iter()
        .find(|(_, b)| {
            b.mods == m
                && if b.keysym == 0 {
                    b.keycode == code
                } else {
                    xkb_lower(b.keysym) == xkb_lower(base) || xkb_lower(b.keysym) == xkb_lower(raw)
                }
        })
        .map(|(c, b)| Action::Bind(*c, b.id))
}

/// The binding for a key while locked: only bindings luneod marked `locked` (set_bind_flags;
/// luneod is the one source of what passes a lock), never luneo-wm's own keys.
fn lookup_locked(binds: &[(usize, Bind)], m: u32, base: u32, raw: u32, code: u32) -> Option<Action> {
    let locked: Vec<(usize, Bind)> = binds.iter().filter(|(_, b)| b.locked).copied().collect();
    client_bind(&locked, m, base, raw, code)
}

/// Whether a combination with modifiers `m` goes the inhibited way (a game keeps luneo's Super
/// combinations, W10b).
fn held_back(i: crate::constraints::Inhibit, m: u32) -> bool {
    use crate::constraints::Inhibit;
    match i {
        Inhibit::Off => false,
        Inhibit::All => true,
        Inhibit::KeepSuper => m & MOD_SUPER == 0,
    }
}

/// The binding for a key while the focused window inhibits shortcuts (A-06): luneo-wm's rescue
/// keys (Ctrl+Alt+Return terminal, Super+Shift+Escape quit), then only bindings luneod marked
/// `always` or `locked` (lock, the agent kill switch, volume and media keys). luneo-wm's other
/// keys go to the window (VT switching passes, handled before).
fn lookup_inhibited(binds: &[(usize, Bind)], m: u32, base: u32, raw: u32, code: u32) -> Option<Action> {
    let rescue = builtin(m, base, code).filter(|a| matches!(a, Action::Terminal | Action::Quit));
    let pass: Vec<(usize, Bind)> = binds.iter().filter(|(_, b)| b.always || b.locked).copied().collect();
    rescue.or_else(|| client_bind(&pass, m, base, raw, code))
}

/// A key combination from luneo_wm_v1.test_key: what a real press would do, nothing reaches a window.
/// `capture`: the sender may end a running key capture with it (keycap::test_key_may).
pub fn test_key(wm: &mut Wm, mods: u32, keysym: u32, keycode: u32, capture: bool) {
    let binds: Vec<(usize, Bind)> =
        wm.proto.clients.iter().enumerate().flat_map(|(i, c)| c.binds.iter().map(move |b| (i, *b))).collect();
    // A keycode alone: its keysym on the current keymap (the map and built-in keys go by keysym).
    let sym = if keysym == 0 && keycode != 0 {
        let keyboard = wm.seat.get_keyboard().expect("seat keyboard");
        keyboard.with_xkb_state(wm, |ctx| {
            let xkb = ctx.xkb().lock().unwrap();
            // SAFETY: only read, the keymap is not changed here.
            unsafe { xkb.state().key_get_one_sym(keycode.into()).raw() }
        })
    } else {
        keysym
    };
    if capture && !wm.lock.locked && crate::keycap::key(wm, mods, sym, keycode) {
        return;
    }
    // As key(): Esc hides headers shown on demand unless a layer holds the keyboard.
    if !wm.lock.locked && mods == 0 && sym == keysyms::KEY_Escape && crate::headers::open(wm) && !wm.keyboard_on_layer() {
        crate::headers::set(wm, 0, 0);
        return;
    }
    let action = if wm.lock.locked {
        lookup_locked(&binds, mods, sym, sym, keycode)
    } else if held_back(crate::constraints::inhibit(wm), mods) {
        lookup_inhibited(&binds, mods, sym, sym, keycode)
    } else {
        lookup(&binds, mods, sym, sym, keycode)
    };
    let tap = match action {
        Some(Action::Bind(c, id)) if crate::proto::wants_release(wm, c, id) => {
            Some((wm.proto.clients[c].res.clone(), id))
        }
        _ => None,
    };
    run(wm, action);
    // A test key is a tap: a hold-to-talk binding hears its release at once (a test may have it held for a while).
    if let Some((res, id)) = tap {
        #[cfg(debug_assertions)]
        if let Some(held) = crate::privileged::test_key_held() {
            use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
            let up = move |_: std::time::Instant, _: &mut (), _: &mut Wm| {
                crate::proto::bind_released(&res, id);
                TimeoutAction::Drop
            };
            let _ = wm.handle.insert_source(Timer::from_duration(held), up);
            return;
        }
        crate::proto::bind_released(&res, id);
    }
}

fn run(wm: &mut Wm, action: Option<Action>) {
    match action {
        Some(Action::Terminal) => {
            match crate::rescue::terminal() {
                Some(term) => crate::state::spawn(&wm.socket, &term),
                None => eprintln!("luneo-wm: no terminal installed (set LUNEO_WM_TERMINAL)"),
            }
        }
        Some(Action::Quit) => wm.signal.stop(),
        Some(Action::Go(t)) => wm.go(t),
        Some(Action::GoN(n)) => wm.go(&n.to_string()),
        Some(Action::Swap(d)) => wm.swap(d),
        Some(Action::Beside(n)) => {
            crate::screens::to_active(wm);
            if let Some(id) = wm.stage.at_place(n as usize) {
                wm.show_app(id, None, true);
            }
        }
        Some(Action::Dual) => wm.set_dual(2),
        Some(Action::Screen(d)) => crate::screens::focus_dir(wm, d),
        Some(Action::SendScreen(d)) => crate::screens::send_dir(wm, d),
        Some(Action::Vt(n)) => crate::udev::change_vt(wm, n),
        Some(Action::SplitToggle) => crate::split::toggle(wm),
        Some(Action::Bind(c, id)) => crate::proto::bind_pressed(wm, c, id),
        Some(Action::HideHeaders) => crate::headers::set(wm, 0, 0),
        Some(Action::None) | None => {}
    }
}

use luneo_wmconf::binds::sym_lower as xkb_lower;

/// luneo-wm's own keys (W2; B-199): apps by place, the dual view, outputs, the ways out. The list is
/// `luneo_wmconf::BUILTIN_BINDS` (luneod's key lookup leaves these combinations out); luneod adds
/// its own bindings over the protocol.
fn builtin(m: u32, sym: u32, code: u32) -> Option<Action> {
    let b = luneo_wmconf::binds::builtin_bind(m, sym, code, crate::split::wanted())?;
    action_of(b.action)
}

/// A builtin's action by its name in `BUILTIN_BINDS`.
fn action_of(name: &str) -> Option<Action> {
    let dir = |d: &str| match d {
        "left" => Some("l"),
        "right" => Some("r"),
        "up" => Some("u"),
        "down" => Some("d"),
        _ => None,
    };
    Some(match name {
        "terminal" => Action::Terminal,
        "quit" => Action::Quit,
        "dual" => Action::Dual,
        "go-last" => Action::Go("last"),
        "split-toggle" => Action::SplitToggle,
        "screen-left" => Action::Screen((-1, 0)),
        "screen-right" => Action::Screen((1, 0)),
        "screen-up" => Action::Screen((0, -1)),
        "screen-down" => Action::Screen((0, 1)),
        "send-screen-left" => Action::SendScreen((-1, 0)),
        "send-screen-right" => Action::SendScreen((1, 0)),
        "send-screen-up" => Action::SendScreen((0, -1)),
        "send-screen-down" => Action::SendScreen((0, 1)),
        "go-next" => Action::Go("next"),
        "go-prev" => Action::Go("prev"),
        _ => {
            if let Some(d) = name.strip_prefix("swap-") {
                Action::Swap(dir(d)?)
            } else if let Some(n) = name.strip_prefix("beside-") {
                Action::Beside(n.parse().ok().filter(|n| (1..=9).contains(n))?)
            } else {
                let g = name.strip_prefix("go-")?;
                match dir(g) {
                    Some(d) => Action::Go(d),
                    None => Action::GoN(g.parse().ok().filter(|n| (1..=9).contains(n))?),
                }
            }
        }
    })
}

/// The pointer moves to `screen` (output coordinates).
pub fn pointer_to(wm: &mut Wm, screen: Point<f64, Logical>, time: u32) {
    let Some(output) = wm.output.clone() else { return };
    let geo = wm.space.output_geometry(&output).unwrap_or_default();
    let screen = Point::from((screen.x.clamp(0.0, geo.size.w as f64 - 1.0), screen.y.clamp(0.0, geo.size.h as f64 - 1.0)));
    wm.pointer_screen = screen;
    crate::zoom::pointer_moved(wm);
    if wm.lock.locked {
        let pos = screen + geo.loc.to_f64();
        let under = wm.surface_under(pos);
        let pointer = wm.seat.get_pointer().expect("seat pointer");
        let serial = SERIAL_COUNTER.next_serial();
        pointer.motion(wm, under, &MotionEvent { location: pos, serial, time });
        pointer.frame(wm);
        return;
    }
    let pos = screen + geo.loc.to_f64();
    if wm.drag.is_some() && !crate::grab::client_drag(wm) {
        // The pointer itself moves on; the window follows it (clients see nothing).
        let pointer = wm.seat.get_pointer().expect("seat pointer");
        let serial = SERIAL_COUNTER.next_serial();
        pointer.motion(wm, None, &MotionEvent { location: pos, serial, time });
        pointer.frame(wm);
        crate::grab::motion(wm, pos);
        return;
    }
    if wm.drag.is_some() {
        crate::grab::motion(wm, pos);
    } else {
        crate::headers::pointer(wm, pos);
    }
    // On a dual view's divider (or dragging it) no client has the pointer.
    let on_divider = wm.drag.is_none() && crate::divider::pointer(wm, pos);
    let under = if on_divider { None } else { wm.surface_under(pos) };
    let pointer = wm.seat.get_pointer().expect("seat pointer");
    let serial = SERIAL_COUNTER.next_serial();
    pointer.motion(wm, under, &MotionEvent { location: pos, serial, time });
    pointer.frame(wm);
    cursor_follows_focus(wm);
    // A constraint of the surface now under the pointer may take hold (A-06).
    crate::constraints::maybe_activate(wm);
}

/// Focus follows the mouse (`[input] focus_follows_mouse`, luneo's default): a person's pointer
/// coming over a window gives it the keyboard. Not while a button or a drag holds the pointer,
/// a layer surface has the keyboard (panel, palette) or lies under the pointer
/// above the windows (the panel lets go of it on the other monitors), nor for a window only partly in sight (a column at the edge would scroll
/// under the pointer): a click takes that one. Warps (a focus moving the pointer) don't count:
/// only real motion calls this (screens::pointer_to_global). The monitor the pointer comes onto
/// becomes the active one (keys, new windows); with no window to take under the pointer there,
/// the keyboard goes to that monitor's front app (none: it leaves the windows).
pub fn hover_focus(wm: &mut Wm) {
    if !wm.conf.cur.input.focus_follows_mouse
        || wm.lock.locked
        || wm.drag.is_some()
        || crate::divider::holds(wm)
        || wm.keycap.is_some()
    {
        return;
    }
    let pointer = wm.seat.get_pointer().expect("seat pointer");
    if pointer.is_grabbed() {
        return;
    }
    let pos = pointer.current_location();
    let Some(output) = wm.output.clone() else { return };
    let crossed = crate::screens::key_of(&output) != wm.active_key;
    // The panel holds the keyboard only on its own monitor.
    let panel = wm.panel();
    let on_panel = panel.as_ref().is_some_and(|(s, _)| wm.seat.get_keyboard().and_then(|k| k.current_focus()).as_ref() == Some(s));
    let left_panel = on_panel && panel.as_ref().is_some_and(|(_, o)| *o != output);
    if (wm.keyboard_on_layer() && !left_panel) || (!crossed && wm.exclusive_layer()) {
        return;
    }
    if crossed && let Some(i) = wm.active_screen() {
        let before = std::mem::take(&mut wm.active_key);
        // Nothing but the panel can still hold it with no monitor active: a question elsewhere keeps the keyboard.
        if wm.exclusive_layer() {
            wm.active_key = before;
            return;
        }
        crate::screens::set_active(wm, i);
        crate::proto::changed(wm);
        if panel.is_some_and(|(_, o)| o == output) {
            wm.layer_focus();
            return;
        }
    }
    if let Some(w) = wm.fullscreen_shown().map(|w| w.window.clone()) {
        if left_panel {
            wm.focus_window(Some(w), SERIAL_COUNTER.next_serial());
        }
        return;
    }
    let geo = wm.space.output_geometry(&output).unwrap_or_default();
    let above = {
        let map = layer_map_for_output(&output);
        [Layer::Overlay, Layer::Top].into_iter().any(|l| crate::layers::under(&map, l, pos - geo.loc.to_f64(), &wm.mapped_layers).is_some())
    };
    let hovered = (!above)
        .then(|| wm.window_under(pos).map(|(w, _, _)| w))
        .flatten()
        .filter(|w| wm.win_by_window(w).is_some() && wm.space.element_geometry(w).is_some_and(|r| geo.contains_rect(r)));
    match hovered {
        Some(window) => {
            // While the panel had the keyboard the window may have stayed the focused one.
            if left_panel || wm.win_by_window(&window).map(|w| w.id) != wm.focused {
                wm.focus_window(Some(window), SERIAL_COUNTER.next_serial());
            }
        }
        None if crossed => match wm.ws_now.and_then(|ws| wm.stage.view(ws)).and_then(|v| v.front(&wm.stage.apps)) {
            Some(f) => wm.focus_id(f),
            // Nothing there takes keys: the panel keeps them.
            None if left_panel => {}
            None if wm.focused.is_some() => wm.focus_window(None, SERIAL_COUNTER.next_serial()),
            None => {}
        },
        None => {}
    }
}

/// A cursor shape belongs to the client under the pointer: when the pointer moves to another
/// client or to nothing (a closed window, the bare world), the default arrow comes back. The new
/// client sets its own in answer to the enter it just got, which arrives after this.
pub fn cursor_follows_focus(wm: &mut Wm) {
    let pointer = wm.seat.get_pointer().expect("seat pointer");
    let client = pointer.current_focus().and_then(|s| smithay::reexports::wayland_server::Resource::client(&s)).map(|c| c.id());
    if client == wm.cursor_client {
        return;
    }
    wm.cursor_client = client;
    if !matches!(&wm.cursor, smithay::input::pointer::CursorImageStatus::Named(i) if *i == Default::default()) {
        wm.cursor = smithay::input::pointer::CursorImageStatus::default_named();
        crate::backend::apply_cursor(wm);
    }
}

/// A confined pointer moves to `global` with its focus kept on the confined surface (A-06): no
/// enter/leave for what lies on top of it, so the constraint stays.
pub fn pointer_to_held(wm: &mut Wm, global: Point<f64, Logical>, focus: Under, time: u32) {
    let Some(output) = wm.output.clone() else { return };
    let geo = wm.space.output_geometry(&output).unwrap_or_default();
    let screen = global - geo.loc.to_f64();
    let screen = Point::from((screen.x.clamp(0.0, geo.size.w as f64 - 1.0), screen.y.clamp(0.0, geo.size.h as f64 - 1.0)));
    wm.pointer_screen = screen;
    if wm.udev.is_some() {
        // luneo-wm draws the cursor itself.
        wm.schedule_redraw();
    }
    crate::zoom::pointer_moved(wm);
    let pointer = wm.seat.get_pointer().expect("seat pointer");
    let serial = SERIAL_COUNTER.next_serial();
    pointer.motion(wm, Some(focus), &MotionEvent { location: screen + geo.loc.to_f64(), serial, time });
    pointer.frame(wm);
}

pub fn pointer_button(wm: &mut Wm, button: u32, state: ButtonState, time: u32) {
    wm.super_tap = None;
    if wm.lock.locked {
        let pointer = wm.seat.get_pointer().expect("seat pointer");
        let serial = SERIAL_COUNTER.next_serial();
        pointer.button(wm, &ButtonEvent { button, state, serial, time });
        pointer.frame(wm);
        return;
    }
    let pointer = wm.seat.get_pointer().expect("seat pointer");
    let serial = SERIAL_COUNTER.next_serial();
    if wm.drag.is_none() && !pointer.is_grabbed() && crate::divider::button(wm, button, state, pointer.current_location()) {
        // A dual view's divider: dragged, or back to 50:50 on a double click; the apps hear nothing.
        if state == ButtonState::Pressed {
            crate::screens::clicked(wm);
        }
        return;
    }
    if wm.drag.is_none() && !pointer.is_grabbed() && crate::headers::button(wm, button, state, pointer.current_location()) {
        // A window's grip: it gets the keyboard and shows its header; the app hears nothing.
        if state == ButtonState::Pressed {
            crate::screens::clicked(wm);
            click_focus(wm, pointer.current_location(), serial);
        }
        return;
    }
    if wm.drag.is_some() && state == ButtonState::Released {
        let client = crate::grab::client_drag(wm);
        crate::grab::end(wm);
        if !client {
            return;
        }
    } else if wm.drag.is_some() {
        return;
    }
    if state == ButtonState::Pressed && !pointer.is_grabbed() {
        // A pointer binding (Super+left moves, Super+right resizes) takes the press.
        if let Some(kind) = button_bind(wm, button) {
            if crate::grab::start_binding(wm, kind) {
                return;
            }
        }
        // A click makes the monitor under the pointer the active one (SPEC 2026-12-15).
        crate::screens::clicked(wm);
        click_focus(wm, pointer.current_location(), serial);
        // The click may have raised another window under the pointer, or the pointer's focus
        // was held on a confined surface: the press goes to what is under it now (same window
        // keeps a held focus).
        let pos = pointer.current_location();
        let under = wm.surface_under(pos);
        let root = crate::constraints::root;
        let focus = pointer.current_focus();
        if under.as_ref().map(|(s, _)| root(s)) != focus.as_ref().map(root) {
            pointer.motion(wm, under, &MotionEvent { location: pos, serial, time });
            pointer.frame(wm);
        }
        crate::squeeze::press(wm, button, serial);
    }
    pointer.button(wm, &ButtonEvent { button, state, serial, time });
    pointer.frame(wm);
}

pub fn pointer_axis(wm: &mut Wm, frame: AxisFrame) {
    wm.super_tap = None;
    if super_wheel(wm, &frame) {
        return;
    }
    let pointer = wm.seat.get_pointer().expect("seat pointer");
    pointer.axis(wm, frame);
    pointer.frame(wm);
}

/// The pointer binding for a button with the modifiers held now.
fn button_bind(wm: &Wm, button: u32) -> Option<crate::grab::Kind> {
    let keyboard = wm.seat.get_keyboard()?;
    let mods = keyboard.modifier_state();
    let m = (mods.shift as u32 * MOD_SHIFT)
        | (mods.ctrl as u32 * MOD_CTRL)
        | (mods.alt as u32 * MOD_ALT)
        | (mods.logo as u32 * MOD_SUPER)
        | wm.test_mods;
    wm.proto.clients.iter().flat_map(|c| c.buttons.iter()).find(|b| b.mods == m && b.button == button).map(|b| b.kind)
}

#[derive(Debug, PartialEq)]
enum Action {
    None,
    Terminal,
    Quit,
    Go(&'static str),
    GoN(u32),
    Swap(&'static str),
    Dual,
    Screen((i32, i32)),
    SendScreen((i32, i32)),
    Beside(u32),
    Vt(i32),
    SplitToggle,
    Bind(usize, u32),
    HideHeaders,
}

/// A click gives the keyboard to what it hits: a layer surface that takes the keyboard, or a
/// window (raised).
/// A finger coming down focuses like a click (touch.rs).
pub fn touch_focus(wm: &mut Wm, pos: Point<f64, Logical>, serial: smithay::utils::Serial) {
    click_focus(wm, pos, serial);
}

fn click_focus(wm: &mut Wm, pos: Point<f64, Logical>, serial: smithay::utils::Serial) {
    let Some(output) = wm.output.clone() else { return };
    let out_loc = wm.space.output_geometry(&output).unwrap_or_default().loc.to_f64();
    let layer_hit = {
        let map = layer_map_for_output(&output);
        [Layer::Overlay, Layer::Top, Layer::Bottom, Layer::Background].into_iter().find_map(|layer| {
            let l = crate::layers::under(&map, layer, pos - out_loc, &wm.mapped_layers)?;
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
    if let Some(w) = wm.fullscreen_shown().map(|w| w.window.clone()) {
        // Nothing but the fullscreen window (and overlays, above) is on screen.
        if wm.keyboard_on_layer() && !wm.exclusive_layer() {
            wm.focus_window(Some(w), serial);
        }
        return;
    }
    if let Some((window, _, _)) = wm.window_under(pos) {
        if wm.exclusive_layer() {
            return;
        }
        if !crate::xwm::clicked_or(wm, &window, serial) {
            wm.focus_window(Some(window), serial);
        }
        return;
    }
    if let Some((surface, interactivity, _)) = layer_hit {
        if interactivity != KeyboardInteractivity::None {
            wm.focus_layer(&surface, serial);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bind(id: u32, mods: u32, keysym: u32, keycode: u32, locked: bool) -> (usize, Bind) {
        (0, Bind { id, mods, keysym, keycode, locked, always: false, lock: false, release: false })
    }

    #[test]
    fn a_tap_binding_is_one_on_super_itself() {
        let binds = [bind(1, MOD_SUPER, 0x64, 0, false), bind(2, 0, keysyms::KEY_Super_L, 0, false), bind(3, MOD_CTRL, keysyms::KEY_Super_R, 0, false)];
        assert_eq!(tap_bind(&binds, keysyms::KEY_Super_L), Some((0, 2)));
        // With another modifier it is no tap.
        assert_eq!(tap_bind(&binds, keysyms::KEY_Super_R), None);
    }

    #[test]
    fn every_builtin_has_an_action() {
        for b in luneo_wmconf::BUILTIN_BINDS {
            assert!(action_of(b.action).is_some(), "{}", b.action);
        }
        assert_eq!(action_of("go-left"), Some(Action::Go("l")));
        assert_eq!(action_of("swap-down"), Some(Action::Swap("d")));
        assert_eq!(action_of("go-7"), Some(Action::GoN(7)));
        assert_eq!(action_of("go-0"), None);
        // As before the list: Super+Alt+arrows, Super+Shift+Tab (base and shifted keysym), the map by keycode.
        assert_eq!(builtin(MOD_SUPER | MOD_ALT, keysyms::KEY_Right, 0), Some(Action::Screen((1, 0))));
        assert_eq!(builtin(MOD_SUPER | MOD_ALT | MOD_SHIFT, keysyms::KEY_Left, 0), Some(Action::SendScreen((-1, 0))));
        assert_eq!(builtin(MOD_SUPER | MOD_ALT, keysyms::KEY_Down, 0), Some(Action::Screen((0, 1))));
        assert_eq!(builtin(MOD_SUPER | MOD_ALT | MOD_CTRL, keysyms::KEY_Up, 0), None);
        assert_eq!(builtin(MOD_SUPER | MOD_SHIFT, keysyms::KEY_3, 0), Some(Action::Beside(3)));
        assert_eq!(builtin(MOD_SUPER | MOD_CTRL, keysyms::KEY_Return, 0), None);
        assert_eq!(builtin(MOD_SUPER | MOD_SHIFT, keysyms::KEY_ISO_Left_Tab, 0), Some(Action::Go("prev")));
        assert_eq!(builtin(MOD_SUPER, keysyms::KEY_Tab, 0), Some(Action::Go("last")));
        assert_eq!(builtin(MOD_SUPER, keysyms::KEY_d, 0), Some(Action::Dual));
        assert_eq!(builtin(MOD_SUPER, keysyms::KEY_L, 0), None);
        assert_eq!(builtin(MOD_SUPER, keysyms::KEY_dead_circumflex, 49), None);
        assert_eq!(builtin(MOD_SUPER, keysyms::KEY_space, 65), None);
    }

    #[test]
    fn an_unplugged_keyboard_releases_only_its_own_held_binds() {
        let h = |code, id, dev: Option<&str>| HeldBind { code, res: (), id, device: dev.map(String::from) };
        let mut held = vec![h(40, 1, Some("kbd-a")), h(41, 2, Some("kbd-b")), h(42, 3, None), h(43, 4, Some("kbd-a"))];
        let gone: Vec<u32> = take_device(&mut held, "kbd-a").iter().map(|h| h.id).collect();
        assert_eq!(gone, [1, 4]);
        assert_eq!(held.iter().map(|h| h.id).collect::<Vec<_>>(), [2, 3]);
    }

    #[test]
    fn an_inhibitor_holds_back_all_but_always_and_locked_binds() {
        let mut lock = bind(1, MOD_SUPER | MOD_CTRL, keysyms::KEY_l, 0, false);
        lock.1.always = true;
        let binds = [
            lock,
            bind(2, MOD_SUPER | MOD_CTRL, keysyms::KEY_Escape, 0, true), // the agent kill switch
            bind(3, 0, keysyms::KEY_XF86AudioRaiseVolume, 0, true),
            bind(4, MOD_SUPER, keysyms::KEY_space, 0, false), // the palette
        ];
        let inh = |m, sym| lookup_inhibited(&binds, m, sym, sym, 0);
        assert_eq!(inh(MOD_SUPER | MOD_CTRL, keysyms::KEY_l), Some(Action::Bind(0, 1)));
        assert_eq!(inh(MOD_SUPER | MOD_CTRL, keysyms::KEY_Escape), Some(Action::Bind(0, 2)));
        assert_eq!(inh(0, keysyms::KEY_XF86AudioRaiseVolume), Some(Action::Bind(0, 3)));
        assert_eq!(inh(MOD_SUPER, keysyms::KEY_space), None, "goes to the VM");
        assert_eq!(inh(MOD_SUPER, keysyms::KEY_Tab), None, "luneo-wm's own keys too");
        assert_eq!(inh(MOD_SUPER, keysyms::KEY_g), None);
        // The rescue builtins always pass.
        assert_eq!(inh(MOD_SUPER | MOD_SHIFT, keysyms::KEY_Escape), Some(Action::Quit));
        assert_eq!(inh(MOD_CTRL | MOD_ALT, keysyms::KEY_Return), Some(Action::Terminal));
    }

    #[test]
    fn only_binds_marked_locked_pass_a_lock() {
        let binds = [
            bind(1, 0, keysyms::KEY_XF86AudioRaiseVolume, 0, true),
            bind(2, MOD_SUPER | MOD_CTRL, keysyms::KEY_Escape, 0, true), // the agent kill switch
            bind(3, 0, keysyms::KEY_XF86AudioPlay, 0, false),
            bind(4, MOD_SUPER, keysyms::KEY_space, 0, false),
            bind(5, 0, 0, 121, true), // by keycode
        ];
        let locked = |m, sym, code| lookup_locked(&binds, m, sym, sym, code);
        assert_eq!(locked(0, keysyms::KEY_XF86AudioRaiseVolume, 0), Some(Action::Bind(0, 1)));
        assert_eq!(locked(MOD_SUPER | MOD_CTRL, keysyms::KEY_Escape, 0), Some(Action::Bind(0, 2)));
        assert_eq!(locked(0, keysyms::KEY_XF86AudioMute, 121), Some(Action::Bind(0, 5)));
        // Unmarked binds (even media keys) and luneo-wm's own keys stay off.
        assert_eq!(locked(0, keysyms::KEY_XF86AudioPlay, 0), None);
        assert_eq!(locked(MOD_SUPER, keysyms::KEY_space, 0), None);
        assert_eq!(locked(MOD_CTRL | MOD_ALT, keysyms::KEY_Return, 36), None);
        assert!(lookup(&binds, MOD_CTRL | MOD_ALT, keysyms::KEY_Return, keysyms::KEY_Return, 36).is_some());
    }
}
