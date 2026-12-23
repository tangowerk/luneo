//! Volume, mute and devices: the actions, their parameters and what they do.

use super::*;

pub(super) const ACTIONS: &[Def] = &[
    Def {
        name: "audio.volume",
        class: Class::Reversible,
        summary: "Set or change the volume (percent, 0..100) of the default output or input, another device (device), or an app playing sound (app)",
        schema: schema::<VolumeParams>,
        run: audio_volume,
        guest: false,
    },
    Def {
        name: "audio.mute",
        class: Class::Reversible,
        summary: "Mute, unmute or toggle the default output or input, another device (device), or an app playing sound (app)",
        schema: schema::<MuteParams>,
        run: audio_mute,
        guest: false,
    },
    Def {
        name: "audio.input",
        class: Class::Reversible,
        summary: "Switch the default audio input (microphone)",
        schema: schema::<OutputParams>,
        run: audio_input,
        guest: false,
    },
    Def {
        name: "audio.move",
        class: Class::Reversible,
        summary: "Play an app's sound on another output (output absent: follow the default output again)",
        schema: schema::<MoveParams>,
        run: audio_move,
        guest: false,
    },
    Def {
        name: "audio.output",
        class: Class::Reversible,
        summary: "Switch the audio output device (running streams move along)",
        schema: schema::<OutputParams>,
        run: audio_output,
        guest: false,
    },
];

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct VolumeParams {
    /// output (default) or input.
    #[serde(default)]
    target: Target,
    /// Absolute volume in percent.
    value: Option<u8>,
    /// Relative change in percent.
    delta: Option<i32>,
    /// Relative change in configured steps (osd.volume_step), e.g. 1 or -1.
    step: Option<i32>,
    /// A specific sink/source by node name (desktop_state audio.outputs / inputs) instead of
    /// the default one (target says which kind).
    device: Option<String>,
    /// An app playing sound: application name, a unique part of it, or the stream id
    /// (desktop_state audio.streams).
    app: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct MoveParams {
    /// Application name, a unique part of it, or the stream id (desktop_state audio.streams).
    app: String,
    /// Node name of the output; absent: follow the default output.
    output: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct MuteParams {
    #[serde(default)]
    target: Target,
    /// true/false; absent toggles.
    mute: Option<bool>,
    /// A specific sink/source by node name instead of the default one.
    device: Option<String>,
    /// An app playing sound: application name, a unique part of it, or the stream id.
    app: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct OutputParams {
    /// PipeWire node name of the sink (see desktop_state audio.outputs), or "next" for the
    /// available output after the current one (shows an OSD).
    name: String,
}

// ---------------------------------------------------------------------------------------------
// Actions

/// A non-default device or an app's streams addressed by audio.volume / audio.mute.
pub(super) enum Node {
    Device(String, bool),
    App(Vec<u32>, String),
}

/// The node `device` / `app` name and its level; None when neither is given (the default).
pub(super) fn audio_node(a: &crate::audio::Audio, target: Target, device: Option<&str>, app: Option<&str>) -> Result<Option<(Node, Level)>, Error> {
    match (device, app) {
        (Some(_), Some(_)) => Err(Error::new(code::INVALID_PARAMS, "give device or app, not both")),
        (Some(d), None) => {
            let input = target == Target::Input;
            let l = a.device_level(d, input).ok_or_else(|| {
                let list = if input { a.inputs() } else { a.outputs() };
                let names: Vec<_> = list.iter().map(|o| o.name.as_str()).collect();
                Error::new(code::INVALID_PARAMS, format!("no {} {d:?} (available: {})", target.as_str(), names.join(", ")))
            })?;
            Ok(Some((Node::Device(d.to_string(), input), l)))
        }
        (None, Some(q)) => {
            let st = a.find_streams(q).map_err(|e| Error::new(code::INVALID_PARAMS, e))?;
            let first = &st[0];
            let l = Level { node: first.app.clone(), percent: first.percent.unwrap_or(100), muted: first.muted };
            Ok(Some((Node::App(st.iter().map(|s| s.id).collect(), first.app.clone()), l)))
        }
        (None, None) => Ok(None),
    }
}

pub(super) fn set_node(a: &mut crate::audio::Audio, n: &Node, percent: Option<u8>, mute: Option<bool>) -> Result<(), Error> {
    match n {
        Node::Device(name, input) => a.set_device(name, *input, percent, mute),
        Node::App(ids, _) => a.set_streams(ids, percent, mute),
    }
    .map_err(failed)
}

pub(super) fn node_params(n: &Node, target: Target) -> Json {
    match n {
        Node::Device(name, _) => json!({ "target": target, "device": name }),
        Node::App(_, app) => json!({ "app": app }),
    }
}

pub(super) fn node_label(n: &Node) -> String {
    match n {
        Node::Device(name, _) => name.clone(),
        Node::App(_, app) => app.clone(),
    }
}

pub(super) fn audio_volume(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: VolumeParams = params(p)?;
    let step = app.core.config.osd.volume_step;
    let a = app.core.audio.as_mut().ok_or_else(|| Error::new(code::UNAVAILABLE, "no PipeWire connection"))?;
    if let Some((n, cur)) = audio_node(a, p.target, p.device.as_deref(), p.app.as_deref())? {
        let new = level(cur.percent.min(100), p.value, p.delta, p.step, step)?;
        let changed = new != cur.percent;
        if !dry && changed {
            set_node(a, &n, Some(new), None)?;
        }
        let mut params = node_params(&n, p.target);
        let mut inv = params.clone();
        inv["value"] = json!(cur.percent);
        params["value"] = json!(new);
        params["muted"] = json!(cur.muted);
        return Ok(Outcome {
            effect: format!("{} volume {} → {new}", node_label(&n), cur.percent),
            inverse: changed.then(|| call("audio.volume", inv)),
            key: Some(format!("audio.volume:{}", node_label(&n))),
            state: params,
        });
    }
    let cur = a.current(p.target).ok_or_else(|| failed("no default audio device"))?;
    let new = level(cur.percent.min(100), p.value, p.delta, p.step, step)?;
    let changed = new != cur.percent;
    if !dry && changed {
        a.set(p.target, Some(new), None).map_err(failed)?;
    }
    let kind = if p.target == Target::Output { OsdKind::Volume } else { OsdKind::Mic };
    if !dry {
        app.show_osd(OsdState { kind, value: new, muted: cur.muted });
    }
    Ok(Outcome {
        effect: format!("{} volume {} → {new}", p.target.as_str(), cur.percent),
        inverse: changed.then(|| call("audio.volume", json!({ "target": p.target, "value": cur.percent }))),
        key: Some(format!("audio.volume:{}", p.target.as_str())),
        state: json!({ "target": p.target, "value": new, "muted": cur.muted }),
    })
}

pub(super) fn audio_mute(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: MuteParams = params(p)?;
    let a = app.core.audio.as_mut().ok_or_else(|| Error::new(code::UNAVAILABLE, "no PipeWire connection"))?;
    let word = |m: bool| if m { "muted" } else { "unmuted" };
    if let Some((n, cur)) = audio_node(a, p.target, p.device.as_deref(), p.app.as_deref())? {
        let new = p.mute.unwrap_or(!cur.muted);
        let changed = new != cur.muted;
        if !dry && changed {
            set_node(a, &n, None, Some(new))?;
        }
        let mut params = node_params(&n, p.target);
        let mut inv = params.clone();
        inv["mute"] = json!(cur.muted);
        params["muted"] = json!(new);
        return Ok(Outcome {
            effect: format!("{} {} → {}", node_label(&n), word(cur.muted), word(new)),
            inverse: changed.then(|| call("audio.mute", inv)),
            key: Some(format!("audio.mute:{}", node_label(&n))),
            state: params,
        });
    }
    let cur = a.current(p.target).ok_or_else(|| failed("no default audio device"))?;
    let new = p.mute.unwrap_or(!cur.muted);
    let changed = new != cur.muted;
    if !dry && changed {
        a.set(p.target, None, Some(new)).map_err(failed)?;
    }
    let kind = if p.target == Target::Output { OsdKind::Volume } else { OsdKind::Mic };
    if !dry {
        app.show_osd(OsdState { kind, value: cur.percent.min(100), muted: new });
    }
    Ok(Outcome {
        effect: format!("{} {} → {}", p.target.as_str(), word(cur.muted), word(new)),
        inverse: changed.then(|| call("audio.mute", json!({ "target": p.target, "mute": cur.muted }))),
        key: Some(format!("audio.mute:{}", p.target.as_str())),
        state: json!({ "target": p.target, "value": cur.percent, "muted": new }),
    })
}

pub(super) fn audio_output(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let mut p: OutputParams = params(p)?;
    let a = app.core.audio.as_mut().ok_or_else(|| Error::new(code::UNAVAILABLE, "no PipeWire connection"))?;
    let outs = a.outputs();
    let next = p.name == "next";
    if next {
        if outs.is_empty() {
            return Err(failed("no available audio output"));
        }
        let cur = a.default_output();
        let i = outs.iter().position(|o| Some(&o.name) == cur.as_ref()).map_or(0, |i| (i + 1) % outs.len());
        p.name = outs[i].name.clone();
    }
    let target = outs.iter().find(|o| o.name == p.name).ok_or_else(|| {
        let names: Vec<_> = outs.iter().map(|o| o.name.as_str()).collect();
        Error::new(code::INVALID_PARAMS, format!("no available output {:?} (available: {})", p.name, names.join(", ")))
    })?;
    let desc = target.desc.clone();
    let old = a.default_output();
    if !dry && old.as_deref() != Some(&p.name) {
        a.set_default_output(&p.name).map_err(failed)?;
    }
    if !dry && next {
        app.osd_text = desc.clone();
        app.show_osd(OsdState { kind: OsdKind::Output, value: 0, muted: false });
    }
    Ok(Outcome {
        effect: format!("audio output {desc}"),
        inverse: old.filter(|o| *o != p.name).map(|o| call("audio.output", json!({ "name": o }))),
        key: None,
        state: json!({ "output": p.name }),
    })
}

pub(super) fn audio_input(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: OutputParams = params(p)?;
    let a = app.core.audio.as_mut().ok_or_else(|| Error::new(code::UNAVAILABLE, "no PipeWire connection"))?;
    let ins = a.inputs();
    let mut name = p.name.clone();
    if name == "next" {
        if ins.is_empty() {
            return Err(failed("no available audio input"));
        }
        let cur = a.default_input();
        let i = ins.iter().position(|o| Some(&o.name) == cur.as_ref()).map_or(0, |i| (i + 1) % ins.len());
        name = ins[i].name.clone();
    }
    let target = ins.iter().find(|o| o.name == name).ok_or_else(|| {
        let names: Vec<_> = ins.iter().map(|o| o.name.as_str()).collect();
        Error::new(code::INVALID_PARAMS, format!("no available input {name:?} (available: {})", names.join(", ")))
    })?;
    let desc = target.desc.clone();
    let old = a.default_input();
    if !dry && old.as_deref() != Some(&name) {
        a.set_default_input(&name).map_err(failed)?;
    }
    Ok(Outcome {
        effect: format!("audio input {desc}"),
        inverse: old.filter(|o| *o != name).map(|o| call("audio.input", json!({ "name": o }))),
        key: None,
        state: json!({ "input": name }),
    })
}

pub(super) fn audio_move(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: MoveParams = params(p)?;
    let a = app.core.audio.as_mut().ok_or_else(|| Error::new(code::UNAVAILABLE, "no PipeWire connection"))?;
    let st = a.find_streams(&p.app).map_err(|e| Error::new(code::INVALID_PARAMS, e))?;
    if let Some(o) = &p.output
        && !a.outputs().iter().any(|x| &x.name == o)
    {
        return Err(Error::new(code::INVALID_PARAMS, format!("no available output {o:?}")));
    }
    let first = &st[0];
    let (old, old_pinned) = (first.output.clone(), first.pinned);
    if !dry {
        for s in &st {
            a.move_stream(s.id, p.output.as_deref()).map_err(failed)?;
        }
    }
    let inverse = if old_pinned { old.map(|o| json!({ "app": first.app, "output": o })) } else { Some(json!({ "app": first.app })) };
    let effect = match &p.output {
        Some(o) => format!("{} plays on {o}", first.app),
        None => format!("{} follows the default output", first.app),
    };
    Ok(Outcome {
        effect,
        inverse: inverse.map(|i| call("audio.move", i)),
        key: Some(format!("audio.move:{}", first.app)),
        state: json!({ "app": first.app, "output": p.output }),
    })
}
