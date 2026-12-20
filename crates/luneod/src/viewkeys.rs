//! F1 inside the panel (KC 2026-12-11): the keys of the view it was pressed in come first in the
//! Keys list, as their own group above the global binds. The footers show the common keys; this
//! lists all of them, including the ones the footer leaves out (Ctrl+R, Ctrl+O, Ctrl+F …).

use crate::palette::{Area, Mode};

/// (view name, [(keys, what they do)]).
pub type ViewKeys = (&'static str, &'static [(&'static str, &'static str)]);

const SEARCH: &[(&str, &str)] = &[
    ("type", "search apps, windows, actions, settings"),
    ("enter", "open / run the selected row"),
    ("ctrl+enter", "the row's alternative (run a > command in the background, copy instead of paste)"),
    ("tab", "actions of the selected row"),
    ("↑ at the top", "workspaces and windows (overview)"),
    ("← →", "quick settings / notifications and agents"),
    ("ctrl+a, ctrl+c", "select and copy the search text"),
    ("ctrl+v, shift+insert", "paste into the search"),
    ("< text", "ask the AI"),
    ("> command", "run a shell command (enter: terminal)"),
    ("= 2+2", "calculator"),
    ("F1", "this list"),
    ("esc", "clear the search, then close"),
];

const OVERVIEW: &[(&str, &str)] = &[
    ("arrows", "move between workspaces and windows"),
    ("enter", "go to the window or workspace"),
    ("tab", "window menu"),
    ("0–9", "move the window to that workspace"),
    ("del, del", "close the window (asks once)"),
    ("drag", "move a window onto a workspace"),
    ("↓", "back to the list"),
];

const RIGHT: &[(&str, &str)] = &[
    ("enter", "open the notification / agent"),
    ("ctrl+enter", "reply to the notification (when the app takes replies)"),
    ("tab", "notification actions"),
    ("del, backspace", "dismiss"),
    ("←", "back to the list"),
];

const LEFT: &[(&str, &str)] = &[
    ("enter", "switch / open the quick setting"),
    ("space", "quick action (mute, Wi-Fi, Bluetooth on/off)"),
    ("arrows", "move"),
];

const AI: &[(&str, &str)] = &[
    ("type + enter", "ask a follow-up"),
    ("shift+↑↓, click", "pick lines"),
    ("ctrl+c", "copy the picked lines"),
    ("ctrl+f", "find in the answer (enter/↓ next, ↑ previous)"),
    ("enter on a fold", "open \"+ N lines of output\""),
    ("pgup, pgdn", "scroll"),
    ("enter", "confirm a question of the AI · esc: not now"),
    ("ctrl+z", "undo every change of the newest answer"),
    ("esc", "cancel a running request, then back"),
    ("ctrl+n", "new chat (the conversation stays stored)"),
    ("alt+1 2 3", "attach the last app's picture, the clipboard, the marked text (context chips)"),
    ("ctrl+h", "history: continue or delete a conversation"),
    ("ctrl+m", "the model luneo answers with"),
    ("↑ (empty field)", "the apps' pictures"),
];

const CLIPBOARD: &[(&str, &str)] = &[
    ("enter", "paste the entry into the focused window"),
    ("ctrl+c, ctrl+enter", "copy only"),
    ("del", "delete the entry (with an empty filter)"),
    ("type", "filter"),
    ("esc", "back"),
];

const EMOJI: &[(&str, &str)] = &[
    ("enter", "insert into the focused window"),
    ("ctrl+c, ctrl+enter", "copy only"),
    ("type", "filter (English and German names)"),
    ("esc", "back"),
];

const MUSIC: &[(&str, &str)] = &[
    ("type", "search YouTube"),
    ("enter", "play the track and the ones after it"),
    ("media keys", "pause, next, previous"),
    ("esc", "back"),
];

const AUDIO: &[(&str, &str)] = &[
    ("← →", "volume (shift: 1 % steps)"),
    ("enter", "make default / mute"),
    ("tab", "actions (move an app to another output …)"),
    ("type", "filter"),
];

const NETWORK: &[(&str, &str)] = &[
    ("enter", "connect / disconnect"),
    ("tab", "actions (forget, autoconnect, reset adapter)"),
    ("type", "filter"),
];

