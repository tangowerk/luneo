//! Brightness, scale, night light and mirroring: the actions, their parameters and what they do.

use super::*;

pub(super) const ACTIONS: &[Def] = &[
    Def {
        name: "display.brightness",
        class: Class::Reversible,
        summary: "Set or change the display brightness (percent)",
        schema: schema::<LevelParams>,
        run: display_brightness,
        guest: false,
    },
    Def {
        name: "display.kbd_backlight",
        class: Class::Reversible,
        summary: "Set or change the keyboard backlight (percent, or step = one device level; cycle = next level, wrapping)",
        schema: schema::<KbdParams>,
        run: display_kbd_backlight,
        guest: false,
    },
    Def {
        name: "display.nightlight",
        class: Class::Reversible,
        summary: "Nightlight on/off (absent: toggle): warmer colours on every monitor",
        schema: schema::<NotifyDndParams>,
        run: nightlight,
        guest: true,
    },
    Def {
        name: "display.scale",
        class: Class::Reversible,
        summary: "Set a monitor's scale (kept across restarts), e.g. 1, 1.25, 1.5, 2",
        schema: schema::<ScaleParams>,
        run: display_scale,
        guest: true,
    },
    Def {
        name: "display.mirror",
        class: Class::Reversible,
        summary: "Let a monitor mirror another one (of absent: stop mirroring)",
        schema: schema::<MirrorParams>,
        run: display_mirror,
        guest: true,
    },
    Def {
        name: "display.mirror_toggle",
        class: Class::Reversible,
        summary: "Mirror on or off (Super+Shift+M): stops every mirror; otherwise with two monitors the other one shows the focused one, with more it opens the palette's \"Mirror displays\"",
        schema: schema::<Empty>,
        run: display_mirror_toggle,
        guest: true,
    },
    Def {
        name: "display.network_test",
        class: Class::ReadOnly,
        summary: "Guest only (tests, B-183): add or remove a network display without a device",
        schema: schema::<NetTestParams>,
        run: display_network_test,
        guest: true,
    },
];

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct LevelParams {
    /// Absolute value in percent.
    value: Option<u8>,
    /// Relative change in percent.
    delta: Option<i32>,
    /// Relative change in configured steps (osd.brightness_step).
    step: Option<i32>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ScaleParams {
    /// Monitor name, e.g. eDP-1.
    output: String,
    /// Scale, rounded up to one the mode supports (1.5 on 3440x1440 becomes 1.6).
    scale: f64,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct MirrorParams {
    /// Monitor that shows the other one's picture.
    output: String,
    /// Monitor to mirror; absent: back to its own picture.
    of: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct KbdParams {
    /// Absolute value in percent (rounded to the nearest device level).
    value: Option<u8>,
    /// Relative change in percent.
    delta: Option<i32>,
    /// Relative change in device levels.
    step: Option<i32>,
    /// Next level, wrapping from the brightest to off.
    cycle: Option<bool>,
}

pub(super) fn display_brightness(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: LevelParams = params(p)?;
    let step = app.core.config.osd.brightness_step;
    let b = app.core.backlight.as_mut().ok_or_else(|| Error::new(code::UNAVAILABLE, "no backlight device"))?;
    let cur = b.percent().ok_or_else(|| failed("cannot read brightness"))?;
    let new = level(cur, p.value, p.delta, p.step, step)?.max(1);
    let changed = new != cur;
    if !dry && changed {
        b.set(new).map_err(failed)?;
    }
    if !dry {
        app.show_osd(OsdState { kind: OsdKind::Brightness, value: new, muted: false });
    }
    Ok(Outcome {
        effect: format!("brightness {cur} → {new}"),
        inverse: changed.then(|| call("display.brightness", json!({ "value": cur }))),
        key: Some("display.brightness".into()),
        state: json!({ "value": new }),
    })
}

pub(super) fn display_kbd_backlight(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: KbdParams = params(p)?;
    let k = crate::kbd::Kbd::find().ok_or_else(|| Error::new(code::UNAVAILABLE, "no keyboard backlight"))?;
    let cur = k.level().ok_or_else(|| failed("cannot read the keyboard backlight"))?;
    let new = match (p.value, p.delta, p.step, p.cycle) {
        (Some(v), None, None, None) => k.level_of(v),
        (None, Some(d), None, None) => k.level_of((k.percent_of(cur) as i32 + d).clamp(0, 100) as u8),
        (None, None, Some(s), None) => (cur as i64 + s as i64).clamp(0, k.max as i64) as u32,
        (None, None, None, Some(true)) => (cur + 1) % (k.max + 1),
        _ => return Err(Error::new(code::INVALID_PARAMS, "give exactly one of value, delta, step, cycle")),
    };
    let changed = new != cur;
    if !dry && changed {
        k.set(new).map_err(failed)?;
    }
    if !dry {
        app.show_osd(OsdState { kind: OsdKind::KbdBacklight, value: k.percent_of(new), muted: false });
    }
    Ok(Outcome {
        effect: format!("keyboard backlight {cur} → {new} (of {})", k.max),
        inverse: changed.then(|| call("display.kbd_backlight", json!({ "value": k.percent_of(cur) }))),
        key: Some("display.kbd_backlight".into()),
        state: json!({ "level": new, "max": k.max }),
    })
}

pub(super) fn display_scale(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: ScaleParams = params(p)?;
    let (old, new) = crate::system::set_scale(app, &p.output, p.scale, dry).map_err(failed)?;
    Ok(Outcome {
        effect: format!("scale {} {old} → {new}", p.output),
        // Journalled as the wm.outputs change it made (one undo step, "Keep?" reverts it).
        inverse: None,
        key: Some(format!("display.scale:{}", p.output)),
        state: json!({ "output": p.output, "scale": new }),
    })
}

pub(super) fn display_mirror(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: MirrorParams = params(p)?;
    crate::system::set_mirror(app, &p.output, p.of.as_deref(), dry).map_err(failed)?;
    let effect = match &p.of {
        Some(of) => format!("{} mirrors {of}", p.output),
        None => format!("{} shows its own picture", p.output),
    };
    Ok(Outcome {
        effect,
        // Journalled as the wm.outputs change it made.
        inverse: None,
        key: Some(format!("display.mirror:{}", p.output)),
        state: json!({ "output": p.output, "of": p.of }),
    })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct NetTestParams {
    /// 1..4: network display NET-n.
    n: u32,
    /// Add (with size and refresh) or remove.
    remove: Option<bool>,
    width: Option<i32>,
    height: Option<i32>,
    /// Hz.
    refresh: Option<f64>,
    scale: Option<f64>,
    /// The device id it stands for.
    serial: Option<String>,
}

pub(super) fn display_network_test(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: NetTestParams = params(p)?;
    if !crate::guest() {
        return Err(failed("only in a test guest".to_string()));
    }
    let name = crate::netdisp::name_of(p.n);
    if dry {
        return Ok(Outcome { effect: format!("would change {name}"), inverse: None, key: None, state: Json::Null });
    }
    if p.remove == Some(true) {
        crate::netdisp::remove(app, &name).map_err(failed)?;
        return Ok(Outcome { effect: format!("{name} removed"), inverse: None, key: None, state: Json::Null });
    }
    let mode = (p.width.unwrap_or(1920), p.height.unwrap_or(1080), (p.refresh.unwrap_or(60.0) * 1000.0).round() as i32);
    let serial = p.serial.unwrap_or_else(|| format!("test{}", p.n));
    crate::netdisp::add(app, &name, mode, p.scale.unwrap_or(1.0), &serial).map_err(failed)?;
    Ok(Outcome { effect: format!("{name} {}x{}@{} added", mode.0, mode.1, mode.2), inverse: None, key: None, state: Json::Null })
}

pub(super) fn display_mirror_toggle(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let _: Empty = params(p)?;
    let mons = crate::monitors::list(app);
    let mirroring: Vec<String> = mons.iter().filter(|m| !m.mirror.is_empty() && m.mirror != "none").filter_map(|m| m.name.clone()).collect();
    if !mirroring.is_empty() {
        for name in &mirroring {
            crate::system::set_mirror(app, name, None, dry).map_err(failed)?;
        }
        return Ok(Outcome {
            effect: format!("{} shows its own picture", mirroring.join(", ")),
            inverse: None,
            key: Some("display.mirror_toggle".into()),
            state: json!({ "stopped": mirroring }),
        });
    }
    let placed: Vec<&crate::monitors::Mon> = mons.iter().filter(|m| m.placed() && m.name.is_some()).collect();
    match placed.as_slice() {
        [] | [_] => Err(failed("only one monitor: nothing to mirror")),
        [a, b] => {
            let (src, dst) = if b.focused { (b, a) } else { (a, b) };
            let (src, dst) = (src.name.clone().unwrap_or_default(), dst.name.clone().unwrap_or_default());
            crate::system::set_mirror(app, &dst, Some(&src), dry).map_err(failed)?;
            Ok(Outcome {
                effect: format!("{dst} mirrors {src}"),
                inverse: None,
                key: Some("display.mirror_toggle".into()),
                state: json!({ "output": dst, "of": src }),
            })
        }
        _ => {
            run(app, call("panel.show", json!({ "mode": "menu", "query": "Mirror displays" })), dry, false, true)?;
            Ok(Outcome {
                effect: "more than two monitors: pick the pair in the palette".into(),
                inverse: None,
                key: None,
                state: json!({ "menu": true }),
            })
        }
    }
}
