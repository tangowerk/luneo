//! Agent input (M8f): mouse and keyboard for agents with a grant, over MCP.
//!
//! - Pointer: one wlr virtual pointer per output (`create_virtual_pointer_with_output`, absolute
//!   motion in the output's physical pixels, no scale maths in the compositor).
//! - Keyboard to the focused window: a virtual keyboard with a keymap made for each call (one
//!   key per needed keysym, like wtype), so any character can be typed.
//! - Keys and text to a given window without focus change: the same virtual keyboard, routed
//!   into that window by luneo-wm for the keys (luneo_wm_v1 v23 route_virtual_keyboard_window).
//! - Coordinates: image pixels of a screenshot (default: the newest one), window-relative or
//!   global logical; see [`super::agent::Map`].
//! - Human priority: an input idle notification (ext-idle-notify v2, [`IDLE_MS`]) runs while a
//!   grant exists. Hyprland counts our own virtual input too, but its `resumed` arrives within
//!   ~1 ms of an injection: a `resumed` without own input just before it is the user's. Agent
//!   input is then refused until [`HUMAN_PAUSE`] after the user's last input.
//! - No-go zones: lock screen, polkit dialog, luneo's own confirmations, the capture overlay.
//! - Pill (agent name, click stops) while a grant exists; a short ring marks agent clicks.
//! - Kill switch: `agent.stop` (Super+Ctrl+Esc) revokes every grant for good (per connection).

use std::collections::HashMap;
use std::fs::File;
use std::io::Write;
use std::os::fd::{AsFd, FromRawFd, OwnedFd};
use std::time::{Duration, Instant};

use calloop::RegistrationToken;
use calloop::timer::{TimeoutAction, Timer};
use luneo_render::Font;
use serde::Deserialize;
use serde_json::{Value as Json, json};
use smithay_client_toolkit::dispatch2::Dispatch2;
use smithay_client_toolkit::shell::wlr_layer::{Anchor, KeyboardInteractivity, Layer};
use wayland_client::protocol::wl_pointer;
use wayland_client::{Connection, Proxy, QueueHandle};
use wayland_protocols::ext::idle_notify::v1::client::ext_idle_notification_v1::{self, ExtIdleNotificationV1};
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::{
    zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1, zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1,
};
use wayland_protocols_wlr::virtual_pointer::v1::client::{
    zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1, zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1,
};
use xkbcommon::xkb;

use super::agent::{self, Reply, Src};
use crate::app::{App, GlobalData, Input, Role, Spec};
use crate::panel::Hits;

pub(crate) mod vout;
pub use vout::forget as forget_test_output;

/// Input idle timeout for telling the user's input from ours.
const IDLE_MS: u32 = 200;
/// A `resumed` this soon after our own input is ours.
const OWN_ECHO: Duration = Duration::from_millis(120);
/// Agent input waits this long after the user's last input.
const HUMAN_PAUSE: Duration = Duration::from_secs(3);
/// A luneo confirmation ignores Enter / clicks this soon after agent input.
const CONFIRM_GUARD: Duration = Duration::from_secs(1);
/// Wait before the screenshot that follows an action (`screenshot: true`).
const SETTLE_SHOT: Duration = Duration::from_millis(400);
/// Click ring: logical radius, duration, frame step.
const RING_R: u32 = 22;
const RING_TIME: Duration = Duration::from_millis(420);
const RING_STEP: Duration = Duration::from_millis(35);
/// Element frame (AT-SPI actions): how long it shows.
const FRAME_TIME: Duration = Duration::from_millis(900);
/// The compositor needs this to take an unmapped surface off screen (no-anim layer rule).
const UNMAP_SETTLE: Duration = Duration::from_millis(90);
/// Drag: motion steps and their interval (apps start a drag only after real time passes).
const DRAG_STEPS: u32 = 12;
const DRAG_STEP: Duration = Duration::from_millis(16);
/// Visible pointer (setting `show_pointer`): glide step, the agent's name beside the pointer
/// stays this long after its last pointer action, a window gets framed again for typing after.
const GLIDE_STEP: Duration = Duration::from_millis(16);
const TAG_HOLD: Duration = Duration::from_millis(1600);
const KEY_FRAME_AGAIN: Duration = Duration::from_secs(3);
/// Longest `wait`.
const MAX_WAIT: f64 = 30.0;
/// Longest text per call.
const MAX_TEXT: usize = 4000;
/// Held keys and buttons are released after this long without an input call.
const HOLD_IDLE: Duration = Duration::from_secs(30);
/// Longest `hold_ms`.
const MAX_HOLD_MS: f64 = 30_000.0;

/// evdev codes.
const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;
const BTN_MIDDLE: u32 = 0x112;

pub const CLICK: &str = "mouse_click";
pub const MOVE: &str = "mouse_move";
pub const DRAG: &str = "mouse_drag";
pub const SCROLL: &str = "mouse_scroll";
/// Most wheel clicks one scroll call sends per axis.
const MAX_CLICKS: u32 = 100;
pub const KEY: &str = "key_press";
pub const TYPE: &str = "type_text";
pub const WAIT: &str = "wait";
pub const KEY_DOWN: &str = "key_down";
pub const KEY_UP: &str = "key_up";
pub const MOUSE_DOWN: &str = "mouse_down";
pub const MOUSE_UP: &str = "mouse_up";

pub fn is_tool(name: &str) -> bool {
    matches!(name, CLICK | MOVE | DRAG | SCROLL | KEY | TYPE | WAIT | KEY_DOWN | KEY_UP | MOUSE_DOWN | MOUSE_UP)
}

struct Ring {
    start: Instant,
    timer: Option<RegistrationToken>,
    /// A frame around an element (AT-SPI action) instead of the click ring.
    frame: bool,
}

type DragDone = Box<dyn FnOnce(&mut App, Result<String, String>)>;

struct Drag {
    /// Modifiers held for the drag (released at its end).
    mods: Vec<usize>,
    out: String,
    /// A drag on a luneo-wm test monitor: every step and the release use only its pointer.
    pinned: bool,
    from: (f64, f64),
    to: (f64, f64),
    button: u32,
    step: u32,
    timer: Option<RegistrationToken>,
    done: Option<DragDone>,
}

/// The user's keymap: keysym → (keycode, level), for `send_shortcut`.
struct UserKeymap {
    id: String,
    syms: HashMap<u32, (u32, u32)>,
}

#[derive(Default)]
pub struct Control {
    ptr_mgr: Option<ZwlrVirtualPointerManagerV1>,
    kb_mgr: Option<ZwpVirtualKeyboardManagerV1>,
    ptrs: HashMap<String, ZwlrVirtualPointerV1>,
    kb: Option<ZwpVirtualKeyboardV1>,
    /// luneo-wm test monitors' own virtual keyboards, routed to their seats (vout).
    test_kbs: HashMap<String, vout::TestKb>,
    /// Tool calls waiting for a test keyboard's route to be confirmed (vout::ensure_kb).
    kb_wait: Vec<(String, vout::KbDone)>,
    /// While set, the keyboard functions type into this test monitor's keyboard (vout::with_kb).
    kb_to: Option<String>,
    /// Keymap text last sent to the virtual keyboard.
    kb_map: String,
    idle: Option<ExtIdleNotificationV1>,
    last_inject: Option<Instant>,
    /// The agent whose tool call ran last (journal origin of what its input does in luneo).
    inject_by: Option<String>,
    /// Per connection: the user's monitor its last own action touched (Take 10 #89): stage, panel
    /// and toast ops without a monitor go there, not to wherever the user typed last.
    agent_out: HashMap<u64, String>,
    /// An agent's click with shift held, when: luneo's own surfaces see the modifier by it.
    shift_click: Option<Instant>,
    /// The user is giving input (resumed, not idle again yet).
    human: bool,
    /// Agent input waits until then.
    pause_end: Option<Instant>,
    pause_timer: Option<RegistrationToken>,
    expiry_timer: Option<RegistrationToken>,
    ring: Option<Ring>,
    drag: Option<Drag>,
    /// The pointer glides to an agent's target (show_pointer).
    gliding: bool,
    /// The agent's name beside the pointer: text drawn, hide timer.
    tag: Option<String>,
    tag_drawn: Option<String>,
    tag_timer: Option<RegistrationToken>,
    /// Window last framed for keyboard input, and when.
    key_frame: Option<(String, Instant)>,
    user_km: Option<UserKeymap>,
    /// Keys held down by `key_down` / `hold_ms`: keysym → keycode of our keymap (kept in every
    /// later keymap with the same code, so the release matches).
    held_keys: Vec<(u32, u32)>,
    /// Modifier indices held down.
    held_mods: Vec<usize>,
    /// Mouse buttons held down: (output of the pointer, button).
    held_buttons: Vec<(String, u32)>,
    /// Releases everything held after [`HOLD_IDLE`] without an input call.
    hold_timer: Option<RegistrationToken>,
    /// An agent's input on a virtual test monitor is under way (kept while a button or key is
    /// held there): its releases go there too.
    spot: bool,
    /// What an agent just did (pill text), on which output, since when.
    act: Option<(String, Option<String>, Instant)>,
    /// The last command per monitor for its pill: (public tool name, what it does). Kept until
    /// the next one there (other monitors' pills don't change: no needless commits).
    last_cmd: HashMap<String, (String, String)>,
    act_timer: Option<RegistrationToken>,
    /// The agents' recent tool calls, oldest first: (unix ms, agent, what) for desktop:agents.
    pub activity: std::collections::VecDeque<(u64, String, String)>,
    /// Text last drawn per pill (pills whose text didn't change aren't redrawn: an idle eDP-1
    /// commit costs DP-2 a frame).
    pill_drawn: HashMap<String, (Pill, bool, bool)>,
    /// Counters for introspection.
    actions: u64,
    refused_human: u64,
    human_seen: u64,
    /// When the user's current burst of input began (for the pause message).
    human_since: Option<Instant>,
    /// The agents' last action with a place was on the virtual test monitor: the pill says so
    /// instead of "paused while you work" (input there isn't paused).
    on_test: bool,
    /// Grants as the agents column last showed them (agent pid, scope).
    column_marks: Vec<(Option<i32>, String)>,
    /// The test monitor a pointer tool runs on right now (vout::run): [`move_to`] moves only its
    /// pointer, never the person's.
    pin: Option<String>,
}

impl Control {
    pub fn new(ptr_mgr: Option<ZwlrVirtualPointerManagerV1>, kb_mgr: Option<ZwpVirtualKeyboardManagerV1>) -> Control {
        Control { ptr_mgr, kb_mgr, ..Default::default() }
    }
}

// ---------------------------------------------------------------------------------------------
// Tools

const COORDS: &str = "x, y are pixels of the newest screen_capture / screen_zoom image (or of `image`); with `window` (address) they are logical pixels relative to that window; with global: true global logical layout pixels.";

fn point_props() -> Json {
    json!({
        "x": { "type": "number" }, "y": { "type": "number" },
        "ref": { "type": "string", "description": "element ref from window_tree / window_find, or a panel row from panel:rows, instead of x, y (its centre)" },
        "image": { "type": "integer", "description": "image id whose pixels x, y refer to (default: the newest)" },
        "window": { "type": "string", "description": "window address: x, y relative to it" },
        "global": { "type": "boolean" },
        "wait_idle": { "type": "boolean", "description": "while the user is using mouse or keyboard, wait (up to 30 s) until agent input may go on instead of refusing" },
        "screenshot": { "type": "boolean", "description": "return a screenshot of the monitor ~0.4 s after the action" },
        "output": { "type": "string", "description": "monitor for the screenshot (default: where the action happened)" }
    })
}

fn with(mut base: Json, extra: Json) -> Json {
    if let (Some(b), Some(e)) = (base.as_object_mut(), extra.as_object()) {
        for (k, v) in e {
            b.insert(k.clone(), v.clone());
        }
    }
    base
}

pub fn tools() -> Vec<Json> {
    let shot = json!({
        "wait_idle": { "type": "boolean", "description": "while the user is using mouse or keyboard, wait (up to 30 s) until agent input may go on instead of refusing" },
        "screenshot": { "type": "boolean", "description": "return a screenshot ~0.4 s after the action" },
        "output": { "type": "string", "description": "monitor for the screenshot (default: the one with the window that got the input); on luneo-wm your test monitor's name (LUNEO-TEST-n) also sends the keys there, to its window with the keyboard focus" }
    });
    vec![
        json!({
            "name": CLICK,
            "description": format!("Click with the mouse (moves the real pointer). {COORDS} button: left (default), right, middle; count: 2 = double click; mods: e.g. \"ctrl\" or \"shift+ctrl\" held while clicking."),
            "inputSchema": { "type": "object", "properties": with(point_props(), json!({
                "button": { "type": "string", "enum": ["left", "right", "middle"] },
                "count": { "type": "integer", "minimum": 1, "maximum": 3 },
                "mods": { "type": "string" }
            })), "required": ["x", "y"] }
        }),
        json!({
            "name": MOVE,
            "description": format!("Move the mouse pointer (hover). {COORDS} The pointer glides there (visible to the user); duration_ms sets how long (≤ 10000, e.g. 1500 for a slow, readable move), path passes through waypoints first."),
            "inputSchema": { "type": "object", "properties": with(point_props(), json!({
                "duration_ms": { "type": "number", "description": "glide duration (default: by distance, up to ~0.35 s)" },
                "path": { "type": "array", "items": { "type": "array", "items": { "type": "number" }, "minItems": 2, "maxItems": 2 }, "description": "waypoints [[x, y], …] (same coordinates as x, y) the pointer glides through before x, y" }
            })), "required": ["x", "y"] }
        }),
        json!({
            "name": DRAG,
            "description": format!("Press at x, y, move to to_x, to_y (same coordinate space) and release. {COORDS}"),
            "inputSchema": { "type": "object", "properties": with(point_props(), json!({
                "to_x": { "type": "number" }, "to_y": { "type": "number" },
                "button": { "type": "string", "enum": ["left", "right", "middle"] },
                "mods": { "type": "string", "description": "modifiers held during the drag, e.g. \"super\" (moves a window)" }
            })), "required": ["x", "y", "to_x", "to_y"] }
        }),
        json!({
            "name": SCROLL,
            "description": format!("Scroll with the mouse wheel at x, y: dy wheel clicks down (negative: up), dx right (negative: left). {COORDS}"),
            "inputSchema": { "type": "object", "properties": with(point_props(), json!({
                "dx": { "type": "number" }, "dy": { "type": "number" }
            })), "required": ["x", "y"] }
        }),
        json!({
            "name": KEY,
            "description": "Press keys: one or more combos separated by spaces, e.g. \"ctrl+l\", \"Return\", \"ctrl+shift+t\", \"super+2\", \"Down Down Return\" (xkb key names; ctrl, shift, alt, super). Goes to the focused window, or with `window` (address) to that window: one on a visible workspace or the test monitor gets the focus first (the user sees it framed; a test-monitor window gives the focus back afterwards), one on a hidden workspace gets the keys without focus (some apps ignore those). hold_ms (≤ 30000): hold all keys of `keys` down together that long, e.g. keys \"w\" hold_ms 2000 walks forward in a game.",
            "inputSchema": { "type": "object", "properties": with(shot.clone(), json!({
                "keys": { "type": "string" },
                "hold_ms": { "type": "number" },
                "repeat": { "type": "integer", "minimum": 1, "maximum": 50 },
                "window": { "type": "string" }
            })), "required": ["keys"] }
        }),
        json!({
            "name": TYPE,
            "description": "Type text (any characters, \\n = Enter) into the focused window, or with `window` (address) into that window: focused first when it is on a visible workspace or the test monitor (the test monitor gives the focus back afterwards); on a hidden workspace without focus (then only characters of the user's keyboard layout, and some apps ignore such keys).",
            "inputSchema": { "type": "object", "properties": with(shot.clone(), json!({
                "text": { "type": "string" },
                "window": { "type": "string" },
                "submit": { "type": "boolean", "description": "press Return 150 ms after the text (sends a chat or prompt: apps that read fast typing as a paste turn a typed \\n into a line break)" }
            })), "required": ["text"] }
        }),
        json!({
            "name": KEY_DOWN,
            "description": "Press and hold keys (e.g. \"w\", \"shift\", \"ctrl a\": each name is held) in the focused window, or with `window` in that window (visible or on the test monitor), until key_up, e.g. for games. Held keys are released by key_up, when the user takes over the keyboard or mouse, when access ends, and after 30 s without any input call.",
            "inputSchema": { "type": "object", "properties": with(shot.clone(), json!({
                "keys": { "type": "string" },
                "window": { "type": "string" }
            })), "required": ["keys"] }
        }),
        json!({
            "name": KEY_UP,
            "description": "Release keys held with key_down (`keys`, default: all).",
            "inputSchema": { "type": "object", "properties": with(shot.clone(), json!({
                "keys": { "type": "string" }
            })) }
        }),
        json!({
            "name": MOUSE_DOWN,
            "description": format!("Move the pointer to x, y and press a mouse button (left default, right, middle) without releasing it: then mouse_move (drag with pauses) and mouse_up. Released like held keys. {COORDS}"),
            "inputSchema": { "type": "object", "properties": with(point_props(), json!({
                "button": { "type": "string", "enum": ["left", "right", "middle"] }
            })), "required": ["x", "y"] }
        }),
        json!({
            "name": MOUSE_UP,
            "description": format!("Release a mouse button held with mouse_down (default: all), optionally after moving to x, y. {COORDS}"),
            "inputSchema": { "type": "object", "properties": with(point_props(), json!({
                "button": { "type": "string", "enum": ["left", "right", "middle"] }
            })) }
        }),
        json!({
            "name": WAIT,
            "description": "Wait (≤ 30 s), e.g. for an app to load; returns a screenshot unless screenshot: false: of `window`, of monitor `output`, else of the monitor of your newest screenshot (else the focused one).",
            "inputSchema": { "type": "object", "properties": {
                "seconds": { "type": "number" },
                "window": { "type": "string" },
                "output": { "type": "string" },
                "screenshot": { "type": "boolean" }
            }, "required": ["seconds"] }
        }),
    ]
}

