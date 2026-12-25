//! One approval popup for every question (B-215): centred on the active monitor, above everything,
//! holding the keyboard while open. One template: head (who asks), the question, a box of
//! label/value rows, a grey line of what luneo knows itself, buttons in a fixed order (accent =
//! yes, then no, agents: Not now on the right) and a footer. Significant questions (whole desktop,
//! power, calls that install what runs later) get an accent frame, a band naming why, and a yes
//! that must be held (Enter 1 s).
//!
//! Agents (MCP connections) must give project and reason; Not now answers the agent at once
//! ("postponed") and brings the question back after 5 min, as long as its connection lives.
//!
//! luneo's own questions (no agent, no Not now): what the person chose in the panel, Setup's
//! deletions, the panel AI's calls, screen sharing (the portal), pairings (Bluetooth, Moonlight).
//! What a pairing or a portal request asks stays with its module and is read live from there.

use std::collections::VecDeque;
use std::rc::Rc;
use std::time::{Duration, Instant};

use calloop::timer::{TimeoutAction, Timer};
use luneo_proto::Call;
use serde_json::{Value as Json, json};
use smithay_client_toolkit::seat::keyboard::Keysym;
use smithay_client_toolkit::shell::wlr_layer::{Anchor, KeyboardInteractivity, Layer};

use crate::ai::scope::Scope;
use crate::app::{App, Input, KeyIn, Role, Spec};
use crate::bluetooth::Ask as Pair;
use crate::capture::portal::{Choice, Kind};
use crate::hits::{ApproveHit, Hit, Hits};
use crate::surface::{SILENT, Surface};
use paint::paint;

/// The question on an output.
pub static SURFACE: Surface = Surface {
    draw,
    pointer: |app, ev| match ev {
        Input::Click(r, x, y) => click(app, r, *x, *y),
        Input::Release(..) => release(app),
        _ => {}
    },
    ..SILENT
};

mod paint;

/// Popup width (logical px) and the margin its glow needs.
const W: f32 = 620.0;
const M: f32 = 12.0;
const PAD: f32 = 22.0;
/// Line height (times the font size) of wrapped text.
const LINE: f32 = 1.4;
/// How long yes is held on a significant question.
pub const HOLD: Duration = Duration::from_millis(1000);
/// Not now: the question comes back after this.
pub const LATER: Duration = Duration::from_secs(300);
/// An agent waits this long for an answer; then it hears "postponed" and the question waits
/// in the background like Not now (it doesn't block the desktop for a person who is away).
pub const ANSWER_WAIT: Duration = Duration::from_secs(60);
/// A yes this soon after a question came up doesn't count: that Enter was meant for something else.
const GRACE: Duration = Duration::from_millis(300);
/// Digits of the PIN a Moonlight device shows.
const PIN_LEN: usize = 4;

/// What a question asks.
#[derive(Clone)]
pub enum Ask {
    /// An agent asks for access (`asked`: what it asked for; Tab steps to narrower ones).
    Grant { tool: String, args: Json, scope: Scope, asked: Scope, remember: bool },
    /// An agent's call that asks each time (power, what installs something that runs later).
    Call { call: Call, effect: String },
    /// The person's own irreversible action from the search or the System menu (step 2): power,
    /// luneo-wm restart, what can't be undone. `key` is the entry's frecency key, `from` where it was chosen.
    Panel { call: Call, effect: String, key: String, from: String },
    /// The search AI's waiting confirmation (step 2): read live from its session.
    Ai,
    /// Setup deletes something.
    Setup(Rc<Delete>),
    /// An app wants the screen, a picture of it or its input (the portal's open request).
    Share,
    /// A Bluetooth device pairs (`ui.bt_prompt`).
    Pair,
    /// A Moonlight device pairs: the PIN it shows is typed here, until then.
    Pin { device: String, typed: String, until: Instant },
}

/// A deletion in Setup: what the popup says and what yes does.
pub struct Delete {
    /// The page, after "Setup ·".
    pub page: &'static str,
    pub question: String,
    pub rows: Vec<(String, String)>,
    /// Can't be undone and worth a held yes.
    pub major: bool,
    /// The verb on the button ("delete").
    pub verb: String,
    pub foot: String,
    pub run: Box<dyn Fn(&mut App)>,
}

/// The `client` of questions luneo asks for itself (no agent connection).
const LOCAL: u64 = u64::MAX;

/// One question.
#[derive(Clone)]
pub struct Item {
    pub id: u64,
    pub ask: Ask,
    /// The agent's connection and its waiting request (None once it heard "postponed").
    pub client: u64,
    pub req: Option<u64>,
    pub agent: String,
    pub project: String,
    pub reason: String,
}

#[derive(Default)]
pub struct State {
    queue: VecDeque<Item>,
    /// Postponed questions and when they come back.
    later: Vec<(Instant, Item)>,
    /// Yes held since (significant questions).
    hold: Option<Instant>,
    next: u64,
    /// The question shown and since when ([`GRACE`]).
    front: Option<(u64, Instant)>,
    /// The countdown's timer runs.
    ticking: bool,
    /// The last key press went to the popup.
    pub pressed: bool,
}

pub fn open(app: &App) -> bool {
    !app.ui.approve.queue.is_empty()
}