const BLUETOOTH: &[(&str, &str)] = &[
    ("enter", "connect / disconnect / pair"),
    ("tab", "actions (forget, trust)"),
    ("type", "filter"),
];

const PICKER: &[(&str, &str)] = &[
    ("↑↓, click", "preview"),
    ("enter, click again", "apply"),
    ("type", "filter"),
];

const MENU: &[(&str, &str)] = &[("enter", "run / open"), ("type", "filter"), ("esc", "back")];

const HISTORY: &[(&str, &str)] =
    &[("enter", "continue the conversation"), ("del", "delete it (with an empty filter)"), ("type", "filter by its questions"), ("esc", "back")];

const MODELS: &[(&str, &str)] =
    &[("enter", "answer with this model (also from now on)"), ("type", "filter"), ("esc", "back")];

const FOLDER: &[(&str, &str)] = &[
    ("enter", "pick the folder (a workspace: move there or merge)"),
    ("type", "filter · ~/ or / starts a path"),
    ("tab", "complete the selected folder into the path"),
    ("esc", "clear / close"),
];

const AGENTS: &[(&str, &str)] = &[
    ("enter", "jump into the session's terminal (answer it there)"),
    ("tab", "more: its test monitor, its folder, a new session there"),
    ("type", "filter · claude <project> in the search opens a new session"),
    ("esc", "clear / close"),
];

const SETUP: &[(&str, &str)] = &[
    ("tab", "between the page list and the page"),
    ("↑↓", "move"),
    ("← →, space", "change a value / switch"),
    ("enter", "edit or run the row"),
    ("del", "reset a value to its default"),
    ("type", "search all settings"),
    ("esc", "back"),
];

const CHAT_LIST: &[(&str, &str)] = &[
    ("↑↓", "choose a chat"),
    ("enter, →", "open it and write"),
    ("type", "filter chats"),
    ("drop a file", "on a chat: attach it"),
    ("esc", "back"),
];

const CHAT: &[(&str, &str)] = &[
    ("enter", "send"),
    ("shift+enter", "new line"),
    ("tab", "AI suggestion for a reply (another one: tab again)"),
    ("ctrl+r", "record a voice message (enter sends, esc drops)"),
    ("ctrl+o", "attach media"),
    ("alt+↑↓", "pick messages · ctrl+c copies them"),
    ("drag in messages", "select text (double click a word, triple click a message, ctrl+a all after a click there)"),
    ("shift+arrows, ctrl+a", "select text in the input"),
    ("ctrl+c, ctrl+x, ctrl+v", "copy, cut, paste"),
    ("pgup, pgdn", "scroll · pgup at the top loads older ones"),
    ("click on media", "open the viewer (← → previous/next, space play/pause, shift+← → seek)"),
    ("esc, ←", "back to the list"),
];

/// The keys of the view the panel shows right now.
pub fn current(app: &crate::app::App, mode: Mode, area: Area, ai: bool) -> Option<ViewKeys> {
    Some(match (mode, area) {
        (_, Area::Ws) => ("Overview", OVERVIEW),
        (_, Area::Right) => ("Notifications and agents", RIGHT),
        (_, Area::Left) => ("Quick settings", LEFT),
        (Mode::All, _) if ai => ("AI answer", AI),
        (Mode::All, _) => ("Search", SEARCH),
        (Mode::Clipboard, _) => ("Clipboard", CLIPBOARD),
        (Mode::Emoji, _) => ("Emoji", EMOJI),
        (Mode::Music, _) => ("Music", MUSIC),
        (Mode::Audio, _) => ("Sound", AUDIO),
        (Mode::Network, _) => ("Network", NETWORK),
        (Mode::Bluetooth, _) => ("Bluetooth", BLUETOOTH),
        (Mode::Themes, _) => ("Themes", PICKER),
        (Mode::Menu, _) => ("Menu", MENU),
        (Mode::Folder, _) => ("Folder", FOLDER),
        (Mode::Agents, _) => ("Agents", AGENTS),
        (Mode::Setup, _) => ("Setup", SETUP),
        (Mode::Chats, _) if app.ui.chats.focus == crate::chats::Focus::Chat => ("Chat", CHAT),
        (Mode::Chats, _) => ("Chats", CHAT_LIST),
        (Mode::History, _) => ("History", HISTORY),
        (Mode::Models, _) => ("Models", MODELS),
        (Mode::Keys, _) => return None,
    })
}