#[derive(Deserialize, Default, Clone)]
#[serde(deny_unknown_fields)]
struct In {
    x: Option<f64>,
    y: Option<f64>,
    to_x: Option<f64>,
    to_y: Option<f64>,
    image: Option<u64>,
    window: Option<String>,
    global: Option<bool>,
    button: Option<String>,
    count: Option<u32>,
    mods: Option<String>,
    dx: Option<f64>,
    dy: Option<f64>,
    keys: Option<String>,
    repeat: Option<u32>,
    text: Option<String>,
    seconds: Option<f64>,
    screenshot: Option<bool>,
    output: Option<String>,
    hold_ms: Option<f64>,
    submit: Option<bool>,
    wait_idle: Option<bool>,
    duration_ms: Option<f64>,
    path: Option<Vec<[f64; 2]>>,
}

/// What to photograph after an action.
#[derive(Clone)]
enum After {
    Output(String),
    Window(String),
    /// Where keyboard input went: the palette's output while it holds the keyboard, else the
    /// active window's monitor.
    Focused,
    /// No input (wait): the monitor of the newest image.
    Seen,
}

/// The monitor an `After` resolves to (None: photograph the window).
fn after_output(app: &App, after: &After) -> Option<String> {
    let last_image = || {
        let id = app.cap.agent.last_image()?;
        match &app.cap.agent.image(id)?.map.src {
            Src::Output(n) => Some(n.clone()),
            Src::Window(addr) => window_output(app, addr),
        }
    };
    match after {
        After::Output(o) => Some(o.clone()),
        After::Window(_) => None,
        After::Focused => app
            .ui
            .pal
            .open
            .as_ref()
            .and_then(|p| p.output.clone())
            .or_else(|| {
                let addr = super::wmlayout::active_window(app)?;
                window_output(app, &addr)
            })
            .or_else(last_image)
            .or_else(|| super::focused_output(app)),
        After::Seen => last_image().or_else(|| super::focused_output(app)),
    }
}

/// The monitor a window is on.
fn window_output(app: &App, addr: &str) -> Option<String> {
    let c = super::wmlayout::client(app, addr).filter(|c| !c.hidden)?;
    Some(c.output).filter(|o| !o.is_empty())
}

/// Runs an input tool; `reply` gets the result (now or later).
/// `client`: the agent connection that asked (None: luneo itself); a luneo-wm test monitor takes
/// input only from the connection it belongs to.
pub fn call(app: &mut App, client: Option<u64>, tool: &str, args: Json, reply: Reply) {
    // luneo-wm: where the action left the pointer is known by the next tool (wmc::pointer): a new
    // question even when one is open, whose answer may predate this tool's moves.
    let reply: Reply = Box::new(move |app: &mut App, r| {
        crate::wmc::pointer::refresh(app);
        reply(app, r)
    });
    let raw = if args.is_null() { json!({}) } else { args };
    let mut a: In = match serde_json::from_value(raw.clone()) {
        Ok(a) => a,
        Err(e) => return reply(app, Err(e.to_string())),
    };
    test_window_keys(app, tool, &mut a);
    if tool == WAIT {
        return wait(app, a, reply);
    }
    // luneo-wm test monitors have a seat of their own: nothing of the person's is borrowed.
    match vout::target(app, client, tool, &a) {
        Ok(Some(out)) => return vout::go(app, client, tool, a, out, reply),
        Ok(None) => {}
        Err(e) => return reply(app, Err(e)),
    }
    // Input on the virtual test monitor goes on while the user works: it isn't paused, it only
    // waits for a short gap in their input (it borrows the one pointer and the focus for a few
    // ms, which the user's next key or move would otherwise land in).
    let unseen = on_test(app, tool, &a);
    if unseen {
        if app.cap.ctl.human && blocked(app, true).is_none() {
            let tool = tool.to_string();
            return when_quiet(app, Instant::now() + WAIT_IDLE_MAX, move |app| {
                if app.cap.agent.grants.is_empty() {
                    return reply(app, Err("not done: the user stopped the agents".into()));
                }
                go(app, &tool, a, true, reply)
            });
        }
        return go(app, tool, a, true, reply);
    }
    if a.wait_idle == Some(true) && paused(app) && blocked(app, true).is_none() {
        let tool = tool.to_string();
        let start = Instant::now();
        return when_idle(app, start + WAIT_IDLE_MAX, move |app| {
            let mut raw = raw;
            raw["wait_idle"] = json!(false);
            let waited = start.elapsed().as_secs_f64();
            let reply: Reply = Box::new(move |app: &mut App, r| {
                reply(app, r.map(|(t, imgs)| (format!("(waited {waited:.1} s for the user's input to pause) {t}"), imgs)))
            });
            call(app, client, &tool, raw, reply)
        });
    }
    go(app, tool, a, false, reply)
}

/// Keys for a window on a test monitor (B-194) go to that monitor's own seat, like keys with its
/// name as output: they reach its window with the keyboard focus there (the newest, or the one
/// clicked last).
fn test_window_keys(app: &App, tool: &str, a: &mut In) {
    if !matches!(tool, KEY | TYPE | KEY_DOWN) || a.output.is_some() {
        return;
    }
    let Some(w) = a.window.as_deref() else { return };
    if let Some(t) = app.core.wm.test_windows.iter().find(|t| crate::wmc::addr(t.id) == w) {
        a.output = Some(t.output.clone());
        a.window = None;
    }
}

/// Whether a call's input lands on the virtual test monitor: keys for a window there, pointer
/// actions aimed there, and releases of what is held there.
fn on_test(app: &App, tool: &str, a: &In) -> bool {
    match tool {
        KEY | TYPE | KEY_DOWN => a.window.as_deref().is_some_and(|w| super::testmon::has_window(app, w)),
        KEY_UP | MOUSE_UP => app.cap.ctl.spot,
        CLICK | MOVE | SCROLL | DRAG | MOUSE_DOWN => {
            xy(a).ok().and_then(|(x, y)| point(app, a, x, y).ok()).is_some_and(|(x, y)| super::testmon::contains(app, x, y))
        }
        _ => false,
    }
}

/// Runs an input tool once it may run (`unseen`: on the test monitor, not paused by the user).
fn go(app: &mut App, tool: &str, a: In, unseen: bool, reply: Reply) {
    if let Err(e) = ready(app, !unseen) {
        return reply(app, Err(e));
    }
    app.cap.ctl.actions += 1;
    // Keys for a test-monitor window go through its focus (below, focus_for_keys): the user's
    // focus and pointer come back afterwards, like after a pointer action there.
    let test_keys = match tool {
        KEY | TYPE | KEY_DOWN => a.window.as_deref().is_some_and(|w| super::testmon::has_window(app, w)),
        KEY_UP => app.cap.ctl.spot,
        _ => false,
    };
    let reply = if test_keys || matches!(tool, CLICK | MOVE | SCROLL | DRAG | MOUSE_DOWN | MOUSE_UP) { give_back(app, reply) } else { reply };
    let glide = match glide_target(app, tool, &a) {
        Ok(g) => g,
        Err(e) => return reply(app, Err(e)),
    };
    if let Some((pts, n)) = glide {
        let tool = tool.to_string();
        app.cap.ctl.gliding = true;
        return glide_step(
            app,
            1,
            n,
            std::rc::Rc::new(pts),
            Box::new(move |app: &mut App| {
                app.cap.ctl.gliding = false;
                if app.cap.agent.grants.is_empty() {
                    return reply(app, Err("not done: the user stopped the agents".into()));
                }
                run(app, &tool, a, reply)
            }),
        );
    }
    run(app, tool, a, reply)
}

fn run(app: &mut App, tool: &str, a: In, reply: Reply) {
    // Text, then a real Return a moment later: apps that take fast typing as a paste (Claude
    // Code) turn a typed newline into a line break instead of sending.
    if tool == TYPE && a.submit == Some(true) {
        let (text, after) = match type_text(app, &a) {
            Ok(r) => r,
            Err(e) => return reply(app, Err(e)),
        };
        later(app, Duration::from_millis(150), move |app| match send_keys(app, &[(Vec::new(), xkb::Keysym::Return)]) {
            Ok(()) => finish(app, &a, format!("{text}, then pressed Return"), after, reply),
            Err(e) => reply(app, Err(e)),
        });
        return;
    }
    if tool == KEY && a.hold_ms.is_some() {
        return hold_keys(app, a, reply);
    }
    let r = match tool {
        KEY_DOWN => key_down(app, &a),
        KEY_UP => key_up(app, &a),
        MOUSE_DOWN => mouse_down(app, &a),
        MOUSE_UP => mouse_up(app, &a),
        CLICK => click(app, &a),
        MOVE => mouse_move(app, &a),
        SCROLL => scroll(app, &a),
        KEY => keys(app, &a),
        TYPE => type_text(app, &a),
        DRAG => return drag(app, a, None, reply),
        _ => Err(format!("unknown tool {tool}")),
    };
    arm_hold_timer(app);
    match r {
        Ok((text, after)) => finish(app, &a, text, after, reply),
        Err(e) => reply(app, Err(e)),
    }
}

// ---------------------------------------------------------------------------------------------
// Holding keys and buttons

fn held_text(app: &App) -> String {
    let c = &app.cap.ctl;
    let mut names: Vec<String> = c.held_mods.iter().map(|&i| MODS[i].0.to_string()).collect();
    names.extend(c.held_keys.iter().map(|(s, _)| xkb::keysym_get_name(xkb::Keysym::new(*s))));
    names.extend(c.held_buttons.iter().map(|(_, b)| match *b {
        BTN_LEFT => "left button".to_string(),
        BTN_RIGHT => "right button".to_string(),
        _ => "middle button".to_string(),
    }));
    if names.is_empty() { "nothing held".into() } else { format!("held: {}", names.join(", ")) }
}

fn held_mask(app: &App) -> u32 {
    // Holds are the person's seat's (a test monitor's keyboard holds nothing).
    if app.cap.ctl.kb_to.is_some() {
        return 0;
    }
    app.cap.ctl.held_mods.iter().fold(0, |m, &i| m | MODS[i].3)
}

/// Keys held down on the keyboard in use (none on a test monitor's).
fn held_keys(app: &App) -> Vec<(u32, u32)> {
    if app.cap.ctl.kb_to.is_some() { Vec::new() } else { app.cap.ctl.held_keys.clone() }
}

/// Splits "ctrl a shift+w" into modifier indices and keysyms (combos are flattened).
fn hold_names(spec: &str) -> Result<(Vec<usize>, Vec<xkb::Keysym>), String> {
    let (mut mods, mut syms) = (Vec::new(), Vec::new());
    for part in spec.split_whitespace().flat_map(|c| if c == "+" { vec!["+"] } else { c.split('+').filter(|p| !p.is_empty()).collect() }) {
        match mod_index(part) {
            Some(i) => mods.push(i),
            None => syms.push(keysym(part)?),
        }
    }
    if mods.is_empty() && syms.is_empty() {
        return Err("keys missing".into());
    }
    Ok((mods, syms))
}

fn key_down(app: &mut App, a: &In) -> Result<(String, After), String> {
    let (mods, syms) = hold_names(a.keys.as_deref().unwrap_or(""))?;
    // Held keys go to the focused window: one on a hidden workspace can't take them.
    if let Some(w) = &a.window
        && !focus_for_keys(app, w)?
    {
        return Err(format!("window {w} is on a hidden workspace: held keys need a visible window (or one on the test monitor)"));
    }
    let new: Vec<xkb::Keysym> = syms.into_iter().filter(|s| !app.cap.ctl.held_keys.iter().any(|(h, _)| *h == s.raw())).collect();
    let fixed = app.cap.ctl.held_keys.clone();
    let (map, codes) = keymap_for(app, &fixed, &new, Pref::User)?;
    let kb = keyboard(app, &map)?;
    let t = now_ms();
    for i in mods {
        if !app.cap.ctl.held_mods.contains(&i) {
            kb.key(t, MODS[i].2, 1);
            app.cap.ctl.held_mods.push(i);
        }
    }
    kb.modifiers(held_mask(app), 0, 0, 0);
    for s in new {
        let code = codes[&s.raw()];
        kb.key(t, code, 1);
        app.cap.ctl.held_keys.push((s.raw(), code));
    }
    mark(app);
    let after = a.window.clone().map_or(After::Focused, After::Window);
    Ok((format!("pressed and holding; {}", held_text(app)), after))
}

fn key_up(app: &mut App, a: &In) -> Result<(String, After), String> {
    let (mods, syms) = match a.keys.as_deref().filter(|k| !k.trim().is_empty()) {
        Some(k) => hold_names(k)?,
        None => (app.cap.ctl.held_mods.clone(), app.cap.ctl.held_keys.iter().map(|(s, _)| xkb::Keysym::new(*s)).collect()),
    };
    release_keys(app, &mods, &syms);
    Ok((format!("released; {}", held_text(app)), After::Focused))
}

/// Releases held keys and modifiers (those not held are skipped).
fn release_keys(app: &mut App, mods: &[usize], syms: &[xkb::Keysym]) {
    let Some(kb) = app.cap.ctl.kb.clone() else {
        app.cap.ctl.held_keys.clear();
        app.cap.ctl.held_mods.clear();
        return;
    };
    let t = now_ms();
    for s in syms {
        if let Some(pos) = app.cap.ctl.held_keys.iter().position(|(h, _)| *h == s.raw()) {
            let (_, code) = app.cap.ctl.held_keys.remove(pos);
            kb.key(t, code, 0);
        }
    }
    for i in mods {
        if let Some(pos) = app.cap.ctl.held_mods.iter().position(|m| m == i) {
            app.cap.ctl.held_mods.remove(pos);
            kb.key(t, MODS[*i].2, 0);
        }
    }
    kb.modifiers(held_mask(app), 0, 0, 0);
    mark(app);
}

fn mouse_down(app: &mut App, a: &In) -> Result<(String, After), String> {
    let (x, y) = xy(a)?;
    let g = point(app, a, x, y)?;
    let b = button(a)?;
    if app.cap.ctl.held_buttons.iter().any(|(_, h)| *h == b) {
        return Err("that button is held already: mouse:up first".into());
    }
    let (p, out, local) = move_to(app, g)?;
    press(&p, now_ms(), b, true);
    app.cap.ctl.held_buttons.push((out.clone(), b));
    mark(app);
    show_ring(app, &out, local);
    Ok((format!("pressed at {:.0},{:.0} (global logical); {}", g.0, g.1, held_text(app)), After::Output(out)))
}

fn mouse_up(app: &mut App, a: &In) -> Result<(String, After), String> {
    let mut out = None;
    if let (Some(x), Some(y)) = (a.x, a.y) {
        let g = point(app, a, x, y)?;
        out = Some(move_to(app, g)?.1);
    }
    let which = match &a.button {
        Some(_) => Some(button(a)?),
        None => None,
    };
    release_buttons(app, which);
    let after = out.map_or(After::Focused, After::Output);
    Ok((format!("released; {}", held_text(app)), after))
}

/// Releases held mouse buttons (`which`: one, None: all) on the pointer that pressed them.
fn release_buttons(app: &mut App, which: Option<u32>) {
    let held = std::mem::take(&mut app.cap.ctl.held_buttons);
    let t = now_ms();
    for (out, b) in held {
        if which.is_some_and(|w| w != b) {
            app.cap.ctl.held_buttons.push((out, b));
            continue;
        }
        // The pointer of the output it now is on would do too; ours is the one that pressed.
        let p = release_ptr(&app.cap.ctl.ptrs, &out, super::testwm::is_virtual(app, &out));
        if let Some(p) = p {
            press(&p, t, b, false);
        }
    }
    mark(app);
}

/// Releases everything held (access ends, the user takes over, 30 s without input).
pub fn release_all(app: &mut App) {
    let c = &app.cap.ctl;
    if c.held_keys.is_empty() && c.held_mods.is_empty() && c.held_buttons.is_empty() {
        app.cap.ctl.spot = false;
        return;
    }
    let mods = c.held_mods.clone();
    let syms: Vec<xkb::Keysym> = c.held_keys.iter().map(|(s, _)| xkb::Keysym::new(*s)).collect();
    release_keys(app, &mods, &syms);
    release_buttons(app, None);
    if let Some(t) = app.cap.ctl.hold_timer.take() {
        app.handle().remove(t);
    }
    app.cap.ctl.spot = false;
}

// ---------------------------------------------------------------------------------------------
// The shared pointer and the virtual test monitor

/// The pointer position (global logical: luneo-wm's screen layout point from query_pointer). `None` when it can't be had, see [`try_cursor_pos`] for the reason.
pub(crate) fn cursor_pos(app: &App) -> Option<(i64, i64)> {
    try_cursor_pos(app).ok()
}