/// For `luneo introspect` (ui.approve): the open questions and the postponed ones.
pub fn state(app: &App) -> Json {
    let st = &app.ui.approve;
    let q = |it: &Item| {
        let kind = match &it.ask {
            Ask::Grant { scope, remember, .. } => json!({ "grant": scope.name(), "remember": remember }),
            Ask::Call { call, .. } => json!({ "call": call.name }),
            Ask::Panel { call, .. } => json!({ "panel": call.name }),
            Ask::Ai => json!({ "ai": crate::ai::pending_view(app).map(|v| v.action) }),
            Ask::Setup(d) => json!({ "setup": d.question }),
            Ask::Share => json!({ "share": view(app, it).question, "pick": view(app, it).pick.map(|p| p.1) }),
            Ask::Pair => json!({ "pair": "bluetooth", "ready": !view(app, it).wait }),
            // The digits themselves stay out of it.
            Ask::Pin { device, typed, .. } => json!({ "pair": "display", "device": device, "typed": typed.len() }),
        };
        json!({ "agent": it.agent, "project": it.project, "reason": it.reason, "waits": it.req.is_some(), "ask": kind })
    };
    json!({
        "open": st.queue.len(),
        "shown": st.queue.front().map(q),
        "holding": st.hold.is_some(),
        "later": st.later.iter().map(|(_, it)| q(it)).collect::<Vec<_>>(),
    })
}

/// Postponed questions: how many and when the first comes back (the frame shows them).
pub fn waiting(app: &App) -> Option<(usize, Instant)> {
    let l = &app.ui.approve.later;
    l.iter().map(|(at, _)| *at).min().map(|at| (l.len(), at))
}

/// Asks the user (queued behind open questions).
pub fn ask(app: &mut App, client: u64, req: u64, agent: String, project: String, reason: String, ask: Ask) {
    let st = &mut app.ui.approve;
    st.next += 1;
    let id = st.next;
    st.queue.push_back(Item { id, ask, client, req: Some(req), agent, project, reason });
    // No answer within ANSWER_WAIT: the agent hears "postponed" and the question waits.
    let timer = app.handle().insert_source(Timer::from_duration(ANSWER_WAIT), move |_, _, app: &mut App| {
        let st = &app.ui.approve;
        if let Some(i) = st.queue.iter().position(|it| it.id == id && it.req.is_some()) {
            postpone(app, i, "no answer within 60 s");
        }
        TimeoutAction::Drop
    });
    if let Err(e) = timer {
        eprintln!("luneod: approve timer: {e}");
    }
    changed(app);
}

/// Asks the person about an action they chose themselves (no agent, no Not now, no time limit).
pub fn ask_panel(app: &mut App, call: Call, effect: String, key: String, from: String) {
    // The same entry twice (Enter repeated): one question.
    if app.ui.approve.queue.iter().any(|it| matches!(&it.ask, Ask::Panel { key: k, .. } if *k == key)) {
        return;
    }
    push_local(app, Ask::Panel { call, effect, key, from });
}

/// Setup asks before it deletes. The same question twice (a key repeated): one.
pub fn ask_delete(app: &mut App, d: Delete) {
    if !app.ui.approve.queue.iter().any(|it| matches!(&it.ask, Ask::Setup(o) if o.question == d.question)) {
        push_local(app, Ask::Setup(Rc::new(d)));
    }
}

/// The portal has a new request (it replaces the one before).
pub fn ask_share(app: &mut App) {
    app.ui.approve.queue.retain(|it| !matches!(it.ask, Ask::Share));
    push_local(app, Ask::Share);
}

/// The portal's request was withdrawn or ran out.
pub fn share_gone(app: &mut App) {
    drop_local(app, |a| matches!(a, Ask::Share));
}

/// BlueZ asks about a pairing (its newest question replaces the one before).
pub fn ask_pair(app: &mut App) {
    app.ui.approve.queue.retain(|it| !matches!(it.ask, Ask::Pair));
    push_local(app, Ask::Pair);
}

pub fn pair_gone(app: &mut App) {
    drop_local(app, |a| matches!(a, Ask::Pair));
}

/// A Moonlight device wants to pair and waits that long for its PIN.
pub fn ask_pin(app: &mut App, device: String, wait: Duration) {
    app.ui.approve.queue.retain(|it| !matches!(it.ask, Ask::Pin { .. }));
    push_local(app, Ask::Pin { device, typed: String::new(), until: Instant::now() + wait });
}

pub fn pin_gone(app: &mut App) {
    drop_local(app, |a| matches!(a, Ask::Pin { .. }));
}

fn drop_local(app: &mut App, which: impl Fn(&Ask) -> bool) {
    let st = &mut app.ui.approve;
    let n = st.queue.len();
    st.queue.retain(|it| !which(&it.ask));
    if st.queue.len() != n {
        changed(app);
    }
}

fn push_local(app: &mut App, ask: Ask) {
    let st = &mut app.ui.approve;
    st.next += 1;
    let id = st.next;
    st.queue.push_back(Item { id, ask, client: LOCAL, req: None, agent: String::new(), project: String::new(), reason: String::new() });
    changed(app);
}

