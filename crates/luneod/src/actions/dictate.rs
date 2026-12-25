//! Dictation: the actions, their parameters and what they do.

use super::*;

pub(super) const ACTIONS: &[Def] = &[
    Def {
        name: "dictation.start",
        class: Class::Reversible,
        summary: "Start dictation (speech to text): with hold = a keysym it stops when that key is released (push-to-talk), else at the next pause; again while running stops it; ai = true sends the text to luneo's AI as a command instead of typing it",
        schema: schema::<DictateStartParams>,
        run: dictate_start,
        guest: false, // the real microphone (LUNEO_GUEST_ALLOW=dictate. with LUNEO_DICTATE_FILE)
    },
    Def {
        name: "dictation.stop",
        class: Class::Reversible,
        summary: "Stop dictation and type the recognised text (panel input, the focused Claude Code session, or the focused window)",
        schema: schema::<Empty>,
        run: dictate_stop,
        guest: false,
    },
    Def {
        name: "dictation.cancel",
        class: Class::Reversible,
        summary: "Stop dictation without recognising it",
        schema: schema::<Empty>,
        run: dictate_cancel,
        guest: false,
    },
    Def {
        name: "dictation.last",
        class: Class::Reversible,
        summary: "Type the last dictated text again where the focus is",
        schema: schema::<Empty>,
        run: dictate_last,
        guest: false,
    },
    Def {
        name: "dictation.undo",
        class: Class::Reversible,
        summary: "Remove the last dictated text (Backspace), if its window still has the focus",
        schema: schema::<Empty>,
        run: dictate_undo,
        guest: false,
    },
];

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct DictateStartParams {
    /// Keysym of the held key (e.g. "less"): recording stops when it is released.
    #[serde(default)]
    hold: Option<String>,
    /// The text becomes an AI request instead of being typed (the panel stays closed).
    #[serde(default)]
    ai: bool,
}

pub(super) fn dictate_outcome(effect: String) -> Outcome {
    Outcome { effect, inverse: None, key: Some("dictate".into()), state: crate::dictate::state_json_empty() }
}

pub(super) fn dictate_start(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: DictateStartParams = params(p)?;
    if dry {
        return Ok(dictate_outcome("would start dictation".into()));
    }
    crate::dictate::start(app, p.hold, p.ai).map(dictate_outcome).map_err(failed)
}

pub(super) fn dictate_stop(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let _: Empty = params(p)?;
    if dry {
        return Ok(dictate_outcome("would stop dictation".into()));
    }
    Ok(dictate_outcome(crate::dictate::stop(app)))
}

pub(super) fn dictate_cancel(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let _: Empty = params(p)?;
    if dry {
        return Ok(dictate_outcome("would cancel dictation".into()));
    }
    Ok(dictate_outcome(crate::dictate::cancel(app)))
}

pub(super) fn dictate_last(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let _: Empty = params(p)?;
    if dry {
        return Ok(dictate_outcome("would type the last dictation again".into()));
    }
    crate::dictate::paste_last(app).map(dictate_outcome).map_err(failed)
}

pub(super) fn dictate_undo(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let _: Empty = params(p)?;
    if dry {
        return Ok(dictate_outcome("would remove the last dictation".into()));
    }
    crate::dictate::undo_last(app).map(dictate_outcome).map_err(failed)
}