/// [`cursor_pos`] with the reason it is missing.
pub(crate) fn try_cursor_pos(app: &App) -> Result<(i64, i64), String> {
    // The last answer (asked again for next time): never waits on the loop.
    crate::wmc::pointer::cursor(app).ok_or_else(|| "luneo-wm hasn't reported the pointer yet".into())
}

/// A pointer tool's reply that marks the input as the test monitor's until it is done (luneo-wm
/// gives each test monitor its own seat: the user's pointer and focus never move).
fn give_back(app: &mut App, reply: Reply) -> Reply {
    if !super::testmon::any(app) {
        return reply;
    }
    // The user's place: pointer off the test monitor, or at least a focused window of theirs.
    let active = super::wmlayout::active_window(app);
    let users_window = active.as_deref().is_some_and(|w| !super::testmon::has_window(app, w));
    if !app.cap.ctl.spot
        && let Some(cursor) = cursor_pos(app)
        && (!super::testmon::contains(app, cursor.0 as f64, cursor.1 as f64) || users_window)
    {
        app.cap.ctl.spot = true;
    }
    Box::new(move |app: &mut App, r| {
        if !app.cap.ctl.held_buttons.is_empty() || !app.cap.ctl.held_keys.is_empty() || app.cap.ctl.drag.is_some() {
            // A button or key held on the test monitor: it stays the test monitor's input until
            // it is released.
            return reply(app, r);
        }
        // The virtual pointer's events go out with the next flush: end it after them.
        later(app, Duration::from_millis(40), move |app| {
            app.cap.ctl.spot = false;
            reply(app, r);
        });
    })
}

/// (Re)starts the 30 s release timer while anything is held.
fn arm_hold_timer(app: &mut App) {
    if let Some(t) = app.cap.ctl.hold_timer.take() {
        app.handle().remove(t);
    }
    let c = &app.cap.ctl;
    if c.held_keys.is_empty() && c.held_mods.is_empty() && c.held_buttons.is_empty() {
        return;
    }
    app.cap.ctl.hold_timer = later(app, HOLD_IDLE, |app| {
        app.cap.ctl.hold_timer = None;
        eprintln!("luneod: agent input held 30 s without a call: released");
        release_all(app);
    });
}

/// `key_press` with `hold_ms`: everything down together, released after the time.
fn hold_keys(app: &mut App, a: In, reply: Reply) {
    let ms = a.hold_ms.unwrap_or(0.0).clamp(1.0, MAX_HOLD_MS);
    let before_keys = app.cap.ctl.held_keys.clone();
    let before_mods = app.cap.ctl.held_mods.clone();
    if let Err(e) = key_down(app, &a) {
        return reply(app, Err(e));
    }
    // Only what this call pressed is released at the end.
    let pressed_keys: Vec<xkb::Keysym> =
        app.cap.ctl.held_keys.iter().filter(|k| !before_keys.contains(k)).map(|(s, _)| xkb::Keysym::new(*s)).collect();
    let pressed_mods: Vec<usize> = app.cap.ctl.held_mods.iter().copied().filter(|m| !before_mods.contains(m)).collect();
    arm_hold_timer(app);
    let spec = a.keys.clone().unwrap_or_default();
    later(app, Duration::from_secs_f64(ms / 1000.0), move |app| {
        let still = pressed_keys.iter().any(|s| app.cap.ctl.held_keys.iter().any(|(h, _)| *h == s.raw()))
            || pressed_mods.iter().any(|m| app.cap.ctl.held_mods.contains(m));
        release_keys(app, &pressed_mods, &pressed_keys);
        arm_hold_timer(app);
        let text = if still {
            format!("held {spec} for {ms:.0} ms")
        } else {
            format!("pressed {spec}; released early (the user took over or access ended)")
        };
        let after = a.window.clone().map_or(After::Focused, After::Window);
        finish(app, &a, text, after, reply);
    });
}

/// Replies, with a screenshot first if asked for.
fn finish(app: &mut App, a: &In, text: String, after: After, reply: Reply) {
    if !a.screenshot.unwrap_or(false) {
        return reply(app, Ok((text, Vec::new())));
    }
    let after = a.output.clone().map_or(after, After::Output);
    later(app, SETTLE_SHOT, move |app| shoot(app, text, after, reply));
}

/// Runs `f` once after `d`.
pub fn later(app: &mut App, d: Duration, f: impl FnOnce(&mut App) + 'static) -> Option<RegistrationToken> {
    let mut f = Some(f);
    let t = app.handle().insert_source(Timer::from_duration(d), move |_, _, app: &mut App| {
        if let Some(f) = f.take() {
            f(app);
        }
        TimeoutAction::Drop
    });
    match t {
        Ok(t) => Some(t),
        Err(e) => {
            eprintln!("luneod: agent timer: {e}");
            None
        }
    }
}

fn shoot(app: &mut App, text: String, after: After, reply: Reply) {
    let args = match (&after, after_output(app, &after)) {
        (After::Window(w), _) => json!({ "target": "window", "window": w }),
        (_, Some(o)) => json!({ "target": "monitor", "output": o }),
        (_, None) => json!({ "target": "monitor" }),
    };
    let mut args = args;
    args["max_px"] = json!(crate::optional::number(app, "access", "action_image_px").unwrap_or(1024).clamp(256, agent::LONG_EDGE as u64));
    agent::call(
        app,
        agent::CAPTURE,
        args,
        Box::new(move |app: &mut App, r| match r {
            Ok((t, imgs)) => reply(app, Ok((format!("{text}\n{t}"), imgs))),
            Err(e) => reply(app, Ok((format!("{text}\n(screenshot failed: {e})"), Vec::new()))),
        }),
    );
}

fn wait(app: &mut App, a: In, reply: Reply) {
    let secs = a.seconds.unwrap_or(1.0).clamp(0.0, MAX_WAIT);
    let after = match (&a.window, &a.output) {
        (Some(w), _) => After::Window(w.clone()),
        (None, Some(o)) => After::Output(o.clone()),
        (None, None) => After::Seen,
    };
    // An agent with a test monitor that hasn't looked at anything yet: don't photograph the
    // user's own monitor unasked.
    let unasked_user_screen = matches!(after, After::Seen) && app.cap.agent.last_image().is_none() && super::testmon::any(app);
    let shot = a.screenshot.unwrap_or(!unasked_user_screen);
    later(app, Duration::from_secs_f64(secs), move |app| {
        let text = format!("waited {secs} s");
        if shot { shoot(app, text, after, reply) } else { reply(app, Ok((text, Vec::new()))) }
    });
}

// ---------------------------------------------------------------------------------------------
// Checks

/// The virtual input managers (the portal's RemoteDesktop makes devices of its own).
pub(crate) fn managers(app: &App) -> (Option<ZwlrVirtualPointerManagerV1>, Option<ZwpVirtualKeyboardManagerV1>) {
    (app.cap.ctl.ptr_mgr.clone(), app.cap.ctl.kb_mgr.clone())
}

/// Lock screen or polkit dialog: no agent access at all (not even asking for it).
pub fn sealed(app: &App) -> Option<&'static str> {
    if app.core.lock.state != crate::lock::State::Unlocked {
        return Some("the screen is locked");
    }
    if crate::polkit::dialog_open(app) {
        return Some("an authentication dialog is open");
    }
    None
}

/// Why agents may neither see nor (with `input`) control the desktop right now.
pub fn blocked(app: &App, input: bool) -> Option<&'static str> {
    if let Some(why) = sealed(app) {
        return Some(why);
    }
    if app.core.ai.session.as_ref().is_some_and(|s| s.pending.is_some()) || crate::approve::open(app) {
        return Some("a luneo confirmation is waiting for the user");
    }
    if input && app.cap.sel.is_some() {
        return Some("the user is selecting a screen area");
    }
    if super::portal::choosing(app) {
        return Some("a screen-sharing request is waiting for the user");
    }
    if crate::palette::confirming(app) {
        return Some("the panel asks the user to confirm");
    }
    None
}

/// The longest `wait_idle` waits for the user's input to pause.
const WAIT_IDLE_MAX: Duration = Duration::from_secs(30);

/// Runs `f` once agent input may go on again (or at `until`).
fn when_idle(app: &mut App, until: Instant, f: impl FnOnce(&mut App) + 'static) {
    if !paused(app) || Instant::now() >= until || app.cap.agent.grants.is_empty() {
        return f(app);
    }
    later(app, Duration::from_millis(100), move |app| when_idle(app, until, f));
}

/// Runs `f` at the next gap in the user's input ([`IDLE_MS`] without input) or at `until`.
fn when_quiet(app: &mut App, until: Instant, f: impl FnOnce(&mut App) + 'static) {
    if !app.cap.ctl.human || Instant::now() >= until || app.cap.agent.grants.is_empty() {
        return f(app);
    }
    later(app, Duration::from_millis(20), move |app| when_quiet(app, until, f));
}

/// Why agent input is paused, with timing: input going on since when, or when it may resume.
fn pause_text(app: &App) -> String {
    let c = &app.cap.ctl;
    let since = c.human_since.map_or(0.0, |t| t.elapsed().as_secs_f64());
    if c.human {
        format!(
            "not done: the user is using the mouse or keyboard (input without a {IDLE_MS} ms pause for {since:.1} s; \
the compositor doesn't say which device). Agent input goes on 3 s after their last input: retry then, or pass wait_idle: true. \
Take a new screenshot first, the screen may have changed."
        )
    } else {
        let left = c.pause_end.map_or(0.0, |t| t.saturating_duration_since(Instant::now()).as_secs_f64());
        format!(
            "not done: the user just used the mouse or keyboard; agent input goes on in {left:.1} s (or pass wait_idle: true). \
Take a new screenshot first, the screen may have changed."
        )
    }
}

fn paused(app: &App) -> bool {
    let c = &app.cap.ctl;
    c.human || c.pause_end.is_some_and(|t| Instant::now() < t)
}

fn ready(app: &mut App, pause: bool) -> Result<(), String> {
    if let Some(why) = blocked(app, true) {
        return Err(format!("not done: {why}"));
    }
    if pause && paused(app) {
        app.cap.ctl.refused_human += 1;
        return Err(pause_text(app));
    }
    if app.cap.ctl.drag.is_some() {
        return Err("not done: a drag is still running".into());
    }
    if app.cap.ctl.gliding {
        return Err("not done: the pointer is still moving to the last target".into());
    }
    Ok(())
}

/// Whether an element action (AT-SPI) on window `addr` may run now. The user's own input pauses
/// it like mouse and keyboard tools, except in windows on a test monitor (like keys sent there).
pub fn ready_for_element(app: &mut App, addr: &str) -> Result<(), String> {
    let unseen = super::testmon::has_window(app, addr);
    ready(app, !unseen)
}

/// A luneo confirmation must not take Enter or a click that may come from an agent.
pub fn guard_confirm(app: &App) -> bool {
    app.cap.ctl.last_inject.is_some_and(|t| t.elapsed() < CONFIRM_GUARD)
}

/// How soon after an agent's input a click or key on luneo's own surfaces counts as the agent's.
const OWN_INPUT: Duration = Duration::from_millis(400);

/// The agent a click or key on luneo's own surfaces most likely came from: its input was just
/// sent and the user isn't giving input (the compositor doesn't name the device). What that
/// input changes is then journalled as the agent's, so desktop:undo lets it take it back.
pub fn input_origin(app: &App) -> Option<String> {
    let c = &app.cap.ctl;
    if c.human || c.last_inject.is_none_or(|t| t.elapsed() > OWN_INPUT) {
        return None;
    }
    c.inject_by.clone()
}

/// How long ago an agent last sent input (None: never).
pub fn since_input(app: &App) -> Option<Duration> {
    app.cap.ctl.last_inject.map(|t| t.elapsed())
}

fn mark(app: &mut App) {
    app.cap.ctl.last_inject = Some(Instant::now());
}

// ---------------------------------------------------------------------------------------------
// Coordinates

/// A visible window by address.
fn visible_window(app: &App, addr: &str) -> Result<crate::wintypes::Client, String> {
    let c = super::wmlayout::client(app, addr).ok_or_else(|| format!("no window {addr}"))?;
    if !super::wmlayout::shown(app, &c) {
        return Err(format!("window {addr} is outside every screen's view: focus it first (window_focus)"));
    }
    super::wmlayout::visible_rect(app, &c)?;
    Ok(c)
}

/// x, y of a call in global logical coordinates.
fn point(app: &App, a: &In, x: f64, y: f64) -> Result<(f64, f64), String> {
    if a.global == Some(true) {
        return Ok((x, y));
    }
    if let Some(addr) = &a.window {
        let c = visible_window(app, addr)?;
        return in_window(app, &c, (c.at.0 as f64 + x, c.at.1 as f64 + y));
    }
    let id = a
        .image
        .or_else(|| app.cap.agent.last_image())
        .ok_or("no image yet: call screen:capture first (or pass global: true)")?;
    let img = app.cap.agent.image(id).ok_or_else(|| format!("no image {id} (only the newest 8 are kept)"))?;
    if x < 0.0 || y < 0.0 || x > img.shown.0 as f64 || y > img.shown.1 as f64 {
        return Err(format!("{x},{y} is outside image {id} ({}x{})", img.shown.0, img.shown.1));
    }
    let f = img.full.0 as f64 / img.shown.0.max(1) as f64;
    let (sx, sy) = (img.map.off.0 + x * f, img.map.off.1 + y * f);
    let mut win = None;
    let origin = match &img.map.src {
        // Whose it is was checked by vout::target before (a call never gets here otherwise).
        Src::Output(n) if super::testwm::is_virtual(app, n) => {
            let o = super::testwm::out(app, n).ok_or_else(|| format!("test monitor {n} is gone"))?;
            (o.x, o.y)
        }
        Src::Output(n) => {
            let o = super::outputs(app).into_iter().find(|o| &o.name == n).ok_or_else(|| format!("monitor {n} is gone"))?;
            (o.x, o.y)
        }
        Src::Window(addr) => {
            let c = visible_window(app, addr)?;
            // The place is checked below, with the window's own visible part.
            win = Some(c.clone());
            (c.at.0 as f64, c.at.1 as f64)
        }
    };
    let scale = if img.map.scale > 0.0 { img.map.scale } else { 1.0 };
    if let (Src::Output(_), Some((z, zx, zy))) = (&img.map.src, img.map.zoom) {
        if zx.is_nan() {
            return Err(format!("image {id} was taken zoomed with an unknown view (a free camera, or luneo-wm didn't report the pointer): capture again (reset the zoom or zoom with desktop:zoom if it repeats)"));
        }
        return Ok((origin.0 + zx + sx / scale / z, origin.1 + zy + sy / scale / z));
    }
    let p = (origin.0 + sx / scale, origin.1 + sy / scale);
    match win {
        Some(c) => in_window(app, &c, p),
        None => Ok(p),
    }
}

/// A global point of window `c`'s own area, refused when it lies beyond the visible part (beyond
/// the camera edge it would hit the neighbour output).
fn in_window(app: &App, c: &crate::wintypes::Client, (px, py): (f64, f64)) -> Result<(f64, f64), String> {
    let (rx, ry, rw, rh) = super::wmlayout::visible_rect(app, c)?;
    if px < rx as f64 || py < ry as f64 || px >= (rx + rw) as f64 || py >= (ry + rh) as f64 {
        return Err(format!("{px:.0},{py:.0} is outside the visible part of window {} ({rw}x{rh} shown): scroll or focus it first", c.address));
    }
    Ok((px, py))
}

fn xy(a: &In) -> Result<(f64, f64), String> {
    Ok((a.x.ok_or("x missing")?, a.y.ok_or("y missing")?))
}

// ---------------------------------------------------------------------------------------------
// Pointer

fn ptr(app: &mut App, out: &str) -> Result<ZwlrVirtualPointerV1, String> {
    if let Some(p) = app.cap.ctl.ptrs.get(out) {
        return Ok(p.clone());
    }
    let mgr = app.cap.ctl.ptr_mgr.clone().ok_or("the compositor offers no virtual pointer")?;
    if mgr.version() < 2 {
        return Err("the compositor's virtual pointer is too old (needs version 2)".into());
    }
    let seat = app.seat().cloned().ok_or("no seat")?;
    let o = app.output_by_name(out).ok_or_else(|| format!("no output {out}"))?;
    let p = mgr.create_virtual_pointer_with_output(Some(&seat), Some(&o), &app.qh(), GlobalData);
    app.cap.ctl.ptrs.insert(out.to_string(), p.clone());
    Ok(p)
}

/// Moves the pointer to a global logical point; returns the output's name and its local point.
fn move_to(app: &mut App, g: (f64, f64)) -> Result<(ZwlrVirtualPointerV1, String, (f64, f64)), String> {
    let pin = app.cap.ctl.pin.clone();
    move_on(app, pin.as_deref(), g)
}

