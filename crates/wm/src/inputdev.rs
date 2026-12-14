//! libinput device settings from `[input]` (A-06): touchpads and pointers get tap, click method,
//! natural scrolling, disable-while-typing, acceleration and left-handed buttons when they appear
//! and on reload. DRM session only: nested, the host compositor configures the devices.

use luneo_wmconf::{AccelProfile, Input};
use smithay::reexports::input::{self as libinput, ClickMethod, DeviceCapability};

/// What a device offers (libinput's `*_is_available` and friends).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Caps {
    pub pointer: bool,
    /// Tap fingers > 0: a touchpad.
    pub tap: bool,
    pub clickfinger: bool,
    pub button_areas: bool,
    pub natural_scroll: bool,
    pub dwt: bool,
    pub accel: bool,
    pub flat: bool,
    pub adaptive: bool,
    pub left_handed: bool,
}

/// The settings a device gets; None: it lacks the setting, left alone.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Settings {
    pub tap: Option<bool>,
    pub click: Option<ClickMethod>,
    pub natural_scroll: Option<bool>,
    pub dwt: Option<bool>,
    pub accel_profile: Option<AccelProfile>,
    pub speed: Option<f64>,
    pub left_handed: Option<bool>,
}

/// The settings for a device with these capabilities.
pub fn settings(c: Caps, i: &Input) -> Settings {
    if !c.pointer {
        return Settings::default();
    }
    let click = match i.clickfinger {
        true if c.clickfinger => Some(ClickMethod::Clickfinger),
        false if c.button_areas => Some(ClickMethod::ButtonAreas),
        _ => None,
    };
    let profile_ok = match i.accel_profile {
        AccelProfile::Flat => c.flat,
        AccelProfile::Adaptive => c.adaptive,
    };
    Settings {
        tap: c.tap.then_some(i.tap),
        click,
        natural_scroll: c.natural_scroll.then_some(i.natural_scroll),
        dwt: c.dwt.then_some(i.disable_while_typing),
        accel_profile: (c.accel && profile_ok).then_some(i.accel_profile),
        speed: c.accel.then_some(i.pointer_speed.clamp(-1.0, 1.0)),
        left_handed: c.left_handed.then_some(i.left_handed),
    }
}

fn caps(d: &libinput::Device) -> Caps {
    let profiles = d.config_accel_profiles();
    let methods = d.config_click_methods();
    Caps {
        pointer: d.has_capability(DeviceCapability::Pointer),
        tap: d.config_tap_finger_count() > 0,
        clickfinger: methods.contains(&ClickMethod::Clickfinger),
        button_areas: methods.contains(&ClickMethod::ButtonAreas),
        natural_scroll: d.config_scroll_has_natural_scroll(),
        dwt: d.config_dwt_is_available(),
        accel: d.config_accel_is_available(),
        flat: profiles.contains(&libinput::AccelProfile::Flat),
        adaptive: profiles.contains(&libinput::AccelProfile::Adaptive),
        left_handed: d.config_left_handed_is_available(),
    }
}

/// Applies `[input]` to one device; settings libinput refuses are logged.
pub fn apply(d: &mut libinput::Device, i: &Input) {
    let s = settings(caps(d), i);
    let name = d.name().to_string();
    let log = |what: &str, r: libinput::DeviceConfigResult| {
        if let Err(e) = r {
            eprintln!("luneo-wm: input device {name:?}: {what}: {e:?}");
        }
    };
    if let Some(v) = s.tap {
        log("tap", d.config_tap_set_enabled(v));
    }
    if let Some(m) = s.click {
        log("click method", d.config_click_set_method(m));
    }
    if let Some(v) = s.natural_scroll {
        log("natural scroll", d.config_scroll_set_natural_scroll_enabled(v));
    }
    if let Some(v) = s.dwt {
        log("disable while typing", d.config_dwt_set_enabled(v));
    }
    if let Some(p) = s.accel_profile {
        let p = match p {
            AccelProfile::Flat => libinput::AccelProfile::Flat,
            AccelProfile::Adaptive => libinput::AccelProfile::Adaptive,
        };
        log("accel profile", d.config_accel_set_profile(p));
    }
    if let Some(v) = s.speed {
        log("pointer speed", d.config_accel_set_speed(v));
    }
    if let Some(v) = s.left_handed {
        log("left handed", d.config_left_handed_set(v));
    }
}

/// The devices luneo-wm configures (DRM session).
#[derive(Default)]
pub struct Devices(Vec<libinput::Device>);

impl Devices {
    pub fn added(&mut self, mut d: libinput::Device, i: &Input) {
        apply(&mut d, i);
        if d.has_capability(DeviceCapability::Pointer) {
            self.0.push(d);
        }
    }

    pub fn removed(&mut self, d: &libinput::Device) {
        self.0.retain(|x| x != d);
    }

    /// `[input]` changed: every pointer device again.
    pub fn apply_all(&mut self, i: &Input) {
        for d in &mut self.0 {
            apply(d, i);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOUCHPAD: Caps = Caps {
        pointer: true,
        tap: true,
        clickfinger: true,
        button_areas: true,
        natural_scroll: true,
        dwt: true,
        accel: true,
        flat: true,
        adaptive: true,
        left_handed: true,
    };
    const MOUSE: Caps = Caps {
        pointer: true,
        tap: false,
        clickfinger: false,
        button_areas: false,
        natural_scroll: true,
        dwt: false,
        accel: true,
        flat: true,
        adaptive: true,
        left_handed: true,
    };

    #[test]
    fn defaults_on_a_touchpad() {
        let s = settings(TOUCHPAD, &Input::default());
        assert_eq!(s.tap, Some(true), "tap on (libinput: off)");
        assert_eq!(s.click, Some(ClickMethod::Clickfinger));
        assert_eq!(s.natural_scroll, Some(false));
        assert_eq!(s.dwt, Some(true));
        assert_eq!(s.accel_profile, Some(AccelProfile::Adaptive));
        assert_eq!(s.speed, Some(0.0));
        assert_eq!(s.left_handed, Some(false));
    }

    #[test]
    fn a_mouse_gets_only_what_it_has() {
        let i = Input {
            tap: false,
            clickfinger: false,
            natural_scroll: true,
            accel_profile: AccelProfile::Flat,
            pointer_speed: -0.4,
            left_handed: true,
            ..Input::default()
        };
        let s = settings(MOUSE, &i);
        assert_eq!((s.tap, s.click, s.dwt), (None, None, None), "touchpad-only settings left alone");
        assert_eq!(s.natural_scroll, Some(true));
        assert_eq!(s.accel_profile, Some(AccelProfile::Flat));
        assert_eq!(s.speed, Some(-0.4));
        assert_eq!(s.left_handed, Some(true));
        // Clickfinger off: the clickpad's button areas.
        assert_eq!(settings(TOUCHPAD, &i).click, Some(ClickMethod::ButtonAreas));
    }

    #[test]
    fn missing_profiles_and_keyboards() {
        let no_flat = Caps { flat: false, ..MOUSE };
        let i = Input { accel_profile: AccelProfile::Flat, pointer_speed: 0.3, ..Input::default() };
        let s = settings(no_flat, &i);
        assert_eq!(s.accel_profile, None, "a profile the device lacks is skipped");
        assert_eq!(s.speed, Some(0.3), "the speed still applies");
        let keyboard = Caps { pointer: false, ..TOUCHPAD };
        assert_eq!(settings(keyboard, &i), Settings::default());
    }
}
