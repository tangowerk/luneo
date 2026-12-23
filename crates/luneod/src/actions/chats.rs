//! WhatsApp and the Chats window: the actions, their parameters and what they do.

use super::*;

pub(super) const ACTIONS: &[Def] = &[
    Def {
        name: "whatsapp.status",
        class: Class::ReadOnly,
        summary: "WhatsApp link state and counts only (chats, unread, messages stored): never names or message text. Linking is done by the user in Setup → WhatsApp; the panel's chats mode (panel.show mode=chats) shows the chats",
        schema: schema::<EmptyMusicParams>,
        run: whatsapp_status,
        guest: false,
    },
    Def {
        name: "whatsapp.open",
        class: Class::ReadOnly,
        summary: "Open a WhatsApp chat (id) in the panel's chats mode; it counts as read there",
        schema: schema::<ChatOpenParams>,
        run: whatsapp_open,
        guest: false,
    },
];

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ChatOpenParams {
    /// Chat id as the chat list has it.
    chat: String,
}

pub(super) fn whatsapp_open(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: ChatOpenParams = params(p)?;
    if !app.core.whatsapp.chats.iter().any(|c| c.id == p.chat) {
        return Err(failed("no such chat".to_string()));
    }
    if !dry {
        crate::chats::open(app, Some(&p.chat));
    }
    Ok(Outcome { effect: "chat opened".into(), inverse: None, key: None, state: Json::Null })
}

pub(super) fn whatsapp_status(app: &mut App, p: Json, _dry: bool) -> Result<Outcome, Error> {
    let _: EmptyMusicParams = params(p)?;
    let w = &app.core.whatsapp;
    let effect = if !app.core.config.whatsapp.enabled {
        "WhatsApp is off (not linked)".to_string()
    } else {
        format!("WhatsApp {}: {} chats, {} unread", w.status, w.chats.len(), crate::whatsapp::unread(app))
    };
    Ok(Outcome { effect, inverse: None, key: None, state: crate::whatsapp::state(app) })
}