/// The search AI's confirmation came or went: one question while it waits.
pub fn sync_ai(app: &mut App) {
    let want = crate::ai::pending_view(app).is_some();
    let have = app.ui.approve.queue.iter().position(|it| matches!(it.ask, Ask::Ai));
    match (want, have) {
        (true, None) => push_local(app, Ask::Ai),
        (false, Some(i)) => {
            app.ui.approve.queue.remove(i);
            changed(app);
        }
        // Its next call: the same question shows the new one.
        (true, Some(_)) => place(app),
        (false, None) => {}
    }
}

/// The question was answered or dropped: show the next one (or close).
fn changed(app: &mut App) {
    let st = &mut app.ui.approve;
    st.hold = None;
    let id = st.queue.front().map(|it| it.id);
    if id != st.front.map(|f| f.0) {
        st.front = id.map(|id| (id, Instant::now()));
    }
    place(app);
    // Closed over the open panel: luneo-wm gives the keyboard to the active window, not back to it.
    if !open(app) && crate::search::is_open(app) {
        crate::panel::take_keyboard(app);
    }
    crate::frame::touch(app);
    crate::capture::control::sync(app);
}

/// The agent's connection ended: its questions go.
pub fn client_gone(app: &mut App, client: u64) {
    let st = &mut app.ui.approve;
    let (q, l) = (st.queue.len(), st.later.len());
    st.queue.retain(|it| it.client != client);
    st.later.retain(|(_, it)| it.client != client);
    if st.queue.len() != q || st.later.len() != l {
        changed(app);
    }
}

/// The agent cancelled its request: the question goes (it no longer waits for the answer).
pub fn cancel(app: &mut App, client: u64, req: u64) {
    let st = &mut app.ui.approve;
    let n = st.queue.len();
    st.queue.retain(|it| it.client != client || it.req != Some(req));
    if st.queue.len() != n {
        changed(app);
    }
}

/// The frame's "question waiting" row: bring the postponed questions back now.
pub fn recall(app: &mut App) {
    let back: Vec<Item> = app.ui.approve.later.drain(..).map(|(_, it)| it).collect();
    if back.is_empty() {
        return;
    }
    app.ui.approve.queue.extend(back);
    changed(app);
}

fn reply(app: &mut App, client: u64, req: Option<u64>, text: String, is_error: bool) {
    if let Some(req) = req {
        crate::ipc::reply(app, client, req, Ok(json!({ "text": text, "is_error": is_error })));
    }
}

/// Yes on the front question.
fn yes(app: &mut App) {
    // An agent's key or click may have landed here (it can't see the question coming).
    if crate::capture::control::guard_confirm(app) {
        return;
    }
    let st = &app.ui.approve;
    let Some(it) = st.queue.front() else { return };
    let v = view(app, it);
    // Not filled in yet, or nothing to say yes to.
    if v.wait || v.yes.is_empty() {
        return;
    }
    // The person's own choice in the panel takes a quick second Enter.
    if !matches!(it.ask, Ask::Panel { .. }) && st.front.is_some_and(|(_, at)| at.elapsed() < GRACE) {
        return;
    }
    let Some(it) = app.ui.approve.queue.pop_front() else { return };
    changed(app);
    let Item { client, req, agent, ask, .. } = it;
    match ask {
        Ask::Grant { tool, args, scope, remember, .. } => {
            if remember {
                crate::ai::remember::remember(app, client, &scope);
            }
            let pid = crate::ipc::peer_agent_pid(app, client);
            app.cap.agent.grant(client, agent, scope, pid);
            app.cap.agent.just_granted.insert(client);
            crate::capture::control::sync(app);
            if let Some(req) = req
                && let Some(r) = crate::ai::mcp::granted_call(app, client, req, &tool, args)
            {
                crate::ipc::reply(app, client, req, r);
            }
        }
        Ask::Call { call, .. } => match req {
            Some(_) => {
                app.core.journal.set_origin(Some(agent));
                let d = crate::ai::exec(app, call, false, true, None);
                app.core.journal.set_origin(None);
                reply(app, client, req, d.text, d.error);
            }
            // Postponed: the agent's next identical call passes.
            None => app.cap.agent.permits.push((client, call)),
        },
        Ask::Panel { call, key, .. } => match crate::actions::run(app, call, false, true, true) {
            Ok(_) => crate::search::ran(app, &key),
            Err(e) => crate::search::set_note(app, e.message, true),
        },
        Ask::Ai => crate::ai::confirm(app),
        Ask::Setup(d) => {
            (d.run)(app);
            crate::panel::refresh(app);
        }
        Ask::Share => crate::capture::portal::answered(app, true),
        Ask::Pair => crate::bluetooth::answered(app, true),
        Ask::Pin { typed, .. } => crate::stream::answer(app, Some(&typed)),
    }
}

/// No on the front question.
fn no(app: &mut App) {
    let Some(it) = app.ui.approve.queue.pop_front() else { return };
    changed(app);
    let text = match it.ask {
        Ask::Grant { .. } => "not allowed: the user declined",
        Ask::Call { .. } => "not done: the user declined",
        Ask::Panel { .. } | Ask::Setup(_) => return,
        Ask::Share => return crate::capture::portal::answered(app, false),
        Ask::Pair => return crate::bluetooth::answered(app, false),
        Ask::Pin { .. } => return crate::stream::answer(app, None),
        Ask::Ai => return crate::ai::decline_one(app, "the user skipped it"),
    };
    reply(app, it.client, it.req, text.into(), true);
}

