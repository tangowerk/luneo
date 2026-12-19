//! Action registry: every user-visible change goes through here (CLI, keybinds, later palette,
//! AI and MCP). Each action declares its class; reversible ones return their inverse, which the
//! journal keeps for `undo`; irreversible ones need `confirm`. Every action supports `dry_run`.

use luneo_proto::{ActionInfo, Call, Class, Error, RunResult, code};
use schemars::JsonSchema;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value as Json, json};

use crate::app::App;
use crate::audio::{Level, Target};
use crate::osd::{OsdKind, OsdState};
use crate::{config, daemon, ipc, items, palette, spawn, status, ui};

pub struct Outcome {
    /// Human-readable effect, e.g. "volume 40 → 45".
    pub effect: String,
    /// None: nothing changed (or nothing to undo).
    pub inverse: Option<Call>,
    /// Coalescing key for the journal (default: the action name).
    pub key: Option<String>,
    pub state: Json,
}

type RunFn = fn(&mut App, Json, bool) -> Result<Outcome, Error>;

pub struct Def {
    pub name: &'static str,
    pub class: Class,
    pub summary: &'static str,
    schema: fn() -> Json,
    run: RunFn,
}

fn schema<T: JsonSchema>() -> Json {
    let mut s = serde_json::to_value(schemars::schema_for!(T)).unwrap_or(Json::Null);
    if let Some(o) = s.as_object_mut() {
        o.remove("$schema");
        o.remove("title");
    }
    s
}

fn params<T: DeserializeOwned>(v: Json) -> Result<T, Error> {
    let v = if v.is_null() { json!({}) } else { v };
    serde_json::from_value(v).map_err(|e| Error::new(code::INVALID_PARAMS, e.to_string()))
}

fn failed(e: impl Into<String>) -> Error {
    Error::new(code::FAILED, e)
}

fn call(name: &str, params: Json) -> Call {
    Call { name: name.into(), params }
}

pub const ACTIONS: &[Def] = &[
    Def {
        name: "desktop.zoom",
        class: Class::ReadOnly,
        summary: "Zoom the screen around the pointer: step in, out ([desktop] zoom_step) or reset",
        schema: schema::<ZoomParams>,
        run: desktop_zoom,
    },
    Def {
        name: "music.play",
        class: Class::Reversible,
        summary: "Play YouTube tracks (audio only, with mpv; the first one now, the others after it); undo stops",
        schema: schema::<MusicPlayParams>,
        run: music_play,
    },
    Def {
        name: "music.search",
        class: Class::ReadOnly,
        summary: "Search YouTube for music: returns the results (id, title, channel, duration in s) for music.play; the panel's music mode (panel mode \"music\") lists them too. A hit with duration 0 is a channel (id UC…, detail \"channel\": music.play plays its 25 newest videos) or a live stream (runs until stopped)",
        schema: schema::<MusicSearchParams>,
        run: music_search,
    },
    Def {
        name: "desktop.agents",
        class: Class::ReadOnly,
        summary: "The coding-agent sessions (Claude Code) of the agents column: name, project dir, state (working, waiting for an answer, done), their terminal window address, what each is doing, its open question and last text; plus what agents did on this desktop lately (their clicks, keys and other tool calls, newest first) and the newest undoable changes with who made them",
        schema: schema::<AgentsParams>,
        run: desktop_agents,
    },
    Def {
        name: "desktop.latency",
        class: Class::ReadOnly,
        summary: "What the person waited for (B-197): luneo-wm's latency counters, input to screen per second (last 60 s) and per minute (last hour), late frames, hold timeouts, bind round trips, the worst apps of the hour. Each call also asks luneo-wm for fresh numbers: `age_ms` says how old these are (call again for fresh ones)",
        schema: schema::<Empty>,
        run: desktop_latency,
    },
    Def {
        name: "keys.list",
        class: Class::ReadOnly,
        summary: "The key binds (the same list as the panel's keys mode): group, what it does, keys, and the combo for keyboard:press; `query` filters by words",
        schema: schema::<KeysListParams>,
        run: keys_list,
    },
    Def {
        name: "desktop.undo",
        class: Class::ReadOnly,
        summary: "Undo the newest undoable step, like the user's Super+Ctrl+Z (`luneo undo`); an agent may only undo its own steps: refused when the newest step is the user's or another agent's",
        schema: schema::<Empty>,
        run: desktop_undo,
    },
    Def {
        name: "dictate.start",
        class: Class::Reversible,
        summary: "Start dictation (speech to text): with hold = a keysym it stops when that key is released (push-to-talk), else at the next pause; again while running stops it; ai = true sends the text to luneo's AI as a command instead of typing it",
        schema: schema::<DictateStartParams>,
        run: dictate_start,
    },
    Def {
        name: "dictate.stop",
        class: Class::Reversible,
        summary: "Stop dictation and type the recognised text (panel input, the focused Claude Code session, or the focused window)",
        schema: schema::<Empty>,
        run: dictate_stop,
    },
    Def {
        name: "dictate.cancel",
        class: Class::Reversible,
        summary: "Stop dictation without recognising it",
        schema: schema::<Empty>,
        run: dictate_cancel,
    },
    Def {
        name: "dictate.last",
        class: Class::Reversible,
        summary: "Type the last dictated text again where the focus is",
        schema: schema::<Empty>,
        run: dictate_last,
    },
    Def {
        name: "dictate.undo",
        class: Class::Reversible,
        summary: "Remove the last dictated text (Backspace), if its window still has the focus",
        schema: schema::<Empty>,
        run: dictate_undo,
    },
    Def {
        name: "music.stop",
        class: Class::Reversible,
        summary: "Stop the music luneo plays",
        schema: schema::<EmptyMusicParams>,
        run: music_stop,
    },
    Def {
        name: "whatsapp.status",
        class: Class::ReadOnly,
        summary: "WhatsApp link state and counts only (chats, unread, messages stored): never names or message text. Linking is done by the user in Setup → WhatsApp; the panel's chats mode (panel.show mode=chats) shows the chats",
        schema: schema::<EmptyMusicParams>,
        run: whatsapp_status,
    },
    Def {
        name: "whatsapp.open",
        class: Class::ReadOnly,
        summary: "Open a WhatsApp chat (id) in the panel's chats mode; it counts as read there",
        schema: schema::<ChatOpenParams>,
        run: whatsapp_open,
    },
    Def {
        name: "agents.claude_limits",
        class: Class::Reversible,
        summary: "Show Claude Code's subscription limits in the panel: on puts luneo's status line command into Claude Code's settings (the user's own one keeps showing), off gives it back",
        schema: schema::<NotifyDndParams>,
        run: agents_claude_limits,
    },
    Def {
        name: "agents.permission_hook",
        class: Class::Reversible,
        summary: "Claude Code's permission questions in the panel: on adds luneo's PermissionRequest hook to Claude Code's settings (the terminal dialog stays usable), off removes it",
        schema: schema::<NotifyDndParams>,
        run: agents_permission_hook,
    },
    Def {
        name: "session.answer",
        class: Class::ReadOnly,
        summary: "Answer a Claude Code session's open permission question (allow true/false); pid from introspect .agents",
        schema: schema::<AgentAnswerParams>,
        run: session_answer,
    },
    Def {
        name: "session.reply",
        class: Class::ReadOnly,
        summary: "Type a message + Enter into a Claude Code session's terminal (without focusing it)",
        schema: schema::<AgentReplyParams>,
        run: session_reply,
    },
    Def {
        name: "session.interrupt",
        class: Class::ReadOnly,
        summary: "Interrupt a Claude Code session (Esc in its terminal)",
        schema: schema::<AgentPidParams>,
        run: session_interrupt,
    },
    Def {
        name: "lane.start",
        class: Class::ReadOnly,
        summary: "Start an agent lane (B-196): Claude Code works on task in dir (default: the place the palette proposes) with luneo scope testmonitor; a second task for a busy folder waits in the queue",
        schema: schema::<LaneStartParams>,
        run: lane_start,
    },
    Def {
        name: "lane.pause",
        class: Class::ReadOnly,
        summary: "Pause an agent lane: its Claude Code ends, lane.resume continues the session; a queued lane leaves the queue",
        schema: schema::<LaneIdParams>,
        run: lane_pause,
    },
    Def {
        name: "lane.close",
        class: Class::ReadOnly,
        summary: "Close an agent lane (its process ends; the Claude Code session stays resumable with claude --resume)",
        schema: schema::<LaneIdParams>,
        run: lane_close,
    },
    Def {
        name: "lane.resume",
        class: Class::ReadOnly,
        summary: "Continue an interrupted, failed or finished agent lane, with text as the next message (default: carry on)",
        schema: schema::<LaneResumeParams>,
        run: lane_resume,
    },
    Def {
        name: "lane.answer",
        class: Class::ReadOnly,
        summary: "Answer an agent lane's open permission question (allow true/false; always: allow and don't ask again for it in this lane)",
        schema: schema::<LaneAnswerParams>,
        run: lane_answer,
    },
    Def {
        name: "network.reset_adapter",
        class: Class::ReadOnly,
        summary: "Reset a hung USB network adapter (like replugging it; asks for the password); interface default: the wired one",
        schema: schema::<ResetAdapterParams>,
        run: network_reset_adapter,
    },
    Def {
        name: "drive.eject",
        class: Class::ReadOnly,
        summary: "Unmount a removable drive and power it off (drive = device, label or mount point; default: the last mounted)",
        schema: schema::<DriveParams>,
        run: drive_eject,
    },
    Def {
        name: "desktop.key",
        class: Class::ReadOnly,
        summary: "Universal copy/paste: send Ctrl+C/V/X/A to the focused window (Ctrl+Shift+C/V in terminals); what = copy, paste, cut or all",
        schema: schema::<UniversalParams>,
        run: desktop_key,
    },
    Def {
        name: "audio.volume",
        class: Class::Reversible,
        summary: "Set or change the volume (percent, 0..100) of the default output or input, another device (device), or an app playing sound (app)",
        schema: schema::<VolumeParams>,
        run: audio_volume,
    },
    Def {
        name: "audio.mute",
        class: Class::Reversible,
        summary: "Mute, unmute or toggle the default output or input, another device (device), or an app playing sound (app)",
        schema: schema::<MuteParams>,
        run: audio_mute,
    },
    Def {
        name: "audio.input",
        class: Class::Reversible,
        summary: "Switch the default audio input (microphone)",
        schema: schema::<OutputParams>,
        run: audio_input,
    },
    Def {
        name: "audio.move",
        class: Class::Reversible,
        summary: "Play an app's sound on another output (output absent: follow the default output again)",
        schema: schema::<MoveParams>,
        run: audio_move,
    },
    Def {
        name: "display.brightness",
        class: Class::Reversible,
        summary: "Set or change the display brightness (percent)",
        schema: schema::<LevelParams>,
        run: display_brightness,
    },
    Def {
        name: "config.set",
        class: Class::Reversible,
        summary: "Set a config key in luneo.toml (dotted, e.g. osd.timeout_ms), keeping comments",
        schema: schema::<ConfigSetParams>,
        run: config_set,
    },
    Def {
        name: "config.unset",
        class: Class::Reversible,
        summary: "Remove a config key from luneo.toml (back to the default)",
        schema: schema::<ConfigKeyParams>,
        run: config_unset,
    },
    Def {
        name: "keyboard.layout",
        class: Class::Reversible,
        summary: "Set the keyboard layouts in one step: layout (xkb codes, comma separated, e.g. \"de,us\"), variant (per layout, comma separated), options (xkb options incl. the grp: switch key); null or empty goes back to the default",
        schema: schema::<KeyboardLayoutParams>,
        run: keyboard_layout,
    },
    Def {
        name: "apps.default",
        class: Class::Reversible,
        summary: "Set the default app for a kind of file or link (category: browser, mail, files, text, images, video, music, pdf, archives; app: desktop id) or for single types (set: {mime: desktop id or null}); written to ~/.config/mimeapps.list",
        schema: schema::<AppsDefaultParams>,
        run: apps_default,
    },
    Def {
        name: "file.open",
        class: Class::Reversible,
        summary: "Open a file with its default app, or the folder it is in (folder: true); nothing to undo",
        schema: schema::<FileOpenParams>,
        run: file_open,
    },
    Def {
        name: "workspace.map",
        class: Class::ReadOnly,
        summary: "Workspaces: open the map (every monitor shows its 9 workspaces live: click or drag windows, pick one), or close it when it is open",
        schema: schema::<Empty>,
        run: ws_map,
    },
    Def {
        name: "workspace.go",
        class: Class::Reversible,
        summary: "Workspaces: go to the next / previous workspace with windows (all monitors), to workspace N (1–9) of the focused monitor, to the nearest window of this workspace in a direction, or to a window (to = next|prev|left|right|up|down|N|0x…: its workspace, then the window)",
        schema: schema::<WsGoParams>,
        run: ws_go,
    },
    Def {
        name: "workspace.dir",
        class: Class::Reversible,
        summary: "Workspaces: bind a workspace (default the focused one; workspace = its id) to a folder (dir: a path, ~ for home; a folder inside a git checkout means the repository's root); a workspace already on that folder takes its windows (they merge)",
        schema: schema::<WsDirParams>,
        run: ws_dir,
    },
    Def {
        name: "workspace.layout",
        class: Class::Reversible,
        summary: "Workspaces: a workspace's layout (default the focused monitor's; workspace = its id): master (master and stack), grid, dwindle, columns (scrolling), next (the next of these, as Super+L), or reset (the dividers back: master 55 %, equal tiles, dwindle halves, columns half wide)",
        schema: schema::<WsLayoutParams>,
        run: ws_layout,
    },
    Def {
        name: "workspace.note",
        class: Class::Reversible,
        summary: "Workspaces: pin a note to a folder or workspace (default the folder the focused window works in, as its header shows, else the focused workspace; workspace = a folder ~/… or #<id>)",
        schema: schema::<WsNoteParams>,
        run: ws_note,
    },
    Def {
        name: "workspace.unnote",
        class: Class::Reversible,
        summary: "Workspaces: remove a note from a workspace by its id (desktop_state notes / workspace.note's reply)",
        schema: schema::<WsUnnoteParams>,
        run: ws_unnote,
    },
    Def {
        name: "workspace.list",
        class: Class::Reversible,
        summary: "Workspaces: pin a short list to a workspace (e.g. the project's open backlog items); no items removes it",
        schema: schema::<WsListParams>,
        run: ws_list,
    },
    Def {
        name: "workspace.focus",
        class: Class::Reversible,
        summary: "Switch to a workspace by id",
        schema: schema::<WorkspaceParams>,
        run: workspace_focus,
    },
    Def {
        name: "window.close",
        class: Class::Irreversible,
        summary: "Close a window (default: the active one); unsaved data may be lost",
        schema: schema::<WindowParams>,
        run: window_close,
    },
    Def {
        name: "display.kbd_backlight",
        class: Class::Reversible,
        summary: "Set or change the keyboard backlight (percent, or step = one device level; cycle = next level, wrapping)",
        schema: schema::<KbdParams>,
        run: display_kbd_backlight,
    },
    Def {
        name: "app.run",
        class: Class::Reversible,
        summary: "Run a command (nothing to undo): focus = launch-or-focus by window class regex (restores a minimized match), here = start in the focused terminal's directory; returns at once (to wait for a command to end and get its exit code and output, agents use app:exec with wait_exit)",
        schema: schema::<RunParams>,
        run: app_run,
    },
    Def {
        name: "window.minimize",
        class: Class::Reversible,
        summary: "Minimize a window (default: the active one) into the info panel",
        schema: schema::<WindowParams>,
        run: window_minimize,
    },
    Def {
        name: "window.restore",
        class: Class::Reversible,
        summary: "Restore a minimized window (default: the newest) to its workspace and focus it",
        schema: schema::<WindowParams>,
        run: window_restore,
    },
    Def {
        name: "window.close_all",
        class: Class::Irreversible,
        summary: "Close all windows, minimized ones included; unsaved data may be lost",
        schema: schema::<Empty>,
        run: window_close_all,
    },
    Def {
        name: "osd.show",
        class: Class::ReadOnly,
        summary: "Show the OSD with a value (no system change)",
        schema: schema::<OsdParams>,
        run: osd_show,
    },
    Def {
        name: "osd.hide",
        class: Class::ReadOnly,
        summary: "Hide the OSD",
        schema: schema::<Empty>,
        run: osd_hide,
    },
    Def {
        name: "panel.toggle",
        class: Class::ReadOnly,
        summary: "Open or close the panel (search + dashboard) on the focused monitor; mode opens it in a mode (an open panel in another mode switches)",
        schema: schema::<PanelParams>,
        run: panel_toggle,
    },
    Def {
        name: "panel.rows",
        class: Class::ReadOnly,
        summary: "The open panel's clickable spots: list rows (music results, settings, apps: panel:row:…), agent cards and their buttons (panel:agent:<name>[:allow|deny|reply|jump|stop]; a card shows its buttons only while the pointer is over it: move there first, a ref is resolved when the step runs), the search field (panel:search), the quick buttons in the header (panel:quick:<name>: a switch switches, a chip – audio, network, bluetooth – opens its view; panel:quick:<name>:open is the same chip), volume bars (panel:level:<key>, @N for N %), workspace previews (panel:workspace:<id>), media buttons (panel:media:…), notifications and their buttons, setup pages (panel:setup:<page>): ref, title, group, global logical rect [x, y, w, h]. Mouse tools take ref instead of x, y and hit the spot where it is at that moment, even when the list moved since; a ref fails while the panel is closed (Escape in a mode such as audio closes the whole panel). Right after a click this waits up to 1.2 s for a panel that closes and reopens in another mode",
        schema: schema::<Empty>,
        run: panel_rows,
    },
    Def {
        name: "panel.show",
        class: Class::ReadOnly,
        summary: "Open the panel; mode: all (default), themes, backgrounds, clipboard, emoji, menu, keys, setup or folder (pick the folder of a workspace, workspace = id, or the folder a window moves to, window = 0x…); query puts text into its search (\"< …\" asks the AI), submit: true runs such an AI request right away (then ai_wait waits for the answer) or a shell command \"> …\" (in a terminal, background: true without; needs the agent grant)",
        schema: schema::<PanelParams>,
        run: panel_show,
    },
    Def {
        name: "panel.hide",
        class: Class::ReadOnly,
        summary: "Close the panel",
        schema: schema::<Empty>,
        run: panel_hide,
    },
    Def {
        name: "panel.type",
        class: Class::ReadOnly,
        summary: "Feed keys to the open panel: text plus <down> <up> <left> <right> <home> <end> <tab> <enter> <esc> <bs> <del> <f1>…<f24> <C-u> <S-enter>, modifiers C S A and M (Super) (tests)",
        schema: schema::<TypeParams>,
        run: panel_type,
    },
    Def {
        name: "panel.snapshot",
        class: Class::ReadOnly,
        summary: "Render the panel in every mode, toasts and the media OSD offscreen into PAM files (visual checks)",
        schema: schema::<SnapshotParams>,
        run: panel_snapshot,
    },
    Def {
        name: "item.add",
        class: Class::ReadOnly,
        summary: "Add or replace (same id) an item in the info panel's column; new ones show as toast",
        schema: schema::<ItemParams>,
        run: item_add,
    },
    Def {
        name: "item.remove",
        class: Class::ReadOnly,
        summary: "Remove items by id or by source",
        schema: schema::<ItemRemoveParams>,
        run: item_remove,
    },
    Def {
        name: "item.clear",
        class: Class::ReadOnly,
        summary: "Dismiss all dismissable items (\"Clear all\")",
        schema: schema::<Empty>,
        run: item_clear,
    },
    Def {
        name: "window.focus",
        class: Class::Reversible,
        summary: "Focus a window (switches to its workspace)",
        schema: schema::<WindowAddrParams>,
        run: window_focus,
    },
    Def {
        name: "window.folder",
        class: Class::Reversible,
        summary: "Set the folder a window's header shows (notes, git): dir a path (~/…; in a git checkout its root), empty: found automatically again",
        schema: schema::<WindowFolderParams>,
        run: window_folder,
    },
    Def {
        name: "window.move",
        class: Class::Reversible,
        summary: "Move a window to a workspace (id, name or folder) or a monitor without following it",
        schema: schema::<WindowMoveParams>,
        run: window_move,
    },
    Def {
        name: "window.grow",
        class: Class::Reversible,
        summary: "Resize a tiled window's tile by width, height px (negative: smaller) through a divider it shares",
        schema: schema::<WindowGrowParams>,
        run: window_grow,
    },
    Def {
        name: "window.swap",
        class: Class::Reversible,
        summary: "Swap two tiled windows' places (focus stays): `with` another window's address, or the neighbour in `direction` (left, right, up, down)",
        schema: schema::<WindowSwapParams>,
        run: window_swap,
    },
    Def {
        name: "window.set",
        class: Class::Reversible,
        summary: "Set a window's position and size (global logical pixels; a tiled window becomes floating), floating or tiled, fullscreen or maximized",
        schema: schema::<WindowSetParams>,
        run: window_set,
    },
    Def {
        name: "app.launch",
        class: Class::Reversible,
        summary: "Launch an application by desktop id (nothing to undo)",
        schema: schema::<LaunchParams>,
        run: app_launch,
    },
    Def {
        name: "ai.ask",
        class: Class::ReadOnly,
        summary: "Ask the AI (headless): its actions run with undo per request, irreversible ones are skipped; events ai.step / ai.done",
        schema: schema::<AskParams>,
        run: ai_ask,
    },
    Def {
        name: "ai.cancel",
        class: Class::ReadOnly,
        summary: "Cancel the running AI request",
        schema: schema::<Empty>,
        run: ai_cancel,
    },
    Def {
        name: "notify.list",
        class: Class::ReadOnly,
        summary: "List desktop notifications in the panel (newest first) with app, text, actions and progress",
        schema: schema::<NotifyListParams>,
        run: notify_list,
    },
    Def {
        name: "notify.dismiss",
        class: Class::ReadOnly,
        summary: "Dismiss notifications: by id, all of an app, or all",
        schema: schema::<NotifyDismissParams>,
        run: notify_dismiss,
    },
    Def {
        name: "notify.invoke",
        class: Class::Irreversible,
        summary: "Run an action of a notification in its app (default = clicking it)",
        schema: schema::<NotifyInvokeParams>,
        run: notify_invoke,
    },
    Def {
        name: "notify.reply",
        class: Class::Irreversible,
        summary: "Send an inline reply to a notification that offers one (e.g. a chat message)",
        schema: schema::<NotifyReplyParams>,
        run: notify_reply,
    },
    Def {
        name: "notify.dnd",
        class: Class::Reversible,
        summary: "Do not disturb on/off (absent: toggle): no toasts or sounds except critical",
        schema: schema::<NotifyDndParams>,
        run: notify_dnd,
    },
    Def {
        name: "notify.summarize",
        class: Class::ReadOnly,
        summary: "Sum up the panel's notifications in one row on top (counts by importance, then a short AI summary)",
        schema: schema::<Empty>,
        run: notify_summarize,
    },
    Def {
        name: "notify.mute",
        class: Class::Reversible,
        summary: "Mute (panel only, no toast or sound) or unmute an app's notifications via a rule",
        schema: schema::<NotifyMuteParams>,
        run: notify_mute,
    },
    Def {
        name: "notify.send",
        class: Class::ReadOnly,
        summary: "Show a desktop notification (toast + panel) from luneo or an agent",
        schema: schema::<NotifySendParams>,
        run: notify_send,
    },
    Def {
        name: "lock",
        class: Class::ReadOnly,
        summary: "Lock the screen (unlock with password or fingerprint)",
        schema: schema::<Empty>,
        run: lock_screen,
    },
    Def {
        name: "idle.stay_awake",
        class: Class::Reversible,
        summary: "Stay awake on/off (absent: toggle): no idle lock or suspend while on",
        schema: schema::<NotifyDndParams>,
        run: stay_awake,
    },
    Def {
        name: "screensaver.show",
        class: Class::ReadOnly,
        summary: "Show the screensaver now; the next input ends it, or `seconds` (default: until input)",
        schema: schema::<SaverParams>,
        run: screensaver_show,
    },
    Def {
        name: "media.control",
        class: Class::ReadOnly,
        summary: "Play/pause, next or previous track, or cycle repeat (off → list → track) on the media player that started playing last",
        schema: schema::<MediaParams>,
        run: media_control,
    },
    Def {
        name: "clipboard.clear",
        class: Class::Irreversible,
        summary: "Delete the clipboard history",
        schema: schema::<Empty>,
        run: clipboard_clear,
    },
    Def {
        name: "system.suspend",
        class: Class::ReadOnly,
        summary: "Suspend (sleep); the screen locks first",
        schema: schema::<Empty>,
        run: sys_suspend,
    },
    Def {
        name: "system.hibernate",
        class: Class::ReadOnly,
        summary: "Hibernate (save the session to disk and power off)",
        schema: schema::<Empty>,
        run: sys_hibernate,
    },
    Def {
        name: "system.logout",
        class: Class::Irreversible,
        summary: "Log out (ends the session, closes every app)",
        schema: schema::<Empty>,
        run: sys_logout,
    },
    Def {
        name: "system.restart_wm",
        class: Class::Irreversible,
        summary: "Restart luneo-wm and luneod without logging out (closes every app)",
        schema: schema::<Empty>,
        run: sys_restart_wm,
    },
    Def {
        name: "system.reboot",
        class: Class::Irreversible,
        summary: "Restart the computer",
        schema: schema::<Empty>,
        run: sys_reboot,
    },
    Def {
        name: "system.shutdown",
        class: Class::Irreversible,
        summary: "Shut down the computer",
        schema: schema::<Empty>,
        run: sys_shutdown,
    },
    Def {
        name: "display.nightlight",
        class: Class::Reversible,
        summary: "Nightlight on/off (absent: toggle): warmer colours on every monitor",
        schema: schema::<NotifyDndParams>,
        run: nightlight,
    },
    Def {
        name: "display.scale",
        class: Class::Reversible,
        summary: "Set a monitor's scale (kept across restarts), e.g. 1, 1.25, 1.5, 2",
        schema: schema::<ScaleParams>,
        run: display_scale,
    },
    Def {
        name: "bluetooth.power",
        class: Class::Reversible,
        summary: "Bluetooth on/off (absent: toggle); turning on also lifts an rfkill soft block",
        schema: schema::<NotifyDndParams>,
        run: bt_power,
    },
    Def {
        name: "bluetooth.connect",
        class: Class::Reversible,
        summary: "Connect a paired Bluetooth device (name, part of it, or address); runs in the background",
        schema: schema::<BtDeviceParams>,
        run: bt_connect,
    },
    Def {
        name: "bluetooth.disconnect",
        class: Class::Reversible,
        summary: "Disconnect a Bluetooth device (name, part of it, or address)",
        schema: schema::<BtDeviceParams>,
        run: bt_disconnect,
    },
    Def {
        name: "bluetooth.trust",
        class: Class::Reversible,
        summary: "Trust a paired Bluetooth device (it may reconnect by itself) or stop trusting it",
        schema: schema::<BtTrustParams>,
        run: bt_trust,
    },
    Def {
        name: "bluetooth.pair",
        class: Class::Irreversible,
        summary: "Pair with a Bluetooth device found nearby (see bluetooth.discover), then connect; codes are confirmed on screen",
        schema: schema::<BtDeviceParams>,
        run: bt_pair,
    },
    Def {
        name: "bluetooth.forget",
        class: Class::Irreversible,
        summary: "Remove a paired Bluetooth device (it has to be paired again)",
        schema: schema::<BtDeviceParams>,
        run: bt_forget,
    },
    Def {
        name: "bluetooth.discover",
        class: Class::ReadOnly,
        summary: "Search for nearby Bluetooth devices for 2 minutes (absent/true) or stop; found devices appear in introspect .bluetooth.devices (rssi set)",
        schema: schema::<NotifyDndParams>,
        run: bt_discover,
    },
    Def {
        name: "network.wifi",
        class: Class::Reversible,
        summary: "Wi-Fi on/off (absent: toggle)",
        schema: schema::<NotifyDndParams>,
        run: net_wifi,
    },
    Def {
        name: "network.tailscale",
        class: Class::Reversible,
        summary: "Tailscale on/off (absent: toggle); a node that needs a sign-in opens the login page",
        schema: schema::<NotifyDndParams>,
        run: net_tailscale,
    },
    Def {
        name: "network.connect",
        class: Class::Reversible,
        summary: "Connect a saved network connection (Wi-Fi, wired, VPN) or an open Wi-Fi in range; networks with a new password are joined in the panel (panel_show mode network), never through this action",
        schema: schema::<NetParams>,
        run: net_connect,
    },
    Def {
        name: "network.disconnect",
        class: Class::Reversible,
        summary: "Disconnect a network connection (name or uuid, see desktop_state network.active)",
        schema: schema::<NetParams>,
        run: net_disconnect,
    },
    Def {
        name: "network.autoconnect",
        class: Class::Reversible,
        summary: "Whether a saved network connection comes up by itself (absent: toggle)",
        schema: schema::<NetAutoParams>,
        run: net_autoconnect,
    },
    Def {
        name: "network.forget",
        class: Class::Irreversible,
        summary: "Delete a saved network connection (its password too)",
        schema: schema::<NetParams>,
        run: net_forget,
    },
    Def {
        name: "network.scan",
        class: Class::ReadOnly,
        summary: "Scan for Wi-Fi networks; the result appears in desktop_state network.in_range a few seconds later",
        schema: schema::<Empty>,
        run: net_scan,
    },
    Def {
        name: "autostart.set",
        class: Class::Reversible,
        summary: "Set or remove autostart commands ([[autostart]] in luneo.toml, run once per login): cmd = the command, entry = { enabled } (enabled = false keeps it without running it), null removes it",
        schema: schema::<AutostartParams>,
        run: autostart_set,
    },
    Def {
        name: "wm.rules",
        class: Class::Reversible,
        summary: "Set or remove luneo-wm's window rules ([[window_rule]] in luneo.toml, kept by name): rule = { enabled, match: { app_id, title } (regexes over the whole text, at least one), workspace (a name or 1-9), output (an [[output]] name or connector), fullscreen, floating, size \"WxH\" }, null removes it; at = list index for a new rule (rules apply in order; default: the end). luneo-wm reloads the file itself",
        schema: schema::<WmRulesParams>,
        run: wm_rules,
    },
    Def {
        name: "wm.outputs",
        class: Class::Reversible,
        summary: "Set or remove luneo-wm's monitor entries ([[output]] in luneo.toml, kept by name: a connector like \"DP-2\" or \"desc:<make model serial>\"): output = { mode \"WxH\" or \"WxH@Hz\", position \"XxY\" (logical px), scale, transform normal|90|180|270|flipped|flipped-90|flipped-180|flipped-270, vrr off|on|fullscreen, enabled }, null removes the entry. luneo-wm reloads the file itself",
        schema: schema::<WmOutputsParams>,
        run: wm_outputs,
    },
    Def {
        name: "keys.bind",
        class: Class::Reversible,
        summary: "Set the user's key binds on key combinations ([[bind]] in luneo.toml; keys like \"SUPER + SHIFT + W\" or \"SUPER + code:20\"; each entry: desc plus one of luneo (luneo CLI command), exec (shell command) or dsp (+ args, a window action, Hyprland dispatcher names), options repeating/locked/release; {unbind: true} switches luneo's default off; entries null goes back to luneo's defaults); the compositor picks them up at once",
        schema: schema::<KeysBindParams>,
        run: keys_bind,
    },
    Def {
        name: "printer.list",
        class: Class::ReadOnly,
        summary: "Printers through CUPS: added ones and driverless printers found on the network (name, added, state, default, jobs) and the print queue. Reading runs in the background (about a second): while \"reading\" is true call it again",
        schema: schema::<Empty>,
        run: printer_list,
    },
    Def {
        name: "printer.options",
        class: Class::ReadOnly,
        summary: "A printer's options luneo sets (PageSize, Duplex, ColorModel, cupsPrintQuality): current value and choices. Network printers take several seconds: while \"reading\" names it, call again",
        schema: schema::<PrinterParams>,
        run: printer_options,
    },
    Def {
        name: "printer.set",
        class: Class::Reversible,
        summary: "Change a printer (name from printer.list): default: true makes it the user's default printer; added: true adds a found printer for good (driverless), false removes an added one; option + value set one of printer.options for this user (e.g. Duplex DuplexNoTumble). Runs in the background, printer.list shows the outcome (last)",
        schema: schema::<PrinterSetParams>,
        run: printer_set,
    },
    Def {
        name: "printer.test_page",
        class: Class::Irreversible,
        summary: "Print CUPS' test page on a printer (uses paper)",
        schema: schema::<PrinterParams>,
        run: printer_test_page,
    },
    Def {
        name: "printer.cancel",
        class: Class::Irreversible,
        summary: "Cancel a print job (id from printer.list jobs)",
        schema: schema::<PrinterJobParams>,
        run: printer_cancel,
    },
    Def {
        name: "display.mirror",
        class: Class::Reversible,
        summary: "Let a monitor mirror another one (of absent: stop mirroring)",
        schema: schema::<MirrorParams>,
        run: display_mirror,
    },
    Def {
        name: "display.mirror_toggle",
        class: Class::Reversible,
        summary: "Mirror on or off (Super+Shift+M): stops every mirror; otherwise with two monitors the other one shows the focused one, with more it opens the palette's \"Mirror displays\"",
        schema: schema::<Empty>,
        run: display_mirror_toggle,
    },
    Def {
        name: "display.network_test",
        class: Class::ReadOnly,
        summary: "Guest only (tests, B-183): add or remove a network display without a device",
        schema: schema::<NetTestParams>,
        run: display_network_test,
    },
    Def {
        name: "audio.output",
        class: Class::Reversible,
        summary: "Switch the audio output device (running streams move along)",
        schema: schema::<OutputParams>,
        run: audio_output,
    },
    Def {
        name: "capture.start",
        class: Class::ReadOnly,
        summary: "Screenshot, text recognition, ask the AI about the screen, colour picker, or screen recording (target select opens the selection overlay; record while recording stops it)",
        schema: schema::<CaptureParams>,
        run: capture_start,
    },
    Def {
        name: "capture.edit",
        class: Class::ReadOnly,
        summary: "Open the annotation editor (arrows, boxes, text, numbers, pixelate, crop) for an image: a file, the clipboard image, or by default the latest screenshot",
        schema: schema::<EditParams>,
        run: capture_edit,
    },
    Def {
        name: "capture.stop",
        class: Class::ReadOnly,
        summary: "Stop the running screen recording (the file is kept)",
        schema: schema::<Empty>,
        run: capture_stop,
    },
    Def {
        name: "capture.pause",
        class: Class::ReadOnly,
        summary: "Pause or resume the running screen recording",
        schema: schema::<Empty>,
        run: capture_pause,
    },
    Def {
        name: "agent.stop",
        class: Class::ReadOnly,
        summary: "Kill switch: end every agent's access (those connections can't ask again) and stop a running palette AI request",
        schema: schema::<Empty>,
        run: agent_stop,
    },
    Def {
        name: crate::a11y::RESTORE,
        class: Class::Reversible,
        summary: "Set an element's text, value, checked state or selection back (undo of an agent's element change)",
        schema: schema::<ElementRestoreParams>,
        run: element_restore,
    },
];

