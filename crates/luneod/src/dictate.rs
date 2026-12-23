//! What luneod does for Dictation (`apps/dictation`): the held key, where the words go, the display and the typing. The
//! microphone, the pauses and the recognizer are the service's, `luneo-ear` (link.rs talks to it).
//!
//! Held key (push-to-talk): the bind is flagged release and the key going up arrives as `bind_released`
//! (`key_released`). The text goes to the panel's input when the panel was open, to a Claude Code session when its
//! terminal had the focus (without Enter), else into the focused window through the virtual keyboard, once no modifier
//! is held any more. With Ctrl (`dictate.start ai`) the text is a spoken command for luneo's AI instead: it is collected
//! until the recording is complete and sent as a new conversation, the panel stays closed and the OSD shows the steps
//! and the answer.

mod link;

use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

use serde_json::{Value as Json, json};

use crate::app::App;
use crate::osd::{OsdKind, OsdState};

pub use link::{language, sync};

/// Waiting for the user to let go of the modifiers before typing.
const MODS_WAIT_MAX: Duration = Duration::from_secs(3);
/// A second dictation into the same place within this time gets a space in front.
const JOIN_WITHIN: Duration = Duration::from_secs(120);
/// The app's id.
const ID: &str = "dictation";

/// The settings luneod goes by; the service has the rest.
#[derive(Clone, Copy)]
struct Cfg {
    tap: bool,
    tap_ms: u64,
    send: bool,
    max_s: u64,
}

fn cfg(app: &App) -> Cfg {
    let flag = |k: &str| crate::optional::flag(app, ID, k);
    let num = |k: &str, d: u64| crate::optional::number(app, ID, k).unwrap_or(d);
    Cfg { tap: flag("tap"), tap_ms: num("tap_ms", 300), send: flag("send"), max_s: num("max_s", 120) }
}

