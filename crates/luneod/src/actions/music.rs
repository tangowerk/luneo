//! luneo's own music: the actions, their parameters and what they do.

use super::*;

pub(super) const ACTIONS: &[Def] = &[
    Def {
        name: "music.play",
        class: Class::Reversible,
        summary: "Play YouTube tracks (audio only, with mpv; the first one now, the others after it); undo stops",
        schema: schema::<MusicPlayParams>,
        run: music_play,
        guest: false,
    },
    Def {
        name: "music.search",
        class: Class::ReadOnly,
        summary: "Search YouTube for music: returns the results (id, title, channel, duration in s) for music.play. A hit with duration 0 is a channel (id UC…, detail \"channel\": music.play plays its 25 newest videos) or a live stream (runs until stopped)",
        schema: schema::<MusicSearchParams>,
        run: music_search,
        guest: false,
    },
    Def {
        name: "music.stop",
        class: Class::Reversible,
        summary: "Stop the music luneo plays",
        schema: schema::<EmptyMusicParams>,
        run: music_stop,
        guest: false,
    },
    Def {
        name: "music.jump",
        class: Class::ReadOnly,
        summary: "Play entry `index` (0 = first) of luneo's music queue now",
        schema: schema::<MusicIndexParams>,
        run: music_jump,
        guest: false,
    },
    Def {
        name: "music.remove",
        class: Class::ReadOnly,
        summary: "Take entry `index` out of luneo's music queue",
        schema: schema::<MusicIndexParams>,
        run: music_remove,
        guest: false,
    },
];

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct MusicPlayParams {
    /// Tracks as the music mode lists them (id, title, channel, duration); the first plays now.
    tracks: Vec<crate::music::Track>,
    /// Start at this volume (percent, 0..100: mpv's own level, from the first sound on, without
    /// changing the app's level in the audio mixer); omitted: full.
    volume: Option<u8>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct MusicIndexParams {
    index: usize,
}

pub(super) fn music_jump(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: MusicIndexParams = params(p)?;
    if dry {
        return Ok(Outcome { effect: format!("play queue entry {}", p.index), inverse: None, key: None, state: Json::Null });
    }
    let effect = crate::music::jump(app, p.index).map_err(|e| Error::new(code::UNAVAILABLE, e))?;
    Ok(Outcome { effect, inverse: None, key: None, state: Json::Null })
}

pub(super) fn music_remove(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: MusicIndexParams = params(p)?;
    if dry {
        return Ok(Outcome { effect: format!("remove queue entry {}", p.index), inverse: None, key: None, state: Json::Null });
    }
    let effect = crate::music::remove(app, p.index).map_err(|e| Error::new(code::UNAVAILABLE, e))?;
    Ok(Outcome { effect, inverse: None, key: None, state: Json::Null })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct MusicSearchParams {
    query: String,
}

pub(super) fn music_search(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: MusicSearchParams = params(p)?;
    if !dry {
        crate::music::search_now(app, &p.query);
        crate::palette::music_changed(app);
    }
    Ok(Outcome { effect: format!("searching YouTube for {}", p.query.trim()), inverse: None, key: None, state: Json::Null })
}

pub(super) fn music_play(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: MusicPlayParams = params(p)?;
    let first = p.tracks.first().map(|t| t.title.clone()).ok_or_else(|| Error::new(code::INVALID_PARAMS, "tracks: empty"))?;
    let effect = if dry { format!("play {first}") } else { crate::music::play(app, p.tracks, p.volume.map(|v| v.min(100))).map_err(failed)? };
    Ok(Outcome { effect, inverse: Some(call("music.stop", json!({}))), key: Some("music".into()), state: Json::Null })
}

pub(super) fn music_stop(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let _: EmptyMusicParams = params(p)?;
    let playing = if dry {
        app.ui.music.player.is_some()
    } else {
        let stopped = crate::music::stop(app);
        crate::palette::music_changed(app);
        stopped
    };
    Ok(Outcome { effect: if playing { "music stopped" } else { "no music playing" }.into(), inverse: None, key: Some("music".into()), state: Json::Null })
}