/// [`move_to`] on the person's screens (`pin` None: never a test monitor's pointer) or only on
/// luneo-wm test monitor `pin` (never the person's pointer).
fn move_on(app: &mut App, pin: Option<&str>, (gx, gy): (f64, f64)) -> Result<(ZwlrVirtualPointerV1, String, (f64, f64)), String> {
    let o = match pin {
        Some(n) => super::testwm::outs(app)
            .into_iter()
            .find(|o| o.name == n)
            .filter(|o| o.contains(gx, gy))
            .ok_or_else(|| format!("{gx:.0},{gy:.0} is not on test monitor {n}"))?,
        None => super::outputs(app)
            .into_iter()
            .find(|o| o.contains(gx, gy))
            .ok_or_else(|| format!("{gx:.0},{gy:.0} is on no monitor"))?,
    };
    let p = ptr(app, &o.name)?;
    let (ew, eh) = ((o.w * o.scale).round().max(1.0) as u32, (o.h * o.scale).round().max(1.0) as u32);
    let px = (((gx - o.x) * o.scale).round().max(0.0) as u32).min(ew - 1);
    let py = (((gy - o.y) * o.scale).round().max(0.0) as u32).min(eh - 1);
    mark(app);
    // Come from one pixel beside the target: a motion to where the cursor already is may be
    // dropped, and the surface under it would get no enter / motion before a click or scroll.
    let t = now_ms();
    p.motion_absolute(t, if px > 0 { px - 1 } else { px + 1 }, py, ew, eh);
    p.frame();
    p.motion_absolute(t, px, py, ew, eh);
    p.frame();
    show_tag(app, (gx, gy));
    Ok((p, o.name.clone(), (gx - o.x, gy - o.y)))
}

/// Moves the pointer to a global logical point through the virtual pointer (the zoomed view's
/// pan on luneo-wm, which has no cursor dispatcher).
/// One motion only (a glide's steps; no hop beside the target, which would jitter the view).
pub(crate) fn warp(app: &mut App, (gx, gy): (f64, f64)) -> Result<(), String> {
    let o = super::outputs(app)
        .into_iter()
        .find(|o| o.contains(gx, gy))
        .ok_or_else(|| format!("{gx:.0},{gy:.0} is on no monitor"))?;
    let p = ptr(app, &o.name)?;
    let (ew, eh) = ((o.w * o.scale).round().max(1.0) as u32, (o.h * o.scale).round().max(1.0) as u32);
    let px = (((gx - o.x) * o.scale).round().max(0.0) as u32).min(ew - 1);
    let py = (((gy - o.y) * o.scale).round().max(0.0) as u32).min(eh - 1);
    mark(app);
    p.motion_absolute(now_ms(), px, py, ew, eh);
    p.frame();
    app.flush_wayland();
    Ok(())
}

fn button(a: &In) -> Result<u32, String> {
    match a.button.as_deref().unwrap_or("left") {
        "left" => Ok(BTN_LEFT),
        "right" => Ok(BTN_RIGHT),
        "middle" => Ok(BTN_MIDDLE),
        b => Err(format!("button {b:?}: left, right or middle")),
    }
}

fn press(p: &ZwlrVirtualPointerV1, t: u32, b: u32, down: bool) {
    let state = if down { wl_pointer::ButtonState::Pressed } else { wl_pointer::ButtonState::Released };
    p.button(t, b, state);
    p.frame();
}

fn click(app: &mut App, a: &In) -> Result<(String, After), String> {
    let (x, y) = xy(a)?;
    let g = point(app, a, x, y)?;
    let b = button(a)?;
    let count = a.count.unwrap_or(1).clamp(1, 3);
    let mods = match a.mods.as_deref() {
        Some(m) if !m.trim().is_empty() => parse_combo(&format!("{m}+x"))?.0,
        _ => Vec::new(),
    };
    if !mods.is_empty() {
        mods_down(app, &mods, true)?;
    }
    app.cap.ctl.shift_click = mods.contains(&0).then(Instant::now);
    let (p, out, local) = move_to(app, g)?;
    let t = now_ms();
    for i in 0..count {
        press(&p, t + 2 * i, b, true);
        press(&p, t + 2 * i + 1, b, false);
    }
    if !mods.is_empty() {
        mods_down(app, &mods, false)?;
    }
    mark(app);
    show_ring(app, &out, local);
    let what = match count {
        1 => "clicked",
        2 => "double-clicked",
        _ => "triple-clicked",
    };
    let name = a.button.as_deref().unwrap_or("left");
    Ok((format!("{what} {name} at {:.0},{:.0} (global logical, monitor {out})", g.0, g.1), After::Output(out)))
}

fn mouse_move(app: &mut App, a: &In) -> Result<(String, After), String> {
    let (x, y) = xy(a)?;
    let g = point(app, a, x, y)?;
    let (_, out, _) = move_to(app, g)?;
    Ok((format!("pointer at {:.0},{:.0} (global logical, monitor {out})", g.0, g.1), After::Output(out)))
}

fn scroll(app: &mut App, a: &In) -> Result<(String, After), String> {
    let (x, y) = xy(a)?;
    let g = point(app, a, x, y)?;
    let (p, out, _) = move_to(app, g)?;
    // One frame per wheel click, like a real wheel (B-073): GTK3 takes a frame with several
    // clicks as one (dy 3 scrolled as far as dy 1); Chrome, GTK4 and terminals count either way.
    let t = now_ms();
    for (axis, v) in [(wl_pointer::Axis::VerticalScroll, a.dy.unwrap_or(0.0)), (wl_pointer::Axis::HorizontalScroll, a.dx.unwrap_or(0.0))] {
        let n = v.round() as i32;
        for _ in 0..n.unsigned_abs().min(MAX_CLICKS) {
            p.axis_source(wl_pointer::AxisSource::Wheel);
            p.axis_discrete(t, axis, 15.0 * n.signum() as f64, n.signum());
            p.frame();
        }
    }
    mark(app);
    Ok((format!("scrolled dy {} dx {} at {:.0},{:.0}", a.dy.unwrap_or(0.0), a.dx.unwrap_or(0.0), g.0, g.1), After::Output(out)))
}

/// `pin`: a drag on that luneo-wm test monitor (vout::target checked that it starts and ends there).
fn drag(app: &mut App, a: In, pin: Option<String>, reply: Reply) {
    let r = (|| -> Result<Drag, String> {
        let (x, y) = xy(&a)?;
        let to = (a.to_x.ok_or("to_x missing")?, a.to_y.ok_or("to_y missing")?);
        let from = point(app, &a, x, y)?;
        let to = point(app, &a, to.0, to.1)?;
        let b = button(&a)?;
        let mods = match a.mods.as_deref() {
            Some(m) if !m.trim().is_empty() => parse_combo(&format!("{m}+x"))?.0,
            _ => Vec::new(),
        };
        let (p, out, local) = move_on(app, pin.as_deref(), from)?;
        if !mods.is_empty() {
            mods_down(app, &mods, true)?;
        }
        press(&p, now_ms(), b, true);
        show_ring(app, &out, local);
        Ok(Drag { mods, out, pinned: pin.is_some(), from, to, button: b, step: 0, timer: None, done: None })
    })();
    let mut d = match r {
        Ok(d) => d,
        Err(e) => return reply(app, Err(e)),
    };
    let (from, to) = (d.from, d.to);
    let shot_a = a.clone();
    // A drag with Super moves the window under its start: say afterwards whether it did.
    let moved = d.mods.contains(&3).then(|| window_at(app, from)).flatten();
    d.done = Some(Box::new(move |app: &mut App, r: Result<String, String>| match r {
        Ok(_) => {
            let out = super::outputs(app).into_iter().chain(super::testwm::outs(app)).find(|o| o.contains(to.0, to.1)).map(|o| o.name);
            let after = out.map_or(After::Focused, After::Output);
            let text = format!("dragged from {:.0},{:.0} to {:.0},{:.0} (global logical)", from.0, from.1, to.0, to.1);
            let Some(w) = moved else { return finish(app, &shot_a, text, after, reply) };
            // The layout places the dropped window a moment after the release.
            later(app, Duration::from_millis(200), move |app| {
                let now = super::wmlayout::client(app, &w.address);
                let note = match now {
                    Some(c) if (c.at, c.size) != (w.at, w.size) => format!(
                        "; window {} ({}) moved from {},{} {}x{} to {},{} {}x{}",
                        w.address, w.class, w.at.0, w.at.1, w.size.0, w.size.1, c.at.0, c.at.1, c.size.0, c.size.1
                    ),
                    Some(_) => format!("; window {} ({}) did not move", w.address, w.class),
                    None => format!("; window {} is gone", w.address),
                };
                finish(app, &shot_a, text + &note, after, reply)
            });
        }
        Err(e) => reply(app, Err(e)),
    }));
    app.cap.ctl.drag = Some(d);
    drag_step(app);
}

/// The topmost window at a global logical point on a visible workspace.
/// Where an input call lands, for limited grants (ai::scope): the caller's test monitor it goes to,
/// the windows under its points (keys: the window named or the focused one; None: no window), and
/// whether it only releases what is held.
pub struct Landing {
    pub test: Option<String>,
    pub wins: Vec<Option<String>>,
    pub release: bool,
}

pub fn landing(app: &App, client: u64, tool: &str, args: &Json) -> Result<Landing, String> {
    let mut a: In = serde_json::from_value(if args.is_null() { json!({}) } else { args.clone() }).map_err(|e| e.to_string())?;
    test_window_keys(app, tool, &mut a);
    let release = matches!(tool, KEY_UP | MOUSE_UP | WAIT);
    let test = if release { None } else { vout::target(app, Some(client), tool, &a)? };
    let mut wins = Vec::new();
    let under = |p: (f64, f64)| window_at(app, p).map(|c| c.address);
    match tool {
        KEY | TYPE | KEY_DOWN => wins.push(a.window.clone().or_else(|| super::wmlayout::active_window(app))),
        CLICK | MOVE | SCROLL | MOUSE_DOWN | DRAG => {
            if a.path.as_ref().is_some_and(|p| !p.is_empty()) {
                return Err("path isn't available with limited access".into());
            }
            match xy(&a) {
                Ok((x, y)) => wins.push(under(point(app, &a, x, y)?)),
                Err(_) => wins.push(cursor_pos(app).and_then(|(x, y)| under((x as f64, y as f64)))),
            }
            if let (Some(tx), Some(ty)) = (a.to_x, a.to_y) {
                wins.push(under(point(app, &a, tx, ty)?));
            }
        }
        _ => {}
    }
    Ok(Landing { test, wins, release })
}

fn window_at(app: &App, (x, y): (f64, f64)) -> Option<crate::wintypes::Client> {
    let (x, y) = (x as i64, y as i64);
    let mut cl = super::wmlayout::clients(app);
    // luneo-wm has no stacking list: fullscreen over floating over tiled, the focused one on top.
    cl.sort_by_key(|c| (c.full.on(), c.floating, c.focus_history == 0));
    // Only what an output shows counts (a zoomed view shows no window-relative places).
    let cl: Vec<_> = cl
        .into_iter()
        .filter_map(|mut c| {
            let (x, y, w, h) = super::wmlayout::visible_rect(app, &c).ok()?;
            (c.at, c.size) = ((x, y), (w, h));
            Some(c)
        })
        .collect();
    topmost_at(cl, |c| super::wmlayout::shown(app, c), (x, y))
}

/// The last (topmost) window of a bottom-first list that is shown and covers the point.
fn topmost_at(cl: Vec<crate::wintypes::Client>, shown: impl Fn(&crate::wintypes::Client) -> bool, (x, y): (i64, i64)) -> Option<crate::wintypes::Client> {
    cl.into_iter().rev().find(|c| {
        c.mapped
            && !c.hidden
            && (shown(c) || c.pinned)
            && (c.at.0..c.at.0 + c.size.0).contains(&x)
            && (c.at.1..c.at.1 + c.size.1).contains(&y)
    })
}

fn drag_step(app: &mut App) {
    let Some(d) = app.cap.ctl.drag.as_mut() else { return };
    d.timer = None;
    d.step += 1;
    let (step, from, to, button, out) = (d.step, d.from, d.to, d.button, d.out.clone());
    let pin = d.pinned.then(|| out.clone());
    if step <= DRAG_STEPS {
        let f = step as f64 / DRAG_STEPS as f64;
        let g = (from.0 + (to.0 - from.0) * f, from.1 + (to.1 - from.1) * f);
        if let Err(e) = move_on(app, pin.as_deref(), g) {
            return drag_end(app, Err(e));
        }
    } else {
        // Release where the last motion went (its output's pointer; a test monitor's own only).
        let target = match pin {
            Some(p) => p,
            None => super::outputs(app).into_iter().find(|o| o.contains(to.0, to.1)).map(|o| o.name).unwrap_or(out),
        };
        match ptr(app, &target) {
            Ok(p) => press(&p, now_ms(), button, false),
            Err(e) => return drag_end(app, Err(e)),
        }
        mark(app);
        return drag_end(app, Ok(String::new()));
    }
    let wait = if step == 1 || step == DRAG_STEPS { DRAG_STEP * 4 } else { DRAG_STEP };
    let t = later(app, wait, drag_step);
    if let Some(d) = app.cap.ctl.drag.as_mut() {
        d.timer = t;
    }
}

/// The pointer that releases a button pressed on `out`: that output's; for a person's output also
/// another of theirs, never a test monitor's; for a test monitor (`virt`) only its own.
fn release_ptr<P: Clone>(ptrs: &HashMap<String, P>, out: &str, virt: bool) -> Option<P> {
    if let Some(p) = ptrs.get(out) {
        return Some(p.clone());
    }
    if virt {
        return None;
    }
    let mut v: Vec<(&String, &P)> = ptrs.iter().filter(|(n, _)| !super::testmon::is_test(n)).collect();
    v.sort_by_key(|(n, _)| n.as_str());
    v.first().map(|(_, p)| (*p).clone())
}

fn drag_end(app: &mut App, r: Result<String, String>) {
    let Some(mut d) = app.cap.ctl.drag.take() else { return };
    if let Some(t) = d.timer.take() {
        app.handle().remove(t);
    }
    // The pointer that pressed; gone with its test monitor (kill switch): nothing to release.
    if r.is_err()
        && let Some(p) = release_ptr(&app.cap.ctl.ptrs, &d.out, d.pinned)
    {
        press(&p, now_ms(), d.button, false);
    }
    if !d.mods.is_empty() {
        let _ = mods_down(app, &d.mods, false);
    }
    if let Some(done) = d.done.take() {
        done(app, r);
    }
}

// ---------------------------------------------------------------------------------------------
// Keyboard

/// Modifier keys of our keymaps: (name, keysym, evdev code, mask bit).
const MODS: [(&str, u32, u32, u32); 4] = [
    ("shift", 0xffe1, 42, 1),
    ("ctrl", 0xffe3, 29, 4),
    ("alt", 0xffe9, 56, 8),
    ("super", 0xffeb, 125, 64),
];

/// luneo_wm_v1 bind modifier bits by [`mod_index`] (shift, ctrl, alt, super).
const BIND_MODS: [u32; 4] =
    [luneo_wmconf::binds::MOD_SHIFT, luneo_wmconf::binds::MOD_CTRL, luneo_wmconf::binds::MOD_ALT, luneo_wmconf::binds::MOD_SUPER];

fn mod_index(name: &str) -> Option<usize> {
    match name.to_ascii_lowercase().as_str() {
        "shift" => Some(0),
        "ctrl" | "control" => Some(1),
        "alt" | "meta" => Some(2),
        "super" | "win" | "logo" | "cmd" | "mod4" => Some(3),
        _ => None,
    }
}

/// A key name or single character → keysym.
fn keysym(name: &str) -> Result<xkb::Keysym, String> {
    let mut chars = name.chars();
    if let (Some(c), None) = (chars.next(), chars.next()) {
        return Ok(char_sym(c));
    }
    let alias = match name.to_ascii_lowercase().as_str() {
        "enter" | "return" => "Return",
        "esc" | "escape" => "Escape",
        "backspace" => "BackSpace",
        "del" | "delete" => "Delete",
        "pgup" | "pageup" => "Prior",
        "pgdn" | "pagedown" => "Next",
        "tab" => "Tab",
        "space" => "space",
        "up" => "Up",
        "down" => "Down",
        "left" => "Left",
        "right" => "Right",
        "home" => "Home",
        "end" => "End",
        "insert" | "ins" => "Insert",
        "plus" => "plus",
        "minus" => "minus",
        _ => name,
    };
    let s = xkb::keysym_from_name(alias, xkb::KEYSYM_NO_FLAGS);
    let s = if s.raw() == 0 { xkb::keysym_from_name(alias, xkb::KEYSYM_CASE_INSENSITIVE) } else { s };
    if s.raw() == 0 { Err(format!("unknown key {name:?}")) } else { Ok(s) }
}

fn char_sym(c: char) -> xkb::Keysym {
    match c {
        '\n' | '\r' => xkb::Keysym::new(0xff0d),
        '\t' => xkb::Keysym::new(0xff09),
        c => xkb::utf32_to_keysym(c as u32),
    }
}

/// "ctrl+shift+t" → (modifier indices, keysym).
fn parse_combo(combo: &str) -> Result<(Vec<usize>, xkb::Keysym), String> {
    let parts: Vec<&str> = if combo == "+" { vec!["+"] } else { combo.split('+').filter(|p| !p.is_empty()).collect() };
    let Some((last, mods)) = parts.split_last() else { return Err("empty key".into()) };
    let mut m = Vec::new();
    for p in mods {
        m.push(mod_index(p).ok_or_else(|| format!("unknown modifier {p:?} in {combo:?}"))?);
    }
    Ok((m, keysym(last)?))
}

/// The keysym name of a lower-case letter's capital (None: not a lower-case letter).
fn upper_name(s: xkb::Keysym) -> Option<String> {
    let c = char::from_u32(xkb::keysym_to_utf32(s))?;
    if !c.is_lowercase() {
        return None;
    }
    let mut up = c.to_uppercase();
    let (u, None) = (up.next()?, up.next()) else { return None };
    let name = xkb::keysym_get_name(xkb::utf32_to_keysym(u as u32));
    (!name.is_empty()).then_some(name)
}

