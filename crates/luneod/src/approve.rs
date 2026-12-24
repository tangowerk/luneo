//! One approval popup for every question (B-215): centred on the active monitor, above everything,
//! holding the keyboard while open. One template: head (who asks), the question, a box of
//! label/value rows, a grey line of what luneo knows itself, buttons in a fixed order (accent =
//! yes, then no, agents: Not now on the right) and a footer. Significant questions (whole desktop,
//! power, calls that install what runs later) get an accent frame, a band naming why, and a yes
//! that must be held (Enter 1 s).
//!
//! Agents (MCP connections) must give project and reason; Not now answers the agent at once
//! ("postponed") and brings the question back after 5 min, as long as its connection lives.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use calloop::timer::{TimeoutAction, Timer};
use luneo_proto::Call;
use serde_json::{Value as Json, json};
use smithay_client_toolkit::seat::keyboard::Keysym;
use smithay_client_toolkit::shell::wlr_layer::{Anchor, KeyboardInteractivity, Layer};

use crate::ai::scope::Scope;
use crate::app::{App, KeyIn, Role, Spec};
use crate::panel::{Hit, Hits};
use crate::theme::Theme;
use luneo_render::{Canvas, Font, Rgba};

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
    /// The palette AI's waiting confirmation (step 2): read live from its session.
    Ai,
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

fn push_local(app: &mut App, ask: Ask) {
    let st = &mut app.ui.approve;
    st.next += 1;
    let id = st.next;
    st.queue.push_back(Item { id, ask, client: LOCAL, req: None, agent: String::new(), project: String::new(), reason: String::new() });
    changed(app);
}

/// The palette AI's confirmation came or went: one question while it waits.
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
    app.ui.approve.hold = None;
    place(app);
    // Closed over the open panel: luneo-wm gives the keyboard to the active window, not back to it.
    if !open(app) && crate::palette::is_open(app) {
        crate::card::take_keyboard(app);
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
            Ok(_) => crate::palette::ran(app, &key),
            Err(e) => crate::palette::set_note(app, e.message, true),
        },
        Ask::Ai => crate::ai::confirm(app),
    }
}

/// No on the front question.
fn no(app: &mut App) {
    let Some(it) = app.ui.approve.queue.pop_front() else { return };
    changed(app);
    let text = match it.ask {
        Ask::Grant { .. } => "not allowed: the user declined",
        Ask::Call { .. } => "not done: the user declined",
        Ask::Panel { .. } => return,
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
        Ask::Panel { .. } | Ask::Ai => "",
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
    match k.sym {
        Keysym::Return | Keysym::KP_Enter if major => start_hold(app),
        Keysym::Return | Keysym::KP_Enter => yes(app),
        Keysym::Escape => no(app),
        Keysym::Tab | Keysym::ISO_Left_Tab => tab(app),
        Keysym::r | Keysym::R if k.ctrl => toggle_remember(app),
        Keysym::n | Keysym::N if !k.ctrl && agent => postpone(app, 0, "the user chose Not now"),
        _ => {}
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
        if start.elapsed() >= HOLD {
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

pub fn click(app: &mut App, role: &Role, x: f32, y: f32) {
    match app.hits(role).and_then(|h| h.at(x, y)).cloned() {
        Some(Hit::ApproveYes) => {
            let major = app.ui.approve.queue.front().is_some_and(|it| view(app, it).major.is_some());
            if major { start_hold(app) } else { yes(app) }
        }
        Some(Hit::ApproveNo) => no(app),
        Some(Hit::ApproveLater) => postpone(app, 0, "the user chose Not now"),
        Some(Hit::ApproveScope) => tab(app),
        Some(Hit::ApproveRemember) => toggle_remember(app),
        _ => {}
    }
}

pub fn pointer_up(app: &mut App) {
    release(app);
}

// ---- texts ----

/// What the popup shows for a question.
struct View {
    glyph: &'static str,
    who: String,
    what: String,
    count: Option<String>,
    major: Option<String>,
    question: String,
    rows: Vec<(String, String)>,
    known: Option<String>,
    yes: String,
    no: String,
    later: bool,
    /// Grants: the scopes Tab steps through (current marked) and remember (None: not offered).
    scopes: Vec<(String, bool)>,
    remember: Option<bool>,
    foot: String,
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
        _ => {}
    }
    let known = crate::ipc::peer_agent_pid(app, it.client).map(|pid| {
        let prog = std::fs::read_to_string(format!("/proc/{pid}/comm")).map(|s| s.trim().to_string()).unwrap_or_default();
        let cwd = std::fs::read_link(format!("/proc/{pid}/cwd")).map(|p| crate::wsdir::tilde(&p)).unwrap_or_default();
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
            }
        }
        Ask::Panel { .. } | Ask::Ai => unreachable!("handled above"),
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
            }
        }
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
    }
}

/// The palette AI's call (mockup "ai"): the request it came from and how many more wait.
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