pub fn on() -> bool {
    crate::optional::is_on(ID)
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Mode {
    /// Push-to-talk: stops when the key is released.
    Hold,
    /// Stops after a pause once speech was heard (tap, panel button, CLI).
    UntilSilence,
}

#[derive(Clone, PartialEq, Debug)]
enum Dest {
    Panel,
    /// A Claude Code session (pid) whose terminal had the focus.
    Session(i64, String),
    Window(String),
    /// No window had the focus.
    Focused,
    /// A spoken AI command (Ctrl + the dictation key): the text goes to luneo's AI, not typed.
    Ai,
}

impl Dest {
    fn label(&self) -> String {
        match self {
            Dest::Panel => "panel".into(),
            Dest::Session(pid, _) => format!("session {pid}"),
            Dest::Window(a) => format!("window {a}"),
            Dest::Focused => "focused window".into(),
            Dest::Ai => "AI command".into(),
        }
    }
}

/// The luneo-wm bind whose key holds a recording.
#[derive(Clone, Debug, PartialEq)]
pub struct HoldKey {
    /// The id at the press: luneo-wm sends the release with this id, even after a re-sync
    /// unbound or renumbered the bind (crates/wm input.rs held_binds).
    pub id: u32,
    /// Keys and command of the bind (wmc): a re-sync that keeps them keeps the recording.
    pub sig: String,
}

struct Rec {
    started: Instant,
    mode: Mode,
    /// The bind whose key is held; its `bind_released` ends the recording. Matched against this id, not the live bind
    /// map (a re-sync may change it).
    key_bind: Option<HoldKey>,
    dest: Dest,
    /// Number of this recording (everything the service says carries it).
    id: u64,
    /// Level and text drawn last (the OSD redraws only on visible changes), and when.
    shown: u8,
    shown_text: String,
    shown_at: Instant,
    /// How it goes, as the service said it last (introspect).
    heard: Json,
}

/// The last text delivered (paste again / undo).
#[derive(Clone)]
struct Last {
    /// Recording the text came from (its parts add up here).
    rec: u64,
    text: String,
    /// What was typed, with a joining space.
    typed: String,
    dest: Dest,
    at: Instant,
}

#[derive(Default)]
pub struct State {
    rec: Option<Rec>,
    /// Recordings whose words haven't all come yet, the running one too: where each one's go.
    open: HashMap<u64, Dest>,
    last: Option<Last>,
    /// Last problem (shown in introspect).
    error: Option<String>,
    /// Timings of the last part: audio ms, server ms.
    timing: Option<(u64, u64)>,
    link: link::Link,
    /// Recordings started so far (the newest one's id).
    seq: u64,
    /// The newest recording's words so far.
    live: Option<String>,
    /// Texts waiting to be typed: (place, text, recording; None: typed again).
    out: VecDeque<(Dest, String, Option<u64>)>,
    flushing: bool,
    /// luneo-wm: a part waits for its window's focus (`type_when_focused`); later parts wait too.
    focus_pending: bool,
    /// Recording whose text went into the open panel (sent at its end, setting `send`).
    panel_rec: Option<u64>,
    /// Held recordings that lost their key's release (`hold_lost`): what still comes of them is thrown away, until the
    /// service is done with them.
    discarded: HashSet<u64>,
    /// Since when typing waits for the modifiers (logged once per wait).
    mods_wait: Option<Instant>,
    /// When typing goes ahead even with a modifier held (set once recording ended).
    flush_deadline: Option<Instant>,
    /// An AI command being collected: (recording, text so far).
    ai: Option<(u64, String)>,
}

/// How long the running recording has gone (None: not recording), and recordings still being recognised.
pub fn recording(app: &App) -> (Option<Duration>, usize) {
    let s = &app.core.dictate;
    (s.rec.as_ref().map(|r| r.started.elapsed()), s.open.len() - s.rec.is_some() as usize)
}

pub fn state_json(app: &App) -> Json {
    let s = &app.core.dictate;
    json!({
        "enabled": on(),
        "service": s.link.up(),
        "recording": s.rec.as_ref().map(|r| json!({
            "mode": format!("{:?}", r.mode).to_lowercase(),
            "ms": r.started.elapsed().as_millis() as u64,
            "dest": r.dest.label(),
            "heard": r.heard,
        })),
        "live": s.live,
        "waiting": s.out.len(),
        "busy": recording(app).1,
        "last": s.last.as_ref().map(|l| json!({ "text": l.text, "dest": l.dest.label() })),
        "timing": s.timing.map(|(a, t)| json!({ "audio_ms": a, "server_ms": t })),
        "error": s.error,
    })
}

/// Action state: nothing (the text never goes back to the caller; `luneo introspect` shows it).
pub fn state_json_empty() -> Json {
    Json::Null
}

pub fn is_recording(app: &App) -> bool {
    app.core.dictate.rec.is_some()
}

/// The panel's microphone: None with dictation off, else whether it records into the panel.
pub fn mic(app: &App) -> Option<bool> {
    if crate::palette::secret_open(app) {
        return None;
    }
    on().then(|| app.core.dictate.rec.as_ref().is_some_and(|r| r.dest == Dest::Panel))
}

/// The panel's microphone was clicked: stop a running dictation, else dictate into the panel
/// until a pause.
pub fn mic_toggle(app: &mut App) {
    if is_recording(app) {
        stop(app);
    } else if let Err(e) = start(app, None, false) {
        crate::setup::note(app, &e, true);
    }
}

/// The microphone in an open panel follows the recording.
fn refresh_card(app: &mut App) {
    if crate::card::is_open(app) {
        crate::card::refresh(app);
    }
}

/// Starts recording. `hold`: keysym of the held key (push-to-talk). `ai`: the text becomes an AI
/// request (the panel stays closed; progress and answer in the OSD). Pressing again while a
/// tapped dictation runs stops it.
pub fn start(app: &mut App, hold: Option<String>, ai: bool) -> Result<String, String> {
    if !on() {
        return Err("dictation is off (Setup → Apps)".into());
    }
    if let Some(r) = &app.core.dictate.rec {
        if r.mode == Mode::UntilSilence {
            stop(app);
            return Ok("dictation stopped".into());
        }
        return Ok("already recording".into());
    }
    let dest = if ai { Dest::Ai } else { dest_now(app) };
    if dest == Dest::Panel && crate::palette::secret_open(app) {
        return Err("no dictation into a password field".into());
    }
    let mode = if hold.is_some() { Mode::Hold } else { Mode::UntilSilence };
    let s = &mut app.core.dictate;
    s.error = None;
    s.seq += 1;
    s.live = None;
    s.ai = None;
    let id = s.seq;
    s.open.insert(id, dest.clone());
    let now = Instant::now();
    s.rec = Some(Rec { started: now, mode, key_bind: None, dest, id, shown: 0, shown_text: String::new(), shown_at: now, heard: Json::Null });
    let language = language(app);
    link::send(app, json!({ "cmd": "start", "rec": id, "hold": mode == Mode::Hold, "language": language }));
    show(app, if ai { "Speak your command" } else { "Recording" }, Some(0));
    refresh_card(app);
    crate::state::touch(app);
    Ok(format!("recording ({})", if mode == Mode::Hold { "hold" } else { "until a pause" }))
}

/// The recording isn't one any more; its words may still come.
fn over(app: &mut App) -> Option<Rec> {
    let r = app.core.dictate.rec.take()?;
    crate::state::touch(app);
    refresh_card(app);
    Some(r)
}

/// Stops recording; what holds speech is recognised.
pub fn stop(app: &mut App) -> String {
    let Some(r) = over(app) else { return "not recording".into() };
    link::send(app, json!({ "cmd": "stop", "rec": r.id }));
    show_text(app);
    "transcribing".into()
}

/// Drops the recording without recognition.
pub fn cancel(app: &mut App) -> String {
    let Some(r) = over(app) else { return "not recording".into() };
    link::send(app, json!({ "cmd": "cancel", "rec": r.id }));
    app.hide_osd();
    "dictation cancelled".into()
}

/// Types the last dictated text again where the focus is now.
pub fn paste_last(app: &mut App) -> Result<String, String> {
    let l = app.core.dictate.last.clone().ok_or("nothing dictated yet")?;
    let dest = dest_now(app);
    app.core.dictate.out.push_back((dest, l.text.clone(), None));
    flush(app);
    Ok(format!("typed again: {}", l.text))
}

/// Removes the last dictated text with Backspace, if its place still has the focus.
pub fn undo_last(app: &mut App) -> Result<String, String> {
    let l = app.core.dictate.last.clone().ok_or("nothing dictated yet")?;
    let now = dest_now(app);
    if now != l.dest {
        return Err("the last dictation went elsewhere; focus that place first".into());
    }
    let n = l.typed.chars().count();
    match &l.dest {
        Dest::Panel => crate::palette::delete_before_cursor(app, n),
        _ => {
            when_mods_released(app, move |app| {
                if let Err(e) = crate::capture::control::press_focused(app, "BackSpace", n) {
                    fail(app, &e);
                }
            });
        }
    }
    app.core.dictate.last = None;
    Ok(format!("removed {n} characters"))
}

// ---------------------------------------------------------------------------------------------
// What the service says

/// An event of recording `rec`.
fn heard(app: &mut App, v: &Json) {
    let id = v["rec"].as_u64().unwrap_or(0);
    let s = &mut app.core.dictate;
    let current = s.rec.as_ref().is_some_and(|r| r.id == id);
    let text = |k: &str| v[k].as_str().map(str::to_string);
    if s.discarded.contains(&id) {
        if v["ev"] == "done" {
            s.discarded.remove(&id);
            s.open.remove(&id);
        }
        return;
    }
    match v["ev"].as_str().unwrap_or("") {
        "level" if current => {
            s.live = text("text");
            level(app, v);
        }
        // It stopped by itself (a pause, the longest time), or as told to.
        "ended" => {
            if id == s.seq {
                s.live = text("text");
            }
            if current {
                over(app);
            }
            if id == app.core.dictate.seq && !is_recording(app) {
                show_text(app);
            }
        }
        "part" => {
            let (Some(dest), Some(t)) = (s.open.get(&id).cloned(), text("text")) else { return };
            s.timing = v["audio_ms"].as_u64().zip(v["server_ms"].as_u64());
            s.out.push_back((dest, t, Some(id)));
            flush(app);
        }
        "done" => {
            s.open.remove(&id);
            let newest = id == s.seq && !is_recording(app);
            match (text("error"), text("note")) {
                (Some(e), _) => fail(app, &e),
                (None, Some(n)) if newest => show(app, &n, None),
                (None, _) if newest => app.hide_osd(),
                _ => {}
            }
            crate::state::touch(app);
            send_when_done(app);
        }
        _ => {}
    }
}

/// How the running recording sounds: the key, the display.
fn level(app: &mut App, v: &Json) {
    let cfg = cfg(app);
    let Some(r) = app.core.dictate.rec.as_mut() else { return };
    r.heard = json!({ "level_db": v["db"], "speech_ms": v["speech_ms"], "parts": v["parts"] });
    let held = r.started.elapsed();
    if r.mode == Mode::Hold {
        match r.key_bind.clone() {
            Some(k) => {
                let over_max = held >= Duration::from_secs(cfg.max_s.max(1));
                if let Some(why) = hold_lost(over_max, crate::lock::is_locked(app), crate::wmc::has_dictation_bind(app, &k.sig)) {
                    return discard(app, why);
                }
            }
            // No bind holds it (`luneo dictate start KEY` in a shell): nobody would say when the key goes up.
            None => {
                if key_up(app, held, cfg) {
                    return;
                }
            }
        }
    }
    let Some(r) = app.core.dictate.rec.as_ref() else { return };
    let value = v["level"].as_u64().unwrap_or(0) as u8;
    let label = app.core.dictate.live.clone().unwrap_or_else(|| {
        match (&r.dest, r.mode) {
            (Dest::Ai, _) => "Speak your command",
            (_, Mode::Hold) => "Recording",
            _ => "Recording (auto)",
        }
        .into()
    });
    // The OSD lingers 1.5 s: a show every second keeps it while nothing moves.
    if r.shown.abs_diff(value) >= 4 || r.shown_text != label || r.shown_at.elapsed() >= Duration::from_secs(1) {
        if let Some(r) = app.core.dictate.rec.as_mut() {
            (r.shown, r.shown_text, r.shown_at) = (value, label.clone(), Instant::now());
        }
        show(app, &label, Some(value));
    }
}

/// The service is gone: nothing comes of what it was doing.
fn lost(app: &mut App) {
    let s = &mut app.core.dictate;
    s.discarded.clear();
    let waited = !s.open.is_empty();
    s.open.clear();
    s.live = None;
    over(app);
    if waited {
        fail(app, "The dictation service stopped; try again");
        send_when_done(app);
    }
}

/// Transcribes an audio file (a voice message in Chats), in the same queue as dictation.
pub fn transcribe_file(app: &mut App, path: std::path::PathBuf, done: impl FnOnce(&mut App, Result<String, String>) + 'static) -> Result<(), String> {
    if !on() {
        return Err("dictation is off (Setup → Apps)".into());
    }
    link::ask(app, json!({ "cmd": "transcribe", "path": path }), done);
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// The key

/// What the held key going up after `held` does.
#[derive(Clone, Copy, PartialEq, Debug)]
enum KeyUp {
    /// A tap (setting `tap`): dictates until a pause.
    UntilSilence,
    /// A tap without `tap`: push-to-talk records nothing.
    Cancel,
    /// Held: the recording ends and goes to recognition.
    Stop,
}

fn key_up_kind(held: Duration, cfg: Cfg) -> KeyUp {
    match (held < Duration::from_millis(cfg.tap_ms), cfg.tap) {
        (false, _) => KeyUp::Stop,
        (true, true) => KeyUp::UntilSilence,
        (true, false) => KeyUp::Cancel,
    }
}

/// The held key went up after `held`. True when the recording ended.
fn key_up(app: &mut App, held: Duration, cfg: Cfg) -> bool {
    match key_up_kind(held, cfg) {
        KeyUp::UntilSilence => {
            if let Some(r) = app.core.dictate.rec.as_mut() {
                r.mode = Mode::UntilSilence;
                let id = r.id;
                link::send(app, json!({ "cmd": "tapped", "rec": id }));
            }
            false
        }
        KeyUp::Cancel => {
            cancel(app);
            show(app, "Hold the key while you speak", None);
            true
        }
        KeyUp::Stop => {
            stop(app);
            true
        }
    }
}

/// The newest recording's number (taken before a bind's press runs dictate.start).
pub fn seq(app: &App) -> u64 {
    app.core.dictate.seq
}

/// luneo-wm (v5): the recording that bind `key` just started hears its key going up as an event
/// (`key_released` with its id); the tick no longer asks for it. Only when this press started it
/// (`seq_before`: `seq()` before the press) and it has no key yet. False otherwise.
pub fn hold_by_event(app: &mut App, seq_before: u64, key: HoldKey) -> bool {
    match app.core.dictate.rec.as_mut() {
        Some(r) if takes_hold(seq_before, r.id, r.mode, r.key_bind.as_ref()) => {
            r.key_bind = Some(key);
            true
        }
        _ => false,
    }
}

/// A press takes the recording's key: it started this recording (a newer number than before the
/// press), the recording is held and no key holds it yet (never overwritten).
fn takes_hold(seq_before: u64, rec: u64, mode: Mode, key: Option<&HoldKey>) -> bool {
    rec > seq_before && mode == Mode::Hold && key.is_none()
}

/// Whether bind `id`'s release ends the recording: a held one started by that very bind.
fn release_matches(mode: Mode, key_bind: Option<&HoldKey>, id: u32) -> bool {
    mode == Mode::Hold && key_bind.is_some_and(|k| k.id == id)
}

/// After luneo-wm's binds were synced again: a held recording whose bind (keys and command) is
/// gone is discarded at once. Its release still comes with the press's id.
pub fn binds_synced(app: &mut App) {
    let Some(sig) = app.core.dictate.rec.as_ref().filter(|r| r.mode == Mode::Hold).and_then(|r| r.key_bind.as_ref()).map(|k| k.sig.clone()) else {
        return;
    };
    if !crate::wmc::has_dictation_bind(app, &sig) {
        discard(app, "its key binding changed");
    }
}

/// Why a recording held by event must end without its release: it reached `max_s`, the session
/// locked, luneo-wm went away, or its bind is no longer a dictation bind (a re-sync dropped or
/// changed it). The release would never come or can't be trusted, so nothing is transcribed.
fn hold_lost(over_max: bool, locked: bool, bind_ok: bool) -> Option<&'static str> {
    if over_max {
        Some("the key was held longer than the longest recording (max_s)")
    } else if locked {
        Some("the session locked")
    } else if !bind_ok {
        Some("its key binding changed")
    } else {
        None
    }
}

/// Ends a held recording that lost its release: cancelled, and parts already sent are thrown
/// away when they come back (nothing is typed).
fn discard(app: &mut App, why: &str) {
    let Some(id) = app.core.dictate.rec.as_ref().map(|r| r.id) else { return };
    eprintln!("luneod: dictation discarded: {why}");
    over(app);
    link::send(app, json!({ "cmd": "cancel", "rec": id, "all": true }));
    forget(&mut app.core.dictate, id);
    show(app, "Dictation discarded", None);
}

/// Drops everything recording `id` produced or would still produce: queued texts, the AI
/// command collected from it, its panel send, and parts the server answers later.
fn forget(s: &mut State, id: u64) {
    s.discarded.insert(id);
    s.out.retain(|(_, _, r)| *r != Some(id));
    if s.ai.as_ref().is_some_and(|(r, _)| *r == id) {
        s.ai = None;
    }
    if s.panel_rec == Some(id) {
        s.panel_rec = None;
    }
}

/// luneo-wm's `bind_released` of bind `id`: ends the recording that bind started, tap or hold by
/// how long it was held.
pub fn key_released(app: &mut App, id: u32) {
    let Some(r) = app.core.dictate.rec.as_ref().filter(|r| release_matches(r.mode, r.key_bind.as_ref(), id)) else { return };
    let held = r.started.elapsed();
    let cfg = cfg(app);
    if !key_up(app, held, cfg) {
        // A tap that now runs until a pause (stop and cancel refresh on their own).
        refresh_card(app);
        crate::state::touch(app);
    }
}

/// After recording: the text so far with an ellipsis, or "Transcribing…".
fn show_text(app: &mut App) {
    let t = app.core.dictate.live.as_ref().map_or_else(|| "Transcribing…".to_string(), |t| format!("{t} …"));
    show(app, &t, None);
}

/// Whether a modifier is held on the person's keyboard (typed keys would trigger the user's
/// binds): luneo-wm's mods_held (v23, B-155).
fn mods_held(app: &App) -> bool {
    app.core.wm.mods != 0
}

/// Runs `f` once no modifier is held (typed keys would otherwise trigger the user's binds).
fn when_mods_released(app: &mut App, f: impl FnOnce(&mut App) + 'static) {
    fn poll(app: &mut App, until: Instant, f: Box<dyn FnOnce(&mut App)>) {
        if !mods_held(app) || Instant::now() >= until {
            return f(app);
        }
        crate::capture::control::later(app, Duration::from_millis(40), move |app| poll(app, until, f));
    }
    poll(app, Instant::now() + MODS_WAIT_MAX, Box::new(f));
}

// ---------------------------------------------------------------------------------------------
// Typing

/// Types the waiting texts in order. Keys wait while a modifier is held (they would trigger the
/// user's binds): as long as a recording runs (push-to-talk holds Super), afterwards at most
/// `MODS_WAIT_MAX`.
fn flush(app: &mut App) {
    if app.core.dictate.flushing {
        return;
    }
    app.core.dictate.flushing = true;
    flush_step(app);
}

fn flush_step(app: &mut App) {
    while let Some((dest, _, _)) = app.core.dictate.out.front() {
        // A part waiting for luneo-wm's focus goes first; type_when_focused resumes here.
        if app.core.dictate.focus_pending {
            return;
        }
        let keys = !(*dest == Dest::Panel && crate::card::is_open(app)) && *dest != Dest::Ai;
        if keys && mods_held(app) {
            let wait = if is_recording(app) {
                true
            } else {
                let until = *app.core.dictate.flush_deadline.get_or_insert_with(|| Instant::now() + MODS_WAIT_MAX);
                Instant::now() < until
            };
            if wait {
                if app.core.dictate.mods_wait.is_none() {
                    app.core.dictate.mods_wait = Some(Instant::now());
                    eprintln!("luneod: dictation: text waits until the modifier keys are released");
                }
                crate::capture::control::later(app, Duration::from_millis(40), flush_step);
                return;
            }
        }
        app.core.dictate.flush_deadline = None;
        if let Some(t) = app.core.dictate.mods_wait.take() {
            eprintln!("luneod: dictation: modifiers released after {} ms", t.elapsed().as_millis());
        }
        let Some((dest, text, rec)) = app.core.dictate.out.pop_front() else { break };
        deliver(app, dest, text, rec);
    }
    app.core.dictate.flushing = false;
    send_when_done(app);
}

/// Once a dictation into the panel is complete (recording ended, every part recognised and
/// delivered), sends what it wrote (setting `send`).
fn send_when_done(app: &mut App) {
    let s = &app.core.dictate;
    if s.rec.is_some() || !s.open.is_empty() || !s.out.is_empty() {
        return;
    }
    if let Some((rec, text)) = app.core.dictate.ai.take()
        && rec == app.core.dictate.seq
    {
        run_ai(app, text);
    }
    let Some(rec) = app.core.dictate.panel_rec.take() else { return };
    if rec != app.core.dictate.seq || !cfg(app).send || !crate::card::is_open(app) {
        return;
    }
    let what = if crate::ui::reply_send_soon(app) { Some("notification reply in 2 s") } else { crate::palette::dictation_send(app) };
    if let Some(w) = what {
        eprintln!("luneod: dictation: sending the {w}");
    }
}

/// Puts `text` where the dictation started (now: no modifier is held, or it was waited for).
/// `rec`: the recording it came from (remembered for paste again / undo); None: typed again.
fn deliver(app: &mut App, dest: Dest, text: String, rec: Option<u64>) {
    if dest == Dest::Ai {
        // Collected until the recording is complete (`send_when_done` runs it).
        let rec = rec.unwrap_or(0);
        match &mut app.core.dictate.ai {
            Some((r, t)) if *r == rec => {
                t.push(' ');
                t.push_str(&text);
            }
            a => *a = Some((rec, text)),
        }
        return;
    }
    let typed = joined(app.core.dictate.last.as_ref(), &dest, &text);
    let session = matches!(&dest, Dest::Session(pid, _) if app.core.agents.list.iter().any(|s| s.pid == *pid));
    let panel = dest == Dest::Panel && crate::card::is_open(app);
    // Keys are remembered (paste again / undo) only once really typed.
    let wm_keys = !session && !panel;
    let done = Typed { rec, text, typed, dest };
    if !wm_keys {
        remember(app, &done);
    }
    eprintln!(
        "luneod: dictation: {} characters to {}{}",
        done.typed.chars().count(),
        done.dest.label(),
        if is_recording(app) { " while recording" } else { "" }
    );
    if panel {
        crate::palette::dictate_into(app, &done.typed);
        app.core.dictate.panel_rec = rec;
        return;
    }
    // luneo-wm: the map or the panel holds the keyboard; keys would land there.
    if wm_keys && (app.core.wm.map || crate::card::is_open(app)) {
        return refused(app, "Not typed: the map or the panel is open");
    }
    let r = match &done.dest {
        Dest::Session(pid, _) if session => crate::agents::send_input(app, *pid, &done.typed, &[], false).map(|_| ()),
        Dest::Window(addr) if !focused_is(app, addr) && window_exists(app, addr) => {
            // luneo-wm: the window gets the focus back; the keys go once luneo-wm says it has it.
            let Some(id) = addr.strip_prefix("0x").and_then(|h| u32::from_str_radix(h, 16).ok()) else { return };
            crate::wmc::focus_window(app, id);
            app.flush_wayland();
            app.core.dictate.focus_pending = true;
            type_when_focused(app, id, done, Instant::now() + FOCUS_WAIT);
            return;
        }
        Dest::Window(addr) if !focused_is(app, addr) && window_exists(app, addr) => {
            crate::capture::control::window_input(app, addr, &done.typed, &[])
        }
        _ => crate::capture::control::type_focused(app, &done.typed),
    };
    match r {
        Ok(()) if wm_keys => remember(app, &done),
        Ok(()) => {}
        Err(e) if wm_keys => refused(app, &format!("Could not type the dictation: {e}")),
        Err(e) => fail(app, &format!("Could not type the dictation: {e}")),
    }
}

/// A dictation part on its way: what to remember once it is typed.
struct Typed {
    rec: Option<u64>,
    text: String,
    /// What is typed, with a joining space.
    typed: String,
    dest: Dest,
}

/// `text` as typed after the last part: with a joining space when it went to the same place
/// moments ago and didn't end in one.
fn joined(last: Option<&Last>, dest: &Dest, text: &str) -> String {
    let join = last.is_some_and(|l| l.dest == *dest && l.at.elapsed() < JOIN_WITHIN && !l.typed.ends_with(char::is_whitespace));
    if join { format!(" {text}") } else { text.to_string() }
}

/// Remembers a delivered part for paste again / undo (parts of one recording add up).
fn remember(app: &mut App, d: &Typed) {
    remember_in(&mut app.core.dictate.last, d);
}

fn remember_in(l: &mut Option<Last>, d: &Typed) {
    let Some(rec) = d.rec else { return };
    match l {
        // Parts of one recording add up (undo removes the whole dictation).
        Some(l) if l.rec == rec && l.dest == d.dest => {
            l.text = format!("{} {}", l.text, d.text);
            l.typed.push_str(&d.typed);
            l.at = Instant::now();
        }
        _ => *l = Some(Last { rec, text: d.text.clone(), typed: d.typed.clone(), dest: d.dest.clone(), at: Instant::now() }),
    }
}

/// luneo-wm: a part was not typed. `dictate.last` stays: it holds only what really was typed
/// (remember runs after typing), so paste again, undo and the joining space keep working.
fn refused(app: &mut App, msg: &str) {
    fail(app, msg);
}

/// How long dictation waits for luneo-wm to focus the target window.
const FOCUS_WAIT: Duration = Duration::from_millis(500);

/// luneo-wm: types a part once window `id` has the focus (its Focus event), else gives up at
/// `until` without typing (the keys would go elsewhere). Then the parts after it go on.
fn type_when_focused(app: &mut App, id: u32, d: Typed, until: Instant) {
    let done = |app: &mut App| {
        app.core.dictate.focus_pending = false;
        if app.core.dictate.flushing {
            flush_step(app);
        }
    };
    if app.core.wm.map || crate::card::is_open(app) {
        refused(app, "Not typed: the map or the panel is open");
        return done(app);
    }
    if app.core.wm.focus.0 == id {
        match crate::capture::control::type_focused(app, &d.typed) {
            Ok(()) => remember(app, &d),
            Err(e) => refused(app, &format!("Could not type the dictation: {e}")),
        }
        return done(app);
    }
    if Instant::now() >= until || !app.core.wm.windows.iter().any(|w| w.id == id) {
        refused(app, "Not typed: the dictation's window did not get the focus");
        return done(app);
    }
    crate::capture::control::later(app, Duration::from_millis(20), move |app| type_when_focused(app, id, d, until));
}

// ---------------------------------------------------------------------------------------------
// Spoken AI commands

/// Answers up to this many characters (one line) stay in the OSD; longer ones open the panel.
const AI_OSD_MAX: usize = 90;
/// How long an answer stays in the OSD.
const AI_ANSWER_FOR: Duration = Duration::from_secs(4);
/// Progress refresh while the AI works (the OSD lingers 1.5 s).
const AI_POLL: Duration = Duration::from_millis(400);

/// Sends a spoken command to luneo's AI as a new conversation. The panel stays closed unless it
/// was open already, or the AI needs a confirmation or answers at length.
fn run_ai(app: &mut App, text: String) {
    eprintln!("luneod: dictation: AI command ({} characters)", text.chars().count());
    let id = match crate::ai::ask(app, &text, false, false, true) {
        Ok(id) => id,
        Err(e) => {
            fail(app, &format!("AI: {e}"));
            return;
        }
    };
    if crate::palette::is_open(app) {
        crate::palette::open_ai(app);
        app.hide_osd();
        return;
    }
    show(app, &format!("{text} …"), None);
    let turn = app.core.ai.session.as_ref().map_or(0, |s| s.turns.len());
    ai_watch(app, id, turn, text);
}

fn ai_watch(app: &mut App, id: u64, turn: usize, ask: String) {
    // Another dictation or the panel took over: stop showing this one.
    if is_recording(app) || crate::palette::is_open(app) {
        return;
    }
    let Some(s) = app.core.ai.session.as_ref().filter(|s| s.id == id && s.turns.len() == turn) else {
        app.hide_osd();
        return;
    };
    let Some(t) = s.turns.last() else { return };
    if s.pending.is_some() {
        // A confirmation (log out, restart, shut down) is asked in the panel.
        crate::palette::open_ai(app);
        app.hide_osd();
        return;
    }
    if !t.done {
        let label = t.steps.last().map_or_else(|| format!("{ask} …"), |st| format!("{} …", st.effect));
        show(app, &label, None);
        crate::capture::control::later(app, AI_POLL, move |app| ai_watch(app, id, turn, ask));
        return;
    }
    if let Some(e) = t.error.clone() {
        fail(app, &format!("AI: {e}"));
        return;
    }
    let answer = t.answer.trim();
    let answer = if !answer.is_empty() {
        answer.to_string()
    } else {
        t.steps.last().map_or_else(|| "Done".to_string(), |st| st.effect.clone())
    };
    let failed = t.steps.iter().any(|st| !st.ok);
    eprintln!("luneod: dictation: AI command done ({} steps{})", t.steps.len(), if failed { ", some failed" } else { "" });
    if answer.chars().count() > AI_OSD_MAX || answer.contains('\n') {
        crate::palette::open_ai(app);
        app.hide_osd();
        return;
    }
    show_for(app, answer, Instant::now() + AI_ANSWER_FOR);
}

/// Keeps `text` in the OSD until `until`, unless something else takes the OSD.
fn show_for(app: &mut App, text: String, until: Instant) {
    if is_recording(app) || crate::palette::is_open(app) {
        return;
    }
    if app.osd_state.is_some_and(|o| o.kind != OsdKind::Dictate) {
        return;
    }
    show(app, &text, None);
    if let Some(left) = until.checked_duration_since(Instant::now()).filter(|d| *d > crate::osd::LINGER) {
        let next = (left - crate::osd::LINGER).min(Duration::from_secs(1));
        crate::capture::control::later(app, next, move |app| show_for(app, text, until));
    }
}

// ---------------------------------------------------------------------------------------------
// Helpers

fn dest_now(app: &App) -> Dest {
    if crate::card::is_open(app) {
        return Dest::Panel;
    }
    let Some(addr) = crate::wmc::focused_address(app) else {
        return Dest::Focused;
    };
    match app.core.agents.list.iter().find(|s| s.window.as_deref() == Some(addr.as_str())) {
        Some(s) => Dest::Session(s.pid, addr),
        None => Dest::Window(addr),
    }
}

fn focused_is(app: &App, addr: &str) -> bool {
    crate::wmc::focused_address(app).is_some_and(|a| a == addr)
}

fn window_exists(app: &App, addr: &str) -> bool {
    crate::wmc::any_clients(app).iter().any(|c| c.address == addr)
}

fn show(app: &mut App, text: &str, level: Option<u8>) {
    app.osd_text = text.to_string();
    app.show_osd(OsdState { kind: OsdKind::Dictate, value: level.unwrap_or(0), muted: level.is_none() });
}

fn fail(app: &mut App, msg: &str) {
    eprintln!("luneod: dictation: {msg}");
    app.core.dictate.error = Some(msg.to_string());
    show(app, msg, None);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A press and its release as luneo-wm sends them (bind_pressed, bind_released after `ms`).
    fn press_release(ms: u64, tap: bool) -> KeyUp {
        let cfg = Cfg { tap, tap_ms: 300, send: true, max_s: 120 };
        let pressed = Instant::now();
        let released = pressed + Duration::from_millis(ms);
        key_up_kind(released - pressed, cfg)
    }

    fn key(id: u32) -> HoldKey {
        HoldKey { id, sig: "0/0/135/Menu/false".into() }
    }

    #[test]
    fn release_only_from_the_bind_that_started_it() {
        assert!(release_matches(Mode::Hold, Some(&key(4)), 4));
        assert!(!release_matches(Mode::Hold, Some(&key(4)), 5), "another bind's release (e.g. after a re-sync)");
        assert!(!release_matches(Mode::Hold, None, 4), "polled hold");
        assert!(!release_matches(Mode::UntilSilence, Some(&key(4)), 4), "already a tap");
    }

    #[test]
    fn only_the_press_that_started_a_recording_holds_it() {
        assert!(takes_hold(6, 7, Mode::Hold, None), "this press started recording 7");
        assert!(!takes_hold(7, 7, Mode::Hold, None), "the recording ran before the press (\"already recording\")");
        assert!(!takes_hold(6, 7, Mode::Hold, Some(&key(3))), "a key already holds it: never overwritten");
        assert!(!takes_hold(6, 7, Mode::UntilSilence, None), "not a held recording");
    }

    #[test]
    fn a_discarded_recording_leaves_nothing_behind() {
        let mut s = State::default();
        s.out.push_back((Dest::Focused, "a".into(), Some(3)));
        s.out.push_back((Dest::Focused, "b".into(), Some(4)));
        s.out.push_back((Dest::Focused, "again".into(), None));
        s.ai = Some((3, "move this".into()));
        s.panel_rec = Some(3);
        forget(&mut s, 3);
        assert_eq!(s.out.iter().map(|o| o.1.as_str()).collect::<Vec<_>>(), ["b", "again"]);
        assert!(s.ai.is_none() && s.panel_rec.is_none());
        s.ai = Some((4, "x".into()));
        s.panel_rec = Some(4);
        forget(&mut s, 5);
        assert!(s.ai.is_some() && s.panel_rec == Some(4), "another recording's collection stays");
        // Two discards in a row: both stay dropped.
        assert!(s.discarded.contains(&3) && s.discarded.contains(&5));
    }

    #[test]
    fn a_hold_that_loses_its_release_is_discarded() {
        assert_eq!(hold_lost(false, false, true), None);
        assert!(hold_lost(true, false, true).is_some_and(|w| w.contains("max_s")));
        assert!(hold_lost(false, true, true).is_some_and(|w| w.contains("locked")));
        assert!(hold_lost(false, false, false).is_some_and(|w| w.contains("binding")));
    }

    #[test]
    fn released_key_tap_or_hold() {
        assert_eq!(press_release(100, true), KeyUp::UntilSilence, "a tap dictates until a pause");
        assert_eq!(press_release(100, false), KeyUp::Cancel, "push-to-talk: a tap records nothing");
        assert_eq!(press_release(600, true), KeyUp::Stop, "held: the recording ends with the key");
        assert_eq!(press_release(600, false), KeyUp::Stop);
        assert_eq!(press_release(300, true), KeyUp::Stop, "tap_ms itself counts as held");
    }

    #[test]
    fn refused_part_keeps_what_was_typed() {
        let dest = Dest::Window("0x2".into());
        let mut last = None;
        let part = |last: &Option<Last>, text: &str| Typed { rec: Some(1), text: text.into(), typed: joined(last.as_ref(), &dest, text), dest: dest.clone() };
        let hello = part(&last, "Hello");
        remember_in(&mut last, &hello);
        // A refused part ("big") is neither typed nor remembered: last stays as it was.
        let _refused = part(&last, "big");
        let world = part(&last, "world");
        assert_eq!(world.typed, " world", "the joining space still follows what was typed");
        remember_in(&mut last, &world);
        let l = last.unwrap();
        assert_eq!(l.typed, "Hello world");
        assert_eq!(l.text, "Hello world");
    }
}