/// Builds a keymap holding the modifiers and `syms`; returns it with keysym → evdev code.
/// `fixed` keys (keysym, code; held down right now) keep their codes. `pref` (keysym → evdev
/// code of the user's own keymap, base level) places a key on the user's code where it is free:
/// Hyprland resolves binds from the key code through ITS keymap, not ours (B-082), so only a
/// key on the user's code triggers a bind.
/// evdev codes of the character keys (digit row, letter rows with their punctuation, the key
/// beside the left shift): handed out first for characters without a code of their own.
const CHAR_CODES: [u32; 48] = [
    2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 30, 31, 32, 33, 34, 35, 36, 37,
    38, 39, 40, 41, 43, 44, 45, 46, 47, 48, 49, 50, 51, 52, 53, 86,
];
/// Codes apps may read as their named key (Escape, Backspace, Tab, Enter, modifiers, function,
/// keypad and navigation keys): handed out last.
const NAMED_CODES: [u32; 44] = [
    1, 14, 15, 28, 29, 42, 54, 56, 57, 58, 59, 60, 61, 62, 63, 64, 65, 66, 67, 68, 69, 70, 87, 88, 96, 97, 98, 99, 100, 102,
    103, 104, 105, 106, 107, 108, 109, 110, 111, 119, 125, 126, 127, 113,
];

fn make_keymap_fixed(
    fixed: &[(u32, u32)],
    syms: &[xkb::Keysym],
    pref: &HashMap<u32, u32>,
) -> Result<(String, HashMap<u32, u32>), String> {
    let mut codes = HashMap::new();
    let mut keycodes = String::new();
    let mut symbols = String::new();
    for (_, sym, code, _) in MODS {
        keycodes.push_str(&format!("<K{0}> = {0};\n", code + 8));
        symbols.push_str(&format!("key <K{}> {{ [ {} ] }};\n", code + 8, xkb::keysym_get_name(xkb::Keysym::new(sym))));
        codes.insert(sym, code);
    }
    for &(sym, code) in fixed {
        if codes.contains_key(&sym) {
            continue;
        }
        keycodes.push_str(&format!("<K{0}> = {0};\n", code + 8));
        symbols.push_str(&format!("key <K{}> {{ [ {} ] }};\n", code + 8, xkb::keysym_get_name(xkb::Keysym::new(sym))));
        codes.insert(sym, code);
    }
    let mut reserved: Vec<u32> = MODS.iter().map(|m| m.2).collect();
    reserved.extend(fixed.iter().map(|f| f.1));
    // The user's codes first, so the free codes handed out below skip them.
    let mut place: Vec<(xkb::Keysym, u32)> = Vec::new();
    for s in syms {
        if codes.contains_key(&s.raw()) || place.iter().any(|(p, _)| p.raw() == s.raw()) {
            continue;
        }
        if let Some(&c) = pref.get(&s.raw())
            && c > 0
            && c + 8 <= 255
            && !reserved.contains(&c)
        {
            reserved.push(c);
            place.push((*s, c));
        }
    }
    // Free codes: the character keys of a keyboard first. Apps such as Chrome treat some codes
    // by their physical meaning whatever the keymap says (code 1 is Escape: a character put
    // there vanished), so Escape, Backspace, Tab, Enter, function and keypad keys come last.
    let mut free = CHAR_CODES.iter().copied().chain((1..=247u32).filter(|c| !CHAR_CODES.contains(c) && !NAMED_CODES.contains(c))).chain(NAMED_CODES.iter().copied());
    for s in syms {
        if codes.contains_key(&s.raw()) {
            continue;
        }
        let code = match place.iter().find(|(p, _)| p.raw() == s.raw()) {
            Some(&(_, c)) => c,
            None => {
                let c = free.by_ref().find(|c| !reserved.contains(c)).ok_or("too many different characters in one call")?;
                reserved.push(c);
                c
            }
        };
        keycodes.push_str(&format!("<K{0}> = {0};\n", code + 8));
        let name = xkb::keysym_get_name(*s);
        if name.is_empty() {
            return Err(format!("no keysym for {:#x}", s.raw()));
        }
        // Lower-case letters get their capital on the shift level (a held shift, games).
        match upper_name(*s) {
            Some(up) => symbols.push_str(&format!("key <K{}> {{ [ {name}, {up} ] }};\n", code + 8)),
            None => symbols.push_str(&format!("key <K{}> {{ [ {name} ] }};\n", code + 8)),
        }
        codes.insert(s.raw(), code);
    }
    let map = format!(
        "xkb_keymap {{\nxkb_keycodes \"luneo\" {{ minimum = 8; maximum = 255;\n{keycodes}}};\nxkb_types \"luneo\" {{ include \"complete\" }};\nxkb_compat \"luneo\" {{ include \"complete\" }};\nxkb_symbols \"luneo\" {{\n{symbols}modifier_map Shift {{ <K50> }};\nmodifier_map Control {{ <K37> }};\nmodifier_map Mod1 {{ <K64> }};\nmodifier_map Mod4 {{ <K133> }};\n}};\n}};\n"
    );
    Ok((map, codes))
}

/// Which of the user's key codes a keymap keeps: all (shortcuts), those of keys without a
/// character (typing), none.
#[derive(Clone, Copy)]
enum Pref {
    User,
    Text,
    None,
}

/// The keymap for `syms` (plus held keys `fixed`). On a test monitor it is a stable one: every
/// printable ASCII character and the usual named keys always at the same codes, other keysyms
/// added after them (B-211 step 4). X apps (Xwayland) apply a new keymap a moment after the
/// keys that follow it, so a per-call keymap lost characters there (as with wtype); plain text
/// now needs no keymap change at all, and a change only adds keys.
fn keymap_for(
    app: &mut App,
    fixed: &[(u32, u32)],
    syms: &[xkb::Keysym],
    pref: Pref,
) -> Result<(String, HashMap<u32, u32>), String> {
    let control = |m: &mut HashMap<u32, u32>| m.retain(|&s, _| xkb::keysym_to_utf32(xkb::Keysym::new(s)) < 0x20);
    if app.cap.ctl.kb_to.is_some() {
        let mut pref = user_codes(app);
        control(&mut pref);
        let mut all = stable_syms();
        for s in syms {
            if !all.iter().any(|a| a.raw() == s.raw()) {
                all.push(*s);
            }
        }
        return make_keymap_fixed(fixed, &all, &pref);
    }
    let pref = match pref {
        Pref::None => HashMap::new(),
        Pref::User => user_codes(app),
        Pref::Text => {
            let mut p = user_codes(app);
            control(&mut p);
            p
        }
    };
    make_keymap_fixed(fixed, syms, &pref)
}

/// The keys a test monitor's keymap always has: printable ASCII, Latin-1, € and the usual named
/// keys (218 of 247 free codes: a call may still add 25 other characters).
fn stable_syms() -> Vec<xkb::Keysym> {
    // Return, BackSpace, Tab, Escape, Delete, Home, arrows, Prior, Next, End, Insert; then F1–F12.
    const NAMED: [u32; 14] =
        [0xff0d, 0xff08, 0xff09, 0xff1b, 0xffff, 0xff50, 0xff51, 0xff52, 0xff53, 0xff54, 0xff55, 0xff56, 0xff57, 0xff63];
    // Latin-1 (umlauts, ß …) and the euro sign too: German text needs no new key either.
    let latin = (0xa0..=0xffu32).chain([0x20ac]);
    (0x20..=0x7eu32).chain(NAMED).chain(0xffbe..=0xffc9).chain(latin).map(xkb::Keysym::new).collect()
}

/// The virtual keyboard with `map` loaded.
/// luneod's virtual keyboard on the person's seat (created on first use, keymap sent later).
fn main_keyboard(app: &mut App) -> Result<ZwpVirtualKeyboardV1, String> {
    if app.cap.ctl.kb.is_none() {
        let mgr = app.cap.ctl.kb_mgr.clone().ok_or("the compositor offers no virtual keyboard")?;
        let seat = app.seat().cloned().ok_or("no seat")?;
        app.cap.ctl.kb = Some(mgr.create_virtual_keyboard(&seat, &app.qh(), GlobalData));
        app.cap.ctl.kb_map.clear();
    }
    Ok(app.cap.ctl.kb.clone().expect("created"))
}

fn keyboard(app: &mut App, map: &str) -> Result<ZwpVirtualKeyboardV1, String> {
    if let Some(out) = app.cap.ctl.kb_to.clone() {
        let t = vout::ready_kb(app, &out)?;
        if t.map != map {
            let fd = keymap_fd(map)?;
            t.kb.keymap(1 /* xkb_v1 */, fd.as_fd(), map.len() as u32 + 1);
            t.map = map.to_string();
        }
        return Ok(t.kb.clone());
    }
    let kb = main_keyboard(app)?;
    if app.cap.ctl.kb_map != map {
        let fd = keymap_fd(map)?;
        kb.keymap(1 /* xkb_v1 */, fd.as_fd(), map.len() as u32 + 1);
        app.cap.ctl.kb_map = map.to_string();
    }
    Ok(kb)
}

/// Presses (`down`) or releases the modifiers with the virtual keyboard.
fn mods_down(app: &mut App, mods: &[usize], down: bool) -> Result<(), String> {
    let fixed = held_keys(app);
    let (map, _) = keymap_for(app, &fixed, &[], Pref::None)?;
    let kb = keyboard(app, &map)?;
    let t = now_ms();
    let base = held_mask(app);
    let mut mask = 0;
    for &i in mods {
        mask |= MODS[i].3;
        kb.key(t, MODS[i].2, down as u32);
    }
    kb.modifiers(if down { mask | base } else { base }, 0, 0, 0);
    mark(app);
    Ok(())
}

/// Sends `seq` (modifier indices + keysym per press) through the virtual keyboard.
fn send_keys(app: &mut App, seq: &[(Vec<usize>, xkb::Keysym)]) -> Result<(), String> {
    send_keys_as(app, seq, false)
}

/// `text`: typing, not shortcuts. Characters then take free character keys instead of the
/// user's codes (those matter only for binds, B-082); keys like Return keep the user's code.
fn send_keys_as(app: &mut App, seq: &[(Vec<usize>, xkb::Keysym)], text: bool) -> Result<(), String> {
    let syms: Vec<xkb::Keysym> = seq.iter().map(|(_, s)| *s).collect();
    let fixed = held_keys(app);
    let (map, codes) = keymap_for(app, &fixed, &syms, if text { Pref::Text } else { Pref::User })?;
    let kb = keyboard(app, &map)?;
    let base = held_mask(app);
    // A new keymap resets the compositor's modifier state: held modifiers again.
    if base != 0 {
        kb.modifiers(base, 0, 0, 0);
    }
    let mut t = now_ms();
    // luneo-wm sends each client the keymap before the first key (A-04): no Shift tap needed.
    for (mods, sym) in seq {
        let code = codes[&sym.raw()];
        let mut mask = 0;
        for &i in mods {
            mask |= MODS[i].3;
            kb.key(t, MODS[i].2, 1);
        }
        if mask != 0 {
            kb.modifiers(mask | base, 0, 0, 0);
        }
        kb.key(t, code, 1);
        kb.key(t + 1, code, 0);
        for &i in mods.iter().rev() {
            // A modifier the agent holds stays down.
            if !app.cap.ctl.held_mods.contains(&i) {
                kb.key(t + 1, MODS[i].2, 0);
            }
        }
        if mask != 0 {
            kb.modifiers(base, 0, 0, 0);
        }
        t += 2;
    }
    mark(app);
    Ok(())
}

/// Presses one combination ("super+shift+b") with the virtual keyboard, for luneo's own use
/// (the panel's lookup replays a bind); no agent grant involved.
pub fn press_combo(app: &mut App, combo: &str) -> Result<(), String> {
    let k = parse_combo(combo)?;
    send_keys(app, &[k])
}

fn keys(app: &mut App, a: &In) -> Result<(String, After), String> {
    let spec = a.keys.as_deref().unwrap_or("").trim();
    if spec.is_empty() {
        return Err("keys missing".into());
    }
    let combos: Vec<&str> = spec.split_whitespace().collect();
    let times = a.repeat.unwrap_or(1).clamp(1, 50);
    // The reply names a repeat (Take 10 #94: "pressed Up" for eight).
    let spec_owned = if times > 1 { format!("{spec} ×{times}") } else { spec.to_string() };
    let mut seq = Vec::new();
    for _ in 0..times {
        for c in &combos {
            seq.push(parse_combo(c)?);
        }
    }
    let shown = spec_owned.as_str();
    if let Some(o) = app.cap.ctl.kb_to.clone() {
        send_keys(app, &seq)?;
        return Ok((format!("pressed {shown} on test monitor {o} (its window with the keyboard focus)"), After::Output(o)));
    }
    // One combination that is a luneo key bind (Super+2, Super+F …): it runs as if typed on the
    // person's keyboard; the virtual keyboard would hand it to the focused app (B-194).
    if a.window.is_none() && seq.len() == 1 && !seq[0].0.is_empty() {
        let (mods, sym) = (&seq[0].0, seq[0].1);
        let bits = mods.iter().fold(0, |b, m| b | BIND_MODS[*m]);
        let code = user_keymap(app).ok().and_then(|k| k.syms.get(&sym.raw()).map(|c| c.0)).unwrap_or(0);
        if crate::wmc::binds::bound(app, bits, sym.raw(), code) && crate::wmc::binds::test_key(app, bits, sym.raw(), code) {
            return Ok((format!("pressed {spec}: ran luneo's key bind on it"), After::Focused));
        }
        // luneo-wm's own keys (Super+1…9, Super+D …) act in luneo-wm before any app sees them,
        // which the virtual keyboard can't reach: the matching app op runs (Take 9 #61).
        if let Some(b) = luneo_wmconf::binds::builtin_bind(bits, sym.raw(), code, false) {
            return stage_key(app, spec, b.action, b.desc);
        }
    }
    if let Some(w) = &a.window
        && !focus_for_keys(app, w)?
    {
        to_window(app, w, &seq)?;
        return Ok((format!("sent {shown} to window {w}"), After::Window(w.clone())));
    }
    frame_for_keys(app, a.window.as_deref());
    send_keys(app, &seq)?;
    if let Some(w) = &a.window {
        return Ok((format!("focused window {w} and pressed {shown} there"), After::Window(w.clone())));
    }
    Ok((format!("pressed {shown} in the focused window"), After::Focused))
}

/// A luneo-wm stage key pressed by an agent: the app op that does the same.
fn stage_key(app: &mut App, spec: &str, action: &str, desc: &str) -> Result<(String, After), String> {
    let n = |p: &str| action.strip_prefix(p).and_then(|n| n.parse::<usize>().ok());
    let (name, params) = if let Some(n) = n("go-") {
        ("app.show", serde_json::json!({ "place": n }))
    } else if let Some(n) = n("beside-") {
        ("app.show", serde_json::json!({ "place": n, "beside": true }))
    } else if action == "dual" {
        ("app.dual", serde_json::json!({}))
    } else {
        return Err(format!("{spec} is luneo-wm's own key ({desc}), which agents can't press: app:show, app:dual and window ops do this"));
    };
    let call = luneo_proto::Call { name: name.into(), params };
    let r = crate::actions::by_agent(|| crate::actions::run(app, call, false, false, true)).map_err(|e| e.message)?;
    Ok((format!("pressed {spec} (luneo-wm: {desc}): {}", r.effect), After::Focused))
}

fn type_text(app: &mut App, a: &In) -> Result<(String, After), String> {
    let text = a.text.as_deref().unwrap_or("");
    if text.is_empty() {
        return Err("text missing".into());
    }
    if text.chars().count() > MAX_TEXT {
        return Err(format!("text too long (≤ {MAX_TEXT} characters per call)"));
    }
    let seq: Vec<(Vec<usize>, xkb::Keysym)> = text.chars().filter(|&c| c != '\r').map(|c| (Vec::new(), char_sym(c))).collect();
    let n = text.chars().count();
    if let Some(o) = app.cap.ctl.kb_to.clone() {
        type_seq(app, seq)?;
        return Ok((format!("typed {n} characters on test monitor {o} (into its window with the keyboard focus)"), After::Output(o)));
    }
    if let Some(w) = &a.window
        && !focus_for_keys(app, w)?
    {
        to_window(app, w, &seq)?;
        return Ok((format!("typed {n} characters into window {w}"), After::Window(w.clone())));
    }
    frame_for_keys(app, a.window.as_deref());
    type_seq(app, seq)?;
    if let Some(w) = &a.window {
        return Ok((format!("focused window {w} and typed {n} characters there"), After::Window(w.clone())));
    }
    Ok((format!("typed {n} characters into the focused window"), After::Focused))
}

/// Types `text` into the focused window through the virtual keyboard (dictation): no agent
/// checks, no frame.
pub fn type_focused(app: &mut App, text: &str) -> Result<(), String> {
    let seq: Vec<(Vec<usize>, xkb::Keysym)> = text.chars().filter(|&c| c != '\r').map(|c| (Vec::new(), char_sym(c))).collect();
    type_seq(app, seq)
}

/// Presses `key` (a key name such as "BackSpace") `n` times in the focused window.
pub fn press_focused(app: &mut App, key: &str, n: usize) -> Result<(), String> {
    let k = parse_combo(key)?;
    type_seq(app, vec![k; n])
}