/// Not now (or no answer in time): the agent hears it at once; the question comes back later.
fn postpone(app: &mut App, i: usize, why: &str) {
    // Not offered for luneo's own questions.
    if app.ui.approve.queue.get(i).is_none_or(|it| it.client == LOCAL) {
        return;
    }
    let Some(mut it) = app.ui.approve.queue.remove(i) else { return };
    let at = Instant::now() + LATER;
    let clock = hhmm_in(LATER);
    let after = match it.ask {
        Ask::Grant { .. } => "once allowed, your calls pass (access:request without scope tells your access)",
        Ask::Call { .. } => "once allowed, the same call passes when you send it again",
        _ => "",
    };
    let text = format!("postponed ({why}): the user decides at {clock} or earlier; {after}");
    reply(app, it.client, it.req.take(), text, true);
    let id = it.id;
    app.ui.approve.later.push((at, it));
    let timer = app.handle().insert_source(Timer::from_duration(LATER), move |_, _, app: &mut App| {
        let st = &mut app.ui.approve;
        if let Some(i) = st.later.iter().position(|(_, it)| it.id == id) {
            let (_, it) = st.later.remove(i);
            st.queue.push_back(it);
            changed(app);
        }
        TimeoutAction::Drop
    });
    if let Err(e) = timer {
        eprintln!("luneod: approve timer: {e}");
    }
    changed(app);
}

/// Local time `d` from now as HH:MM.
pub fn hhmm_in(d: Duration) -> String {
    // SAFETY: time/localtime_r with valid pointers; tm is plain data.
    let tm = unsafe {
        let t = libc::time(std::ptr::null_mut()) + d.as_secs() as libc::time_t;
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&t, &mut tm);
        tm
    };
    format!("{:02}:{:02}", tm.tm_hour, tm.tm_min)
}

/// Tab on a grant: the next narrower scope (after the narrowest, the asked one again).
fn tab(app: &mut App) {
    let Some(it) = app.ui.approve.queue.front() else { return };
    let Ask::Grant { scope, asked, .. } = &it.ask else { return };
    let all = crate::ai::scope::options(app, it.client, asked);
    if all.len() < 2 {
        return;
    }
    let i = all.iter().position(|x| x == scope).unwrap_or(0);
    let next = all[(i + 1) % all.len()].clone();
    if let Some(Item { ask: Ask::Grant { scope, .. }, .. }) = app.ui.approve.queue.front_mut() {
        *scope = next;
    }
    place(app);
}

/// Ctrl+R on a grant: remember it for this program in this folder (B-187; not for desktop).
fn toggle_remember(app: &mut App) {
    // An agent's key must not switch it on (the user would allow more than they think).
    if crate::capture::control::guard_confirm(app) {
        return;
    }
    if let Some(Item { ask: Ask::Grant { scope, remember, .. }, .. }) = app.ui.approve.queue.front_mut()
        && crate::ai::remember::rememberable(scope)
    {
        *remember = !*remember;
        place(app);
    }
}

/// Keys while the popup is up.
pub fn key(app: &mut App, k: &KeyIn) {
    let Some(it) = app.ui.approve.queue.front() else { return };
    let major = view(app, it).major.is_some();
    let agent = it.client != LOCAL;
    let share = matches!(it.ask, Ask::Share);
    match k.sym {
        Keysym::Return | Keysym::KP_Enter if major => start_hold(app),
        Keysym::Return | Keysym::KP_Enter => yes(app),
        Keysym::Escape => no(app),
        Keysym::Left | Keysym::Up | Keysym::ISO_Left_Tab if share => pick(app, -1),
        Keysym::Right | Keysym::Down | Keysym::Tab if share => pick(app, 1),
        Keysym::Tab | Keysym::ISO_Left_Tab => tab(app),
        Keysym::r | Keysym::R if k.ctrl => toggle_remember(app),
        Keysym::n | Keysym::N if !k.ctrl && agent => postpone(app, 0, "the user chose Not now"),
        _ if !agent && !k.ctrl => type_code(app, k),
        _ => {}
    }
}

/// Whether a held key may repeat now. In the popup not Enter or Esc, which may still be down from the key press that
/// opened it (a deletion in Setup) and would hold its yes. A key pressed in the popup ends with it: still down, it
/// would go on in what is behind (Esc closed Setup too, Enter asked again).
pub fn repeats(app: &App, sym: Keysym) -> bool {
    if open(app) { editing(sym) } else { !app.ui.approve.pressed }
}

fn editing(sym: Keysym) -> bool {
    matches!(sym, Keysym::BackSpace | Keysym::Left | Keysym::Right | Keysym::Up | Keysym::Down)
}

