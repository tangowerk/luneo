//! The panel's AI: the actions, their parameters and what they do.

use super::*;

pub(super) const ACTIONS: &[Def] = &[
    Def {
        name: "ai.ask",
        class: Class::ReadOnly,
        summary: "Ask the AI (headless): its actions run with undo per request, irreversible ones are skipped; events ai.step / ai.done",
        schema: schema::<AskParams>,
        run: ai_ask,
        guest: true,
    },
    Def {
        name: "ai.cancel",
        class: Class::ReadOnly,
        summary: "Cancel the running AI request",
        schema: schema::<Empty>,
        run: ai_cancel,
        guest: true, // Screenshots and recordings of the guest's outputs.
    },
];

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct AskParams {
    text: String,
    /// Validate the model's calls by dry runs instead of running them.
    #[serde(default)]
    dry_run: bool,
    /// Start a new conversation (default: continue the headless one).
    #[serde(default)]
    new: bool,
}

pub(super) fn ai_ask(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: AskParams = params(p)?;
    if dry {
        return Ok(Outcome { effect: format!("ask {:?}", p.text), inverse: None, key: None, state: Json::Null });
    }
    let id = crate::ai::ask(app, &p.text, p.dry_run, true, p.new).map_err(|e| Error::new(code::UNAVAILABLE, e))?;
    Ok(Outcome { effect: format!("asked {:?}", p.text), inverse: None, key: None, state: json!({ "session": id }) })
}

pub(super) fn ai_cancel(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let _: Empty = params(p)?;
    if !dry {
        crate::ai::cancel(app);
    }
    Ok(Outcome { effect: "cancelled".into(), inverse: None, key: None, state: Json::Null })
}