fn type_seq(app: &mut App, seq: Vec<(Vec<usize>, xkb::Keysym)>) -> Result<(), String> {
    // One keymap holds the character keys (48): texts with more different characters go in
    // chunks.
    let mut chunk: Vec<(Vec<usize>, xkb::Keysym)> = Vec::new();
    let mut distinct = std::collections::HashSet::new();
    for k in seq {
        if distinct.insert(k.1.raw()) && distinct.len() > 40 {
            send_keys_as(app, &chunk, true)?;
            chunk.clear();
            distinct.clear();
            distinct.insert(k.1.raw());
        }
        chunk.push(k);
    }
    send_keys_as(app, &chunk, true)
}

// ---------------------------------------------------------------------------------------------
// Keys to a window without focus (luneo-wm window route, v23)

/// keysym → evdev code of the keys on the user's base level (for [`make_keymap_fixed`]).
fn user_codes(app: &mut App) -> HashMap<u32, u32> {
    match user_keymap(app) {
        Ok(km) => km.syms.iter().filter(|(_, v)| v.1 == 0).map(|(&s, &(code, _))| (s, code - 8)).collect(),
        Err(_) => HashMap::new(),
    }
}

/// keysym → (keycode, level) of a keymap by names (empty ones are left to libxkbcommon's
/// XKB_DEFAULT_*, like luneo-wm does), for layout index `idx`.
fn keymap_syms(layout: &str, variant: &str, options: &str, idx: u32) -> Result<HashMap<u32, (u32, u32)>, String> {
    let ctx = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    let opts = (!options.is_empty()).then(|| options.to_string());
    let km = xkb::Keymap::new_from_names(&ctx, "", "", layout, variant, opts, xkb::KEYMAP_COMPILE_NO_FLAGS)
        .ok_or_else(|| format!("cannot compile keymap {layout} {variant}"))?;
    let mut syms = HashMap::new();
    let (min, max) = (km.min_keycode().raw(), km.max_keycode().raw());
    for code in min..=max {
        let kc = xkb::Keycode::new(code);
        let li = idx.min(km.num_layouts_for_key(kc).saturating_sub(1));
        for level in 0..km.num_levels_for_key(kc, li).min(4) {
            for s in km.key_get_syms_by_level(kc, li, level) {
                // Prefer the lowest level and the main block (lowest keycode) for each keysym.
                syms.entry(s.raw()).or_insert((code, level));
            }
        }
    }
    Ok(syms)
}

/// The user's main keyboard keymap (for keycodes and levels).
fn user_keymap(app: &mut App) -> Result<&UserKeymap, String> {
    // luneo-wm's keymap is `[input]` (layout 0 is the active one: it has no layout switch yet).
    let i = &app.core.config.input;
    let (layout, variant, options, idx) = (i.kb_layout.clone(), i.kb_variant.clone(), i.kb_options.clone(), 0);
    let id = format!("{layout}|{variant}|{options}|{idx}");
    if app.cap.ctl.user_km.as_ref().is_none_or(|k| k.id != id) {
        let syms = keymap_syms(&layout, &variant, &options, idx)?;
        app.cap.ctl.user_km = Some(UserKeymap { id, syms });
    }
    Ok(app.cap.ctl.user_km.as_ref().expect("set"))
}

/// Text and then key combos ("escape", "return") to a window without focusing it, for luneo's
/// own use (agent cards, M14c); no agent grant involved.
pub fn window_input(app: &mut App, addr: &str, text: &str, keys: &[&str]) -> Result<(), String> {
    let mut seq: Vec<(Vec<usize>, xkb::Keysym)> = text.chars().map(|c| (Vec::new(), char_sym(c))).collect();
    for k in keys {
        seq.push(parse_combo(k)?);
    }
    // The focused one takes them from the virtual keyboard like the user's own (dictation into
    // the agent's terminal); others through luneo-wm's window route (to_window).
    if super::wmlayout::active_window(app).as_deref() == Some(addr) {
        let to = app.cap.ctl.kb_to.take();
        let r = type_seq(app, seq);
        app.cap.ctl.kb_to = to;
        return r;
    }
    to_window(app, addr, &seq)
}

/// Keys for window `addr`: a window on screen gets the keyboard focus first (the agent's, without
/// a camera flight) and the keys go through the virtual keyboard like the user's own. Returns
/// false when the keys must go by `to_window` instead (no camera shows the window).
fn focus_for_keys(app: &mut App, addr: &str) -> Result<bool, String> {
    let c = super::wmlayout::client(app, addr).ok_or_else(|| format!("no window {addr}"))?;
    if !super::wmlayout::shown(app, &c) {
        return Ok(false);
    }
    if super::wmlayout::active_window(app).as_deref() == Some(addr) {
        return Ok(true);
    }
    if crate::card::is_open(app) {
        return Err("not done: luneo's panel is open and holds the keyboard; close it (panel_hide) before sending keys to a window".into());
    }
    // Focusing flies the camera and would close the map: refuse rather than move the user's view.
    if super::wmlayout::zoomed(app) {
        return Err("not done: the map or overview is open and focusing the window would close it; close it first or focus the window yourself".into());
    }
    let id = u32::from_str_radix(addr.trim_start_matches("0x"), 16).map_err(|_| format!("no window {addr}"))?;
    if app.core.wm.wm.is_none() {
        return Err("luneo-wm is not connected".into());
    }
    // The agent's focus, not the person's: no camera flight to a window on screen.
    crate::wmc::focus_window_quiet(app, id);
    Ok(true)
}

/// A short frame around the window keyboard input goes to (show_pointer), not again for the
/// same window within [`KEY_FRAME_AGAIN`]; none while a luneo surface has the keyboard.
fn frame_for_keys(app: &mut App, addr: Option<&str>) {
    // The focus change may fly the camera: the window's place is only known after the landing
    // camera event (looked at every 60 ms, for up to 1.5 s).
    wait_frame(app, addr.map(str::to_string), 25);
}

fn wait_frame(app: &mut App, addr: Option<String>, tries: u32) {
    later(app, Duration::from_millis(60), move |app| {
        if crate::wmc::flying(&app.core.wm) && tries > 0 {
            wait_frame(app, addr, tries - 1);
        } else {
            frame_for_keys_now(app, addr.as_deref());
        }
    });
}

fn frame_for_keys_now(app: &mut App, addr: Option<&str>) {
    if !crate::optional::switch(app, "access", "show_pointer") || crate::card::is_open(app) {
        return;
    }
    let Some(addr) = addr.map(str::to_string).or_else(|| super::wmlayout::active_window(app)) else { return };
    if app.cap.ctl.key_frame.as_ref().is_some_and(|(w, t)| *w == addr && t.elapsed() < KEY_FRAME_AGAIN) {
        return;
    }
    let Some(c) = super::wmlayout::client(app, &addr).filter(|c| !c.hidden) else { return };
    let Ok((x, y, w, h)) = super::wmlayout::visible_rect(app, &c) else { return };
    app.cap.ctl.key_frame = Some((addr, Instant::now()));
    show_frame(app, (x as f64, y as f64, w as f64, h as f64));
}

// ---------------------------------------------------------------------------------------------
// Visible pointer (show_pointer)

/// Where a pointer action glides along (from the pointer through `path` to the target) and in
/// how many steps: when the setting is on (or the agent set duration_ms / path), all points on
/// the user's screens and the way long enough.
fn glide_target(app: &App, tool: &str, a: &In) -> Result<Option<(Vec<(f64, f64)>, u32)>, String> {
    let asked = a.duration_ms.is_some() || a.path.as_ref().is_some_and(|p| !p.is_empty());
    if tool != MOVE && a.path.is_some() {
        return Err("path only works with mouse:move".into());
    }
    if !matches!(tool, CLICK | MOVE | SCROLL | DRAG | MOUSE_DOWN) || !(crate::optional::switch(app, "access", "show_pointer") || asked) {
        return Ok(None);
    }
    let Ok((x, y)) = xy(a) else { return Ok(None) };
    let to = point(app, a, x, y)?;
    let Some((cx, cy)) = cursor_pos(app) else { return Ok(None) };
    let mut pts = vec![(cx as f64, cy as f64)];
    for [px, py] in a.path.iter().flatten() {
        pts.push(point(app, a, *px, *py)?);
    }
    pts.push(to);
    if pts.iter().any(|p| super::testmon::contains(app, p.0, p.1)) {
        return Ok(None);
    }
    let len = path_len(&pts);
    let n = match a.duration_ms {
        Some(ms) => ((ms.clamp(0.0, GLIDE_MAX_MS) / GLIDE_STEP.as_millis() as f64).round() as u32).max(1),
        // 8–22 steps of 16 ms: short hops are quick, a long way takes about a third of a second.
        None => ((len / 60.0).round() as u32).clamp(8, 22),
    };
    Ok((len > 24.0 || asked).then_some((pts, n)))
}

/// The longest glide an agent may ask for.
const GLIDE_MAX_MS: f64 = 10_000.0;

fn path_len(pts: &[(f64, f64)]) -> f64 {
    pts.windows(2).map(|w| ((w[1].0 - w[0].0).powi(2) + (w[1].1 - w[0].1).powi(2)).sqrt()).sum()
}

/// The point at fraction `f` (0–1) of the way along a polyline.
fn along(pts: &[(f64, f64)], f: f64) -> (f64, f64) {
    let total = path_len(pts);
    let mut left = total * f.clamp(0.0, 1.0);
    for w in pts.windows(2) {
        let d = ((w[1].0 - w[0].0).powi(2) + (w[1].1 - w[0].1).powi(2)).sqrt();
        if left <= d && d > 0.0 {
            let t = left / d;
            return (w[0].0 + (w[1].0 - w[0].0) * t, w[0].1 + (w[1].1 - w[0].1) * t);
        }
        left -= d;
    }
    *pts.last().expect("a glide has points")
}

fn glide_step(app: &mut App, i: u32, n: u32, pts: std::rc::Rc<Vec<(f64, f64)>>, then: Box<dyn FnOnce(&mut App)>) {
    let f = i as f64 / n as f64;
    let e = f * f * (3.0 - 2.0 * f);
    let g = along(&pts, e);
    if i >= n || move_to(app, g).is_err() || app.cap.agent.grants.is_empty() {
        return then(app);
    }
    let mut then = Some(then);
    let t = later(app, GLIDE_STEP, move |app| {
        if let Some(f) = then.take() {
            glide_step(app, i + 1, n, pts, f);
        }
    });
    if t.is_none() {
        app.cap.ctl.gliding = false;
    }
}

/// The name of the agent in control, beside the pointer at `g` (global logical).
fn show_tag(app: &mut App, (gx, gy): (f64, f64)) {
    if !crate::optional::switch(app, "access", "show_pointer") {
        return;
    }
    let Some(o) = super::outputs(app).into_iter().find(|o| o.contains(gx, gy)) else { return };
    if super::testmon::is_test(&o.name) {
        return;
    }
    let names = app.cap.agent.visible_names();
    let name = if names.is_empty() { "agent".to_string() } else { names.join(", ") };
    let t = app.theme;
    let tw = app.measure(1.0, |_, c| c.measure(&name, pill_font(&t)));
    let h = (t.fs_small * 1.9).round();
    let w = (tw + h).ceil();
    let x = (gx - o.x + 16.0).min(o.w - w as f64).max(0.0);
    let y = (gy - o.y + 20.0).min(o.h - h as f64).max(0.0);
    let spec = Spec {
        layer: Layer::Overlay,
        anchor: Anchor::TOP | Anchor::LEFT,
        size: (w as u32, h as u32),
        margin: [y.round() as i32, 0, 0, x.round() as i32],
        keyboard: KeyboardInteractivity::None,
        input: false,
        namespace: "luneo-capture",
        output: Some(o.name.clone()),
        tiny: false,
    };
    if app.cap.ctl.tag.as_deref() != Some(name.as_str()) {
        app.cap.ctl.tag_drawn = None;
    }
    app.cap.ctl.tag = Some(name);
    app.place(Role::AgentTag, spec);
    if app.is_mapped(&Role::AgentTag) && app.cap.ctl.tag_drawn != app.cap.ctl.tag {
        draw_tag(app);
    }
    if let Some(t) = app.cap.ctl.tag_timer.take() {
        app.handle().remove(t);
    }
    app.cap.ctl.tag_timer = later(app, TAG_HOLD, |app| {
        app.cap.ctl.tag_timer = None;
        app.cap.ctl.tag = None;
        app.cap.ctl.tag_drawn = None;
        app.unmap(&Role::AgentTag);
    });
}

fn draw_tag(app: &mut App) {
    let Some(name) = app.cap.ctl.tag.clone() else { return };
    app.cap.ctl.tag_drawn = Some(name.clone());
    let t = app.theme;
    app.present(&Role::AgentTag, move |_, c, w, h| {
        c.rrect(0.0, 0.0, w, h, h / 2.0, t.accent);
        c.text(h / 2.0, h / 2.0, &name, pill_font(&t), t.on_accent);
        Hits::default()
    });
}

/// Keys to a window without the focus (luneo_wm_v1 v23 route_virtual_keyboard_window, B-155):
/// luneod's virtual keyboard is routed into the window, types, and goes back to the person's
/// seat; luneo-wm handles the requests in order, so no key reaches another window.
fn to_window(app: &mut App, addr: &str, seq: &[(Vec<usize>, xkb::Keysym)]) -> Result<(), String> {
    if super::wmlayout::client(app, addr).is_none() {
        return Err(format!("no window {addr}"));
    }
    let id = addr.strip_prefix("0x").and_then(|h| u32::from_str_radix(h, 16).ok()).ok_or_else(|| format!("no window {addr}"))?;
    let Some(wm) = app.core.wm.wm.clone().filter(|w| w.version() >= 23) else {
        return Err("this luneo-wm sends no keys to a window without focus (needs luneo_wm_v1 v23: luneo restart-wm)".into());
    };
    if app.cap.ctl.kb_to.is_some() {
        return Err("keys go to the test monitor now: focus its window instead".into());
    }
    // The route before the first key (type_seq sends the keymap, then the keys), back after.
    let pid = main_keyboard(app)?.id().protocol_id();
    wm.route_virtual_keyboard_window(pid, id);
    let r = type_seq(app, seq.to_vec());
    wm.route_virtual_keyboard_window(pid, 0);
    app.flush_wayland();
    r
}

// ---------------------------------------------------------------------------------------------
// Human priority

pub struct AgentIdle;

impl Dispatch2<ExtIdleNotificationV1, App> for AgentIdle {
    fn event(&self, app: &mut App, _: &ExtIdleNotificationV1, e: ext_idle_notification_v1::Event, _: &Connection, _: &QueueHandle<App>) {
        match e {
            ext_idle_notification_v1::Event::Idled => idle_event(app, true),
            ext_idle_notification_v1::Event::Resumed => idle_event(app, false),
            _ => {}
        }
    }
}

fn idle_event(app: &mut App, idled: bool) {
    let c = &mut app.cap.ctl;
    if !idled {
        if c.last_inject.is_some_and(|t| t.elapsed() < OWN_ECHO) {
            return;
        }
        if !c.human {
            c.human_since = Some(Instant::now());
        }
        c.human = true;
        c.human_seen += 1;
        c.pause_end = None;
        if let Some(t) = c.pause_timer.take() {
            app.handle().remove(t);
        }
        // The user takes over: nothing the agent holds stays down.
        release_all(app);
        if std::env::var_os("LUNEO_AGENT_DEBUG").is_some() {
            eprintln!("luneod: agent input paused (user input)");
        }
    } else if c.human {
        c.human = false;
        let rest = HUMAN_PAUSE.saturating_sub(Duration::from_millis(IDLE_MS as u64));
        c.pause_end = Some(Instant::now() + rest);
        let t = later(app, rest, |app| {
            app.cap.ctl.pause_timer = None;
            refresh_pill(app);
        });
        app.cap.ctl.pause_timer = t;
    } else {
        return;
    }
    refresh_pill(app);
}

// ---------------------------------------------------------------------------------------------
// Grant lifecycle, pill, kill switch

/// Brings the pill, idle watch and expiry timer in line with the grants.
pub fn sync(app: &mut App) {
    let next = app.cap.agent.expire();
    // Test monitors live as long as their agent's grant (closed connections: see testmon).
    super::testmon::prune(app);
    // The agents column names each session's grant.
    let mut marks: Vec<(Option<i32>, String)> = app.cap.agent.grants.values().map(|g| (g.pid, g.scope.name())).collect();
    marks.sort();
    if marks != app.cap.ctl.column_marks {
        app.cap.ctl.column_marks = marks;
        if crate::card::is_open(app) {
            crate::card::refresh(app);
        }
    }
    if let Some(t) = app.cap.ctl.expiry_timer.take() {
        app.handle().remove(t);
    }
    let Some(next) = next else { return teardown(app) };
    if app.cap.ctl.idle.is_none() {
        app.cap.ctl.idle = app.input_idle_notification(IDLE_MS, AgentIdle);
    }
    app.cap.ctl.expiry_timer = later(app, next + Duration::from_secs(1), |app| {
        app.cap.ctl.expiry_timer = None;
        sync(app);
    });
    refresh_pill(app);
}