/// Typing into the code field of a pairing.
fn type_code(app: &mut App, k: &KeyIn) {
    let (typed, max, digits) = match app.ui.approve.queue.front_mut().map(|it| &mut it.ask) {
        Some(Ask::Pin { typed, .. }) => (typed, PIN_LEN, true),
        Some(Ask::Pair) => match app.ui.bt_prompt.as_mut() {
            Some(p) if p.ask == Pair::Pin => (&mut p.input, 16, false),
            Some(p) if p.ask == Pair::Passkey => (&mut p.input, 6, true),
            _ => return,
        },
        _ => return,
    };
    if k.sym == Keysym::BackSpace {
        typed.pop();
    } else {
        type_into(typed, k.text.as_deref().unwrap_or(""), max, digits);
    }
    redraw(app);
}

fn type_into(typed: &mut String, text: &str, max: usize, digits: bool) {
    let room = max.saturating_sub(typed.chars().count());
    typed.extend(text.chars().filter(|c| if digits { c.is_ascii_digit() } else { !c.is_control() }).take(room));
}

/// ←→ on a portal request: another monitor, window or a region.
fn pick(app: &mut App, d: i64) {
    app.ui.approve.hold = None;
    crate::capture::portal::step(app, d);
    place(app);
}

/// Counts down the seconds a question has left, while such a question shows.
fn tick(app: &mut App) {
    let front = app.ui.approve.queue.front().and_then(|it| view(app, it).expires);
    if front.is_none() || std::mem::replace(&mut app.ui.approve.ticking, true) {
        return;
    }
    let sec = Duration::from_secs(1);
    let timer = app.handle().insert_source(Timer::from_duration(sec), move |_, _, app: &mut App| {
        if app.ui.approve.queue.front().is_some_and(|it| view(app, it).expires.is_some()) {
            redraw(app);
            return TimeoutAction::ToDuration(sec);
        }
        app.ui.approve.ticking = false;
        TimeoutAction::Drop
    });
    if let Err(e) = timer {
        app.ui.approve.ticking = false;
        eprintln!("luneod: approve timer: {e}");
    }
}

/// Enter (or the button) released: a hold that hasn't reached HOLD ends.
pub fn key_up(app: &mut App, sym: Keysym) {
    if matches!(sym, Keysym::Return | Keysym::KP_Enter) {
        release(app);
    }
}

fn release(app: &mut App) {
    if app.ui.approve.hold.take().is_some() {
        redraw(app);
    }
}

/// Starts holding yes (key repeats and a second press keep the first start).
fn start_hold(app: &mut App) {
    if app.ui.approve.hold.is_some() || crate::capture::control::guard_confirm(app) {
        return;
    }
    let start = Instant::now();
    app.ui.approve.hold = Some(start);
    let tick = Duration::from_millis(40);
    let timer = app.handle().insert_source(Timer::from_duration(tick), move |_, _, app: &mut App| {
        if app.ui.approve.hold != Some(start) {
            return TimeoutAction::Drop;
        }
        // Its release may wait unread after a slow frame.
        if start.elapsed() >= HOLD && !app.wayland_unread() {
            yes(app);
            return TimeoutAction::Drop;
        }
        redraw(app);
        TimeoutAction::ToDuration(tick)
    });
    if let Err(e) = timer {
        eprintln!("luneod: approve timer: {e}");
    }
    redraw(app);
}

fn click(app: &mut App, role: &Role, x: f32, y: f32) {
    match app.hits(role).and_then(|h| h.at(x, y)).cloned() {
        Some(Hit::Approve(ApproveHit::Yes)) => {
            let major = app.ui.approve.queue.front().is_some_and(|it| view(app, it).major.is_some());
            if major { start_hold(app) } else { yes(app) }
        }
        Some(Hit::Approve(ApproveHit::No)) => no(app),
        Some(Hit::Approve(ApproveHit::Later)) => postpone(app, 0, "the user chose Not now"),
        Some(Hit::Approve(ApproveHit::Scope)) => tab(app),
        Some(Hit::Approve(ApproveHit::Pick(d))) => pick(app, d),
        Some(Hit::Approve(ApproveHit::Remember)) => toggle_remember(app),
        _ => {}
    }
}

// ---- texts ----

/// A code in the box.
enum Code {
    /// To compare, or to type on the device.
    Show(String),
    /// So many digits, typed here.
    Digits(String, usize),
    /// Any text, typed here.
    Text(String),
}

