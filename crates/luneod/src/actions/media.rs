//! What plays: the actions, their parameters and what they do.

use super::*;

pub(super) const ACTIONS: &[Def] = &[
    Def {
        name: "media.control",
        class: Class::ReadOnly,
        summary: "Play/pause, next or previous track, or cycle repeat (off → list → track) on the active media player",
        schema: schema::<MediaParams>,
        run: media_control,
        guest: false,
    },
    Def {
        name: "media.seek",
        class: Class::ReadOnly,
        summary: "Seek the active player: `to` 0–1 of the track or `by` seconds",
        schema: schema::<MediaSeekParams>,
        run: media_seek,
        guest: false,
    },
    Def {
        name: "media.volume",
        class: Class::ReadOnly,
        summary: "Set the active media player's own volume (percent; system volume: audio.volume)",
        schema: schema::<MediaVolumeParams>,
        run: media_volume,
        guest: false,
    },
];

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct MediaSeekParams {
    to: Option<f64>,
    by: Option<f64>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct MediaVolumeParams {
    percent: f64,
}

pub(super) fn media_seek(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: MediaSeekParams = params(p)?;
    let what = match (p.to, p.by) {
        (Some(f), None) => format!("to {:.0} %", f.clamp(0.0, 1.0) * 100.0),
        (None, Some(s)) => format!("by {s} s"),
        _ => return Err(Error::new(code::INVALID_PARAMS, "give either to (0–1) or by (seconds)")),
    };
    if dry {
        return Ok(Outcome { effect: format!("seek {what}"), inverse: None, key: None, state: Json::Null });
    }
    let player = match (p.to, p.by) {
        (Some(f), _) => crate::media::seek_to(app, f),
        (_, Some(s)) => crate::media::seek_by(app, s),
        _ => unreachable!(),
    }
    .map_err(|e| Error::new(code::UNAVAILABLE, e))?;
    Ok(Outcome { effect: format!("seek {what} ({player})"), inverse: None, key: None, state: Json::Null })
}

pub(super) fn media_volume(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: MediaVolumeParams = params(p)?;
    let v = (p.percent / 100.0).clamp(0.0, 1.0);
    if dry {
        return Ok(Outcome { effect: format!("player volume {:.0} %", v * 100.0), inverse: None, key: None, state: Json::Null });
    }
    let effect = crate::media::set_volume(app, v).map_err(|e| Error::new(code::UNAVAILABLE, e))?;
    Ok(Outcome { effect: format!("player volume {effect}"), inverse: None, key: None, state: Json::Null })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct MediaParams {
    /// play-pause, next or previous.
    cmd: String,
    /// Show the OSD (default true).
    osd: Option<bool>,
}

pub(super) fn media_control(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: MediaParams = params(p)?;
    let cmd = crate::media::Cmd::parse(&p.cmd).ok_or_else(|| Error::new(code::INVALID_PARAMS, "cmd: play-pause, next or previous"))?;
    if dry {
        return Ok(Outcome { effect: format!("media {}", p.cmd), inverse: None, key: None, state: Json::Null });
    }
    let player = crate::media::command(app, cmd, p.osd.unwrap_or(true)).map_err(|e| Error::new(code::UNAVAILABLE, e))?;
    Ok(Outcome { effect: format!("media {} ({player})", p.cmd), inverse: None, key: None, state: json!({ "player": player }) })
}