fn teardown(app: &mut App) {
    release_all(app);
    drag_end(app, Err("stopped".into()));
    let c = &mut app.cap.ctl;
    for (_, p) in c.ptrs.drain() {
        p.destroy();
    }
    if let Some(kb) = c.kb.take() {
        kb.destroy();
    }
    for (_, t) in c.test_kbs.drain() {
        t.kb.destroy();
    }
    let waiting = std::mem::take(&mut c.kb_wait);
    c.kb_to = None;
    c.kb_map.clear();
    if let Some(n) = c.idle.take() {
        n.destroy();
    }
    c.human = false;
    c.on_test = false;
    c.pause_end = None;
    if let Some(t) = c.pause_timer.take() {
        app.handle().remove(t);
    }
    hide_pills(app);
    hide_ring(app);
    for (_, done) in waiting {
        done(app, Err("not done: the user stopped the agents".into()));
    }
}

/// Kill switch: every grant ends and its connection is never asked again; a running palette AI
/// request is cancelled with its processes. Returns how many agents were stopped.
pub fn stop(app: &mut App) -> usize {
    if app.core.ai.session.as_ref().is_some_and(|s| s.busy.is_some()) {
        crate::ai::cancel_as(app, "stopped with the kill switch");
    }
    // Agent recordings end with the kill switch too.
    if app.cap.video.rec.as_ref().is_some_and(|r| r.agent.is_some()) {
        super::video::stop(app);
    }
    let ids: Vec<u64> = app.cap.agent.grants.keys().copied().collect();
    for id in &ids {
        app.cap.agent.revoked.insert(*id);
    }
    app.cap.agent.grants.clear();
    super::testmon::remove_all(app);
    sync(app);
    ids.len()
}

/// How long the pill shows an agent's action.
const ACT_SHOW: Duration = Duration::from_secs(2);

/// An agent with a grant is about to run `tool`: the pill on the affected monitor names it.
pub fn acting(app: &mut App, client: u64, tool: &str, args: &Json) {
    let who = app.cap.agent.grants.get(&client).map(|g| g.agent.clone()).unwrap_or_else(|| "agent".into());
    let (what, out) = act_text(app, tool, args);
    if let Some(o) = out.as_ref().filter(|o| !super::testmon::is_test(o)) {
        app.cap.ctl.agent_out.insert(client, o.clone());
    }
    // A test monitor agent's actions stay off the user's monitors (no pill): only the activity log.
    if app.cap.agent.grants.get(&client).is_some_and(|g| !g.on_user_screens()) {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
        app.cap.ctl.activity.push_back((now, who.clone(), what));
        if app.cap.ctl.activity.len() > 60 {
            app.cap.ctl.activity.pop_front();
        }
        app.cap.ctl.inject_by = Some(who);
        return;
    }
    if tool == super::testmon::TOOL {
        app.cap.ctl.on_test = true;
    } else if let Some(o) = &out {
        app.cap.ctl.on_test = super::testmon::is_test(o);
    }
    // Nothing is drawn on test monitors: their actions show where the user looks.
    // The focus may sit on the test monitor for the moment of the action: then the first of the
    // user's monitors.
    let out = out
        .filter(|o| !super::testmon::is_test(o))
        .or_else(|| super::focused_output(app).filter(|o| !super::testmon::is_test(o)))
        .or_else(|| app.user_output_names().into_iter().next());
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
    app.cap.ctl.activity.push_back((now, who.clone(), what.clone()));
    if app.cap.ctl.activity.len() > 60 {
        app.cap.ctl.activity.pop_front();
    }
    app.cap.ctl.inject_by = Some(who.clone());
    if let Some(o) = &out {
        let cmd = crate::ai::surface::public_name(tool).unwrap_or_else(|| tool.replace('_', " "));
        app.cap.ctl.last_cmd.insert(o.clone(), (cmd, what.clone()));
    }
    app.cap.ctl.act = Some((format!("{who} · {what}"), out, Instant::now()));
    if let Some(t) = app.cap.ctl.act_timer.take() {
        app.handle().remove(t);
    }
    app.cap.ctl.act_timer = later(app, ACT_SHOW, |app| {
        app.cap.ctl.act_timer = None;
        app.cap.ctl.act = None;
        refresh_pill(app);
    });
    refresh_pill(app);
}

/// An agent clicked with shift held just now (its release reaches luneo's surface after the
/// modifier went up again).
pub fn shift_clicked(app: &App) -> bool {
    app.cap.ctl.shift_click.is_some_and(|t| t.elapsed() < Duration::from_millis(800))
}

/// The user's monitor connection `client`'s last own action touched, if it still exists.
pub fn agent_output(app: &App, client: u64) -> Option<String> {
    let o = app.cap.ctl.agent_out.get(&client)?;
    super::outputs(app).iter().any(|x| &x.name == o).then(|| o.clone())
}

/// A short description of a tool call and the monitor it touches.
fn act_text(app: &App, tool: &str, args: &Json) -> (String, Option<String>) {
    let win = args["window"].as_str().and_then(|a| {
        let c = super::wmlayout::client(app, a)?;
        let out = Some(c.output.clone()).filter(|o| !o.is_empty());
        Some((if c.class.is_empty() { "a window".to_string() } else { c.class }, out))
    });
    let in_win = |verb: &str| match &win {
        Some((class, _)) => format!("{verb} in {class}"),
        None => verb.to_string(),
    };
    let arg = |k: &str| args[k].as_str().map(|v| v.chars().take(40).collect::<String>()).unwrap_or_default();
    let what = match tool {
        CLICK | MOUSE_DOWN | MOUSE_UP => in_win("clicks"),
        DRAG => in_win("drags"),
        SCROLL => in_win("scrolls"),
        MOVE => "moves the pointer".into(),
        KEY | KEY_DOWN => format!("{} {}", in_win("presses"), arg("keys")),
        KEY_UP => format!("releases {}", arg("keys")),
        // The count, not the text: an agent may type a password.
        TYPE => in_win(&format!("types {} characters", args["text"].as_str().map_or(0, |t| t.chars().count()))),
        WAIT => "waits".into(),
        super::launch::EXEC => {
            let cmd = arg("cmd");
            format!("starts {}", std::path::Path::new(&cmd).file_name().and_then(|f| f.to_str()).unwrap_or("a program"))
        }
        "app_launch" => format!("starts {}", arg("id")),
        "app_run" => {
            let cmd = args["command"].as_str().unwrap_or("");
            let prog = cmd.split_whitespace().find(|w| !w.contains('=')).unwrap_or("a program");
            format!("starts {}", screen_text(prog))
        }
        super::clip::READ => "reads the clipboard".into(),
        super::clip::SET => "sets the clipboard".into(),
        super::watch::RECORD => "records the screen".into(),
        super::watch::ASK => "asks the palette AI".into(),
        super::testmon::TOOL => "uses its test monitor".into(),
        t if t.starts_with("screen_") => "looks at the screen".into(),
        crate::a11y::TREE | crate::a11y::FIND => in_win("reads"),
        crate::a11y::ACT => match args["action"].as_str() {
            Some("set_text" | "insert_text") => in_win("fills in a field"),
            Some("set_value") => in_win("sets a value"),
            Some("select" | "deselect") => in_win("selects"),
            Some("focus") => in_win("focuses an element"),
            Some("scroll") => in_win("scrolls"),
            _ => in_win("presses"),
        },
        "window_close" => format!("closes {}", win.as_ref().map_or("a window", |w| w.0.as_str())),
        t if t.starts_with("window_") => format!("arranges {}", win.as_ref().map_or("a window", |w| w.0.as_str())),
        _ => brief_args(args),
    };
    let out = win
        .and_then(|w| w.1)
        .or_else(|| args["output"].as_str().or(args["monitor"].as_str()).filter(|o| !o.is_empty()).map(str::to_string))
        .or_else(|| {
            // A ref: the monitor its spot lies on.
            let (x, y) = crate::card::ref_point(app, args["ref"].as_str()?).ok()?;
            super::outputs(app).into_iter().find(|o| o.contains(x, y)).map(|o| o.name)
        })
        .or_else(|| {
            // Global coordinates: the monitor under them.
            let (x, y) = (args["x"].as_f64()?, args["y"].as_f64()?);
            (is_tool(tool) && args["global"] == true).then(|| super::outputs(app).into_iter().find(|o| o.contains(x, y)).map(|o| o.name)).flatten()
        })
        .or_else(|| (is_tool(tool) && args["global"] != true).then(|| after_output(app, &After::Seen)).flatten());
    (what, out)
}