pub fn draw(app: &mut App, role: &Role) {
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

fn tint(t: &Theme, a: f32) -> Rgba {
    t.accent.with_alpha(a)
}

/// Paints the popup at (M, M) and returns its height (also used to measure it).
fn paint(c: &mut Canvas, t: &Theme, v: &View, held: f32, hits: &mut Hits) -> f32 {
    use crate::panel::{fit, icon, ui};
    let (x0, y0) = (M, M);
    let inner = W - 2.0 * PAD;
    let r = t.radius.clamp(6.0, 14.0);
    // Layout first (heights), painted in the same pass below the frame.
    let mut y = y0;
    let band_h = if v.major.is_some() { 32.0 } else { 0.0 };
    let frame_at = |c: &mut Canvas, h: f32| {
        if v.major.is_some() {
            c.shadow(x0 - 6.0, y0 - 6.0, W + 12.0, h + 12.0, r + 6.0, 8.0, tint(t, 0.22));
            c.rrect(x0, y0, W, h, r, t.surface);
            c.border(x0, y0, W, h, r, 2.0, t.accent);
        } else {
            c.shadow(x0, y0 + 4.0, W, h, r, 10.0, Rgba(0, 0, 0, 160));
            c.rrect(x0, y0, W, h, r, t.surface);
            c.border(x0, y0, W, h, r, 1.0, t.line_strong);
        }
    };
    // Measure pass: the height decides the frame, so paint twice is avoided by computing it
    // from the same layout code with a closure that only advances y.
    let qf = Font { family: t.font_ui, size: 21.0, weight: 500 };
    let body = ui(t, t.fs_body.max(13.0), false);
    let small = ui(t, t.fs_small, false);
    let label_w = 74.0;
    let line_h = |f: Font| f.size * 1.4;
    let head_h = 40.0;
    let q_h = |c: &mut Canvas| c.text_at(0.0, -10_000.0, &v.question, qf, t.text, Some(inner), LINE).1;
    let row_h = |c: &mut Canvas, s: &str| c.text_at(0.0, -10_000.0, s, body, t.text, Some(inner - 24.0 - label_w - 12.0), LINE).1.max(line_h(body));
    let qh = q_h(c);
    let rows_h: Vec<f32> = v.rows.iter().map(|(_, s)| row_h(c, s)).collect();
    let box_h = rows_h.iter().sum::<f32>() + 6.0 * (rows_h.len().saturating_sub(1)) as f32 + 20.0;
    let known_h = if v.known.is_some() { 6.0 + line_h(small) } else { 0.0 };
    // luneo's own questions may have no footer (no scopes, no remember, nothing to add).
    let has_foot = !v.foot.is_empty() || !v.scopes.is_empty() || v.remember.is_some();
    let foot_h = if has_foot { 1.0 + 44.0 } else { 0.0 };
    let total = band_h + 18.0 + head_h + 14.0 + qh + 12.0 + box_h + known_h + 16.0 + 38.0 + 16.0 + foot_h;
    frame_at(c, total);
    // Band.
    if let Some(why) = &v.major {
        c.clip(x0, y0, W, total);
        c.rrect(x0, y0, W, band_h + r, r, t.accent);
        c.rect(x0, y0 + band_h, W, r, t.surface);
        c.border(x0, y0, W, total, r, 2.0, t.accent);
        c.unclip();
        let bf = ui(t, t.fs_small, true);
        let gx = x0 + PAD;
        c.text(gx, y0 + band_h / 2.0, "\u{f071}", icon(13.0), t.on_accent);
        c.text(gx + 22.0, y0 + band_h / 2.0, &why.to_uppercase(), bf, t.on_accent);
    }
    y += band_h + 18.0;
    // Head: tile, who, count.
    let x = x0 + PAD;
    c.rrect(x, y, head_h, head_h, 10.0, tint(t, 0.16));
    let gw = c.measure(v.glyph, icon(20.0));
    c.text(x + (head_h - gw) / 2.0, y + head_h / 2.0, v.glyph, icon(20.0), t.accent);
    let wx = x + head_h + 12.0;
    let bw = c.text(wx, y + head_h / 2.0, &v.who, ui(t, t.fs_body, true), t.text);
    c.text(wx + bw + 6.0, y + head_h / 2.0, &v.what, body, t.muted);
    if let Some(n) = &v.count {
        let nw = c.measure(n, small) + 16.0;
        let nx = x0 + W - PAD - nw;
        c.border(nx, y, nw, 20.0, 10.0, 1.0, t.line);
        c.text(nx + 8.0, y + 10.0, n, small, t.faint);
    }
    y += head_h + 14.0;
    // Question.
    c.text_at(x, y, &v.question, qf, t.text, Some(inner), LINE);
    y += qh + 12.0;
    // Box.
    c.rrect(x, y, inner, box_h, 9.0, t.surface_hi);
    let mut ry = y + 10.0;
    for ((k, s), h) in v.rows.iter().zip(&rows_h) {
        c.text(x + 12.0, ry + line_h(body) / 2.0, k, small, t.muted);
        c.text_at(x + 12.0 + label_w + 12.0, ry, s, body, t.text, Some(inner - 24.0 - label_w - 12.0), LINE);
        ry += h + 6.0;
    }
    y += box_h;
    if let Some(k) = &v.known {
        let s = fit(c, k, small, inner);
        c.text(x, y + 6.0 + line_h(small) / 2.0, &s, small, t.faint);
        y += known_h;
    }
    y += 16.0;
    // Buttons: yes (accent), no, Not now on the right.
    let bf = ui(t, t.fs_body.max(13.0), false);
    let kf = Font { family: t.font_num, size: 11.0, weight: 400 };
    let bh = 38.0;
    let button = |c: &mut Canvas, bx: f32, label: &str, key: &str, kind: u8| -> f32 {
        // kind: 0 yes, 1 yes held (significant), 2 plain.
        let lw = c.measure(label, if kind == 0 { ui(t, bf.size, true) } else { bf });
        let kw = c.measure(key, kf) + 8.0;
        let w = 16.0 + lw + 8.0 + kw + 16.0;
        let (fg, kc) = match kind {
            0 => {
                c.rrect(bx, y, w, bh, 9.0, t.accent);
                (t.on_accent, t.on_accent.with_alpha(0.6))
            }
            1 => {
                c.rrect(bx, y, w, bh, 9.0, t.surface_hi);
                if held > 0.0 {
                    c.clip(bx, y, w * held, bh);
                    c.rrect(bx, y, w, bh, 9.0, tint(t, 0.35));
                    c.unclip();
                }
                c.border(bx, y, w, bh, 9.0, 1.0, t.accent);
                (t.accent, t.accent.with_alpha(0.6))
            }
            _ => {
                c.rrect(bx, y, w, bh, 9.0, t.surface_hi);
                c.border(bx, y, w, bh, 9.0, 1.0, t.line_strong);
                (t.text, t.muted)
            }
        };
        c.text(bx + 16.0, y + bh / 2.0, label, if kind == 0 { ui(t, bf.size, true) } else { bf }, fg);
        let kx = bx + 16.0 + lw + 8.0;
        c.border(kx, y + bh / 2.0 - 9.0, kw, 18.0, 4.0, 1.0, kc);
        c.text(kx + 4.0, y + bh / 2.0, key, kf, kc);
        w
    };
    let major = v.major.is_some();
    let yw = button(c, x, &v.yes, if major { "hold Enter" } else { "Enter" }, if major { 1 } else { 0 });
    hits.push(x, y, yw, bh, Hit::ApproveYes);
    let nx = x + yw + 10.0;
    let nw = button(c, nx, &v.no, "Esc", 2);
    hits.push(nx, y, nw, bh, Hit::ApproveNo);
    if v.later {
        let label = "Not now · 5 min";
        let lw = c.measure(label, bf) + 16.0 + 8.0 + c.measure("N", kf) + 8.0 + 16.0;
        let lx = x0 + W - PAD - lw;
        button(c, lx, label, "N", 2);
        hits.push(lx, y, lw, bh, Hit::ApproveLater);
    }
    y += bh + 16.0;
    if !has_foot {
        return total;
    }
    // Footer.
    c.rect(x0 + 1.0, y, W - 2.0, 1.0, t.line);
    y += 1.0;
    let fy = y + 22.0;
    let mut fx = x;
    if !v.scopes.is_empty() {
        let sx = fx;
        for (name, on) in &v.scopes {
            let w = c.measure(name, small) + 16.0;
            c.border(fx, fy - 11.0, w, 22.0, 6.0, 1.0, if *on { t.accent } else { t.line });
            c.text(fx + 8.0, fy, name, small, if *on { t.accent } else { t.muted });
            fx += w + 4.0;
        }
        hits.push(sx, fy - 12.0, fx - sx, 24.0, Hit::ApproveScope);
        fx += 10.0;
    }
    if let Some(on) = v.remember {
        let s = if on { "☑ remember · Ctrl+R" } else { "☐ remember · Ctrl+R" };
        let w = c.text(fx, fy, s, small, if on { t.accent } else { t.muted });
        hits.push(fx, fy - 12.0, w, 24.0, Hit::ApproveRemember);
        fx += w + 14.0;
    }
    let right = if v.scopes.is_empty() { v.foot.clone() } else { format!("tab: narrower · {}", v.foot) };
    let avail = x0 + W - PAD - fx;
    let s = fit(c, &right, small, avail.max(40.0));
    let sw = c.measure(&s, small);
    c.text(if v.scopes.is_empty() && v.remember.is_none() { fx } else { x0 + W - PAD - sw }, fy, &s, small, t.faint);
    total
}