pub fn find(name: &str) -> Option<&'static Def> {
    ACTIONS.iter().find(|d| d.name == name)
}

pub fn list() -> Vec<ActionInfo> {
    ACTIONS
        .iter()
        .map(|d| ActionInfo { name: d.name.into(), class: d.class, summary: d.summary.into(), params: (d.schema)() })
        .collect()
}

/// Actions a guest luneod (`LUNEO_GUEST=1`, scripts/guest.sh, wm-guest.sh) may run: they act on
/// the guest's own compositor, config, state, session bus and agents only. Every other action
/// would reach the real system (audio, Bluetooth, network, drives, media and music, power and
/// session, lock, brightness, the user's default apps and agent sessions …) and is refused in a
/// guest before it runs, from every caller (CLI, binds, panel rows, palette AI, MCP, undo), unless
/// a guest test fake stands in ([`guest_fake`]). A new action is refused in a guest until it is
/// listed here. Not a sandbox: programs a guest starts (app.run, app.launch, file.open, the
/// panel's `>` line, MCP app:exec) run as the user without confinement; only commands naming
/// pkexec/sudo/doas/su or a systemctl/loginctl power verb are refused (spawn::guest_line_gate).
const GUEST_SAFE: &[&str] = &[
    // The guest's compositor: windows, workspaces, monitors, zoom, keys.
    "desktop.zoom",
    "desktop.key",
    "workspace.focus",
    "window.focus",
    "window.move",
    "window.folder",
    "window.swap",
    "window.grow",
    "window.set",
    "window.close",
    "window.minimize",
    "window.restore",
    "window.close_all",
    "workspace.map",
    "workspace.go",
    "workspace.dir",
    "workspace.layout",
    "workspace.note",
    "workspace.unnote",
    "workspace.list",
    "app.run",
    "app.launch",
    "file.open",
    "display.nightlight",
    "display.scale",
    "display.mirror",
    "display.mirror_toggle",
    "display.network_test",
    "printer.list",
    "printer.options",
    "printer.set",
    "printer.test_page",
    "printer.cancel",
    "screensaver.show",
    // The guest's config file (LUNEO_CONFIG).
    "config.set",
    "config.unset",
    "keyboard.layout",
    "keys.bind",
    "keys.list",
    "autostart.set",
    "wm.rules",
    "wm.outputs",
    // luneod's own surfaces and state (XDG_STATE_HOME of the guest).
    "osd.show",
    "osd.hide",
    "panel.toggle",
    "panel.rows",
    "panel.show",
    "panel.hide",
    "panel.type",
    "panel.snapshot",
    "item.add",
    "item.remove",
    "item.clear",
    "clipboard.clear",
    "desktop.undo",
    "desktop.agents",
    "desktop.latency",
    "agent.stop",
    crate::a11y::RESTORE,
    // The guest's private session bus (its notification server) and its AI.
    "notify.list",
    "notify.dismiss",
    "notify.invoke",
    "notify.reply",
    "notify.dnd",
    "notify.summarize",
    "notify.mute",
    "notify.send",
    "ai.ask",
    "ai.cancel",
    // Screenshots and recordings of the guest's outputs.
    "capture.start",
    "capture.edit",
    "capture.stop",
    "capture.pause",
];

/// Whether a guest refuses action `name`: not guest-safe, no guest fake stands in for the real
/// system ([`guest_fake`]) and not let through by LUNEO_GUEST_ALLOW.
pub fn guest_refuses(name: &str) -> bool {
    crate::guest() && !GUEST_SAFE.contains(&name) && !guest_fake(name) && !crate::guest_allowed(name)
}

/// Refused actions a guest may run while its test fake replaces the real thing.
fn guest_fake(name: &str) -> bool {
    let set = |v: &str| std::env::var_os(v).is_some_and(|v| !v.is_empty());
    match name {
        // A debug luneo-lock on the guest's display (W6/W7 lock tests).
        "lock" => set("LUNEO_LOCK_BIN"),
        // The fake sleep (LUNEO_GUEST_SLEEP): idle ends in sleepask's fake, never logind.
        "idle.stay_awake" => crate::sleepask::is_fake(),
        // The WAV file stands in for the microphone (dictate::capture refuses the real one anyway).
        n if n.starts_with("dictate.") => set("LUNEO_DICTATE_FILE"),
        // The guest's own Claude Code sessions (agents::dir reads only CLAUDE_CONFIG_DIR in a guest).
        "session.answer" | "session.reply" | "session.interrupt" => own_claude_dir(),
        // A fake Claude Code (LUNEO_LANE_CLAUDE) runs the guest's lanes.
        n if n.starts_with("lane.") => set("LUNEO_LANE_CLAUDE"),
        _ => false,
    }
}

/// CLAUDE_CONFIG_DIR is set and is not the user's ~/.claude.
fn own_claude_dir() -> bool {
    let Some(d) = std::env::var_os("CLAUDE_CONFIG_DIR").filter(|d| !d.is_empty()).map(std::path::PathBuf::from) else { return false };
    let real = std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".claude"));
    let canon = |p: &std::path::Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    real.is_none_or(|r| canon(&d) != canon(&r))
}

fn guest_refusal(name: &str) -> Error {
    Error::new(code::UNAVAILABLE, format!("not on a guest desktop: {name} would reach the real system, not the guest"))
}

/// Runs an action. `journal`: record reversible changes (false while undoing).
pub fn run(app: &mut App, c: Call, dry_run: bool, confirm: bool, journal: bool) -> Result<RunResult, Error> {
    let def = find(&c.name).ok_or_else(|| Error::new(code::UNKNOWN_ACTION, format!("unknown action {:?}", c.name)))?;
    if guest_refuses(def.name) {
        eprintln!("luneod: guest: refused {}", def.name);
        return Err(guest_refusal(def.name));
    }
    if def.class == Class::Irreversible && !dry_run && !confirm {
        let o = (def.run)(app, c.params.clone(), true)?;
        return Err(Error::new(
            code::NEEDS_CONFIRMATION,
            format!("{} cannot be undone: {}. Repeat with confirm: true (CLI: --yes).", def.name, o.effect),
        ));
    }
    let o = (def.run)(app, c.params.clone(), dry_run)?;
    let inverse = if def.class == Class::Reversible { o.inverse } else { None };
    if !dry_run {
        if journal && let Some(inv) = &inverse {
            let key = o.key.unwrap_or_else(|| def.name.to_string());
            app.core.journal.record(c.clone(), inv.clone(), key);
        }
        if def.class != Class::ReadOnly {
            ipc::broadcast(app, "action", json!({ "action": c, "effect": o.effect, "undo": !journal }));
        }
    }
    Ok(RunResult { action: c, dry_run, effect: o.effect, inverse, state: o.state })
}