/// What the popup shows for a question.
#[derive(Default)]
struct View {
    glyph: &'static str,
    who: String,
    what: String,
    count: Option<String>,
    major: Option<String>,
    question: String,
    /// A code or its field, above the rows (label, code).
    code: Option<(&'static str, Code)>,
    rows: Vec<(String, String)>,
    /// What ←→ changes, below the rows (label, choice).
    pick: Option<(&'static str, String)>,
    known: Option<String>,
    /// Empty: there is nothing to say yes to.
    yes: String,
    /// Yes doesn't count yet (the code isn't complete).
    wait: bool,
    no: String,
    later: bool,
    /// Grants: the scopes Tab steps through (current marked) and remember (None: not offered).
    scopes: Vec<(String, bool)>,
    remember: Option<bool>,
    foot: String,
    expires: Option<Duration>,
}

fn cap_first(s: &str) -> String {
    // The name of a setting stays as it is written (palette.web_search).
    if s.split([' ', ':']).next().is_some_and(|w| w.contains('.')) {
        return s.to_string();
    }
    let mut c = s.chars();
    c.next().map_or(String::new(), |f| f.to_uppercase().chain(c).collect())
}

fn view(app: &App, it: &Item) -> View {
    let count = app.ui.approve.queue.len();
    let count = (count > 1).then(|| format!("1 of {count}"));
    match &it.ask {
        Ask::Panel { call, effect, from, .. } => return panel_view(call, effect, from, count),
        Ask::Ai => return ai_view(app, count),
        Ask::Setup(d) => return delete_view(d, count),
        Ask::Share => return share_view(app, count),
        Ask::Pair => return pair_view(app, count),
        Ask::Pin { device, typed, until } => return pin_view(device, typed, *until, count),
        Ask::Grant { .. } | Ask::Call { .. } => {}
    }
    let known = crate::ipc::peer_agent_pid(app, it.client).map(|pid| {
        let prog = std::fs::read_to_string(format!("/proc/{pid}/comm")).map(|s| s.trim().to_string()).unwrap_or_default();
        let cwd = std::fs::read_link(format!("/proc/{pid}/cwd")).map(|p| crate::folders::tilde(&p)).unwrap_or_default();
        format!("luneo sees: {prog} (pid {pid}) · {cwd}")
    });
    let mut rows = vec![("Project".to_string(), it.project.clone()), ("Reason".to_string(), it.reason.clone())];
    match &it.ask {
        Ask::Grant { scope, asked, remember, .. } => {
            rows.push(("Allows".into(), cap_first(scope.detail()) + "."));
            let all = crate::ai::scope::options(app, it.client, asked);
            let scopes = if all.len() > 1 { all.iter().map(|s| (s.name(), s == scope)).collect() } else { Vec::new() };
            let remember = crate::ai::remember::rememberable(scope).then_some(*remember);
            let major = (*scope == Scope::Desktop).then(|| "Your whole desktop: every screen, window and setting".to_string());
            View {
                glyph: "\u{f489}",
                who: it.agent.clone(),
                what: "asks for access".into(),
                count,
                yes: if major.is_some() { "Hold to allow".into() } else { "Allow".into() },
                major,
                question: format!("{}?", cap_first(&scope.label(app))),
                rows,
                known,
                no: "Deny".into(),
                later: true,
                foot: match remember {
                    Some(true) => "remembered for this program in this folder (Setup → Features → Desktop access revokes it)".into(),
                    _ => "ends with the connection or after 30 min unused".into(),
                },
                scopes,
                remember,
                ..View::default()
            }
        }
        Ask::Call { call, effect } => {
            rows.push(("Call".into(), call.name.clone()));
            let major = match call.name.as_str() {
                "system.restart_wm" | "system.logout" => "Closes every window",
                "system.reboot" | "system.shutdown" => "Closes every window and the computer goes down",
                _ => "Installs something that runs later without asking",
            };
            View {
                glyph: "\u{f489}",
                who: it.agent.clone(),
                what: "wants to act".into(),
                count,
                major: Some(major.into()),
                question: format!("{}?", cap_first(effect)),
                rows,
                known,
                yes: "Hold to run".into(),
                no: "Deny".into(),
                later: true,
                scopes: Vec::new(),
                remember: None,
                foot: "This call only; the agent's access stays as it is.".into(),
                ..View::default()
            }
        }
        _ => unreachable!("handled above"),
    }
}

/// The person's own action (mockup "Panel: luneo-wm neu starten"): only a luneo-wm restart is
/// significant (held); power and other irreversible actions take one Enter, as the double Enter did.
fn panel_view(call: &Call, effect: &str, from: &str, count: Option<String>) -> View {
    let (what, yes, major, foot) = match call.name.as_str() {
        "system.restart_wm" => (
            "All windows close; unsaved work is lost. luneo-wm and luneod start again.",
            "Hold to restart",
            Some("Closes every window"),
            "luneo comes back in about 2 s.",
        ),
        "system.logout" => ("All windows close and the session ends.", "Log out", None, ""),
        "system.reboot" => ("All windows close and the computer restarts.", "Restart", None, ""),
        "system.shutdown" => ("All windows close and the computer turns off.", "Shut down", None, ""),
        "window.kill" => ("The app ends at once; unsaved work is lost.", "Force quit", None, ""),
        _ => ("Can't be undone.", "Run", None, ""),
    };
    // A glyph by what it does (os-tester 0.7.0 A1: ↻ on Shut down).
    let glyph = match call.name.as_str() {
        "system.shutdown" => "\u{f011}",
        "system.logout" => "\u{f08b}",
        "window.close_all" | "window.kill" => "\u{f00d}",
        _ => "\u{f2f1}",
    };
    View {
        glyph,
        who: "luneo".into(),
        what: "· you chose this".into(),
        count,
        major: major.map(str::to_string),
        question: format!("{}?", cap_first(effect)),
        rows: vec![("Effect".into(), what.into())],
        known: (!from.is_empty()).then(|| from.to_string()),
        yes: yes.into(),
        no: "Cancel".into(),
        later: false,
        scopes: Vec::new(),
        remember: None,
        foot: foot.into(),
        ..View::default()
    }
}

/// The search AI's call (mockup "ai"): the request it came from and how many more wait.
fn ai_view(app: &App, count: Option<String>) -> View {
    let v = crate::ai::pending_view(app);
    let who = crate::ai::provider_label(app).map(|p| format!("· {p}")).unwrap_or_default();
    let (question, mut rows, known) = match &v {
        Some(v) => (
            format!("{}?", cap_first(&v.effect)),
            vec![("Request".to_string(), format!("“{}”", v.ask.trim()))],
            Some(format!("action {} · {}", v.action, if v.undoable { "can be undone" } else { "can't be undone" })),
        ),
        None => ("Run the AI's step?".into(), Vec::new(), None),
    };
    if let Some(n) = v.as_ref().map(|v| v.more).filter(|n| *n > 0) {
        rows.push(("Step".into(), format!("{n} more waiting after this one")));
    }
    View {
        glyph: "\u{f0eb}",
        who: "luneo AI".into(),
        what: who,
        count,
        major: None,
        question,
        rows,
        known,
        yes: "Run".into(),
        no: "Skip".into(),
        later: false,
        scopes: Vec::new(),
        remember: None,
        foot: "Enter runs it, Esc skips it (the AI hears it was not done).".into(),
        ..View::default()
    }
}

/// A deletion in Setup (mockup "delete").
fn delete_view(d: &Delete, count: Option<String>) -> View {
    View {
        glyph: "\u{f013}",
        who: "Setup".into(),
        what: format!("· {}", d.page),
        count,
        major: d.major.then(|| "Can't be undone".to_string()),
        question: d.question.clone(),
        rows: d.rows.clone(),
        yes: if d.major { format!("Hold to {}", d.verb) } else { cap_first(&d.verb) },
        no: "Cancel".into(),
        foot: d.foot.clone(),
        ..View::default()
    }
}

/// An app's request through the portal (mockup "share"): yes is always held, but for a region, which
/// is still drawn by hand.
fn share_view(app: &App, count: Option<String>) -> View {
    let Some(a) = crate::capture::portal::asked(app) else { return View { count, question: "Withdrawn".into(), no: "Close".into(), ..View::default() } };
    // "Monitor “DP-2”" and the word for the band.
    let (thing, kind) = match &a.pick {
        Some(Choice::Output(n)) => (format!("monitor “{n}”"), "this monitor"),
        Some(Choice::Window { .. }) => (format!("the window “{}”", a.label), "this window"),
        Some(Choice::Region) => ("a region you draw".to_string(), "this region"),
        Some(Choice::Control) | None => (String::new(), ""),
    };
    let region = matches!(a.pick, Some(Choice::Region));
    let nothing = a.pick.is_none();
    let (question, row, major, verb) = match a.kind {
        Kind::Cast => (
            format!("Share {thing}?"),
            ("Shares", format!("Everything {} until the app stops.", if region { "in it".into() } else { format!("on {kind}") })),
            format!("Others may see {kind}"),
            "share",
        ),
        Kind::Remote => (
            format!("Let it see {thing} and control your desktop?"),
            ("Allows", format!("It sees {kind} and uses {}, until the app stops.", a.devices)),
            "It can do what you can do".to_string(),
            "allow",
        ),
        Kind::Control => (
            format!("Let it use {}?", a.devices),
            ("Allows", "It types and clicks anywhere on your desktop, until the app stops.".to_string()),
            "It can do what you can do".to_string(),
            "allow",
        ),
        Kind::Shot => (
            format!("Give it a picture of {thing}?"),
            ("Gets", "One screenshot; it is also saved with yours.".to_string()),
            format!("The app gets to see {kind}"),
            "allow",
        ),
        Kind::Access => (a.title.clone(), ("Asks", a.detail.clone()), "The app asks for a permission".to_string(), "allow"),
    };
    let question = if nothing { "It wants a window, but none is open".to_string() } else { question };
    View {
        glyph: "\u{f108}",
        who: a.app.clone(),
        what: match a.kind {
            Kind::Cast => "wants to share your screen",
            Kind::Remote | Kind::Control => "wants to control this computer",
            Kind::Shot => "wants a screenshot",
            Kind::Access => "asks for access",
        }
        .into(),
        count,
        major: (!region && !nothing).then_some(major),
        question,
        rows: if nothing || row.1.is_empty() { Vec::new() } else { vec![(row.0.to_string(), row.1)] },
        pick: (a.of > 1).then(|| ("Pick ←→", format!("{} · {} of {}", a.choice, a.at + 1, a.of))),
        known: Some("asked through the desktop portal".into()),
        yes: match (nothing, region) {
            (true, _) => String::new(),
            (_, true) => "Draw it".into(),
            _ => format!("Hold to {verb}"),
        },
        no: "Deny".into(),
        expires: Some(a.left),
        ..View::default()
    }
}

/// A Bluetooth device pairs (mockup "bt").
fn pair_view(app: &App, count: Option<String>) -> View {
    let Some(p) = app.ui.bt_prompt.as_ref() else { return View { count, question: "Withdrawn".into(), no: "Close".into(), ..View::default() } };
    let six = |k: u32| {
        let s = format!("{k:06}");
        Code::Show(format!("{} {}", &s[..3], &s[3..]))
    };
    let on_device = "Type it on the device, then press its Enter.";
    let (code, check, yes, wait) = match &p.ask {
        Pair::Confirm(k) => (Some(("Code", six(*k))), "The device shows the same code.".to_string(), "Pair", false),
        Pair::Authorize => (None, "The device wants to pair with this computer.".into(), "Pair", false),
        Pair::Pin => (Some(("PIN", Code::Text(p.input.clone()))), "Type the device's PIN (often 0000, see its manual).".into(), "Pair", p.input.is_empty()),
        Pair::Passkey => (Some(("Code", Code::Digits(p.input.clone(), 6))), "Type the 6 digits the device shows.".into(), "Pair", p.input.len() != 6),
        Pair::ShowPin(pin) => (Some(("PIN", Code::Show(pin.clone()))), on_device.into(), "", false),
        Pair::ShowPasskey(k, n) => (Some(("Code", six(*k))), format!("{on_device} {n} of 6 typed."), "", false),
    };
    View {
        glyph: "\u{f293}",
        who: "Bluetooth".into(),
        what: "· pairing".into(),
        count,
        question: format!("Pair with “{}”?", p.device),
        code,
        rows: vec![("Check".into(), check)],
        yes: yes.into(),
        wait,
        no: if yes.is_empty() { "Cancel" } else { "Deny" }.into(),
        foot: "Once paired, it connects by itself.".into(),
        ..View::default()
    }
}

/// A Moonlight device pairs (mockup "moon").
fn pin_view(device: &str, typed: &str, until: Instant, count: Option<String>) -> View {
    View {
        glyph: "\u{f108}",
        who: "Network display".into(),
        what: "· a device wants to pair".into(),
        count,
        question: format!("Pair “{device}” as a display?"),
        code: Some(("PIN", Code::Digits(typed.to_string(), PIN_LEN))),
        rows: vec![
            ("Check".into(), format!("Type the PIN {device} shows.")),
            ("Allows".into(), "It shows this desktop and uses its mouse and keyboard whenever it connects.".into()),
        ],
        known: Some("Moonlight · on the local network".into()),
        yes: "Pair".into(),
        wait: typed.len() != PIN_LEN,
        no: "Deny".into(),
        foot: "Setup → Features → Network displays forgets it".into(),
        expires: Some(until.saturating_duration_since(Instant::now())),
        ..View::default()
    }
}

// ---- surface ----

/// Places (and draws) the popup on the active output, which gives it the keyboard; unmaps it
/// when nothing waits.
pub fn place(app: &mut App) {
    let out = if open(app) && app.ready() {
        crate::wmc::active_output(app).or_else(|| app.user_output_names().into_iter().next())
    } else {
        None
    };
    // Destroyed, not unmapped: a key that answered (N, Enter) is still down, and sctk repeats it
    // into whatever gets the focus next until the surface dies (an unmapped one gets no leave).
    for r in app.roles() {
        if let Role::Approve(o) = &r
            && Some(o) != out.as_ref()
        {
            app.destroy(&r);
        }
    }
    let Some(out) = out else { return };
    tick(app);
    let Some(it) = app.ui.approve.queue.front() else { return };
    let v = view(app, it);
    let t = app.theme;
    let h = app.measure(1.0, |_, c| paint(c, &t, &v, 0.0, &mut Hits::default()));
    let spec = Spec {
        layer: Layer::Overlay,
        anchor: Anchor::empty(),
        size: ((W + 2.0 * M) as u32, (h + 2.0 * M).ceil() as u32),
        margin: [0; 4],
        keyboard: KeyboardInteractivity::Exclusive,
        input: true,
        namespace: "luneo-approve",
        output: Some(out.clone()),
        tiny: false,
    };
    let role = Role::Approve(out);
    app.place(role.clone(), spec);
    if app.is_mapped(&role) {
        draw(app, &role);
    }
}

fn redraw(app: &mut App) {
    for r in app.roles() {
        if matches!(r, Role::Approve(_)) && app.is_mapped(&r) {
            draw(app, &r);
        }
    }
}

fn draw(app: &mut App, role: &Role) {
    let Some(it) = app.ui.approve.queue.front() else { return };
    let v = view(app, it);
    let held = app.ui.approve.hold.map_or(0.0, |s| (s.elapsed().as_secs_f32() / HOLD.as_secs_f32()).min(1.0));
    let t = app.theme;
    app.present(role, move |_, c, _, _| {
        let mut hits = Hits::default();
        paint(c, &t, &v, held, &mut hits);
        hits
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_code_takes_only_what_fits() {
        let mut pin = String::new();
        type_into(&mut pin, "1a2", 4, true);
        type_into(&mut pin, "3456", 4, true);
        assert_eq!(pin, "1234");
        let mut text = String::from("ab");
        type_into(&mut text, "ü\n!x", 4, false);
        assert_eq!(text, "abü!");
    }

    #[test]
    fn enter_never_repeats_into_a_question() {
        assert!(!editing(Keysym::Return) && !editing(Keysym::KP_Enter) && !editing(Keysym::Escape));
        assert!(editing(Keysym::BackSpace));
    }

    #[test]
    fn a_pin_must_be_complete() {
        let v = |typed: &str| pin_view("Tablet", typed, Instant::now() + Duration::from_secs(90), None);
        assert!(v("123").wait && !v("1234").wait);
        assert!(v("").expires.is_some_and(|d| d.as_secs() >= 88));
    }
}