/// Text for the screen (pill, recordings): no absolute paths. Every path-like word becomes its
/// file name (`/home/user/x/run.sh --fast` → `run.sh --fast`).
pub(crate) fn screen_text(s: &str) -> String {
    s.split(' ')
        .map(|w| {
            // A path starts at a '/' or '~' that doesn't continue a word (`a/b` stays).
            let start = w.char_indices().find(|&(i, c)| (c == '/' || c == '~') && !w[..i].chars().next_back().is_some_and(|p| p.is_alphanumeric() || p == '.' || p == '_' || p == '-'));
            let (pre, rest) = w.split_at(start.map_or(w.len(), |(i, _)| i));
            if rest.starts_with('/') || rest.starts_with("~/") {
                let name = rest.trim_end_matches('/').rsplit('/').next().unwrap_or("");
                format!("{pre}{}", if name.is_empty() || name == "~" { "~" } else { name })
            } else {
                w.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// A call's parameters in a few words for the pill (`mode=setup query=screensaver`): strings
/// and numbers only, `op` left out (it is in the command name).
fn brief_args(args: &Json) -> String {
    let Some(o) = args.as_object() else { return String::new() };
    let mut parts = Vec::new();
    // Secrets never reach the screen (network:connect password …).
    const HIDDEN: [&str; 6] = ["password", "passphrase", "psk", "secret", "token", "pin"];
    for (k, v) in o.iter().filter(|(k, _)| k.as_str() != "op" && !HIDDEN.iter().any(|h| k.to_lowercase().contains(h))) {
        let v = match v {
            Json::String(s) => {
                let s: String = screen_text(s).chars().take(24).collect();
                if s.contains(' ') { format!("\"{s}\"") } else { s }
            }
            Json::Number(n) => n.to_string(),
            Json::Bool(b) => b.to_string(),
            _ => continue,
        };
        parts.push(format!("{k}={v}"));
        if parts.len() == 3 {
            break;
        }
    }
    parts.join(" ")
}

/// What a pill on one monitor shows: who has control and the last command there.
#[derive(Clone, Debug, PartialEq)]
struct Pill {
    who: String,
    paused: bool,
    /// The agents work on their test monitor (the user's input doesn't pause them there).
    test: bool,
    /// Public tool name (`mouse:click`) and what it does (`clicks in kitty`); None: no call yet.
    cmd: Option<(String, String)>,
    /// The command is running or just ran (first seconds): drawn in the accent colour.
    fresh: bool,
}

fn pill_view(app: &App, out: &str) -> Pill {
    let names = app.cap.agent.visible_names();
    let fresh = app.cap.ctl.act.as_ref().is_some_and(|(_, o, _)| o.as_deref() == Some(out));
    let test = app.cap.ctl.on_test;
    Pill { who: names.join(", "), paused: paused(app) && !test, test, cmd: app.cap.ctl.last_cmd.get(out).cloned(), fresh }
}

impl Pill {
    fn status(&self) -> &'static str {
        if self.test {
            "works on its test monitor"
        } else if self.paused {
            "paused while you work"
        } else {
            "has control"
        }
    }

    fn second(&self) -> (String, String) {
        match &self.cmd {
            Some((c, w)) => (c.clone(), w.clone()),
            None => (String::new(), "click to stop · Super+Ctrl+Esc".into()),
        }
    }
}

fn pill_font(t: &crate::theme::Theme) -> Font {
    Font { family: t.font_ui, size: t.fs_small, weight: 400 }
}

fn pill_name_font(t: &crate::theme::Theme) -> Font {
    Font { family: t.font_ui, size: t.fs_body, weight: t.weight_strong }
}

fn pill_cmd_font(t: &crate::theme::Theme) -> Font {
    Font { family: t.font_num, size: t.fs_small, weight: 600 }
}

/// Label of the pill's button that brings hidden test monitor previews back.
const PREVIEW_CHIP: &str = "show test monitor";
/// Pill width bounds (logical): the command line is cut to fit.
const PILL_MIN_W: f32 = 300.0;
const PILL_MAX_W: f32 = 560.0;

/// Pill size (logical), with or without the preview button; returns (w, h, chip w).
fn pill_size(app: &mut App, p: &Pill, chip: bool) -> (u32, u32, f32) {
    let t = app.theme;
    let (cmd, what) = p.second();
    let l1 = app.measure(1.0, |_, c| c.measure(&p.who, pill_name_font(&t)) + 10.0 + c.measure(p.status(), pill_font(&t)));
    let l2 = app.measure(1.0, |_, c| if cmd.is_empty() { 0.0 } else { c.measure(&cmd, pill_cmd_font(&t)) + 10.0 } + c.measure(&what, pill_font(&t)));
    let h = (t.fs_body * 1.5 + t.fs_small * 1.5 + 18.0).round();
    let cw = if chip { app.measure(1.0, |_, c| c.measure(PREVIEW_CHIP, pill_font(&t))) + 28.0 } else { 0.0 };
    // Dot column on the left, padding on the right.
    let text_w = l1.max(l2).clamp(PILL_MIN_W - 64.0, PILL_MAX_W - 64.0);
    ((text_w + 64.0 + cw).ceil() as u32, h as u32, cw)
}

/// A preview was hidden or shown again: the pills offer or drop their button.
pub fn previews_changed(app: &mut App) {
    refresh_pill(app);
}

/// A recording started or ended: the pills move out of (or back into) the recorded area.
pub(crate) fn recording_changed(app: &mut App) {
    refresh_pill(app);
    // Toasts on screen leave the recorded monitor as well.
    app.items_changed(None);
}

/// Pills on every monitor (the user may be looking at any of them). A pill is only redrawn
/// when its text changes.
fn refresh_pill(app: &mut App) {
    if app.cap.agent.grants.is_empty() || !app.ready() {
        return;
    }
    // Agents only on their test monitor show in the panel's agents column, not as a pill (B-187).
    if app.cap.agent.visible_names().is_empty() {
        return hide_pills(app);
    }
    let t = app.theme;
    let mut outs = app.user_output_names();
    // Keep out of a running recording (the pill and its absolute command lines ended up in every
    // take); where every monitor is recorded the pill stays: the user must see who has control.
    let chip0 = super::preview::any_hidden(app);
    let geo = super::user_outputs(app);
    let free: Vec<String> = outs
        .iter()
        .filter(|o| {
            let view = pill_view(app, o);
            let (w, h, _) = pill_size(app, &view, chip0);
            let rect = match pill_slot(app, o, h) {
                Some((x, y, w)) => (x as f64, y as f64, w as f64, h as f64),
                None => {
                    let ow = geo.iter().find(|g| &g.name == *o).map_or(0.0, |g| g.w);
                    ((ow - w as f64) / 2.0, (t.pad * 1.5) as f64, w as f64, h as f64)
                }
            };
            !super::video::records(app, o, rect)
        })
        .cloned()
        .collect();
    if !free.is_empty() {
        outs = free;
    }
    for r in app.roles() {
        if let Role::AgentPill(o) = &r
            && !outs.contains(o)
        {
            app.unmap(&r);
            app.cap.ctl.pill_drawn.remove(o);
        }
    }
    let chip = super::preview::any_hidden(app);
    for out in outs {
        let view = pill_view(app, &out);
        let active = !view.paused;
        let (w, h, _) = pill_size(app, &view, chip);
        // In the frame's column above its bottom block; on a monitor without one, top centre.
        let slot = pill_slot(app, &out, h);
        let (anchor, size, margin) = match slot {
            Some((x, y, sw)) => (Anchor::TOP | Anchor::LEFT, (sw as u32, h), [y as i32, 0, 0, x as i32]),
            None => (Anchor::TOP, (w, h), [(t.pad * 1.5) as i32, 0, 0, 0]),
        };
        let spec = Spec {
            layer: Layer::Overlay,
            anchor,
            size,
            margin,
            keyboard: KeyboardInteractivity::None,
            input: true,
            namespace: "luneo-capture",
            output: Some(out.clone()),
            tiny: false,
        };
        let role = Role::AgentPill(out.clone());
        let was = app.is_mapped(&role);
        app.place(role.clone(), spec);
        let key = (view, active, chip);
        if app.is_mapped(&role) && (!was || app.cap.ctl.pill_drawn.get(&out) != Some(&key)) {
            draw_pill(app, &role);
        }
    }
    crate::frame::pills_changed(app);
}

/// The agent pill's place in `out`'s frame column: above the recording pill when that is there.
fn pill_slot(app: &App, out: &str, h: u32) -> Option<(f32, f32, f32)> {
    let rec = Role::RecPill(out.to_string());
    let above = if app.is_mapped(&rec) { app.surface_size(&rec).map_or(0.0, |s| s.1 as f32 + 8.0) } else { 0.0 };
    crate::frame::pill_slot(app, out, h as f32, above)
}

/// The frame's bottom block moved: the pills follow it.
pub(crate) fn frame_moved(app: &mut App) {
    refresh_pill(app);
}

fn hide_pills(app: &mut App) {
    for r in app.roles() {
        if matches!(r, Role::AgentPill(_)) {
            app.unmap(&r);
        }
    }
    crate::frame::pills_changed(app);
    app.cap.ctl.pill_drawn.clear();
    app.cap.ctl.last_cmd.clear();
    app.cap.ctl.act = None;
    if let Some(t) = app.cap.ctl.act_timer.take() {
        app.handle().remove(t);
    }
}

fn draw_pill(app: &mut App, role: &Role) {
    let Role::AgentPill(out) = role else { return };
    let view = pill_view(app, out);
    let active = !view.paused;
    let chip = super::preview::any_hidden(app);
    app.cap.ctl.pill_drawn.insert(out.clone(), (view.clone(), active, chip));
    let (_, _, cw) = pill_size(app, &view, chip);
    let t = app.theme;
    app.present(role, move |_, c, w, h| {
        let r = t.radius.max(10.0).min(h / 2.0);
        c.rrect(0.0, 0.0, w, h, r, t.surface);
        c.border(0.0, 0.0, w, h, r, t.border.max(1.0), if active { t.accent } else { t.line_strong });
        let dot_col = if active { t.accent } else { t.muted };
        // Status dot with a soft halo, centred on the first line.
        let (y1, y2) = (h * 0.36, h * 0.70);
        let dx = 22.0;
        let halo = 16.0;
        c.rrect(dx - halo / 2.0, y1 - halo / 2.0, halo, halo, halo / 2.0, dot_col.with_alpha(0.25));
        c.rrect(dx - 4.0, y1 - 4.0, 8.0, 8.0, 4.0, dot_col);
        let tx = 42.0;
        let right = w - 22.0 - if chip { cw + 6.0 } else { 0.0 };
        let who = crate::panel::fit(c, &view.who, pill_name_font(&t), (right - tx) * 0.6);
        let nw = c.text(tx, y1, &who, pill_name_font(&t), if active { t.text } else { t.muted });
        c.text(tx + nw + 10.0, y1, view.status(), pill_font(&t), if active { t.muted } else { t.faint });
        let (cmd, what) = view.second();
        let mut x2 = tx;
        if !cmd.is_empty() {
            let col = if view.fresh && active { t.accent } else { t.muted };
            x2 += c.text(x2, y2, &cmd, pill_cmd_font(&t), col) + 10.0;
        }
        let rest = crate::panel::fit(c, &what, pill_font(&t), right - x2);
        c.text(x2, y2, &rest, pill_font(&t), if view.cmd.is_some() && view.fresh && active { t.text } else { t.faint });
        let mut hits = Hits::default();
        if chip {
            let ch = 26.0;
            let (cx, cy) = (w - cw - 14.0, (h - ch) / 2.0);
            c.rrect(cx, cy, cw, ch, ch / 2.0, t.surface_hi);
            c.text(cx + 14.0, h / 2.0, PREVIEW_CHIP, pill_font(&t), t.text);
            hits.push(cx, 0.0, cw, h, crate::panel::Hit::Preview);
        }
        hits
    });
}

fn show_ring(app: &mut App, out: &str, (x, y): (f64, f64)) {
    let r = RING_R as f64;
    show_mark(app, out, (x - r, y - r, r * 2.0, r * 2.0), false);
}

/// Marks an element an agent acted on: a short fading frame around `rect` (global logical).
pub fn show_frame(app: &mut App, (x, y, w, h): (f64, f64, f64, f64)) {
    let Some(o) = super::outputs(app).into_iter().find(|o| o.contains(x + w / 2.0, y + h / 2.0)) else { return };
    let pad = FRAME_PAD;
    let (lx, ly) = ((x - o.x - pad).max(0.0), (y - o.y - pad).max(0.0));
    let (lw, lh) = ((w + pad * 2.0).min(o.w - lx), (h + pad * 2.0).min(o.h - ly));
    if lw < 4.0 || lh < 4.0 {
        return;
    }
    show_mark(app, &o.name, (lx, ly, lw, lh), true);
}

/// Room around a marked element.
const FRAME_PAD: f64 = 4.0;

fn show_mark(app: &mut App, out: &str, (x, y, w, h): (f64, f64, f64, f64), frame: bool) {
    if super::testmon::is_test(out) {
        return;
    }
    if let Some(t) = app.cap.ctl.ring.as_mut().and_then(|r| r.timer.take()) {
        app.handle().remove(t);
    }
    let spec = Spec {
        layer: Layer::Overlay,
        anchor: Anchor::TOP | Anchor::LEFT,
        size: (w.round().max(1.0) as u32, h.round().max(1.0) as u32),
        margin: [y.round() as i32, 0, 0, x.round() as i32],
        keyboard: KeyboardInteractivity::None,
        input: false,
        namespace: "luneo-capture",
        output: Some(out.to_string()),
        tiny: false,
    };
    app.cap.ctl.ring = Some(Ring { start: Instant::now(), timer: None, frame });
    app.place(Role::AgentRing, spec);
    if app.is_mapped(&Role::AgentRing) {
        draw_ring(app);
    }
    ring_tick(app);
}

fn ring_tick(app: &mut App) {
    let t = later(app, RING_STEP, |app| {
        let Some(r) = app.cap.ctl.ring.as_mut() else { return };
        r.timer = None;
        if r.start.elapsed() >= if r.frame { FRAME_TIME } else { RING_TIME } {
            hide_ring(app);
            return;
        }
        // A frame doesn't change while it holds: no needless commits.
        let holding = r.frame && r.start.elapsed() < FRAME_TIME.mul_f32(0.66);
        if app.is_mapped(&Role::AgentRing) && !holding {
            draw_ring(app);
        }
        ring_tick(app);
    });
    if let Some(r) = app.cap.ctl.ring.as_mut() {
        r.timer = t;
    }
}

fn draw_ring(app: &mut App) {
    let Some(r) = &app.cap.ctl.ring else { return };
    let frame = r.frame;
    let total = if frame { FRAME_TIME } else { RING_TIME };
    let p = (r.start.elapsed().as_secs_f32() / total.as_secs_f32()).min(1.0);
    let t = app.theme;
    app.present(&Role::AgentRing, move |_, c, w, h| {
        if frame {
            // Holds, then fades in the last third.
            c.set_alpha(if p < 0.66 { 1.0 } else { 1.0 - (p - 0.66) / 0.34 * 0.9 });
            c.border(1.0, 1.0, w - 2.0, h - 2.0, 6.0, 2.5, t.accent);
            return Hits::default();
        }
        let ease = 1.0 - (1.0 - p) * (1.0 - p);
        let rad = 5.0 + (w / 2.0 - 7.0) * ease;
        c.set_alpha(1.0 - p * 0.85);
        c.border(w / 2.0 - rad, h / 2.0 - rad, rad * 2.0, rad * 2.0, rad, 2.5, t.accent);
        c.rrect(w / 2.0 - 3.0, h / 2.0 - 3.0, 6.0, 6.0, 3.0, t.accent);
        Hits::default()
    });
}

/// Takes the click ring off screen; returns how long the compositor needs for that.
pub fn hide_ring(app: &mut App) -> Duration {
    let Some(mut r) = app.cap.ctl.ring.take() else { return Duration::ZERO };
    if let Some(t) = r.timer.take() {
        app.handle().remove(t);
    }
    let was = app.is_mapped(&Role::AgentRing);
    app.unmap(&Role::AgentRing);
    if was { UNMAP_SETTLE } else { Duration::ZERO }
}

/// Pointer events on the pill: a click stops every agent.
pub fn input(app: &mut App, ev: &Input) -> bool {
    match ev {
        Input::Click(r @ Role::AgentPill(_), x, y) => {
            // The preview button brings hidden test monitor previews back; anywhere else stops.
            if app.hits(r).and_then(|h| h.at(*x, *y)) == Some(&crate::panel::Hit::Preview) {
                super::preview::show_hidden(app);
            } else {
                stop(app);
            }
            true
        }
        Input::Enter(Role::AgentPill(_))
        | Input::Leave(Role::AgentPill(_))
        | Input::Motion(Role::AgentPill(_), ..)
        | Input::Release(Role::AgentPill(_), ..)
        | Input::Scroll(Role::AgentPill(_), _) => true,
        _ => false,
    }
}

pub fn redraw(app: &mut App, role: &Role) {
    match role {
        Role::AgentPill(_) => draw_pill(app, role),
        Role::AgentRing => draw_ring(app),
        Role::AgentTag => draw_tag(app),
        _ => {}
    }
}

pub fn state(app: &App) -> Json {
    let c = &app.cap.ctl;
    json!({
        "available": { "pointer": c.ptr_mgr.as_ref().map(|m| m.version()), "keyboard": c.kb_mgr.is_some() },
        "pointers": c.ptrs.keys().collect::<Vec<_>>(),
        "keyboard": c.kb.is_some(),
        "watching_input": c.idle.is_some(),
        "user_active": c.human,
        "paused": paused(app),
        "on_test_monitor": c.on_test,
        "pills": app.roles().iter().filter(|r| app.is_mapped(r)).filter_map(|r| match r { Role::AgentPill(o) => Some(o.clone()), _ => None }).collect::<Vec<_>>(),
        "drag": c.drag.is_some(),
        "held": held_text(app),
        "actions": c.actions,
        "refused_user_active": c.refused_human,
        "user_input_seen": c.human_seen,
    })
}

// ---------------------------------------------------------------------------------------------
// Helpers

pub(crate) fn now_ms() -> u32 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: plain clock read into a local.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    (ts.tv_sec as u64 * 1000 + ts.tv_nsec as u64 / 1_000_000) as u32
}

/// A keymap in a memfd (NUL-terminated, as the protocol wants).
pub(crate) fn keymap_fd(map: &str) -> Result<OwnedFd, String> {
    // SAFETY: memfd_create with a static name.
    let fd = unsafe { libc::memfd_create(c"luneo-agent-keymap".as_ptr(), libc::MFD_CLOEXEC) };
    if fd < 0 {
        return Err("memfd_create failed".into());
    }
    // SAFETY: fresh fd owned here.
    let mut f = unsafe { File::from_raw_fd(fd) };
    f.write_all(map.as_bytes()).and_then(|_| f.write_all(&[0])).map_err(|e| e.to_string())?;
    Ok(OwnedFd::from(f))
}

macro_rules! ignore_events {
    ($($t:ty),* $(,)?) => {$(
        impl Dispatch2<$t, App> for GlobalData {
            fn event(&self, _: &mut App, _: &$t, _: <$t as Proxy>::Event, _: &Connection, _: &QueueHandle<App>) {}
        }
    )*};
}

ignore_events!(ZwlrVirtualPointerManagerV1, ZwlrVirtualPointerV1);

#[cfg(test)]
mod tests {
    use super::*;

    fn win(address: &str, at: (i64, i64), hidden: bool) -> crate::wintypes::Client {
        crate::wintypes::Client {
            address: address.into(),
            class: String::new(),
            title: String::new(),
            workspace: crate::wintypes::WsRef { id: 0, name: String::new() },
            mapped: true,
            focus_history: 1,
            pid: 1,
            at,
            size: (100, 100),
            floating: false,
            pinned: false,
            hidden,
            fullscreen: 0,
            monitor: 0,
            stable_id: String::new(),
            output: String::new(),
            place: Default::default(),
            full: Default::default(),
        }
    }

    #[test]
    fn test_monitor_keymap_is_stable() {
        // Plain text needs no new keymap; another keysym only adds a key, the others keep theirs.
        let base = stable_syms();
        let (map, codes) = make_keymap_fixed(&[], &base, &HashMap::new()).unwrap();
        let mut more = base.clone();
        more.push(xkb::Keysym::new(0x100263a)); // ☺
        let (map2, codes2) = make_keymap_fixed(&[], &more, &HashMap::new()).unwrap();
        assert_ne!(map, map2);
        assert!(codes.iter().all(|(s, c)| codes2.get(s) == Some(c)));
        assert_eq!(make_keymap_fixed(&[], &base, &HashMap::new()).unwrap().0, map);
    }

    #[test]
    fn topmost_window_is_the_last_shown_one_under_the_point() {
        let cl = vec![win("0x1", (0, 0), false), win("0x2", (50, 50), false), win("0x3", (50, 50), true)];
        let at = |p| topmost_at(cl.clone(), |_| true, p).map(|c| c.address);
        assert_eq!(at((60, 60)).as_deref(), Some("0x2"), "hidden 0x3 doesn't count");
        assert_eq!(at((10, 10)).as_deref(), Some("0x1"));
        assert_eq!(at((500, 10)), None);
        assert_eq!(topmost_at(cl, |c| c.address != "0x2", (60, 60)).map(|c| c.address).as_deref(), Some("0x1"));
    }

    #[test]
    fn keymap_follows_the_input_section() {
        let us = keymap_syms("us", "", "", 0).unwrap();
        let de = keymap_syms("de", "", "", 0).unwrap();
        let ue = char_sym('ü').raw();
        assert!(de.contains_key(&ue) && !us.contains_key(&ue));
        // `us,de` with layout index 1 is the German one.
        assert!(keymap_syms("us,de", "", "", 1).unwrap().contains_key(&ue));
        // Options reach the keymap: caps:escape takes Caps_Lock off its key.
        let caps = 0xffe5;
        assert!(keymap_syms("us", "", "", 0).unwrap().contains_key(&caps));
        assert!(!keymap_syms("us", "", "caps:escape", 0).unwrap().contains_key(&caps));
    }

    #[test]
    fn pill_args() {
        use serde_json::json;
        assert_eq!(super::brief_args(&json!({ "op": "show", "mode": "setup", "query": "screen saver" })), "mode=setup query=\"screen saver\"");
        assert_eq!(super::brief_args(&json!({ "ssid": "home", "password": "x" })), "ssid=home");
    }

    #[test]
    fn letters_get_their_capital_on_the_shift_level() {
        assert_eq!(upper_name(char_sym('a')).as_deref(), Some("A"));
        assert_eq!(upper_name(char_sym('ü')).as_deref(), Some("Udiaeresis"));
        assert_eq!(upper_name(char_sym('A')), None);
        assert_eq!(upper_name(char_sym('1')), None);
        let (map, codes) = make_keymap_fixed(&[(0x77, 40)], &[char_sym('a')], &HashMap::new()).unwrap();
        assert_eq!(codes[&0x77], 40, "a held key keeps its code");
        assert!(map.contains("[ a, A ]"));
    }

    #[test]
    fn keys_sit_on_the_users_codes() {
        // B-082: Hyprland resolves binds from the code through the user's keymap.
        let pref = HashMap::from([(char_sym(' ').raw(), 57), (char_sym('a').raw(), 1), (0xffe3, 29)]);
        let syms = [char_sym(' '), char_sym('a'), char_sym('€'), char_sym('b')];
        let (_, codes) = make_keymap_fixed(&[], &syms, &pref).unwrap();
        assert_eq!(codes[&char_sym(' ').raw()], 57);
        assert_eq!(codes[&char_sym('a').raw()], 1);
        let (e, b) = (codes[&char_sym('€').raw()], codes[&char_sym('b').raw()]);
        assert!(e != 1 && b != 1 && e != 57 && b != 57 && e != b, "free codes skip the user's codes");
    }

    #[test]
    fn free_codes_are_character_keys() {
        // Code 1 is Escape: Chrome dropped a character placed there.
        let syms: Vec<xkb::Keysym> = "/:[".chars().map(char_sym).collect();
        let (_, codes) = make_keymap_fixed(&[], &syms, &HashMap::new()).unwrap();
        for s in &syms {
            assert!(CHAR_CODES.contains(&codes[&s.raw()]), "{:?}", codes);
        }
    }

    #[test]
    fn hold_names_split_combos() {
        let (m, k) = hold_names("ctrl+shift w").unwrap();
        assert_eq!(m, vec![1, 0]);
        assert_eq!(k.len(), 1);
    }

    #[test]
    fn combos() {
        let (m, s) = parse_combo("ctrl+shift+t").unwrap();
        assert_eq!(m, vec![1, 0]);
        assert_eq!(s.raw(), 't' as u32);
        assert_eq!(parse_combo("Return").unwrap().1.raw(), 0xff0d);
        assert_eq!(parse_combo("enter").unwrap().1.raw(), 0xff0d);
        assert_eq!(parse_combo("super+2").unwrap().0, vec![3]);
        assert_eq!(parse_combo("+").unwrap().1.raw(), '+' as u32);
        assert!(parse_combo("hyper+x").is_err());
        assert!(parse_combo("ctrl+nosuchkey").is_err());
    }

    #[test]
    fn keymap_compiles() {
        let syms: Vec<xkb::Keysym> = "Hällo €😀\n".chars().map(char_sym).collect();
        let (map, codes) = make_keymap_fixed(&[], &syms, &HashMap::new()).unwrap();
        let ctx = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let km = xkb::Keymap::new_from_string(&ctx, map, xkb::KEYMAP_FORMAT_TEXT_V1, xkb::KEYMAP_COMPILE_NO_FLAGS)
            .expect("keymap compiles");
        for s in &syms {
            let code = codes[&s.raw()];
            assert_eq!(km.key_get_syms_by_level(xkb::Keycode::new(code + 8), 0, 0), &[*s]);
        }
        // Modifier keys sit on their usual codes with their modifiers.
        assert_eq!(codes[&0xffe1], 42);
        assert_eq!(codes[&0xffe3], 29);
    }
}

#[cfg(test)]
mod screen_text_tests {
    use super::screen_text;

    #[test]
    fn paths_become_names() {
        assert_eq!(screen_text("/home/user/projects/demo/run.sh --fast"), "run.sh --fast");
        assert_eq!(screen_text("sh -c '/home/user/x/y.sh'"), "sh -c 'y.sh'");
        assert_eq!(screen_text("cat ~/notes.txt"), "cat notes.txt");
        assert_eq!(screen_text("dir=/home/user/"), "dir=user");
        assert_eq!(screen_text("plain words a/b"), "plain words a/b");
    }
}