thread_local! {
    /// True while `undo` runs a journal entry's inverse: only then are restore slots honoured.
    static UNDOING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn undoing() -> bool {
    UNDOING.with(|u| u.get())
}

thread_local! {
    /// True while an action runs for an agent (MCP): focus changes are then the agent's, not the
    /// person's (luneo-wm focus_window_quiet).
    static AGENT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Runs `f` (an action call) for an agent, also when it unwinds.
pub fn by_agent<T>(f: impl FnOnce() -> T) -> T {
    struct Reset(bool);
    impl Drop for Reset {
        fn drop(&mut self) {
            AGENT.with(|u| u.set(self.0));
        }
    }
    let _reset = Reset(AGENT.with(|u| u.replace(true)));
    f()
}

/// Whether the action running now runs for an agent ([`by_agent`]).
pub fn for_agent() -> bool {
    AGENT.with(|u| u.get())
}

/// Runs `f` as an undo (slots honoured), also when it unwinds.
fn as_undo<T>(f: impl FnOnce() -> T) -> T {
    struct Reset(bool);
    impl Drop for Reset {
        fn drop(&mut self) {
            UNDOING.with(|u| u.set(self.0));
        }
    }
    let _reset = Reset(UNDOING.with(|u| u.replace(true)));
    f()
}

/// Runs the inverse of the newest journal entry and removes the entry. Entries of one group
/// (an AI request) are undone together, newest first; the result is the last inverse run with
/// all effects joined.
pub fn undo(app: &mut App, dry_run: bool) -> Result<RunResult, Error> {
    let n = app.core.journal.last_group_len();
    if n == 0 {
        return Err(Error::new(code::NOTHING_TO_UNDO, "nothing to undo"));
    }
    let entries: Vec<_> = app.core.journal.recent(n).iter().rev().cloned().collect();
    let mut effects = Vec::new();
    let mut last = None;
    for e in entries {
        let r = match as_undo(|| run(app, e.inverse, dry_run, true, false)) {
            Ok(r) => r,
            // The step can't be undone (its device or window is gone): it leaves the history, or every
            // later undo would stop at it and the older steps could never be reached.
            Err(mut err) => {
                if !dry_run {
                    app.core.journal.pop();
                    err.message = format!("{} (that step can't be undone and was dropped; undo again for the one before)", err.message);
                }
                return Err(err);
            }
        };
        if !dry_run {
            app.core.journal.pop();
        }
        effects.push(r.effect.clone());
        last = Some(r);
    }
    let mut r = last.expect("n > 0");
    r.effect = effects.join("; ");
    Ok(r)
}

/// Undo for one origin (a client such as luneodeck): only when the newest step is its own, so
/// it never reverts something done at the desk.
pub fn undo_of(app: &mut App, origin: &str, dry_run: bool) -> Result<RunResult, Error> {
    let last = app.core.journal.last().ok_or_else(|| Error::new(code::NOTHING_TO_UNDO, "nothing to undo"))?;
    if last.origin.as_deref() != Some(origin) {
        let whose = last.origin.as_deref().map_or("the user's".to_string(), |o| format!("{o}'s"));
        return Err(Error::new(code::NOTHING_TO_UNDO, format!("nothing of {origin} to undo: the newest step ({}) is {whose}", last.action.name)));
    }
    let prev = app.core.journal.origin().map(String::from);
    app.core.journal.set_origin(Some(origin.to_string()));
    let r = undo(app, dry_run);
    app.core.journal.set_origin(prev);
    r
}

// ---------------------------------------------------------------------------------------------
// Params

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Empty {}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct VolumeParams {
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
struct NetParams {
    /// Saved connection name or uuid, or a Wi-Fi name (SSID) in range; a unique part is enough.
    network: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct NetAutoParams {
    network: String,
    /// true/false; absent toggles.
    on: Option<bool>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct MoveParams {
    /// Application name, a unique part of it, or the stream id (desktop_state audio.streams).
    app: String,
    /// Node name of the output; absent: follow the default output.
    output: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct MuteParams {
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
struct LevelParams {
    /// Absolute value in percent.
    value: Option<u8>,
    /// Relative change in percent.
    delta: Option<i32>,
    /// Relative change in configured steps (osd.brightness_step).
    step: Option<i32>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct AutostartParams {
    changes: Vec<AutostartChange>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct AutostartChange {
    /// The command (the entry's key).
    cmd: String,
    /// The whole entry without `cmd`; null removes it.
    entry: Option<Json>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct WmRulesParams {
    rules: Vec<WmRuleChange>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct WmRuleChange {
    /// The rule's name.
    name: String,
    /// The whole rule (its name is `name`); null removes it.
    #[serde(default)]
    rule: Option<Json>,
    /// Index in the list for a rule that doesn't exist yet; absent: at the end.
    #[serde(default)]
    at: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct WmOutputsParams {
    outputs: Vec<WmOutputChange>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct WmOutputChange {
    /// The entry's name: connector or "desc:…".
    name: String,
    /// The whole entry without its name; null removes it.
    #[serde(default)]
    output: Option<Json>,
    /// Index in the list for an entry that doesn't exist yet; absent: at the end.
    #[serde(default)]
    at: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct KeysBindParams {
    binds: Vec<KeysBindParam>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct KeysBindParam {
    /// Key combination: modifiers and key joined by "+" ("SUPER + SHIFT + W", "XF86AudioMute", "SUPER + code:20").
    keys: String,
    /// The user's binds on these keys; null removes them (luneo's defaults apply again).
    entries: Option<Vec<Json>>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ConfigSetParams {
    /// Dotted key, e.g. `theme.name` or `osd.timeout_ms`.
    key: String,
    /// Bool, number, string or array.
    value: Json,
    /// Set by undo only (hidden from tools, ignored outside `undo`): where the old entry was
    /// (position, comments), to restore it exactly.
    #[serde(default)]
    #[schemars(skip)]
    slot: Option<Json>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ConfigKeyParams {
    key: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct WindowAddrParams {
    /// Window address (0x…).
    address: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct WindowMoveParams {
    /// Window address (0x…).
    address: String,
    /// Workspace: id, monitor and number ("DP-2 3"), name, or folder ("~/projects/x": its
    /// workspace, else the lowest free one); default the focused monitor's.
    workspace: Option<String>,
    /// Instead of workspace: a monitor (name, or left/right/up/down).
    monitor: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct WindowGrowParams {
    address: Option<String>,
    width: Option<i64>,
    height: Option<i64>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct WindowSwapParams {
    /// Window address (0x…); default: the active window.
    address: Option<String>,
    /// The other window's address.
    with: Option<String>,
    /// left, right, up or down: the neighbour there.
    direction: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct WindowSetParams {
    /// Window address (0x…); default: the active window.
    address: Option<String>,
    /// Left edge in global logical pixels (desktop_state lists monitor positions).
    x: Option<i64>,
    /// Top edge in global logical pixels.
    y: Option<i64>,
    /// Width in logical pixels.
    width: Option<i64>,
    /// Height in logical pixels.
    height: Option<i64>,
    /// true: floating, false: back into the tiling layout.
    floating: Option<bool>,
    /// off, maximized, fullscreen, or pseudo (app fullscreen in its tile).
    fullscreen: Option<String>,
    /// Show or hide its header.
    header: Option<bool>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct LaunchParams {
    /// Desktop file id, e.g. `firefox.desktop`.
    id: String,
    /// Desktop action id (e.g. `new-private-window`).
    action: Option<String>,
    /// Agents (MCP): wait up to 10 s for the app's new window and return its address
    /// (default true).
    wait_window: Option<bool>,
    /// Focus (or restore) the app's most recent window instead of starting it again, if it
    /// has one (default false; the palette sets it).
    focus: Option<bool>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CaptureParams {
    /// screenshot (default), edit, text, ask, explain, translate, color or record.
    mode: Option<String>,
    /// select (overlay, default), monitor or window (the active one).
    target: Option<String>,
    /// Monitor for target monitor (default: the focused one).
    output: Option<String>,
    /// Seconds to wait (with a countdown) before a monitor or window capture.
    delay: Option<u32>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct EditParams {
    /// Image file (PNG or JPEG); default: the latest screenshot.
    file: Option<String>,
    /// Edit the image on the clipboard instead.
    clipboard: Option<bool>,
    /// Edit this clipboard history entry (an image).
    clipboard_id: Option<u64>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct PanelParams {
    /// Output name; default: the focused monitor.
    output: Option<String>,
    /// What the main area shows: all (default: search + dashboard), themes (theme picker),
    /// backgrounds (background picker), clipboard (history), emoji, menu (system menu), keys
    /// (key binds), setup, bluetooth, audio (outputs, inputs, apps with volume), network
    /// (Wi-Fi, wired, VPN), music (YouTube search and player; the query searches) or folder
    /// (a workspace's folder, or the folder a window moves to: workspace, window).
    mode: Option<String>,
    /// Setup page to open (mode setup, panel.show only; default desktop), by topic: Look effects;
    /// Desktop desktop, monitors; Input keyboard, keys; luneo-wm wmlook, wmrules, wminput; Power
    /// idle, power, battery; Assistants ai, agents, dictation, whatsapp; System apps, time, printers, session,
    /// autostart, env, fingerprint, updates, system. A query searches
    /// every setting (the rows of luneo's own pages too: Enter opens the page on that row).
    page: Option<String>,
    /// Text put into the search (panel.show only), e.g. `< make it darker` for the AI.
    query: Option<String>,
    /// Run the query right away like Enter (panel.show only; `< …` and `> …` only).
    submit: Option<bool>,
    /// With a `>` query: run it in the background (Ctrl+Enter) instead of a terminal.
    background: Option<bool>,
    /// Mode folder (panel.show only): the workspace whose folder to pick (id; default the focused
    /// one).
    workspace: Option<u32>,
    /// Mode folder (panel.show only): the window (0x…) to move to the picked folder's workspace.
    window: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct AskParams {
    text: String,
    /// Validate the model's calls by dry runs instead of running them.
    #[serde(default)]
    dry_run: bool,
    /// Start a new conversation (default: continue the headless one).
    #[serde(default)]
    new: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct TypeParams {
    keys: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct MusicPlayParams {
    /// Tracks as the music mode lists them (id, title, channel, duration); the first plays now.
    tracks: Vec<crate::music::Track>,
    /// Start at this volume (percent, 0..100: mpv's own level, from the first sound on, without
    /// changing the app's level in the audio mixer); omitted: full.
    volume: Option<u8>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct EmptyMusicParams {}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct DictateStartParams {
    /// Keysym of the held key (e.g. "less"): recording stops when it is released.
    #[serde(default)]
    hold: Option<String>,
    /// The text becomes an AI request instead of being typed (the panel stays closed).
    #[serde(default)]
    ai: bool,
}

fn dictate_outcome(effect: String) -> Outcome {
    Outcome { effect, inverse: None, key: Some("dictate".into()), state: crate::dictate::state_json_empty() }
}

fn dictate_start(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: DictateStartParams = params(p)?;
    if dry {
        return Ok(dictate_outcome("would start dictation".into()));
    }
    crate::dictate::start(app, p.hold, p.ai).map(dictate_outcome).map_err(failed)
}

fn dictate_stop(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let _: Empty = params(p)?;
    if dry {
        return Ok(dictate_outcome("would stop dictation".into()));
    }
    Ok(dictate_outcome(crate::dictate::stop(app)))
}

fn dictate_cancel(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let _: Empty = params(p)?;
    if dry {
        return Ok(dictate_outcome("would cancel dictation".into()));
    }
    Ok(dictate_outcome(crate::dictate::cancel(app)))
}

fn dictate_last(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let _: Empty = params(p)?;
    if dry {
        return Ok(dictate_outcome("would type the last dictation again".into()));
    }
    crate::dictate::paste_last(app).map(dictate_outcome).map_err(failed)
}

fn dictate_undo(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let _: Empty = params(p)?;
    if dry {
        return Ok(dictate_outcome("would remove the last dictation".into()));
    }
    crate::dictate::undo_last(app).map(dictate_outcome).map_err(failed)
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct MusicSearchParams {
    query: String,
}

fn music_search(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: MusicSearchParams = params(p)?;
    if !dry {
        crate::music::search_now(app, &p.query);
        crate::palette::music_changed(app);
    }
    Ok(Outcome { effect: format!("searching YouTube for {}", p.query.trim()), inverse: None, key: None, state: Json::Null })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct KeysListParams {
    /// Words that must all appear in the group, description or keys (case-insensitive).
    query: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct AgentsParams {
    /// How many recent agent actions and changes (default 15).
    limit: Option<usize>,
}

fn desktop_latency(app: &mut App, p: Json, _dry: bool) -> Result<Outcome, Error> {
    let _: Empty = params(p)?;
    let asked = crate::wmc::ask_latency(app);
    let part = |i: usize| -> (Json, Option<u128>) {
        match &app.core.wm.latency[i] {
            Some((t, d)) => (serde_json::from_str(d).unwrap_or(Json::Null), Some(t.elapsed().as_millis())),
            None => (Json::Null, None),
        }
    };
    let (secs, age) = part(0);
    let (mins, _) = part(1);
    let (apps, _) = part(2);
    let effect = match (asked, age) {
        (false, _) => "luneo-wm has no latency counters (needs luneo_wm_v1 v26)".to_string(),
        (true, None) => "asked luneo-wm: call again for the numbers".to_string(),
        (true, Some(a)) => format!("latency counters, {a} ms old"),
    };
    let state = serde_json::json!({ "age_ms": age, "secs": secs, "mins": mins, "apps": apps,
        "format": "bucket [answered inputs, avg, median, max, frames, late frames, hold timeouts, bind round trips, slowest bind]; app [id, inputs, avg, max, hold timeouts]; times in 0.1 ms" });
    Ok(Outcome { effect, inverse: None, key: None, state })
}

fn desktop_agents(app: &mut App, p: Json, _dry: bool) -> Result<Outcome, Error> {
    let p: AgentsParams = params(p)?;
    let r = crate::agents::report(app, p.limit.unwrap_or(15).clamp(1, 60));
    let n = r["sessions"].as_array().map_or(0, |a| a.len());
    Ok(Outcome { effect: format!("{n} agent sessions"), inverse: None, key: None, state: r })
}

fn keys_list(app: &mut App, p: Json, _dry: bool) -> Result<Outcome, Error> {
    let p: KeysListParams = params(p)?;
    crate::card::load_lookup(app);
    let words: Vec<String> = p.query.unwrap_or_default().to_lowercase().split_whitespace().map(String::from).collect();
    let mut rows = Vec::new();
    for g in &app.ui.card.lookup {
        for r in &g.rows {
            let keys = r.keys.join(" ");
            let mut hay = format!("{} {} {keys} {}", g.name, r.name, r.combo.as_deref().unwrap_or("")).to_lowercase();
            // Mouse binds are named after the gesture (Super Drag L): find them as "mouse" too.
            if ["drag", "click", "scroll", "wheel", "mouse"].iter().any(|w| hay.contains(w)) {
                hay.push_str(" mouse pointer button drag click");
            }
            if words.iter().all(|w| hay.contains(w.as_str())) {
                rows.push(json!({ "group": g.name, "does": r.name, "keys": keys, "combo": r.combo }));
            }
        }
    }
    Ok(Outcome { effect: format!("{} key binds", rows.len()), inverse: None, key: None, state: json!(rows) })
}

fn desktop_undo(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let _: Empty = params(p)?;
    let me = app.core.journal.origin().map(String::from);
    let last = app.core.journal.last().ok_or_else(|| Error::new(code::NOTHING_TO_UNDO, "nothing to undo"))?;
    if let Some(me) = &me
        && last.origin.as_deref() != Some(me.as_str())
    {
        let whose = last.origin.as_deref().map_or("the user's".to_string(), |o| format!("{o}'s"));
        return Err(Error::new(code::INVALID_PARAMS, format!("not done: the newest step ({}) is {whose}, not yours", last.action.name)));
    }
    let r = undo(app, dry)?;
    Ok(Outcome { effect: format!("undone: {}", r.effect), inverse: None, key: None, state: Json::Null })
}

fn music_play(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: MusicPlayParams = params(p)?;
    let first = p.tracks.first().map(|t| t.title.clone()).ok_or_else(|| Error::new(code::INVALID_PARAMS, "tracks: empty"))?;
    let effect = if dry { format!("play {first}") } else { crate::music::play(app, p.tracks, p.volume.map(|v| v.min(100))).map_err(failed)? };
    Ok(Outcome { effect, inverse: Some(call("music.stop", json!({}))), key: Some("music".into()), state: Json::Null })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SaverParams {
    /// Hide it again after this many seconds (1..=600); absent: until the next input.
    seconds: Option<u32>,
}

fn screensaver_show(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: SaverParams = params(p)?;
    if app.core.lock.state != crate::lock::State::Unlocked {
        return Err(Error::new(code::UNAVAILABLE, "the screen is locked"));
    }
    let secs = p.seconds.map(|s| s.clamp(1, 600));
    if !dry {
        crate::saver::show(app);
        if let Some(s) = secs {
            crate::saver::hide_after(app, std::time::Duration::from_secs(s as u64));
        }
    }
    let effect = match secs {
        Some(s) => format!("screensaver shown for {s} s (any input ends it sooner)"),
        None => "screensaver shown until the next input".into(),
    };
    Ok(Outcome { effect, inverse: None, key: None, state: Json::Null })
}

fn music_stop(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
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

fn agents_claude_limits(_app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: NotifyDndParams = params(p)?;
    let was = crate::agents::statusline_on();
    let on = p.on.unwrap_or(!was);
    let effect = crate::agents::set_statusline(on, dry).map_err(failed)?;
    let inverse = (on != was).then(|| call("agents.claude_limits", json!({ "on": was })));
    Ok(Outcome { effect, inverse, key: Some("agents.claude_limits".into()), state: json!({ "on": on }) })
}

fn agents_permission_hook(_app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: NotifyDndParams = params(p)?;
    let was = crate::agents::permission_hook_on();
    let on = p.on.unwrap_or(!was);
    let effect = crate::agents::set_permission_hook(on, dry).map_err(failed)?;
    let inverse = (on != was).then(|| call("agents.permission_hook", json!({ "on": was })));
    Ok(Outcome { effect, inverse, key: Some("agents.permission_hook".into()), state: json!({ "on": on }) })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct AgentPidParams {
    /// The session's process id (introspect .agents.sessions[].pid).
    pid: i64,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct AgentAnswerParams {
    pid: i64,
    allow: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct AgentReplyParams {
    pid: i64,
    /// One line; line breaks become spaces.
    text: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct LaneStartParams {
    task: String,
    /// Folder to work in (`~/` allowed); default: the first place the palette proposes.
    #[serde(default)]
    dir: Option<String>,
    /// project, newproject (made with git init) or task (made); default from the folder.
    #[serde(default)]
    kind: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct LaneIdParams {
    /// The lane's id (introspect .lanes.list[].id).
    id: u64,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct LaneResumeParams {
    id: u64,
    #[serde(default)]
    text: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct LaneAnswerParams {
    id: u64,
    allow: bool,
    /// With allow: don't ask again for this in this lane (Claude Code's own proposal, session only).
    #[serde(default)]
    always: bool,
}

fn lane_start(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: LaneStartParams = params(p)?;
    let kind = match p.kind.as_deref() {
        None | Some("") => None,
        Some("project") => Some(crate::lanes::PlaceKind::Project),
        Some("newproject") => Some(crate::lanes::PlaceKind::NewProject),
        Some("task") => Some(crate::lanes::PlaceKind::Task),
        Some(k) => return Err(Error::new(code::INVALID_PARAMS, format!("kind {k:?}: project, newproject or task"))),
    };
    let dir = p.dir.filter(|d| !d.trim().is_empty()).map(|d| crate::wsdir::expand(d.trim()));
    let effect = crate::lanes::start(app, &p.task, dir, kind, dry).map_err(failed)?;
    Ok(Outcome { effect, inverse: None, key: None, state: Json::Null })
}

fn lane_pause(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: LaneIdParams = params(p)?;
    let effect = crate::lanes::stop(app, p.id, dry).map_err(failed)?;
    Ok(Outcome { effect, inverse: None, key: None, state: Json::Null })
}

fn lane_close(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: LaneIdParams = params(p)?;
    let effect = crate::lanes::close(app, p.id, dry).map_err(failed)?;
    Ok(Outcome { effect, inverse: None, key: None, state: Json::Null })
}

fn lane_resume(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: LaneResumeParams = params(p)?;
    let effect = crate::lanes::resume(app, p.id, p.text.as_deref(), dry).map_err(failed)?;
    Ok(Outcome { effect, inverse: None, key: None, state: Json::Null })
}

fn lane_answer(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: LaneAnswerParams = params(p)?;
    let how = match (p.allow, p.always) {
        (false, _) => crate::lanes::Answer::Deny,
        (true, false) => crate::lanes::Answer::Allow,
        (true, true) => crate::lanes::Answer::Always,
    };
    let effect = crate::lanes::answer(app, p.id, how, dry).map_err(failed)?;
    Ok(Outcome { effect, inverse: None, key: None, state: Json::Null })
}

fn session_answer(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: AgentAnswerParams = params(p)?;
    let effect = crate::agents::answer(app, p.pid, p.allow, dry).map_err(failed)?;
    Ok(Outcome { effect, inverse: None, key: None, state: Json::Null })
}

fn session_reply(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: AgentReplyParams = params(p)?;
    if p.text.trim().is_empty() {
        return Err(Error::new(code::INVALID_PARAMS, "text is empty"));
    }
    let effect = crate::agents::send_input(app, p.pid, &p.text, &["Return"], dry).map_err(failed)?;
    Ok(Outcome { effect, inverse: None, key: None, state: Json::Null })
}

fn session_interrupt(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: AgentPidParams = params(p)?;
    let effect = crate::agents::send_input(app, p.pid, "", &["Escape"], dry).map_err(failed)?;
    Ok(Outcome { effect, inverse: None, key: None, state: Json::Null })
}


#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ResetAdapterParams {
    /// Interface name (eth0); default: the wired adapter.
    #[serde(default)]
    interface: Option<String>,
}

fn network_reset_adapter(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: ResetAdapterParams = params(p)?;
    let effect = crate::wired::reset(app, p.interface.as_deref(), dry).map_err(failed)?;
    Ok(Outcome { effect, inverse: None, key: None, state: Json::Null })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct DriveParams {
    /// Device (/dev/sdb1), label or mount point; empty: the last mounted drive.
    #[serde(default)]
    drive: String,
}

fn drive_eject(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: DriveParams = params(p)?;
    let effect = crate::drives::eject(app, &p.drive, dry).map_err(failed)?;
    Ok(Outcome { effect, inverse: None, key: None, state: Json::Null })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ZoomParams {
    /// in, out, reset, or pan (keep the factor, move the view to x, y).
    step: String,
    /// Global logical point to centre the zoomed view on (moves the pointer; the view follows
    /// the pointer). Default: around the pointer.
    #[serde(default)]
    x: Option<f64>,
    #[serde(default)]
    y: Option<f64>,
    /// How long the view glides to x, y (default 450 ms, at most 5000; 0 jumps).
    #[serde(default)]
    duration_ms: Option<f64>,
    /// true (default): x, y in the middle of the view. The camera follows the pointer, which
    /// sits at the same relative spot of the view as of the monitor: near an edge it ends at
    /// that edge, far from x, y. false: the pointer goes onto x, y and the view shows that point
    /// where the camera puts it (x, y stays visible, not centred) – better in a video.
    #[serde(default)]
    centre: Option<bool>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct UniversalParams {
    /// copy, paste, cut or all.
    what: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ChatOpenParams {
    /// Chat id as the chat list has it.
    chat: String,
}

fn whatsapp_open(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: ChatOpenParams = params(p)?;
    if !app.core.whatsapp.chats.iter().any(|c| c.id == p.chat) {
        return Err(failed("no such chat".to_string()));
    }
    if !dry {
        crate::palette::open_chat(app, &p.chat);
    }
    Ok(Outcome { effect: "chat opened".into(), inverse: None, key: None, state: Json::Null })
}

fn whatsapp_status(app: &mut App, p: Json, _dry: bool) -> Result<Outcome, Error> {
    let _: EmptyMusicParams = params(p)?;
    let w = &app.core.whatsapp;
    let effect = if !app.core.config.whatsapp.enabled {
        "WhatsApp is off (not linked)".to_string()
    } else {
        format!("WhatsApp {}: {} chats, {} unread", w.status, w.chats.len(), crate::whatsapp::unread(app))
    };
    Ok(Outcome { effect, inverse: None, key: None, state: crate::whatsapp::state(app) })
}

fn desktop_zoom(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: ZoomParams = params(p)?;
    let at = p.x.zip(p.y);
    let effect = if dry { format!("zoom {}", p.step) } else { crate::desktop::zoom(app, &p.step, at, p.duration_ms, p.centre.unwrap_or(true)).map_err(failed)? };
    Ok(Outcome { effect, inverse: None, key: None, state: Json::Null })
}

fn desktop_key(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: UniversalParams = params(p)?;
    let effect = if dry { p.what.clone() } else { crate::desktop::universal(app, &p.what).map_err(failed)? };
    Ok(Outcome { effect, inverse: None, key: None, state: Json::Null })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct WorkspaceParams {
    id: i64,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct WindowParams {
    /// Window address (0x…); default: the active window.
    address: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct OsdParams {
    /// volume, brightness, mic or kbd.
    kind: String,
    value: u8,
    #[serde(default)]
    muted: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ItemParams {
    /// Stable id: the same id replaces the item (default: generated).
    #[serde(default)]
    id: String,
    /// needs (stays until removed) or notice (dismissable). Default notice.
    #[serde(default)]
    kind: items::Kind,
    /// Who adds it, e.g. "claude" or "build" (also used by item.remove).
    source: String,
    title: String,
    #[serde(default)]
    body: String,
    #[serde(default)]
    urgency: items::Urgency,
    /// {"window": "0x…"}, {"workspace": 3} or {"command": "…"}.
    target: Option<items::Target>,
    /// Button label for the target (default Jump / Open).
    action: Option<String>,
    /// Needs items: may the user dismiss it (notices always can).
    #[serde(default)]
    dismissable: bool,
    /// How long its toast stays on screen in ms (500–60000; default the user's panel.toast_ms).
    toast_ms: Option<u32>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct NotifyListParams {
    /// Only this app (glob, case-insensitive).
    app: Option<String>,
    /// At most this many (default 20).
    limit: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct NotifyDismissParams {
    /// Notification id (`n12` or 12).
    id: Option<String>,
    /// All notifications of this app (glob).
    app: Option<String>,
    /// All notifications.
    #[serde(default)]
    all: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct NotifyInvokeParams {
    /// Notification id (`n12` or 12).
    id: String,
    /// Action key (see notify.list); default `default` (the click).
    action: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct NotifyReplyParams {
    /// Notification id (`n12` or 12).
    id: String,
    text: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct MediaParams {
    /// play-pause, next or previous.
    cmd: String,
    /// Show the OSD (default true).
    osd: Option<bool>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct BtDeviceParams {
    /// Device name (or a unique part of it) or its address (AA:BB:…).
    device: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct BtTrustParams {
    /// Device name (or a unique part of it) or its address.
    device: String,
    /// true/false; absent toggles.
    on: Option<bool>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct NotifyDndParams {
    /// true/false; absent toggles.
    on: Option<bool>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct NotifyMuteParams {
    /// App name as notifications report it (glob allowed).
    app: String,
    /// false: unmute (default true).
    mute: Option<bool>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct NotifySendParams {
    summary: String,
    #[serde(default)]
    body: String,
    /// Sender name shown (default "luneo").
    app: Option<String>,
    /// low, normal (default) or critical.
    urgency: Option<String>,
    /// Remove after this many ms (default: stays until dismissed).
    timeout_ms: Option<u32>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SnapshotParams {
    /// Directory for the files.
    dir: String,
    /// Scale (default 1.25).
    scale: Option<f32>,
    /// Search query for an extra results snapshot (default: none).
    query: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ItemRemoveParams {
    id: Option<String>,
    source: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ScaleParams {
    /// Monitor name, e.g. eDP-1.
    output: String,
    /// Scale, rounded up to one the mode supports (1.5 on 3440x1440 becomes 1.6).
    scale: f64,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct PrinterParams {
    /// Printer (queue) name from printer.list.
    name: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct PrinterSetParams {
    /// Printer (queue) name from printer.list.
    name: String,
    /// true: the user's default printer.
    default: Option<bool>,
    /// true: add a found printer for good; false: remove an added one.
    added: Option<bool>,
    /// Option key from printer.options (PageSize, Duplex, ColorModel, cupsPrintQuality).
    option: Option<String>,
    /// The option's new value, one of its choices.
    value: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct PrinterJobParams {
    /// Job id from printer.list (`queue-N`).
    job: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct MirrorParams {
    /// Monitor that shows the other one's picture.
    output: String,
    /// Monitor to mirror; absent: back to its own picture.
    of: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct OutputParams {
    /// PipeWire node name of the sink (see desktop_state audio.outputs), or "next" for the
    /// available output after the current one (shows an OSD).
    name: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RunParams {
    /// Shell command line.
    command: String,
    /// Regex on window classes: focus the most recent match instead of starting.
    focus: Option<String>,
    /// Start in the focused terminal's directory (else the home directory).
    #[serde(default)]
    here: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct KbdParams {
    /// Absolute value in percent (rounded to the nearest device level).
    value: Option<u8>,
    /// Relative change in percent.
    delta: Option<i32>,
    /// Relative change in device levels.
    step: Option<i32>,
    /// Next level, wrapping from the brightest to off.
    cycle: Option<bool>,
}

/// New percent from value / delta / step (exactly one).
fn level(cur: u8, value: Option<u8>, delta: Option<i32>, step: Option<i32>, step_size: u8) -> Result<u8, Error> {
    let new = match (value, delta, step) {
        (Some(v), None, None) => v as i32,
        (None, Some(d), None) => cur as i32 + d,
        (None, None, Some(s)) => {
            // Snap to the step grid, so 37 +5 → 40, not 42.
            let st = step_size.max(1) as i32;
            if s > 0 { (cur as i32 / st + s) * st } else { ((cur as i32 + st - 1) / st + s) * st }
        }
        _ => return Err(Error::new(code::INVALID_PARAMS, "give exactly one of value, delta, step")),
    };
    Ok(new.clamp(0, 100) as u8)
}

// ---------------------------------------------------------------------------------------------
// Actions

/// A non-default device or an app's streams addressed by audio.volume / audio.mute.
enum Node {
    Device(String, bool),
    App(Vec<u32>, String),
}

/// The node `device` / `app` name and its level; None when neither is given (the default).
fn audio_node(a: &crate::audio::Audio, target: Target, device: Option<&str>, app: Option<&str>) -> Result<Option<(Node, Level)>, Error> {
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

fn set_node(a: &mut crate::audio::Audio, n: &Node, percent: Option<u8>, mute: Option<bool>) -> Result<(), Error> {
    match n {
        Node::Device(name, input) => a.set_device(name, *input, percent, mute),
        Node::App(ids, _) => a.set_streams(ids, percent, mute),
    }
    .map_err(failed)
}

fn node_params(n: &Node, target: Target) -> Json {
    match n {
        Node::Device(name, _) => json!({ "target": target, "device": name }),
        Node::App(_, app) => json!({ "app": app }),
    }
}

fn node_label(n: &Node) -> String {
    match n {
        Node::Device(name, _) => name.clone(),
        Node::App(_, app) => app.clone(),
    }
}

fn audio_volume(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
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

fn audio_mute(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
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

fn display_brightness(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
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

fn display_kbd_backlight(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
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

fn config_change(app: &mut App, key: &str, value: Option<&Json>, slot: Option<&Json>, dry: bool) -> Result<Outcome, Error> {
    // Templates carry shell commands (`reload`): only a hand edit of luneo.toml sets them.
    if key == "template" || key.starts_with("template.") {
        return Err(Error::new(code::INVALID_PARAMS, "template entries can only be edited in luneo.toml by hand"));
    }
    let path = app.core.config_path.clone().unwrap_or_else(config::path);
    let text = config::read(&path).map_err(failed)?;
    let config::Edited { text: new_text, old, slot: old_slot } =
        config::edit_slot(&text, key, value, slot).map_err(|e| Error::new(code::INVALID_PARAMS, e))?;
    let cfg = config::Config::parse(&new_text).map_err(|e| Error::new(code::INVALID_PARAMS, e))?;
    let changed = new_text != text;
    if !dry && changed {
        config::write(&path, &new_text).map_err(failed)?;
        daemon::apply_config(app, cfg, new_text);
    }
    let show = |v: Option<&Json>| v.map_or("default".to_string(), |v| v.to_string());
    // The slot puts the old entry back where it was, comments and spelling included.
    let inverse = changed.then(|| match &old {
        Some(v) => call("config.set", json!({ "key": key, "value": v, "slot": old_slot })),
        None => call("config.unset", json!({ "key": key })),
    });
    Ok(Outcome {
        effect: format!("{key}: {} → {}", show(old.as_ref()), show(value)),
        inverse,
        key: Some(format!("config:{key}")),
        state: json!({ "key": key, "value": value }),
    })
}

/// Checks one bind entry: an object with exactly one of luneo / exec / dsp, or `unbind = true`.
fn check_bind(keys: &str, e: &Json) -> Result<(), String> {
    let Json::Object(m) = e else { return Err(format!("{keys}: an entry must be an object")) };
    const KNOWN: [&str; 18] = [
        "desc", "luneo", "exec", "dsp", "args", "unbind", "repeating", "locked", "release", "non_consuming", "transparent", "ignore_mods",
        "dont_inhibit", "long_press", "click", "drag", "allow_input_capture", "mouse",
    ];
    if let Some(k) = m.keys().find(|k| !KNOWN.contains(&k.as_str())) {
        return Err(format!("{keys}: unknown field {k:?}"));
    }
    if m.get("unbind").and_then(Json::as_bool) == Some(true) {
        return Ok(());
    }
    let actions = ["luneo", "exec", "dsp"].iter().filter(|k| m.get(**k).and_then(Json::as_str).is_some_and(|s| !s.trim().is_empty())).count();
    if actions != 1 {
        return Err(format!("{keys}: needs exactly one of luneo, exec or dsp"));
    }
    if let Some(d) = m.get("dsp").and_then(Json::as_str)
        && !d.split('.').all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
    {
        return Err(format!("{keys}: dsp {d:?} is not a dispatcher name like window.close"));
    }
    Ok(())
}

/// Writes `new_text` (checked first) and applies it.
fn write_config(app: &mut App, path: &std::path::Path, _text: &str, new_text: String) -> Result<(), Error> {
    let cfg = config::Config::parse(&new_text).map_err(|e| Error::new(code::INVALID_PARAMS, e))?;
    config::write(path, &new_text).map_err(failed)?;
    daemon::apply_config(app, cfg, new_text);
    Ok(())
}

fn autostart_set(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: AutostartParams = params(p)?;
    if p.changes.is_empty() {
        return Err(Error::new(code::INVALID_PARAMS, "changes is empty"));
    }
    if p.changes.iter().any(|c| c.cmd.trim().is_empty()) {
        return Err(Error::new(code::INVALID_PARAMS, "cmd is empty"));
    }
    let changes: Vec<(String, Option<Json>)> = p.changes.into_iter().map(|c| (c.cmd, c.entry)).collect();
    let path = app.core.config_path.clone().unwrap_or_else(config::path);
    let text = config::read(&path).map_err(failed)?;
    let (new_text, olds) = config::set_keyed(&text, "autostart", "cmd", &changes).map_err(|e| Error::new(code::INVALID_PARAMS, e))?;
    config::Config::parse(&new_text).map_err(|e| Error::new(code::INVALID_PARAMS, e))?;
    let changed = new_text != text;
    if !dry && changed {
        write_config(app, &path, &text, new_text)?;
    }
    let keys: Vec<&str> = changes.iter().map(|(k, _)| k.as_str()).collect();
    let inverse = changed.then(|| {
        let ch: Vec<Json> = changes
            .iter()
            .zip(&olds)
            .map(|((k, _), old)| {
                let old = old.clone().map(|mut o| {
                    if let Json::Object(m) = &mut o {
                        m.remove("cmd");
                    }
                    o
                });
                json!({ "cmd": k, "entry": old })
            })
            .collect();
        call("autostart.set", json!({ "changes": ch }))
    });
    Ok(Outcome {
        effect: format!("autostart: {}", keys.join(", ")),
        inverse,
        key: Some(format!("autostart:{}", keys.join(","))),
        state: json!({ "commands": keys }),
    })
}

/// luneo-wm's `[[output]]` entries by name (Setup → Monitors on luneo-wm). The inverse puts a
/// removed entry back at its old index.
fn wm_outputs(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: WmOutputsParams = params(p)?;
    if p.outputs.is_empty() {
        return Err(Error::new(code::INVALID_PARAMS, "outputs is empty"));
    }
    if p.outputs.iter().any(|c| c.name.trim().is_empty() || c.name.trim() == "desc:") {
        return Err(Error::new(code::INVALID_PARAMS, "name is empty"));
    }
    let changes: Vec<crate::setup_wmrules::Change> = p.outputs.into_iter().map(|c| (c.name, c.output, c.at)).collect();
    let path = app.core.config_path.clone().unwrap_or_else(config::path);
    let text = config::read(&path).map_err(failed)?;
    let (new_text, olds) = crate::wmout::set_outputs(&text, &changes).map_err(|e| Error::new(code::INVALID_PARAMS, e))?;
    let cfg = config::Config::parse(&new_text).map_err(|e| Error::new(code::INVALID_PARAMS, e))?;
    let changed = new_text != text;
    if !dry && changed {
        config::write(&path, &new_text).map_err(failed)?;
        daemon::apply_config(app, cfg, new_text);
    }
    let names: Vec<&str> = changes.iter().map(|(n, _, _)| n.as_str()).collect();
    let inverse = changed.then(|| {
        let outs: Vec<Json> = changes
            .iter()
            .zip(&olds)
            .rev()
            .map(|((n, _, _), (old, at))| {
                let old = old.clone().map(|mut o| {
                    if let Json::Object(m) = &mut o {
                        m.remove("name");
                    }
                    o
                });
                json!({ "name": n, "output": old, "at": at })
            })
            .collect();
        call("wm.outputs", json!({ "outputs": outs }))
    });
    Ok(Outcome {
        effect: format!("luneo-wm monitors: {}", names.join(", ")),
        inverse,
        key: Some(format!("wm.outputs:{}", names.join(","))),
        state: json!({ "outputs": names }),
    })
}

/// luneo-wm's `[[window_rule]]` entries by name (Setup → Window rules). The inverse puts a removed
/// rule back at its old index.
fn wm_rules(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: WmRulesParams = params(p)?;
    if p.rules.is_empty() {
        return Err(Error::new(code::INVALID_PARAMS, "rules is empty"));
    }
    // Names are matched exactly (a rule may be named " x "); only an empty one is refused.
    if p.rules.iter().any(|c| c.name.trim().is_empty()) {
        return Err(Error::new(code::INVALID_PARAMS, "name is empty"));
    }
    let changes: Vec<crate::setup_wmrules::Change> = p.rules.into_iter().map(|c| (c.name, c.rule, c.at)).collect();
    let path = app.core.config_path.clone().unwrap_or_else(config::path);
    let text = config::read(&path).map_err(failed)?;
    let (new_text, olds) = crate::setup_wmrules::set_rules(&text, &changes).map_err(|e| Error::new(code::INVALID_PARAMS, e))?;
    let cfg = config::Config::parse(&new_text).map_err(|e| Error::new(code::INVALID_PARAMS, e))?;
    let changed = new_text != text;
    if !dry && changed {
        config::write(&path, &new_text).map_err(failed)?;
        daemon::apply_config(app, cfg, new_text);
    }
    let names: Vec<&str> = changes.iter().map(|(n, _, _)| n.as_str()).collect();
    let inverse = changed.then(|| {
        // Backwards, so a rename (remove + insert at the old index) is undone in the right order.
        let rules: Vec<Json> = changes.iter().zip(&olds).rev().map(|((n, _, _), (old, at))| json!({ "name": n, "rule": old, "at": at })).collect();
        call("wm.rules", json!({ "rules": rules }))
    });
    Ok(Outcome {
        effect: format!("luneo-wm window rules: {}", names.join(", ")),
        inverse,
        // Edits of the same rules coalesce; adding or removing one is a step of its own (a delete
        // and a re-add of the same name must not merge into one undo).
        key: Some(format!(
            "wm.rules:{}",
            changes
                .iter()
                .zip(&olds)
                .map(|((n, r, _), (old, _))| match (r.is_some(), old.is_some()) {
                    (true, true) => format!("={n}"),
                    (true, false) => format!("+{n}"),
                    _ => format!("-{n}"),
                })
                .collect::<Vec<_>>()
                .join(",")
        )),
        state: json!({ "rules": names }),
    })
}

fn keys_bind(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: KeysBindParams = params(p)?;
    if p.binds.is_empty() {
        return Err(Error::new(code::INVALID_PARAMS, "binds is empty"));
    }
    for b in &p.binds {
        for e in b.entries.iter().flatten() {
            check_bind(&b.keys, e).map_err(|e| Error::new(code::INVALID_PARAMS, e))?;
        }
    }
    let changes: Vec<(String, Option<Vec<Json>>)> = p.binds.into_iter().map(|b| (b.keys, b.entries)).collect();
    let path = app.core.config_path.clone().unwrap_or_else(config::path);
    let text = config::read(&path).map_err(failed)?;
    let (new_text, olds) = config::set_binds(&text, &changes).map_err(|e| Error::new(code::INVALID_PARAMS, e))?;
    config::Config::parse(&new_text).map_err(|e| Error::new(code::INVALID_PARAMS, e))?;
    let changed = new_text != text;
    if !dry && changed {
        write_config(app, &path, &text, new_text)?;
    }
    let keys: Vec<&str> = changes.iter().map(|(k, _)| k.as_str()).collect();
    let inverse = changed.then(|| {
        let binds: Vec<Json> = changes.iter().zip(&olds).map(|((k, _), old)| json!({ "keys": k, "entries": old })).collect();
        call("keys.bind", json!({ "binds": binds }))
    });
    Ok(Outcome {
        effect: format!("key binds: {}", keys.join(", ")),
        inverse,
        key: Some(format!("keys:{}", keys.join(","))),
        state: json!({ "keys": keys }),
    })
}

fn config_set(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: ConfigSetParams = params(p)?;
    // Slots come only from the journal: a tool, the palette or IPC can't place entries with one.
    let slot = p.slot.filter(|_| undoing());
    // An undo's value is the file's own: never unquoted.
    let value = if slot.is_some() { p.value } else { unquote(p.value) };
    config_change(app, &p.key, Some(&value), slot.as_ref(), dry)
}

/// Models sometimes send a string with its JSON quotes kept (`"\"ember\""`, `"'ember'"`):
/// one such layer is removed.
fn unquote(v: Json) -> Json {
    let Json::String(s) = &v else { return v };
    let t = s.trim();
    if t.len() >= 2
        && t.starts_with('"')
        && t.ends_with('"')
        && let Ok(Json::String(inner)) = serde_json::from_str::<Json>(t)
    {
        return Json::String(inner);
    }
    if t.len() >= 2 && t.starts_with('\'') && t.ends_with('\'') {
        return Json::String(t[1..t.len() - 1].to_string());
    }
    v
}

fn config_unset(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: ConfigKeyParams = params(p)?;
    config_change(app, &p.key, None, None, dry)
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct KeyboardLayoutParams {
    /// Required (an empty string goes back to the default), so the panel never runs this
    /// without values.
    layout: String,
    #[serde(default)]
    variant: Option<String>,
    #[serde(default)]
    options: Option<String>,
    /// Set by undo only (hidden from tools, ignored outside `undo`): where each old entry
    /// (layout, variant, options) was, as `[field, slot]` pairs in the order they are applied.
    #[serde(default)]
    #[schemars(skip)]
    slots: Option<Vec<(String, Json)>>,
}

/// The fields keyboard.layout writes (`kb_<field>`): config::KEYBOARD_LAYOUT_KEYS, which the AI
/// check reviews as XKB names only.
const KB_FIELDS: [&str; 3] = ["layout", "variant", "options"];

fn keyboard_layout(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: KeyboardLayoutParams = params(p)?;
    let path = app.core.config_path.clone().unwrap_or_else(config::path);
    let text = config::read(&path).map_err(failed)?;
    let mut new_text = text.clone();
    let mut old = serde_json::Map::new();
    let mut slots: Vec<(String, Json)> = Vec::new();
    let layout = Some(p.layout.clone());
    // luneo-wm reads its own [input] (W8).
    let section = "input";
    let [fl, fv, fo] = KB_FIELDS;
    let mut fields = vec![(fl, &layout), (fv, &p.variant), (fo, &p.options)];
    // An undo goes in its slots' order: each slot was taken after the fields before it were
    // written, so they come back last first.
    let given = p.slots.as_deref().filter(|_| undoing()).unwrap_or_default();
    fields.sort_by_key(|(f, _)| given.iter().position(|(g, _)| g == f).unwrap_or(usize::MAX));
    for (field, v) in fields {
        let key = format!("{section}.kb_{field}");
        let v = v.as_ref().filter(|s| !s.trim().is_empty()).map(|s| json!(s.trim()));
        let slot = given.iter().find(|(g, _)| g == field).map(|(_, s)| s);
        let e = config::edit_slot(&new_text, &key, v.as_ref(), slot).map_err(|e| Error::new(code::INVALID_PARAMS, e))?;
        let (t, o) = (e.text, e.old);
        if let Some(s) = e.slot {
            slots.insert(0, (field.to_string(), s));
        }
        new_text = t;
        // The inverse's layout must be a string (it is required): "" = the default.
        old.insert(field.to_string(), o.unwrap_or(if field == "layout" { json!("") } else { Json::Null }));
    }
    let cfg = config::Config::parse(&new_text).map_err(|e| Error::new(code::INVALID_PARAMS, e))?;
    let changed = new_text != text;
    if !dry && changed {
        config::write(&path, &new_text).map_err(failed)?;
        daemon::apply_config(app, cfg, new_text);
    }
    let shown = |s: &Option<String>| s.clone().filter(|s| !s.is_empty()).unwrap_or_else(|| "default".into());
    Ok(Outcome {
        effect: format!("keyboard: {} {} {}", shown(&layout), shown(&p.variant), shown(&p.options)),
        inverse: changed.then(|| {
            if !slots.is_empty() {
                old.insert("slots".into(), json!(slots));
            }
            call("keyboard.layout", Json::Object(old))
        }),
        key: Some("keyboard.layout".into()),
        state: Json::Null,
    })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct AppsDefaultParams {
    #[serde(default)]
    category: Option<String>,
    #[serde(default)]
    app: Option<String>,
    #[serde(default)]
    set: Option<std::collections::BTreeMap<String, Option<String>>>,
}

fn apps_default(_app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: AppsDefaultParams = params(p)?;
    let bad = |m: String| Error::new(code::INVALID_PARAMS, m);
    let (set, key, what) = match (p.category, p.app, p.set) {
        (Some(c), Some(a), None) => {
            let cat = crate::setup_apps::cat(&c).ok_or_else(|| bad(format!("unknown category {c:?}")))?;
            let a = if a.ends_with(".desktop") { a } else { format!("{a}.desktop") };
            (cat.mimes.iter().map(|m| (m.to_string(), Some(a.clone()))).collect(), format!("apps.default:{c}"), format!("{} → {a}", cat.label))
        }
        (None, None, Some(s)) if !s.is_empty() => {
            let what = format!("{} type{}", s.len(), if s.len() == 1 { "" } else { "s" });
            (s, "apps.default:set".to_string(), what)
        }
        _ => return Err(bad("give category and app, or set".into())),
    };
    if dry {
        return Ok(Outcome { effect: format!("would set {what}"), inverse: None, key: None, state: Json::Null });
    }
    let old = crate::setup_apps::write(&set).map_err(|e| Error::new(code::UNAVAILABLE, e))?;
    let inverse = Call { name: "apps.default".into(), params: json!({ "set": old }) };
    Ok(Outcome { effect: format!("default app: {what}"), inverse: Some(inverse), key: Some(key), state: Json::Null })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct FileOpenParams {
    /// Absolute path.
    path: String,
    /// Open the folder it is in instead.
    #[serde(default)]
    folder: bool,
}

fn file_open(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: FileOpenParams = params(p)?;
    let effect = if dry { format!("would open {}", p.path) } else { crate::files::open(app, &p.path, p.folder).map_err(|e| Error::new(code::UNAVAILABLE, e))? };
    Ok(Outcome { effect, inverse: None, key: None, state: Json::Null })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct WsGoParams {
    /// next, prev, left|right|up|down (a window of this workspace), a workspace key (1…9) or a
    /// window address (0x…).
    #[schemars(with = "String")]
    to: Json,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct WsDirParams {
    /// The folder: a path (~ for home); its git repository's root when it lies in one.
    dir: String,
    /// The workspace's id (desktop_state); default the focused monitor's.
    workspace: Option<u32>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct WsLayoutParams {
    /// master, grid, dwindle, columns, next or reset.
    layout: String,
    /// The workspace's id (desktop_state); default the focused monitor's.
    workspace: Option<u32>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct WsNoteParams {
    /// The note's text (up to 400 characters).
    text: String,
    /// Workspace: its folder ("~/projects/x") or #<id>; default the focused one.
    workspace: Option<String>,
    /// Who wrote it.
    by: Option<String>,
    /// Replaces the text of this note (from the notes in introspect) instead of adding one.
    id: Option<u64>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct WsUnnoteParams {
    id: u64,
    workspace: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct WsListParams {
    /// Heading, e.g. "Backlog · luneo".
    #[serde(default)]
    title: String,
    /// Up to 12 short lines; [] removes the list (required: a call without it changes nothing).
    items: Option<Vec<String>>,
    workspace: Option<String>,
    by: Option<String>,
}

fn ws_note(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: WsNoteParams = params(p)?;
    if dry {
        return Ok(Outcome { effect: "would pin the note".into(), inverse: None, key: None, state: Json::Null });
    }
    if let Some(id) = p.id {
        let (key, old) = crate::wsnotes::edit_note(app, p.workspace, id, &p.text).map_err(|e| Error::new(code::INVALID_PARAMS, e))?;
        return Ok(Outcome {
            effect: format!("note {id} on {key} changed"),
            inverse: Some(call("workspace.note", json!({ "text": old, "workspace": key, "id": id }))),
            key: None,
            state: json!({ "id": id, "workspace": key }),
        });
    }
    let by = p.by.unwrap_or_default();
    let (key, id) = crate::wsnotes::add_note(app, p.workspace, &p.text, &by).map_err(|e| Error::new(code::UNAVAILABLE, e))?;
    Ok(Outcome {
        effect: format!("note {id} on {key}"),
        inverse: Some(call("workspace.unnote", json!({ "id": id, "workspace": key }))),
        key: None,
        state: json!({ "id": id, "workspace": key }),
    })
}

fn ws_unnote(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: WsUnnoteParams = params(p)?;
    if dry {
        return Ok(Outcome { effect: format!("would remove note {}", p.id), inverse: None, key: None, state: Json::Null });
    }
    let (key, n) = crate::wsnotes::remove_note(app, p.workspace, p.id).map_err(|e| Error::new(code::INVALID_PARAMS, e))?;
    // The undo puts the very note back (same id).
    let inverse = call("workspace.note", json!({ "text": n.text, "workspace": key, "by": n.by }));
    Ok(Outcome { effect: format!("removed note {} from {key}", p.id), inverse: Some(inverse), key: None, state: Json::Null })
}

fn ws_list(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: WsListParams = params(p)?;
    let Some(items) = p.items else {
        return Err(Error::new(code::INVALID_PARAMS, "items: the lines to pin ([] removes the list; desktop_state lists the workspaces)"));
    };
    if dry {
        return Ok(Outcome { effect: format!("would show {} items", items.len()), inverse: None, key: None, state: Json::Null });
    }
    let by = p.by.unwrap_or_default();
    let n = items.len();
    let (key, old) = crate::wsnotes::set_list(app, p.workspace, &p.title, items, &by).map_err(|e| Error::new(code::UNAVAILABLE, e))?;
    let inverse = match old {
        Some(l) => json!({ "title": l.title, "items": l.items, "workspace": key, "by": l.by }),
        None => json!({ "items": [], "workspace": key }),
    };
    Ok(Outcome {
        effect: if n == 0 { format!("list removed from {key}") } else { format!("list of {n} on {key}") },
        inverse: Some(call("workspace.list", inverse)),
        key: Some(format!("workspace.list:{key}")),
        state: Json::Null,
    })
}

fn ws_map(app: &mut App, _: Json, dry: bool) -> Result<Outcome, Error> {
    let wm = app.core.wm.wm.clone().ok_or_else(|| Error::new(code::UNAVAILABLE, "no luneo-wm connection"))?;
    let open = app.core.wm.map;
    if !dry {
        // 2 = toggle: open shows the map, an open map closes (back to the workspace).
        wm.map(2);
    }
    let effect = if open { "close the map" } else { "open the map" };
    Ok(Outcome { effect: if dry { format!("would {effect}") } else { effect.into() }, inverse: None, key: None, state: Json::Null })
}

/// The workspace name of a folder as given (`~`, a path): the root of its repository in `~`
/// form. `#` alone passes as no name (the undo of a binding takes the name away again).
fn folder_name(dir: &str) -> Result<String, Error> {
    let dir = dir.trim();
    if dir == "#" {
        return Ok(String::new());
    }
    let d = match dir {
        "" => return Err(Error::new(code::INVALID_PARAMS, "dir: a folder")),
        "home" | "~" => return Ok(crate::wsdir::HOME.into()),
        d => crate::wsdir::expand(d),
    };
    if !d.is_absolute() || !d.is_dir() {
        return Err(failed(format!("no folder {dir}")));
    }
    Ok(crate::wsdir::tilde(&crate::wsdir::root(&d)))
}

/// A workspace as people know it: its folder's name, else its key on its monitor.
/// [`ws_shown`] with its monitor ("LUNEO-2 1").
fn ws_on(st: &crate::wmc::State, id: u32) -> String {
    match st.workspaces.iter().find(|w| w.id == id) {
        Some(w) if w.name.is_empty() => format!("{} {}", w.output, w.slot),
        Some(w) => format!("{} on {}", ws_shown(st, id), w.output),
        None => ws_shown(st, id),
    }
}

fn ws_shown(st: &crate::wmc::State, id: u32) -> String {
    let w = st.workspaces.iter().find(|w| w.id == id);
    let name = w.map(|w| crate::wsdir::label(&w.name)).unwrap_or_default();
    if name.is_empty() { format!("workspace {}", crate::wmc::ws_key(st, id)) } else { name }
}

fn ws_dir(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: WsDirParams = params(p)?;
    let st = &app.core.wm;
    let wm = st.wm.clone().ok_or_else(|| Error::new(code::UNAVAILABLE, "no luneo-wm connection"))?;
    let id = p.workspace.unwrap_or(st.focus.1);
    let ws = st.workspaces.iter().find(|w| w.id == id).cloned().ok_or_else(|| failed(format!("no workspace {id}")))?;
    let to = folder_name(&p.dir)?;
    let shown = ws_shown(st, id);
    if ws.name == to {
        return Ok(Outcome { effect: format!("{shown} is on {to} already"), inverse: None, key: None, state: Json::Null });
    }
    if let Some(other) = st.workspaces.iter().find(|w| w.name == to && !to.is_empty()).map(|w| w.id) {
        // Same folder: this workspace's windows join that one (their notes are that folder's).
        let wins: Vec<u32> = st.windows.iter().filter(|w| w.workspace == id && !w.floating).map(|w| w.id).collect();
        if !dry {
            for w in &wins {
                wm.move_window_to(*w, other, 0);
            }
        }
        return Ok(Outcome { effect: format!("{shown} joins {to} ({} windows)", wins.len()), inverse: None, key: None, state: json!({ "merged": to }) });
    }
    if !dry {
        wm.name_workspace(id, to.clone());
    }
    let back = if ws.name.is_empty() { "#".to_string() } else { ws.name.clone() };
    Ok(Outcome {
        effect: format!("{shown} → {}", if to.is_empty() { "no folder" } else { &to }),
        inverse: Some(call("workspace.dir", json!({ "dir": back, "workspace": id }))),
        key: Some(format!("workspace.dir:{id}")),
        state: Json::Null,
    })
}

fn ws_layout(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: WsLayoutParams = params(p)?;
    let st = &app.core.wm;
    let wm = st.wm.clone().ok_or_else(|| Error::new(code::UNAVAILABLE, "no luneo-wm connection"))?;
    let id = p.workspace.unwrap_or(st.focus.1);
    let ws = st.workspaces.iter().find(|w| w.id == id).cloned().ok_or_else(|| failed(format!("no workspace {id}")))?;
    let shown = ws_shown(st, id);
    let layout = p.layout.trim();
    if layout == "reset" {
        if !dry {
            wm.reset_layout(id);
        }
        return Ok(Outcome { effect: format!("{shown}: dividers reset"), inverse: None, key: None, state: Json::Null });
    }
    let all = luneo_wmconf::LAYOUTS;
    let to = match layout {
        l if all.contains(&l) => l.to_string(),
        "next" | "toggle" => {
            let at = all.iter().position(|l| *l == ws.layout).unwrap_or(all.len() - 1);
            all[(at + 1) % all.len()].to_string()
        }
        _ => return Err(Error::new(code::INVALID_PARAMS, "layout: master, grid, dwindle, columns, next or reset")),
    };
    if !dry && to != ws.layout {
        wm.set_layout(id, to.clone());
    }
    Ok(Outcome {
        effect: format!("{shown}: layout {to}"),
        inverse: (to != ws.layout && !ws.layout.is_empty()).then(|| call("workspace.layout", json!({ "layout": ws.layout, "workspace": id }))),
        key: Some(format!("workspace.layout:{id}")),
        state: Json::Null,
    })
}

fn ws_go(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: WsGoParams = params(p)?;
    let to = p.to.as_str().map(str::to_string).unwrap_or_else(|| p.to.to_string());
    let wm = app.core.wm.wm.clone().ok_or_else(|| Error::new(code::UNAVAILABLE, "no luneo-wm connection"))?;
    let cur = app.core.wm.focus.1;
    let effect = match to.as_str() {
        "next" | "prev" => format!("go to the {to} workspace"),
        d @ ("l" | "r" | "u" | "d" | "left" | "right" | "up" | "down") => {
            let d = &d[..1];
            if !dry {
                wm.go(d.to_string());
            }
            return Ok(Outcome { effect: format!("focus {d}"), inverse: None, key: None, state: Json::Null });
        }
        k if k.len() == 1 && k.chars().all(|c| ('1'..='9').contains(&c)) => {
            if !dry {
                wm.go(k.to_string());
            }
            return Ok(Outcome {
                effect: format!("go to workspace {k}"),
                inverse: (cur != 0).then(|| call("workspace.focus", json!({ "id": cur }))),
                key: Some("workspace.focus".into()),
                state: Json::Null,
            });
        }
        k if k.starts_with("0x") && k.len() > 2 && k[2..].chars().all(|c| c.is_ascii_hexdigit()) => {
            let id = wm_id(app, k)?;
            if !dry {
                crate::wmc::focus_window_for(app, id);
            }
            format!("go to {}", wm_label(app, id))
        }
        _ => return Err(Error::new(code::INVALID_PARAMS, "to: next, prev, left|right|up|down (a window of this workspace), 1-9 or a window address (0x…)")),
    };
    if !dry && (to == "next" || to == "prev") {
        wm.go(to.clone());
    }
    Ok(Outcome {
        effect: if dry { format!("would {effect}") } else { effect },
        inverse: (cur != 0).then(|| call("workspace.focus", json!({ "id": cur }))),
        key: Some("workspace.focus".into()),
        state: Json::Null,
    })
}

fn workspace_focus(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: WorkspaceParams = params(p)?;
    wm_ws_focus(app, p.id, dry)
}

fn window_close(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: WindowParams = params(p)?;
    // A window on a test monitor (B-194) closes like the others.
    let test = p.address.as_deref().and_then(|a| app.core.wm.test_windows.iter().find(|t| crate::wmc::addr(t.id) == a));
    let (id, label) = match (test, &p.address) {
        (Some(t), _) => (t.id, format!("{} \"{}\" on {}", t.app_id, t.title, t.output)),
        (None, Some(a)) => {
            let id = wm_id(app, a)?;
            (id, wm_label(app, id))
        }
        (None, None) => {
            let id = Some(app.core.wm.focus.0).filter(|f| *f != 0).ok_or_else(|| failed("no active window"))?;
            (id, wm_label(app, id))
        }
    };
    if !dry && let Some(wm) = &app.core.wm.wm {
        wm.close_window(id);
    }
    Ok(Outcome { effect: format!("close window {label}"), inverse: None, key: None, state: json!({ "address": format!("0x{id:x}") }) })
}

fn app_run(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: RunParams = params(p)?;
    if p.command.trim().is_empty() {
        return Err(Error::new(code::INVALID_PARAMS, "command is empty"));
    }
    let done = crate::launch::run(app, &p.command, p.focus.as_deref(), p.here, dry).map_err(failed)?;
    let effect = match done {
        crate::launch::Done::Focused(w) => format!("focus {w}"),
        crate::launch::Done::Restored(w) => format!("restore {w}"),
        crate::launch::Done::Started(Some(d)) => format!("start {} in {}", p.command, d.display()),
        crate::launch::Done::Started(None) => format!("start {}", p.command),
    };
    Ok(Outcome { effect, inverse: None, key: None, state: Json::Null })
}

fn window_minimize(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: WindowParams = params(p)?;
    let addr = match &p.address {
        Some(a) => Some(hex_addr(a)?),
        None => crate::wmc::focused_address(app),
    };
    let (class, title, from) = crate::minimize::minimize(app, addr.as_deref(), dry).map_err(failed)?;
    Ok(Outcome {
        effect: format!("minimize {class} \"{title}\" (from workspace {from})"),
        inverse: addr.map(|a| call("window.restore", json!({ "address": a }))),
        key: None,
        state: Json::Null,
    })
}

fn window_restore(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: WindowParams = params(p)?;
    let (addr, class, title, to) = crate::minimize::restore(app, p.address.as_deref(), dry).map_err(failed)?;
    Ok(Outcome {
        effect: format!("restore {class} \"{title}\" to workspace {to}"),
        inverse: Some(call("window.minimize", json!({ "address": addr }))),
        key: None,
        state: Json::Null,
    })
}

fn window_close_all(app: &mut App, _p: Json, dry: bool) -> Result<Outcome, Error> {
    let ids: Vec<u32> = app.core.wm.windows.iter().map(|w| w.id).collect();
    if !dry && let Some(wm) = &app.core.wm.wm {
        for id in &ids {
            wm.close_window(*id);
        }
    }
    let n = ids.len();
    Ok(Outcome { effect: format!("close all {n} windows"), inverse: None, key: None, state: json!({ "windows": n }) })
}

/// On luneo-wm (B-133) a window's address is `0x<its luneo-wm id>`.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct WindowFolderParams {
    /// Window address (0x…).
    address: String,
    /// A folder (~/… or /…); empty: luneo finds it again.
    #[serde(default)]
    dir: String,
}

fn window_folder(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: WindowFolderParams = params(p)?;
    let id = wm_id(app, &p.address)?;
    let dir = p.dir.trim();
    let to = if dir.is_empty() {
        None
    } else {
        let full = crate::wsdir::expand(dir);
        if !full.is_dir() {
            return Err(Error::new(code::INVALID_PARAMS, format!("no folder {dir}")));
        }
        Some(crate::wsdir::tilde(&crate::wsdir::root(&full)))
    };
    let old = app.ui.header.folders.manual.get(&id).cloned().unwrap_or_default();
    let label = wm_label(app, id);
    let effect = match &to {
        Some(d) => format!("{label} works in {d}"),
        None => format!("{label}: folder found by luneo again"),
    };
    if dry {
        return Ok(Outcome { effect: format!("would set: {effect}"), inverse: None, key: None, state: Json::Null });
    }
    match &to {
        Some(d) => {
            app.ui.header.folders.manual.insert(id, d.clone());
        }
        None => {
            app.ui.header.folders.manual.remove(&id);
        }
    }
    crate::header::changed(app);
    Ok(Outcome {
        effect,
        inverse: Some(call("window.folder", json!({ "address": p.address, "dir": old }))),
        key: None,
        state: json!({ "address": p.address, "dir": to }),
    })
}

fn wm_id(app: &App, address: &str) -> Result<u32, Error> {
    let hex = address.strip_prefix("0x").unwrap_or(address);
    let id = u32::from_str_radix(hex, 16).map_err(|_| Error::new(code::INVALID_PARAMS, format!("invalid window address {address:?}")))?;
    if !app.core.wm.windows.iter().any(|w| w.id == id) {
        return Err(failed(format!("no window {address}")));
    }
    Ok(id)
}

fn wm_label(app: &App, id: u32) -> String {
    app.core.wm.windows.iter().find(|w| w.id == id).map_or(format!("0x{id:x}"), |w| format!("{} \"{}\"", w.app_id, w.title))
}

/// Workspace `id` (luneo-wm's): its monitor shows it.
fn wm_ws_focus(app: &mut App, id: i64, dry: bool) -> Result<Outcome, Error> {
    let st = &app.core.wm;
    let ws = st.workspaces.iter().find(|w| w.id as i64 == id).ok_or_else(|| failed(format!("no workspace {id}")))?;
    let cur = st.focus.1;
    let changed = cur as i64 != id;
    if !dry && changed && let Some(wm) = &st.wm {
        wm.show_workspace(ws.id);
    }
    Ok(Outcome {
        effect: ws_shown(st, ws.id),
        inverse: (changed && cur != 0).then(|| call("workspace.focus", json!({ "id": cur }))),
        key: Some("workspace.focus".into()),
        state: json!({ "workspace": id }),
    })
}

fn hex_addr(address: &str) -> Result<String, Error> {
    let hex = address.strip_prefix("0x").unwrap_or(address);
    if hex.is_empty() || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(Error::new(code::INVALID_PARAMS, format!("invalid window address {address:?}")));
    }
    Ok(format!("0x{hex}"))
}

fn window_focus(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: WindowAddrParams = params(p)?;
    let id = wm_id(app, &p.address)?;
    let prev = Some(app.core.wm.focus.0).filter(|f| *f != 0 && *f != id);
    if !dry {
        crate::wmc::focus_window_for(app, id);
    }
    Ok(Outcome {
        effect: format!("focus {}", wm_label(app, id)),
        inverse: prev.map(|a| call("window.focus", json!({ "address": format!("0x{a:x}") }))),
        key: Some("window.focus".into()),
        state: Json::Null,
    })
}

fn window_move(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: WindowMoveParams = params(p)?;
    let id = wm_id(app, &p.address)?;
    let st = &app.core.wm;
    let from = st.windows.iter().find(|w| w.id == id).map(|w| w.workspace).unwrap_or(0);
    // The target: a workspace by id or name; a folder no workspace has: the lowest free one of
    // the focused monitor, which takes the folder's name (luneo-wm's move_window).
    enum To {
        Id(u32),
        Name(String),
    }
    if p.monitor.is_some() && p.workspace.is_some() {
        return Err(Error::new(code::INVALID_PARAMS, "give workspace or monitor, not both"));
    }
    if let Some(m) = p.monitor.as_deref().map(str::trim) {
        let here = st.workspaces.iter().find(|x| x.id == from).map(|x| x.output.clone()).unwrap_or_default();
        let to = match st.workspaces.iter().find(|x| x.output == m && x.shown) {
            Some(x) => Some(x.id),
            None => crate::wmc::neighbour_ws(app, &here, m),
        };
        let to = to.ok_or_else(|| failed(format!("no monitor {m:?} (a name from desktop_state, or left, right, up, down of {here})")))?;
        let st = &app.core.wm;
        let changed = to != from;
        if !dry && changed && let Some(wm) = &st.wm {
            wm.move_window_to(id, to, 0);
        }
        return Ok(Outcome {
            effect: format!("move {}: {} → {}", wm_label(app, id), ws_on(st, from), ws_on(st, to)),
            inverse: changed.then(|| call("window.move", json!({ "address": format!("0x{id:x}"), "workspace": from.to_string() }))),
            key: Some(format!("window.move:0x{id:x}")),
            state: Json::Null,
        });
    }
    let target = match p.workspace {
        None => To::Id(st.focus.1),
        Some(w) => match crate::wmc::ws_by(st, w.trim()) {
            Some(id) => To::Id(id),
            None if crate::wsdir::is_dir(w.trim()) => match folder_name(&w)? {
                n if st.workspaces.iter().any(|x| x.name == n) => To::Id(crate::wmc::ws_by(st, &n).unwrap_or(0)),
                n => To::Name(n),
            },
            // A name of its own (no folder): the lowest free workspace takes it.
            None if w.trim().parse::<u32>().is_err() && !w.trim().is_empty() => To::Name(w.trim().to_string()),
            None => return Err(failed(format!("no workspace {w}"))),
        },
    };
    let (changed, shown) = match &target {
        To::Id(t) => (*t != from && *t != 0, ws_shown(st, *t)),
        To::Name(n) => (true, n.clone()),
    };
    if !dry && changed && let Some(wm) = &st.wm {
        match &target {
            To::Id(t) => wm.move_window_to(id, *t, 0),
            To::Name(n) => wm.move_window(id, n.clone()),
        }
    }
    Ok(Outcome {
        effect: format!("move {}: {} → {shown}", wm_label(app, id), ws_shown(st, from)),
        inverse: changed.then(|| call("window.move", json!({ "address": format!("0x{id:x}"), "workspace": from.to_string() }))),
        key: Some(format!("window.move:0x{id:x}")),
        state: Json::Null,
    })
}

fn window_swap(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: WindowSwapParams = params(p)?;
    wm_swap(app, p, dry)
}

/// luneo-wm's swap moves the focused window one place in a direction (luneo_wm_v1 `swap`).
fn wm_swap(app: &mut App, p: WindowSwapParams, dry: bool) -> Result<Outcome, Error> {
    let st = &app.core.wm;
    let focused = Some(st.focus.0).filter(|f| *f != 0).ok_or_else(|| failed("no active window"))?;
    if let Some(a) = &p.address
        && wm_id(app, a)? != focused
    {
        return Err(failed("on luneo-wm only the focused window swaps places (focus it first)"));
    }
    let (d, back) = match (p.with.as_deref(), p.direction.as_deref()) {
        (None, Some("left" | "l")) => ("l", "right"),
        (None, Some("right" | "r")) => ("r", "left"),
        (None, Some("up" | "u")) => ("u", "down"),
        (None, Some("down" | "d")) => ("d", "up"),
        (Some(_), _) => return Err(failed("on luneo-wm windows swap by direction (left, right, up, down), not `with`")),
        (None, Some(d)) => return Err(Error::new(code::INVALID_PARAMS, format!("direction {d:?}: left, right, up or down"))),
        (None, None) => return Err(Error::new(code::INVALID_PARAMS, "give with or direction")),
    };
    let w = st.windows.iter().find(|w| w.id == focused);
    if w.is_some_and(|w| w.floating || w.workspace == 0) {
        return Err(failed(format!("{} floats: only tiled windows swap places", wm_label(app, focused))));
    }
    if w.is_some_and(|w| w.fullscreen) {
        return Err(failed(format!("{} is fullscreen: leave fullscreen to swap places", wm_label(app, focused))));
    }
    // Only a neighbour to trade with counts; nothing moved = an error, no journal step.
    let Some(other) = crate::wmc::neighbour(st, focused, d) else {
        return Err(failed(format!("{}: no window to swap with in that direction", wm_label(app, focused))));
    };
    if !dry && let Some(wm) = &st.wm {
        wm.swap(d.into());
    }
    Ok(Outcome {
        effect: format!("swapped {} with {}", wm_label(app, focused), wm_label(app, other)),
        inverse: Some(call("window.swap", json!({ "address": format!("0x{focused:x}"), "direction": back }))),
        key: None,
        state: Json::Null,
    })
}

fn window_grow(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: WindowGrowParams = params(p)?;
    let st = &app.core.wm;
    let wm = st.wm.clone().ok_or_else(|| Error::new(code::UNAVAILABLE, "luneo-wm is not connected"))?;
    if wayland_client::Proxy::version(&wm) < 27 {
        return Err(failed("this luneo-wm can't size tiles (needs luneo_wm_v1 v27: luneo restart-wm)"));
    }
    let id = match &p.address {
        Some(a) => wm_id(app, a)?,
        None => Some(st.focus.0).filter(|f| *f != 0).ok_or_else(|| failed("no active window"))?,
    };
    let w = st.windows.iter().find(|w| w.id == id).cloned().ok_or_else(|| failed("window gone"))?;
    if w.floating || w.workspace == 0 {
        return Err(failed("the window floats: window.set gives it a size"));
    }
    let (dw, dh) = (p.width.unwrap_or(0) as i32, p.height.unwrap_or(0) as i32);
    if dw == 0 && dh == 0 {
        return Err(Error::new(code::INVALID_PARAMS, "give width and/or height (px, negative: smaller)"));
    }
    if !dry {
        wm.grow_window(id, dw, dh);
        app.flush_wayland();
    }
    let addr = format!("0x{id:x}");
    Ok(Outcome {
        effect: format!("{} {dw:+} x {dh:+} px (was {}x{}; an edge without a neighbour stays)", wm_label(app, id), w.place.2, w.place.3),
        inverse: Some(call("window.grow", json!({ "address": addr, "width": -dw, "height": -dh }))),
        key: None,
        state: Json::Null,
    })
}

fn window_set(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: WindowSetParams = params(p)?;
    wm_window_set(app, p, dry)
}

/// Whether window.set leaves a window's fullscreen or maximized state (`old_fs` not "off"): for
/// a geometry, a floating change or another mode, never for a request that changes nothing.
fn leaves_fullscreen(old_fs: &str, want: Option<&str>, geometry: bool, float_change: bool) -> bool {
    old_fs != "off" && (geometry || float_change || want.is_some_and(|f| f != old_fs))
}

/// window.set on luneo-wm: floating, fullscreen and maximized by its requests; position and size
/// (v7 set_window_geometry) for floating windows only. x, y are layout coordinates as
/// desktop_state and the pointer tools use them (the output's camera turns them into world ones).
fn wm_window_set(app: &mut App, p: WindowSetParams, dry: bool) -> Result<Outcome, Error> {
    let st = &app.core.wm;
    let wm = st.wm.clone().ok_or_else(|| Error::new(code::UNAVAILABLE, "luneo-wm is not connected"))?;
    let id = match &p.address {
        Some(a) => wm_id(app, a)?,
        None => Some(st.focus.0).filter(|f| *f != 0).ok_or_else(|| failed("no active window"))?,
    };
    let w = st.windows.iter().find(|w| w.id == id).cloned().ok_or_else(|| failed("window gone"))?;
    let addr = format!("0x{id:x}");
    let old_fs = if w.fullscreen {
        "fullscreen"
    } else if w.maximized {
        "maximized"
    } else if w.pseudo {
        "pseudo"
    } else {
        "off"
    };
    let want_fs = match p.fullscreen.as_deref() {
        None => None,
        Some(m @ ("off" | "maximized" | "fullscreen" | "pseudo")) => Some(m),
        Some(m) => return Err(Error::new(code::INVALID_PARAMS, format!("fullscreen {m:?}: off, maximized, fullscreen or pseudo"))),
    };
    if [p.width, p.height].iter().flatten().any(|v| *v < 20) {
        return Err(Error::new(code::INVALID_PARAMS, "width and height must be at least 20"));
    }
    let geometry = p.x.is_some() || p.y.is_some() || p.width.is_some() || p.height.is_some();
    let floating = p.floating.unwrap_or(w.floating);
    if geometry && !floating {
        return Err(Error::new(
            code::INVALID_PARAMS,
            "the window is tiled on its workspace: only a floating window takes a position and size (add floating: true to float it)",
        ));
    }
    if geometry && matches!(want_fs, Some("maximized" | "fullscreen" | "pseudo")) {
        return Err(Error::new(code::INVALID_PARAMS, "position and size don't apply to a fullscreen or maximized window"));
    }
    let float_change = p.floating.is_some_and(|f| f != w.floating);
    // Fullscreen or maximized is left only for a real change: floating toggled, a geometry, or
    // another fullscreen mode (floating: true on a floating fullscreen window changes nothing).
    let leave_fs = leaves_fullscreen(old_fs, want_fs, geometry, float_change);
    let v = wayland_client::Proxy::version(&wm);
    let need = |n: u32, what: &str| if v < n { Err(failed(format!("this luneo-wm can't {what} (needs luneo_wm_v1 v{n})"))) } else { Ok(()) };
    if float_change || want_fs == Some("fullscreen") || (leave_fs && old_fs == "fullscreen") {
        need(2, "float or fullscreen windows")?;
    }
    if want_fs == Some("maximized") || (leave_fs && old_fs == "maximized") {
        need(5, "maximize windows")?;
    }
    if geometry {
        need(7, "move or size windows")?;
    }
    if want_fs == Some("pseudo") || (leave_fs && old_fs == "pseudo") {
        need(21, "set pseudo fullscreen")?;
    }
    if p.header.is_some() {
        need(22, "show headers on demand")?;
    }
    // Where the window is on screen now (layout coordinates) and the world point of a layout one.
    let now = crate::capture::wmlayout::client(app, &addr).filter(|c| !c.hidden);
    let world = |app: &App, x: i64, y: i64| -> Result<(i32, i32), Error> {
        let o = crate::capture::wmlayout::outputs(app)
            .into_iter()
            .find(|o| o.contains(x as f64, y as f64))
            .ok_or_else(|| Error::new(code::INVALID_PARAMS, format!("{x},{y} is on no screen")))?;
        let c = app.core.wm.cameras.iter().find(|c| c.0 == o.name).ok_or_else(|| failed(format!("no camera for {}", o.name)))?;
        if app.core.wm.map {
            return Err(failed("the map is open: close it first (workspace.map)".to_string()));
        }
        if (c.3 as f64 - o.w).abs() > 1.0 {
            return Err(failed(format!("{} shows a zoomed view (map or overview): close it first", o.name)));
        }
        Ok((c.1 + (x as f64 - o.x) as i32, c.2 + (y as f64 - o.y) as i32))
    };
    let pos = match (p.x, p.y) {
        (None, None) => (w.place.0, w.place.1),
        (x, y) => {
            let at = now.as_ref().map(|c| c.at);
            let (lx, ly) = match (x, y, at) {
                (Some(x), Some(y), _) => (x, y),
                (Some(x), None, Some(a)) => (x, a.1),
                (None, Some(y), Some(a)) => (a.0, y),
                _ => return Err(Error::new(code::INVALID_PARAMS, "the window is off screen: give both x and y")),
            };
            world(app, lx, ly)?
        }
    };
    let size = (p.width.unwrap_or(w.place.2 as i64) as i32, p.height.unwrap_or(w.place.3 as i64) as i32);
    let mut parts = Vec::new();
    let mut changed = false;
    if !dry {
        // Leaving fullscreen or maximized first: floating and geometry apply to the normal window.
        if leave_fs {
            match old_fs {
                "fullscreen" => wm.set_fullscreen(id, 0),
                "pseudo" => wm.set_pseudo_fullscreen(id, 0),
                _ => wm.set_maximized(id, 0),
            }
        }
        if let Some(f) = p.floating.filter(|f| *f != w.floating) {
            wm.set_floating(id, f as u32);
        }
        if geometry {
            let keep = p.width.is_none() && p.height.is_none();
            wm.set_window_geometry(id, pos.0, pos.1, if keep { 0 } else { size.0 }, if keep { 0 } else { size.1 });
        }
        match want_fs {
            Some("fullscreen") if old_fs != "fullscreen" => wm.set_fullscreen(id, 1),
            Some("maximized") if old_fs != "maximized" => wm.set_maximized(id, 1),
            Some("pseudo") if old_fs != "pseudo" => wm.set_pseudo_fullscreen(id, 1),
            _ => {}
        }
        if let Some(h) = p.header {
            wm.show_headers(id, h as u32);
        }
        app.flush_wayland();
    }
    if let Some(f) = p.floating.filter(|f| *f != w.floating) {
        parts.push(if f { "floating".to_string() } else { "tiled".to_string() });
        changed = true;
    }
    if p.width.is_some() || p.height.is_some() {
        parts.push(format!("size {}x{}", size.0, size.1));
        changed = true;
    }
    if let (Some(x), Some(y)) = (p.x, p.y) {
        parts.push(format!("at {x},{y}"));
        changed = true;
    }
    if let Some(f) = want_fs.filter(|f| *f != old_fs) {
        parts.push(format!("fullscreen {f}"));
        changed = true;
    } else if leave_fs {
        // Left for the floating change or geometry: said, and undone with the rest.
        parts.push("fullscreen off".into());
        changed = true;
    }
    if let Some(h) = p.header {
        // On demand only: hidden again by Esc or a click elsewhere, so nothing to undo.
        parts.push(if h { "header shown".to_string() } else { "header hidden".to_string() });
    }
    // The way back: the old floating state, its place on screen (floating only) and fullscreen mode.
    let mut back = json!({ "address": addr, "floating": w.floating, "fullscreen": old_fs });
    if w.floating
        && old_fs == "off"
        && let Some(c) = &now
    {
        back["x"] = json!(c.at.0);
        back["y"] = json!(c.at.1);
        back["width"] = json!(w.place.2);
        back["height"] = json!(w.place.3);
    }
    let what = if parts.is_empty() { "unchanged".to_string() } else { parts.join(", ") };
    Ok(Outcome {
        effect: format!("window {} \"{}\": {what}", w.app_id, w.title.chars().take(60).collect::<String>()),
        inverse: changed.then(|| call("window.set", back)),
        key: Some(format!("window.set:{addr}")),
        state: Json::Null,
    })
}

fn app_launch(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: LaunchParams = params(p)?;
    app.ui.pal_apps_refresh();
    let entry = app.ui.pal_app(&p.id).ok_or_else(|| Error::new(code::INVALID_PARAMS, format!("unknown app {:?}", p.id)))?;
    let name = entry.name.clone();
    let exec = entry.exec.clone();
    let wm_class = entry.wm_class.clone();
    let terminal = entry.terminal;
    let mut pid: Option<u32> = None;
    if let Some(a) = &p.action
        && !entry.actions.iter().any(|(id, _)| id == a)
    {
        return Err(Error::new(code::INVALID_PARAMS, format!("{} has no action {a:?}", p.id)));
    }
    // Launch-or-focus, except for terminals (a new one is what you want) and when the app's
    // window is the focused one already (Enter would do nothing).
    if p.focus.unwrap_or(false) && p.action.is_none() && !terminal {
        let id = p.id.clone();
        let mine = |app: &App, class: &str| app.ui.pal.apps.for_class(class).is_some_and(|a| a.id == id);
        if let Some(done) = crate::launch::focus_existing(app, mine, true, dry).map_err(failed)? {
            let effect = match done {
                crate::launch::Done::Restored(w) => format!("restore {w}"),
                crate::launch::Done::Focused(w) => format!("focus {w}"),
                crate::launch::Done::Started(_) => format!("launch {name}"),
            };
            return Ok(Outcome { effect, inverse: None, key: None, state: json!({ "focused": true, "id": p.id }) });
        }
    }
    if !dry {
        if spawn::uwsm() {
            let id = match &p.action {
                Some(a) => format!("{}:{a}", p.id),
                None => p.id.clone(),
            };
            pid = Some(spawn::spawn_launch(app, &spawn::session_argv(&[id]), None).map_err(failed)?);
        } else {
            ui::exec_app(app, &crate::apps::exec_line(&exec), Some(p.id.trim_end_matches(".desktop"))).map_err(failed)?;
        }
    }
    let what = p.action.as_ref().map_or(name.clone(), |a| format!("{name} ({a})"));
    let state = json!({ "pid": pid, "wm_class": wm_class, "id": p.id, "wait_window": p.wait_window.unwrap_or(true) });
    Ok(Outcome { effect: format!("launch {what}"), inverse: None, key: None, state })
}

fn panel_mode(p: &PanelParams) -> Result<palette::Mode, Error> {
    match p.mode.as_deref() {
        None => Ok(palette::Mode::All),
        Some(m) => palette::Mode::parse(m).ok_or_else(|| Error::new(code::INVALID_PARAMS, format!("mode: expected all, themes, backgrounds, clipboard, emoji, menu, keys, setup, bluetooth, audio, network, music, chats or folder, got {m:?}"))),
    }
}

fn panel_toggle(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: PanelParams = params(p)?;
    let mode = panel_mode(&p)?;
    let open = !palette::is_open(app) || app.ui.pal.open.as_ref().is_some_and(|x| x.mode != mode);
    // Shared mode with a window holding the keyboard: the toggle focuses the panel instead.
    if !open && crate::card::wants_keyboard(app) {
        if !dry {
            crate::card::take_keyboard(app);
        }
        return Ok(Outcome { effect: "panel focused".into(), inverse: None, key: None, state: json!({ "open": true }) });
    }
    if !dry {
        if open { palette::open_mode(app, p.output, mode) } else { palette::close(app) }
    }
    Ok(Outcome { effect: if open { "panel opened" } else { "panel closed" }.into(), inverse: None, key: None, state: json!({ "open": open }) })
}

fn panel_rows(app: &mut App, p: Json, _dry: bool) -> Result<Outcome, Error> {
    let _: Empty = params(p)?;
    if !crate::palette::is_open(app) {
        return Err(Error::new(code::INVALID_PARAMS, "the panel is closed (panel:show opens it)"));
    }
    let rows = crate::card::rows(app);
    Ok(Outcome { effect: format!("{} rows", rows.len()), inverse: None, key: None, state: json!(rows) })
}

fn panel_show(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: PanelParams = params(p)?;
    let mode = panel_mode(&p)?;
    let submit = p.submit.unwrap_or(false);
    let query = p.query.clone().unwrap_or_default();
    // Submit runs an AI request (`<`) or a shell command (`>`; over MCP only with the agent
    // grant, checked in ai/mcp.rs). Enter on anything else (power entries, a waiting
    // confirmation) needs real keys (key_press, under the agent grant).
    let t = query.trim_start();
    let shell = t.strip_prefix('>').is_some_and(|c| !c.trim().is_empty());
    if submit && !shell && t.strip_prefix('<').is_none_or(|q| q.trim().is_empty()) {
        return Err(Error::new(code::INVALID_PARAMS, "submit works only for AI requests (\"< …\") and shell commands (\"> …\"); press Enter with keyboard:press for other entries"));
    }
    if submit && mode != palette::Mode::All {
        return Err(Error::new(code::INVALID_PARAMS, "submit needs mode all"));
    }
    if p.page.is_some() && mode != palette::Mode::Setup {
        return Err(Error::new(code::INVALID_PARAMS, "page needs mode setup"));
    }
    if (p.workspace.is_some() || p.window.is_some()) && mode != palette::Mode::Folder {
        return Err(Error::new(code::INVALID_PARAMS, "workspace and window need mode folder"));
    }
    let dir_for = match (&p.window, p.workspace) {
        (Some(w), _) => Some(palette::DirFor::Window(wm_id(app, w)?)),
        (None, Some(i)) => Some(palette::DirFor::Ws(i)),
        (None, None) => None,
    };
    let page = p.page.clone().unwrap_or_else(|| "desktop".into());
    if mode == palette::Mode::Setup && !crate::setup::has_page(&page) {
        return Err(Error::new(code::INVALID_PARAMS, format!("page {page:?}: no such setup page")));
    }
    if !dry {
        // An agent always lands on a known page (the user's last one may be a page where keys
        // act, e.g. Delete removes a fingerprint).
        if mode == palette::Mode::Setup {
            crate::setup::preselect(app, &page);
        }
        crate::corners::explicit_open(app);
        if mode == palette::Mode::Folder {
            let t = dir_for.unwrap_or(palette::DirFor::Ws(app.core.wm.focus.1));
            palette::open_folders(app, p.output, t);
        } else {
            palette::open_mode(app, p.output, mode);
        }
        // Setup: text left in the field would hide the page asked for (typing searches).
        if p.query.is_some() || mode == palette::Mode::Setup {
            palette::set_query(app, &query);
        }
        // The search over all settings builds its rows as the text changes (typing does this in card).
        if mode == palette::Mode::Setup {
            crate::setup::query_changed(app);
        }
        if submit && shell {
            palette::submit_shell(app, p.background.unwrap_or(false)).map_err(failed)?;
        } else if submit {
            palette::submit_ai(app).map_err(failed)?;
        }
    }
    let effect = match (submit, p.query.is_some()) {
        (true, _) if shell => {
            let how = if p.background.unwrap_or(false) { "in the background" } else { "in a terminal" };
            format!("ran {:?} {how}", t.trim_start_matches('>').trim())
        }
        (true, _) => format!("panel opened, asked the AI {:?}", query.trim_start().trim_start_matches('<').trim()),
        (false, true) => format!("panel opened with {query:?}"),
        _ => "panel opened".into(),
    };
    Ok(Outcome { effect, inverse: None, key: None, state: Json::Null })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ElementRestoreParams {
    bus: String,
    path: String,
    /// text, value, checked or selection
    kind: String,
    value: Json,
    #[serde(default)]
    label: Option<String>,
}

fn element_restore(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let q: ElementRestoreParams = params(p.clone())?;
    if q.bus.is_empty() || q.path.is_empty() {
        return Err(Error::new(code::INVALID_PARAMS, "bus and path of the element missing"));
    }
    let what = q.label.clone().unwrap_or_else(|| "element".into());
    let effect = if dry {
        format!("{what}: {} back to {}", q.kind, q.value)
    } else {
        crate::a11y::restore(app, p).map_err(failed)?
    };
    Ok(Outcome { effect, inverse: None, key: None, state: Json::Null })
}

fn agent_stop(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let _: Empty = params(p)?;
    let ai = crate::ai::is_busy(app);
    let n = if dry { app.cap.agent.grants.len() } else { crate::capture::control::stop(app) };
    let also = if ai { " and the palette AI request" } else { "" };
    Ok(Outcome { effect: format!("agent control stopped ({n} agent(s)){also}"), inverse: None, key: None, state: Json::Null })
}

fn capture_start(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    use crate::capture::{Mode, Target};
    let p: CaptureParams = params(p)?;
    let mode = match p.mode.as_deref() {
        None => Mode::Shot,
        Some(m) => Mode::parse(m)
            .ok_or_else(|| Error::new(code::INVALID_PARAMS, format!("mode {m:?}: expected screenshot, text, ask, color or record")))?,
    };
    let target = match p.target.as_deref() {
        None | Some("select") => Target::Select,
        Some("monitor") => Target::Monitor(p.output.clone()),
        Some("window") => Target::Window,
        Some(t) => return Err(Error::new(code::INVALID_PARAMS, format!("target {t:?}: expected select, monitor or window"))),
    };
    let delay = p.delay.unwrap_or(0).min(30);
    if !dry {
        crate::capture::start(app, mode, target.clone(), delay).map_err(failed)?;
    }
    Ok(Outcome { effect: format!("capture {mode:?} {target:?}"), inverse: None, key: None, state: Json::Null })
}

fn capture_edit(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    use crate::clipboard::Kind;
    let p: EditParams = params(p)?;
    let (file, out) = if let Some(f) = &p.file {
        (std::path::PathBuf::from(crate::capture::expand_home(f)), None)
    } else if p.clipboard == Some(true) || p.clipboard_id.is_some() {
        let entries = app.clip.entries();
        let e = match p.clipboard_id {
            Some(id) => entries.iter().find(|e| e.id == id),
            None => entries.first(),
        };
        let Some(e) = e.filter(|e| e.kind == Kind::Image).cloned() else {
            return Err(failed("the clipboard holds no image".to_string()));
        };
        (app.clip.path(&e), Some(crate::capture::edit::clipboard_out(app)))
    } else {
        let Some(f) = crate::capture::edit::last_screenshot(app) else {
            return Err(failed("no screenshot found".to_string()));
        };
        (f, None)
    };
    if !dry {
        crate::capture::edit::open(app, &file, out, None).map_err(failed)?;
    }
    Ok(Outcome { effect: format!("editor opened for {}", file.display()), inverse: None, key: None, state: Json::Null })
}

fn capture_stop(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let _: Empty = params(p)?;
    if !crate::capture::video::running(app) {
        return Err(failed("no recording is running".to_string()));
    }
    if !dry {
        crate::capture::video::stop(app);
    }
    Ok(Outcome { effect: "recording stopped".into(), inverse: None, key: None, state: Json::Null })
}

fn capture_pause(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let _: Empty = params(p)?;
    if !crate::capture::video::running(app) {
        return Err(failed("no recording is running".to_string()));
    }
    let effect = if dry {
        "recording paused/resumed".to_string()
    } else {
        match crate::capture::video::toggle_pause(app) {
            Some(true) => "recording paused".into(),
            Some(false) => "recording resumed".into(),
            None => return Err(failed("the recording is still starting".to_string())),
        }
    };
    Ok(Outcome { effect, inverse: None, key: None, state: Json::Null })
}

fn panel_hide(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let _: Empty = params(p)?;
    if !dry {
        palette::close(app);
    }
    Ok(Outcome { effect: "panel closed".into(), inverse: None, key: None, state: Json::Null })
}

fn panel_type(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: TypeParams = params(p)?;
    if !dry {
        palette::type_keys(app, &p.keys).map_err(failed)?;
    }
    Ok(Outcome { effect: format!("typed {:?}", p.keys), inverse: None, key: None, state: palette::state(app) })
}

fn ai_ask(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: AskParams = params(p)?;
    if dry {
        return Ok(Outcome { effect: format!("ask {:?}", p.text), inverse: None, key: None, state: Json::Null });
    }
    let id = crate::ai::ask(app, &p.text, p.dry_run, true, p.new).map_err(|e| Error::new(code::UNAVAILABLE, e))?;
    Ok(Outcome { effect: format!("asked {:?}", p.text), inverse: None, key: None, state: json!({ "session": id }) })
}

fn ai_cancel(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let _: Empty = params(p)?;
    if !dry {
        crate::ai::cancel(app);
    }
    Ok(Outcome { effect: "cancelled".into(), inverse: None, key: None, state: Json::Null })
}

fn osd_show(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: OsdParams = params(p)?;
    let kind = OsdKind::parse(&p.kind).ok_or_else(|| Error::new(code::INVALID_PARAMS, "kind: volume, brightness, mic or kbd"))?;
    if !dry {
        app.show_osd(OsdState { kind, value: p.value.min(100), muted: p.muted });
    }
    Ok(Outcome { effect: format!("osd {} {}", p.kind, p.value.min(100)), inverse: None, key: None, state: Json::Null })
}

fn osd_hide(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let _: Empty = params(p)?;
    if !dry {
        app.hide_osd();
    }
    Ok(Outcome { effect: "osd hidden".into(), inverse: None, key: None, state: Json::Null })
}

fn panel_snapshot(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: SnapshotParams = params(p)?;
    let files = if dry { Vec::new() } else { ui::snapshot(app, std::path::Path::new(&p.dir), p.scale.unwrap_or(1.25), p.query.as_deref().unwrap_or("")).map_err(failed)? };
    Ok(Outcome { effect: format!("{} file(s) in {}", files.len(), p.dir), inverse: None, key: None, state: json!({ "files": files }) })
}

fn item_add(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: ItemParams = params(p)?;
    if p.source.trim().is_empty() || p.title.trim().is_empty() {
        return Err(Error::new(code::INVALID_PARAMS, "source and title must not be empty"));
    }
    let item = items::Item {
        id: p.id,
        kind: p.kind,
        source: p.source,
        title: p.title,
        body: p.body,
        urgency: p.urgency,
        target: p.target,
        action: p.action,
        dismissable: p.dismissable || p.kind == items::Kind::Notice,
        created: 0,
        read: false,
        opened: false,
        added: None,
        notif: None,
    };
    let mut effect = format!("item {:?}", item.title);
    // The confirmation must say what its button would do.
    if let Some(d) = item.target.as_ref().and_then(items::Target::describe) {
        effect.push_str(&format!(" whose button {d}"));
    }
    let id = if dry { item.id.clone() } else { status::add_item(app, item) };
    if !dry {
        if let Some(ms) = p.toast_ms {
            crate::ui::retime_toast(app, &id, ms.clamp(500, 60_000));
        }
        match crate::ui::toast_on(app, &id) {
            Some(o) => {
                let ms = p.toast_ms.map_or(app.core.config.panel.toast_ms, |m| m.clamp(500, 60_000));
                effect.push_str(&format!(" (toast on {o} for {:.1} s)", ms as f64 / 1000.0));
            }
            None if crate::card::is_open(app) => effect.push_str(" (no toast: the panel is open, the item is in its list)"),
            None => effect.push_str(" (no toast: an unchanged item or a quieter replacement)"),
        }
    }
    Ok(Outcome { effect, inverse: None, key: None, state: json!({ "id": id }) })
}

fn item_remove(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: ItemRemoveParams = params(p)?;
    let n = match (&p.id, &p.source) {
        (Some(id), None) => app.core.items.get(id).is_some() as usize,
        (None, Some(src)) => app.core.items.all().iter().filter(|i| &i.source == src).count(),
        _ => return Err(Error::new(code::INVALID_PARAMS, "give exactly one of id, source")),
    };
    if !dry && n > 0 {
        match (&p.id, &p.source) {
            (Some(id), _) => {
                app.core.items.remove(id);
            }
            (_, Some(src)) => {
                app.core.items.remove_source(src);
            }
            _ => {}
        }
        status::items_changed(app);
    }
    Ok(Outcome { effect: format!("{n} item(s) removed"), inverse: None, key: None, state: json!({ "removed": n }) })
}

fn item_clear(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let _: Empty = params(p)?;
    let n = if dry {
        app.core.items.all().iter().filter(|i| i.dismissable).count()
    } else {
        crate::notify::note_clear_all(app);
        let n = app.core.items.clear();
        if n > 0 {
            status::items_changed(app);
        }
        n
    };
    Ok(Outcome { effect: format!("{n} item(s) dismissed"), inverse: None, key: None, state: json!({ "removed": n }) })
}

// ---------------------------------------------------------------------------------------------
// Notifications

fn notif_id(app: &App, id: &str) -> Result<String, Error> {
    let id = id.trim();
    let id = if id.starts_with('n') { id.to_string() } else { format!("n{id}") };
    app.core
        .items
        .get(&id)
        .filter(|i| i.notif.is_some())
        .map(|i| i.id.clone())
        .ok_or_else(|| Error::new(code::INVALID_PARAMS, format!("no notification {id}")))
}

fn notify_on(app: &App) -> Result<(), Error> {
    app.core.notify.as_ref().map(|_| ()).ok_or_else(|| Error::new(code::UNAVAILABLE, "notification server is off"))
}

fn notify_list(app: &mut App, p: Json, _dry: bool) -> Result<Outcome, Error> {
    let p: NotifyListParams = params(p)?;
    let list: Vec<Json> = app
        .core
        .items
        .sorted()
        .into_iter()
        .filter_map(|i| i.notif.as_ref().map(|n| (i, n)))
        .filter(|(_, n)| p.app.as_deref().is_none_or(|g| crate::notify::glob(g, &n.app)))
        .take(p.limit.unwrap_or(20))
        .map(|(i, n)| {
            json!({
                "id": i.id, "app": n.app, "summary": i.title, "body": i.body, "urgency": n.level,
                "age": items::age(i.created), "read": i.read, "actions": n.actions,
                "default_action": n.default_action, "value": n.value, "reply": n.reply.is_some(),
            })
        })
        .collect();
    Ok(Outcome { effect: format!("{} notification(s)", list.len()), inverse: None, key: None, state: json!(list) })
}

fn notify_dismiss(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: NotifyDismissParams = params(p)?;
    let ids: Vec<String> = match (&p.id, &p.app, p.all) {
        (Some(id), None, false) => vec![notif_id(app, id)?],
        (None, Some(g), false) => app
            .core
            .items
            .all()
            .iter()
            .filter(|i| i.notif.as_ref().is_some_and(|n| crate::notify::glob(g, &n.app)))
            .map(|i| i.id.clone())
            .collect(),
        (None, None, true) => app.core.items.all().iter().filter(|i| i.notif.is_some()).map(|i| i.id.clone()).collect(),
        _ => return Err(Error::new(code::INVALID_PARAMS, "give exactly one of id, app, all")),
    };
    if !dry && !ids.is_empty() {
        for id in &ids {
            app.core.items.remove(id);
        }
        status::items_changed(app);
    }
    let n = ids.len();
    Ok(Outcome { effect: format!("{n} notification(s) dismissed"), inverse: None, key: None, state: json!({ "removed": n }) })
}

fn notify_invoke(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: NotifyInvokeParams = params(p)?;
    let id = notif_id(app, &p.id)?;
    let key = p.action.unwrap_or_else(|| "default".into());
    let it = app.core.items.get(&id).expect("checked");
    let n = it.notif.as_ref().expect("checked");
    let label = match key.as_str() {
        "default" => "open".to_string(),
        k => n.actions.iter().find(|a| a.key == k).map(|a| a.label.clone()).ok_or_else(|| {
            Error::new(code::INVALID_PARAMS, format!("{id} has no action {k:?} (actions: {:?})", n.actions.iter().map(|a| &a.key).collect::<Vec<_>>()))
        })?,
    };
    let effect = format!("{label:?} on {} notification {:?}", n.app, it.title);
    if !dry {
        crate::notify::invoke(app, &id, &key).map_err(failed)?;
    }
    Ok(Outcome { effect, inverse: None, key: None, state: json!({ "id": id, "action": key }) })
}

fn notify_reply(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: NotifyReplyParams = params(p)?;
    let id = notif_id(app, &p.id)?;
    let it = app.core.items.get(&id).expect("checked");
    let n = it.notif.as_ref().expect("checked");
    if n.reply.is_none() {
        return Err(Error::new(code::INVALID_PARAMS, format!("{id} takes no reply")));
    }
    if p.text.trim().is_empty() {
        return Err(Error::new(code::INVALID_PARAMS, "text must not be empty"));
    }
    let effect = format!("reply {:?} to {} notification {:?}", p.text, n.app, it.title);
    if !dry {
        crate::notify::reply(app, &id, &p.text).map_err(failed)?;
    }
    Ok(Outcome { effect, inverse: None, key: None, state: json!({ "id": id }) })
}

fn notify_summarize(app: &mut App, _p: Json, dry: bool) -> Result<Outcome, Error> {
    if !dry {
        crate::notify::digest::summarize(app).map_err(failed)?;
    }
    let ai = app.core.config.ai.active().is_some();
    let effect = if ai { "summary row added; the AI summary follows in a few seconds" } else { "summary row added (no AI provider: counts only)" };
    Ok(Outcome { effect: effect.into(), inverse: None, key: None, state: json!({ "id": crate::notify::digest::ID }) })
}

fn notify_dnd(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: NotifyDndParams = params(p)?;
    let on = p.on.unwrap_or(!app.core.config.notify.dnd);
    let mut o = config_change(app, "notify.dnd", Some(&json!(on)), None, dry)?;
    o.effect = format!("do not disturb {}", if on { "on" } else { "off" });
    Ok(o)
}

fn notify_mute(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: NotifyMuteParams = params(p)?;
    if p.app.trim().is_empty() {
        return Err(Error::new(code::INVALID_PARAMS, "app must not be empty"));
    }
    let mute = p.mute.unwrap_or(true);
    let path = app.core.config_path.clone().unwrap_or_else(config::path);
    let text = config::read(&path).map_err(failed)?;
    let new_text = config::set_mute_rule(&text, &p.app, mute).map_err(|e| Error::new(code::INVALID_PARAMS, e))?;
    let cfg = config::Config::parse(&new_text).map_err(|e| Error::new(code::INVALID_PARAMS, e))?;
    let changed = new_text != text;
    if !dry && changed {
        config::write(&path, &new_text).map_err(failed)?;
        daemon::apply_config(app, cfg, new_text);
    }
    Ok(Outcome {
        effect: format!("{} {}{}", if mute { "mute" } else { "unmute" }, p.app, if changed { "" } else { " (already)" }),
        inverse: changed.then(|| call("notify.mute", json!({ "app": p.app, "mute": !mute }))),
        key: Some(format!("notify.mute:{}", p.app)),
        state: json!({ "app": p.app, "mute": mute }),
    })
}

fn notify_send(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: NotifySendParams = params(p)?;
    notify_on(app)?;
    if p.summary.trim().is_empty() {
        return Err(Error::new(code::INVALID_PARAMS, "summary must not be empty"));
    }
    let level = match p.urgency.as_deref() {
        None | Some("normal") => crate::notify::Level::Normal,
        Some("low") => crate::notify::Level::Low,
        Some("critical") => crate::notify::Level::Critical,
        Some(u) => return Err(Error::new(code::INVALID_PARAMS, format!("urgency {u:?}: expected low, normal or critical"))),
    };
    let mut effect = format!("notification {:?}", p.summary);
    let app_name = p.app.clone().unwrap_or_else(|| "luneo".into());
    let summary = p.summary.clone();
    let nid = if dry {
        0
    } else {
        let req = crate::notify::Request {
            app: app_name.clone(),
            summary: p.summary,
            body: crate::notify::markup::escape(&p.body),
            level,
            timeout: p.timeout_ms.map_or(-1, |t| t.min(i32::MAX as u32) as i32),
            ..Default::default()
        };
        crate::notify::notify(app, req)
    };
    if !dry {
        effect += &match crate::ui::toast_on(app, &crate::notify::item_id(nid)) {
            Some(o) if o.is_empty() => ", shown as a toast".to_string(),
            Some(o) => format!(", shown as a toast on {o}"),
            None => format!(", no toast: {}", crate::notify::quiet_reason(app, &app_name, &summary, level)),
        };
    }
    Ok(Outcome { effect, inverse: None, key: None, state: json!({ "id": crate::notify::item_id(nid) }) })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every action is classified for a guest: listed in GUEST_SAFE, or here as refused (it
    /// reaches the real system). A new action fails this test until its author decides.
    const GUEST_REFUSED: &[&str] = &[
        "music.play",
        "music.search",
        "music.stop",
        "dictate.start", // the real microphone (LUNEO_GUEST_ALLOW=dictate. with LUNEO_DICTATE_FILE)
        "dictate.stop",
        "dictate.cancel",
        "dictate.last",
        "dictate.undo",
        "whatsapp.status",
        "whatsapp.open",
        "agents.claude_limits",
        "agents.permission_hook",
        "session.answer",
        "session.reply",
        "session.interrupt",
        "lane.start", // a fake Claude Code with LUNEO_LANE_CLAUDE
        "lane.pause",
        "lane.close",
        "lane.resume",
        "lane.answer",
        "network.reset_adapter",
        "network.wifi",
        "network.tailscale",
        "network.connect",
        "network.disconnect",
        "network.autoconnect",
        "network.forget",
        "network.scan",
        "drive.eject",
        "audio.volume",
        "audio.mute",
        "audio.input",
        "audio.move",
        "audio.output",
        "display.brightness",
        "display.kbd_backlight",
        "apps.default", // the user's ~/.config/mimeapps.list
        "lock",
        "idle.stay_awake",
        "media.control",
        "system.suspend",
        "system.hibernate",
        "system.logout",
        "system.restart_wm",
        "system.reboot",
        "system.shutdown",
        "bluetooth.power",
        "bluetooth.connect",
        "bluetooth.disconnect",
        "bluetooth.trust",
        "bluetooth.pair",
        "bluetooth.forget",
        "bluetooth.discover",
    ];

    #[test]
    fn every_action_is_classified_for_a_guest() {
        let mut seen = std::collections::HashSet::new();
        for n in GUEST_SAFE.iter().chain(GUEST_REFUSED) {
            assert!(seen.insert(*n), "{n} listed twice");
            assert!(find(n).is_some(), "{n} is no action");
        }
        for d in ACTIONS {
            assert!(seen.contains(d.name), "{}: add it to GUEST_SAFE (acts on the guest only) or GUEST_REFUSED (reaches the real system)", d.name);
        }
    }

    #[test]
    fn real_system_areas_are_never_guest_safe() {
        const AREAS: [&str; 12] =
            ["audio.", "bluetooth.", "network.", "drive.", "media.", "music.", "system.", "session.", "agents.", "dictate.", "whatsapp.", "idle."];
        const NAMES: [&str; 4] = ["lock", "display.brightness", "display.kbd_backlight", "apps.default"];
        for n in GUEST_SAFE {
            assert!(!AREAS.iter().any(|a| n.starts_with(a)) && !NAMES.contains(n), "{n} reaches the real system");
        }
    }

    #[test]
    fn window_set_leaves_fullscreen_only_for_a_change() {
        assert!(!leaves_fullscreen("fullscreen", None, false, false), "floating: true on a floating fullscreen window");
        assert!(!leaves_fullscreen("maximized", Some("maximized"), false, false));
        assert!(leaves_fullscreen("maximized", None, false, true), "floating toggled");
        assert!(leaves_fullscreen("fullscreen", None, true, false), "a geometry");
        assert!(leaves_fullscreen("fullscreen", Some("maximized"), false, false));
        assert!(!leaves_fullscreen("off", None, true, true));
    }

    #[test]
    fn item_add_effect_names_the_button() {
        let d = |t: Json| serde_json::from_value::<items::Target>(t).unwrap().describe();
        assert_eq!(d(json!({ "command": "echo hi" })).unwrap(), "runs the command `echo hi`");
        assert_eq!(d(json!({ "open": "/tmp/x" })).unwrap(), "opens \"/tmp/x\"");
        assert_eq!(d(json!({ "run": ["audio.volume", { "value": 10 }] })).unwrap(), "runs audio.volume {\"value\":10}");
        assert_eq!(d(json!({ "workspace": 2 })), None);
        let then = items::Target::Command("x".into());
        let fold = items::Target::Expand { details: String::new(), label: String::new(), then: Box::new(then) };
        assert_eq!(fold.describe().unwrap(), "folds out, then runs the command `x`");
    }

    #[test]
    fn keyboard_layout_writes_reviewed_keys() {
        let keys: Vec<String> = KB_FIELDS.iter().map(|f| format!("kb_{f}")).collect();
        assert_eq!(keys, config::KEYBOARD_LAYOUT_KEYS);
    }

    #[test]
    fn restore_slots_are_undo_only() {
        // Tools never see them.
        for s in [schema::<ConfigSetParams>(), schema::<KeyboardLayoutParams>()] {
            let t = s.to_string();
            assert!(!t.contains("slot"), "{t}");
        }
        // Honoured only inside undo, also after a panic in it.
        assert!(!undoing());
        assert!(as_undo(undoing));
        assert!(std::panic::catch_unwind(|| as_undo(|| panic!("x"))).is_err());
        assert!(!undoing());
    }

    #[test]
    fn quoted_strings_are_unwrapped() {
        assert_eq!(unquote(json!("\"ember\"")), json!("ember"));
        assert_eq!(unquote(json!("'glass'")), json!("glass"));
        assert_eq!(unquote(json!("ember")), json!("ember"));
        assert_eq!(unquote(json!("\"")), json!("\""));
        assert_eq!(unquote(json!(42)), json!(42));
    }

    #[test]
    fn steps_snap_to_grid() {
        assert_eq!(level(37, None, None, Some(1), 5).unwrap(), 40);
        assert_eq!(level(37, None, None, Some(-1), 5).unwrap(), 35);
        assert_eq!(level(40, None, None, Some(-1), 5).unwrap(), 35);
        assert_eq!(level(98, None, None, Some(1), 5).unwrap(), 100);
        assert_eq!(level(50, None, Some(-80), None, 5).unwrap(), 0);
        assert!(level(50, Some(1), Some(1), None, 5).is_err());
    }

    #[test]
    fn schemas_generate() {
        for a in list() {
            assert!(a.params.is_object(), "{}", a.name);
        }
    }
}

fn lock_screen(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let _: Empty = params(p)?;
    if !dry {
        crate::lock::lock(app).map_err(failed)?;
    }
    Ok(Outcome { effect: "screen locked".into(), inverse: None, key: None, state: Json::Null })
}

fn media_control(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: MediaParams = params(p)?;
    let cmd = crate::media::Cmd::parse(&p.cmd).ok_or_else(|| Error::new(code::INVALID_PARAMS, "cmd: play-pause, next or previous"))?;
    if dry {
        return Ok(Outcome { effect: format!("media {}", p.cmd), inverse: None, key: None, state: Json::Null });
    }
    let player = crate::media::command(app, cmd, p.osd.unwrap_or(true)).map_err(|e| Error::new(code::UNAVAILABLE, e))?;
    Ok(Outcome { effect: format!("media {} ({player})", p.cmd), inverse: None, key: None, state: json!({ "player": player }) })
}

fn clipboard_clear(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let _: Empty = params(p)?;
    let n = app.clip.entries().len();
    if !dry {
        app.clip.clear();
    }
    Ok(Outcome { effect: format!("delete {n} clipboard entries"), inverse: None, key: None, state: Json::Null })
}

fn stay_awake(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: NotifyDndParams = params(p)?;
    let old = app.core.idle.stay_awake;
    let on = p.on.unwrap_or(!old);
    if !dry {
        crate::idle::set_stay_awake(app, on);
    }
    Ok(Outcome {
        effect: format!("stay awake {}", if on { "on" } else { "off" }),
        inverse: (on != old).then(|| call("idle.stay_awake", json!({ "on": old }))),
        key: None,
        state: json!({ "stay_awake": on }),
    })
}

fn power(app: &mut App, p: Json, dry: bool, what: &str, method: &str) -> Result<Outcome, Error> {
    let _: Empty = params(p)?;
    if !dry {
        crate::lock::power(app, method).map_err(failed)?;
    }
    Ok(Outcome { effect: what.into(), inverse: None, key: None, state: Json::Null })
}

fn sys_suspend(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    power(app, p, dry, "suspend", "Suspend")
}

fn sys_hibernate(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    if crate::lock::can(app, "CanHibernate").is_some_and(|c| c == "na" || c == "no") {
        return Err(Error::new(code::UNAVAILABLE, "hibernation is not set up (no resume device or swap)"));
    }
    power(app, p, dry, "hibernate", "Hibernate")
}

fn sys_reboot(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    power(app, p, dry, "reboot", "Reboot")
}

fn sys_shutdown(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    power(app, p, dry, "shut down", "PowerOff")
}

fn sys_logout(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let _: Empty = params(p)?;
    if !dry {
        if spawn::uwsm() {
            spawn::spawn(app, &["uwsm".into(), "stop".into()], None).map_err(failed)?;
        } else {
            crate::lock::terminate_session(app).map_err(failed)?;
        }
    }
    Ok(Outcome { effect: "log out".into(), inverse: None, key: None, state: Json::Null })
}

/// Ends the luneo session and starts it again in the same login session: luneo-session (contrib/
/// session) sees its marker when luneo-wm ends and starts luneo-wm again, no greeter in between.
fn sys_restart_wm(_app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let _: Empty = params(p)?;
    let active = crate::spawn::command("systemctl")
        .args(["--user", "-q", "is-active", "luneo-wm.service"])
        .status()
        .is_ok_and(|s| s.success());
    if !active {
        return Err(Error::new(code::UNAVAILABLE, "luneo-wm doesn't run as luneo-wm.service (started by luneo-session)"));
    }
    if !dry {
        let dir = std::env::var_os("XDG_RUNTIME_DIR").ok_or_else(|| failed("no XDG_RUNTIME_DIR"))?;
        std::fs::write(std::path::Path::new(&dir).join("luneo-session-restart"), b"").map_err(|e| failed(e.to_string()))?;
        crate::spawn::command("systemctl")
            .args(["--user", "--no-block", "stop", "luneo-wm.service"])
            .status()
            .map_err(|e| failed(e.to_string()))?;
    }
    Ok(Outcome { effect: "restart luneo-wm (closes every app)".into(), inverse: None, key: None, state: Json::Null })
}

fn nightlight(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: NotifyDndParams = params(p)?;
    let on = p.on.unwrap_or(!app.core.config.display.nightlight);
    if on && !crate::system::nightlight_available(app) {
        return Err(Error::new(code::UNAVAILABLE, "nightlight needs luneo-wm's CTM control (another program may hold it)"));
    }
    let mut o = config_change(app, "display.nightlight", Some(&json!(on)), None, dry)?;
    o.effect = format!("nightlight {}", if on { "on" } else { "off" });
    Ok(o)
}

fn bt_outcome(effect: String, inverse: Option<Call>, key: String, state: Json) -> Outcome {
    Outcome { effect, inverse, key: Some(key), state }
}

fn bt_power(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: NotifyDndParams = params(p)?;
    let was = crate::bluetooth::powered(app).ok_or_else(|| Error::new(code::UNAVAILABLE, "no Bluetooth adapter"))?;
    let on = p.on.unwrap_or(!was);
    if !dry && on != was {
        crate::bluetooth::power(app, on).map_err(failed)?;
    }
    let inverse = (on != was).then(|| call("bluetooth.power", json!({ "on": was })));
    Ok(bt_outcome(format!("Bluetooth {}", if on { "on" } else { "off" }), inverse, "bluetooth.power".into(), json!({ "on": on })))
}

fn bt_dev(app: &App, q: &str) -> Result<crate::bluetooth::Device, Error> {
    crate::bluetooth::find(app, q).map_err(|e| Error::new(code::INVALID_PARAMS, e))
}

fn bt_connect(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: BtDeviceParams = params(p)?;
    let d = bt_dev(app, &p.device)?;
    if !d.paired {
        return Err(Error::new(code::INVALID_PARAMS, format!("{} is not paired: use bluetooth.pair", d.name)));
    }
    if !dry && !d.connected {
        crate::bluetooth::connect(app, &d).map_err(failed)?;
    }
    let inverse = (!d.connected).then(|| call("bluetooth.disconnect", json!({ "device": d.address })));
    let effect = if d.connected { format!("{} is already connected", d.name) } else { format!("connecting {}", d.name) };
    Ok(bt_outcome(effect, inverse, format!("bluetooth.link:{}", d.address), json!({ "device": d.address })))
}

fn bt_disconnect(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: BtDeviceParams = params(p)?;
    let d = bt_dev(app, &p.device)?;
    if !dry && d.connected {
        crate::bluetooth::disconnect(app, &d).map_err(failed)?;
    }
    let inverse = d.connected.then(|| call("bluetooth.connect", json!({ "device": d.address })));
    let effect = if d.connected { format!("disconnecting {}", d.name) } else { format!("{} is not connected", d.name) };
    Ok(bt_outcome(effect, inverse, format!("bluetooth.link:{}", d.address), json!({ "device": d.address })))
}

fn bt_trust(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: BtTrustParams = params(p)?;
    let d = bt_dev(app, &p.device)?;
    let on = p.on.unwrap_or(!d.trusted);
    if !dry && on != d.trusted {
        crate::bluetooth::trust(app, &d, on).map_err(failed)?;
    }
    let inverse = (on != d.trusted).then(|| call("bluetooth.trust", json!({ "device": d.address, "on": d.trusted })));
    Ok(bt_outcome(format!("{} {}trusted", d.name, if on { "" } else { "not " }), inverse, format!("bluetooth.trust:{}", d.address), json!({ "on": on })))
}

fn bt_pair(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: BtDeviceParams = params(p)?;
    let d = bt_dev(app, &p.device)?;
    if d.paired {
        return Err(Error::new(code::INVALID_PARAMS, format!("{} is already paired", d.name)));
    }
    if !dry {
        crate::bluetooth::pair(app, &d).map_err(failed)?;
    }
    Ok(bt_outcome(format!("pair with {} ({})", d.name, d.address), None, "bluetooth.pair".into(), json!({ "device": d.address })))
}

fn bt_forget(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: BtDeviceParams = params(p)?;
    let d = bt_dev(app, &p.device)?;
    if !dry {
        crate::bluetooth::forget(app, &d).map_err(failed)?;
    }
    Ok(bt_outcome(format!("forget {} ({})", d.name, d.address), None, "bluetooth.forget".into(), json!({ "device": d.address })))
}

fn bt_discover(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: NotifyDndParams = params(p)?;
    if crate::bluetooth::powered(app) != Some(true) {
        return Err(Error::new(code::UNAVAILABLE, "Bluetooth is off (bluetooth.power on: true)"));
    }
    let on = p.on.unwrap_or(true);
    if !dry {
        // From the panel's search row tied to the open mode; from outside (AI, MCP) only by time.
        let tied = app.ui.pal.open.as_ref().is_some_and(|p| p.mode == crate::palette::Mode::Bluetooth);
        crate::bluetooth::discover(app, on, tied);
    }
    let effect = if on { format!("searching for {} s", crate::bluetooth::DISCOVER_FOR.as_secs()) } else { "search stopped".into() };
    Ok(bt_outcome(effect, None, "bluetooth.discover".into(), json!({ "on": on })))
}

fn net_target(app: &mut App, q: &str) -> Result<crate::network::Target, Error> {
    crate::network::refresh(app).map_err(|e| Error::new(code::UNAVAILABLE, format!("NetworkManager: {e}")))?;
    crate::network::find(app, q).map_err(|e| Error::new(code::INVALID_PARAMS, e))
}

fn net_saved(app: &mut App, q: &str) -> Result<crate::network::Saved, Error> {
    match net_target(app, q)? {
        crate::network::Target::Saved(s) => Ok(s),
        crate::network::Target::New(w) => Err(Error::new(code::INVALID_PARAMS, format!("{} is not a saved connection", w.ssid))),
    }
}

fn net_outcome(effect: String, inverse: Option<Call>, key: String, state: Json) -> Outcome {
    Outcome { effect, inverse, key: Some(key), state }
}

fn net_wifi(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: NotifyDndParams = params(p)?;
    crate::network::refresh(app).map_err(|e| Error::new(code::UNAVAILABLE, format!("NetworkManager: {e}")))?;
    let r = app.core.network.as_ref().map(|n| n.radio.clone()).unwrap_or_default();
    if r.iface.is_none() {
        return Err(Error::new(code::UNAVAILABLE, "no Wi-Fi device"));
    }
    let was = r.enabled;
    let on = p.on.unwrap_or(!was);
    if !dry && on != was {
        crate::network::set_wifi(app, on).map_err(failed)?;
    }
    let mut effect = format!("Wi-Fi {}", if on { "on" } else { "off" });
    if on && !r.hw_enabled {
        effect.push_str(" (the hardware switch keeps it off)");
    }
    Ok(net_outcome(effect, (on != was).then(|| call("network.wifi", json!({ "on": was }))), "network.wifi".into(), json!({ "on": on })))
}

fn net_tailscale(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: NotifyDndParams = params(p)?;
    if !crate::tailscale::present() {
        return Err(Error::new(code::UNAVAILABLE, "Tailscale isn't installed"));
    }
    let was = app.core.tailscale.info.as_ref().is_some_and(|i| i.running());
    let on = p.on.unwrap_or(!was);
    let effect = if dry {
        format!("Tailscale {}", if on { "on" } else { "off" })
    } else if on == was {
        format!("Tailscale is already {}", if on { "on" } else { "off" })
    } else {
        crate::tailscale::set(app, on).map_err(failed)?
    };
    let inverse = (on != was).then(|| call("network.tailscale", json!({ "on": was })));
    Ok(net_outcome(effect, inverse, "network.tailscale".into(), json!({ "on": on })))
}

fn net_connect(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: NetParams = params(p)?;
    match net_target(app, &p.network)? {
        crate::network::Target::Saved(s) => {
            let state = app.core.network.as_ref().and_then(|n| n.active_of(&s.uuid)).map(|a| a.state);
            let up = state == Some(2);
            // Still coming up (e.g. no DHCP answer): activating again starts over.
            if !dry && !up {
                crate::network::activate(app, &s).map_err(failed)?;
            }
            let effect = match state {
                Some(2) => format!("{} is already connected", s.id),
                Some(_) => format!("trying {} again", s.id),
                None => format!("connecting {}", s.id),
            };
            let inverse = state.is_none().then(|| call("network.disconnect", json!({ "network": s.uuid })));
            Ok(net_outcome(effect, inverse, format!("network.link:{}", s.uuid), json!({ "network": s.id })))
        }
        crate::network::Target::New(w) => {
            if w.secured() {
                return Err(Error::new(
                    code::INVALID_PARAMS,
                    format!("{} needs a password: the user joins it in the panel (panel:show mode network)", w.ssid),
                ));
            }
            if !dry {
                crate::network::connect_new(app, &w, None).map_err(failed)?;
            }
            Ok(net_outcome(format!("joining {} (open network)", w.ssid), None, format!("network.join:{}", w.ssid), json!({ "network": w.ssid })))
        }
    }
}

fn net_disconnect(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: NetParams = params(p)?;
    let s = net_saved(app, &p.network)?;
    let up = app.core.network.as_ref().is_some_and(|n| n.active_of(&s.uuid).is_some());
    if !dry && up {
        crate::network::deactivate(app, &s.uuid).map_err(failed)?;
    }
    let effect = if up { format!("disconnecting {}", s.id) } else { format!("{} is not connected", s.id) };
    let inverse = up.then(|| call("network.connect", json!({ "network": s.uuid })));
    Ok(net_outcome(effect, inverse, format!("network.link:{}", s.uuid), json!({ "network": s.id })))
}

fn net_autoconnect(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: NetAutoParams = params(p)?;
    let s = net_saved(app, &p.network)?;
    let on = p.on.unwrap_or(!s.autoconnect);
    if !dry && on != s.autoconnect {
        crate::network::set_autoconnect(app, &s, on).map_err(failed)?;
    }
    let inverse = (on != s.autoconnect).then(|| call("network.autoconnect", json!({ "network": s.uuid, "on": s.autoconnect })));
    Ok(net_outcome(
        format!("{} {}", s.id, if on { "connects by itself" } else { "connects only when asked" }),
        inverse,
        format!("network.auto:{}", s.uuid),
        json!({ "on": on }),
    ))
}

fn net_forget(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: NetParams = params(p)?;
    let s = net_saved(app, &p.network)?;
    if !dry {
        crate::network::forget(app, &s).map_err(failed)?;
    }
    Ok(net_outcome(format!("forget {} ({})", s.id, s.kind), None, "network.forget".into(), json!({ "network": s.id })))
}

fn net_scan(app: &mut App, _p: Json, dry: bool) -> Result<Outcome, Error> {
    crate::network::refresh(app).map_err(|e| Error::new(code::UNAVAILABLE, format!("NetworkManager: {e}")))?;
    if !dry {
        crate::network::scan(app);
    }
    Ok(net_outcome("scanning for Wi-Fi networks".into(), None, "network.scan".into(), json!({})))
}

fn display_scale(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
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

fn display_mirror(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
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

fn printer_list(app: &mut App, p: Json, _dry: bool) -> Result<Outcome, Error> {
    let _: Empty = params(p)?;
    crate::printers::refresh(app);
    let st = crate::printers::state(app);
    Ok(Outcome { effect: format!("{} printers", app.core.printers.printers.len()), inverse: None, key: None, state: st })
}

fn printer_known(app: &App, name: &str) -> Result<crate::printers::Printer, Error> {
    app.core.printers.printers.iter().find(|p| p.name == name).cloned().ok_or_else(|| {
        let names = crate::printers::names(app);
        Error::new(code::INVALID_PARAMS, format!("no printer {name:?} (known: {}; printer.list reads again)", names.join(", ")))
    })
}

fn printer_options(app: &mut App, p: Json, _dry: bool) -> Result<Outcome, Error> {
    let p: PrinterParams = params(p)?;
    printer_known(app, &p.name)?;
    let s = &app.core.printers;
    let have = s.opts.as_ref().filter(|(n, _)| *n == p.name).map(|(_, o)| o.clone());
    if have.is_none() {
        crate::printers::read_opts(app, &p.name);
    }
    let reading = app.core.printers.opts_reading.clone();
    Ok(Outcome {
        effect: format!("options of {}", p.name),
        inverse: None,
        key: None,
        state: json!({
            "printer": p.name,
            "reading": reading,
            "options": have.map(|o| o.iter().map(|o| json!({ "key": o.key, "current": o.current, "choices": o.choices })).collect::<Vec<_>>()),
        }),
    })
}

fn printer_set(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    use crate::printers::Change;
    let p: PrinterSetParams = params(p)?;
    let pr = printer_known(app, &p.name)?;
    let n = p.name.clone();
    let (change, inverse) = match (p.default, p.added, p.option, p.value) {
        (Some(true), None, None, None) => {
            let old = app.core.printers.printers.iter().find(|x| x.default).map(|x| x.name.clone()).filter(|o| *o != n);
            (Change::Default(n), old.map(|o| call("printer.set", json!({ "name": o, "default": true }))))
        }
        (None, Some(true), None, None) => (Change::Add(n.clone()), Some(call("printer.set", json!({ "name": n, "added": false })))),
        (None, Some(false), None, None) => (Change::Remove(n.clone()), pr.added.then(|| call("printer.set", json!({ "name": n, "added": true })))),
        (None, None, Some(k), Some(v)) => {
            let opts = app.core.printers.opts.as_ref().filter(|(on, _)| *on == n).map(|(_, o)| o.clone());
            let old = match &opts {
                Some(o) => {
                    let o = o.iter().find(|o| o.key == k).ok_or_else(|| Error::new(code::INVALID_PARAMS, format!("{n} has no option {k}")))?;
                    if !o.choices.contains(&v) {
                        return Err(Error::new(code::INVALID_PARAMS, format!("{k} takes {}", o.choices.join(", "))));
                    }
                    Some(o.current.clone())
                }
                None => None,
            };
            let inv = old.map(|o| call("printer.set", json!({ "name": n, "option": k, "value": o })));
            (Change::Option(n, k, v), inv)
        }
        _ => return Err(Error::new(code::INVALID_PARAMS, "give exactly one of: default: true, added: true|false, option + value")),
    };
    let what = change.describe();
    // Each kind of change is its own journal entry; stepping through one option coalesces.
    let key = match &change {
        Change::Default(_) => "printer.default".to_string(),
        Change::Option(n, k, _) => format!("printer.option:{n}:{k}"),
        Change::Add(n) | Change::Remove(n) => format!("printer.added:{n}"),
        _ => "printer.set".into(),
    };
    if !dry {
        crate::printers::change(app, change).map_err(failed)?;
    }
    Ok(Outcome { effect: format!("{what} (running; printer.list shows the outcome)"), inverse, key: Some(key), state: json!({ "printer": p.name }) })
}

fn printer_test_page(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: PrinterParams = params(p)?;
    printer_known(app, &p.name)?;
    let c = crate::printers::Change::TestPage(p.name.clone());
    let what = c.describe();
    if !dry {
        crate::printers::change(app, c).map_err(failed)?;
    }
    Ok(Outcome { effect: what, inverse: None, key: None, state: json!({ "printer": p.name }) })
}

fn printer_cancel(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: PrinterJobParams = params(p)?;
    let c = crate::printers::Change::Cancel(p.job.clone());
    let what = c.describe();
    if !dry {
        crate::printers::change(app, c).map_err(failed)?;
    }
    Ok(Outcome { effect: what, inverse: None, key: None, state: json!({ "job": p.job }) })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct NetTestParams {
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

fn display_network_test(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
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

fn display_mirror_toggle(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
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

fn audio_output(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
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

fn audio_input(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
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

fn audio_move(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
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
