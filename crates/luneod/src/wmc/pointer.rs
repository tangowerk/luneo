//! Where the pointer is on luneo-wm (luneo_wm_v1 v7 query_pointer). luneo-wm has no stream of
//! pointer positions: luneod asks on its main connection and the answer comes as an event through
//! the event loop. [`cursor`] never waits: it returns the last answer and asks for a fresh one (at
//! most one question open at a time); an agent's pointer tool asks again when it is done
//! ([`refresh`]), so the next tool starts from where it left the pointer. Where an old answer would
//! do harm (the zoomed view: capture mapping, the start of a pan) [`fresh`] waits a short while for
//! the answer to a question sent now. Older luneo-wm: no answer, nothing asked.
//!
//! luneo-wm answers every query_pointer with exactly one pointer event, in order: the n-th answer
//! belongs to the n-th question, so an answer is newer than a question when its number is at least
//! the question's.

use std::time::{Duration, Instant};

use calloop::timer::{TimeoutAction, Timer};
use wayland_client::Proxy;

use crate::app::App;

/// A question older than this counts as lost (luneo-wm answers at once): ask again.
const LOST: Duration = Duration::from_millis(200);

/// How long [`fresh`] waits for its answer (luneo-wm answers within a frame or two).
pub const FRESH_BUDGET: Duration = Duration::from_millis(100);

/// The pointer: its output, the point in the screen layout (logical px, as Hyprland's
/// cursorpos), the world point under it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Pointer {
    pub output: String,
    pub x: i32,
    pub y: i32,
    pub world_x: i32,
    pub world_y: i32,
}

/// Called with an answer newer than its question, or None when none came in time.
type Waiter = Box<dyn FnOnce(&mut App, Option<Pointer>)>;

#[derive(Default)]
pub struct State {
    /// The last answer and when it came.
    pub last: Option<(Instant, Pointer)>,
    /// When the open question went out.
    asked: std::cell::Cell<Option<Instant>>,
    /// Questions sent and answers received so far (the n-th answer is the n-th question's).
    sent: std::cell::Cell<u64>,
    got: u64,
    /// Waiting for the answer to question `.1` (`.0`: waiter id for its timeout).
    waiters: Vec<(u64, u64, Waiter)>,
    next_waiter: u64,
}

fn send(app: &App) -> Option<u64> {
    let wm = app.core.wm.wm.as_ref().filter(|w| w.version() >= 7)?;
    let st = &app.core.wm.pointer;
    st.asked.set(Some(Instant::now()));
    st.sent.set(st.sent.get() + 1);
    wm.query_pointer();
    app.flush_wayland();
    Some(st.sent.get())
}

/// Asks luneo-wm where the pointer is, unless a question is open already (the answer arrives
/// with the event loop). False before v7.
pub fn ask(app: &App) -> bool {
    if app.core.wm.wm.as_ref().is_none_or(|w| w.version() < 7) {
        return false;
    }
    if app.core.wm.pointer.asked.get().is_some_and(|t| t.elapsed() < LOST) {
        return true;
    }
    send(app).is_some()
}

/// Asks again even with a question open: luneod just moved the pointer (an agent's mouse tool, a
/// zoom pan), and the open question's answer may predate the move. False before v7.
pub fn refresh(app: &App) -> bool {
    send(app).is_some()
}

/// The pointer as luneo-wm last reported it (screen layout), asking again for next time. None
/// before the first answer or before v7. May be old: see [`fresh`].
pub fn cursor(app: &App) -> Option<(i64, i64)> {
    if !ask(app) {
        return None;
    }
    app.core.wm.pointer.last.as_ref().map(|(_, p)| (p.x as i64, p.y as i64))
}

/// Asks now and calls `then` with the answer to this question (or a later one), or with None when
/// none comes within `budget` (or luneo-wm is older than v7). Never with an answer to an earlier
/// question.
pub fn fresh(app: &mut App, budget: Duration, then: impl FnOnce(&mut App, Option<Pointer>) + 'static) {
    let Some(seq) = send(app) else { return then(app, None) };
    let st = &mut app.core.wm.pointer;
    st.next_waiter += 1;
    let id = st.next_waiter;
    st.waiters.push((id, seq, Box::new(then)));
    let t = app.handle().insert_source(Timer::from_duration(budget), move |_, _, app: &mut App| {
        let ws = &mut app.core.wm.pointer.waiters;
        if let Some(i) = ws.iter().position(|w| w.0 == id) {
            let (_, _, then) = ws.remove(i);
            eprintln!("luneod: luneo-wm didn't report the pointer within {} ms", budget.as_millis());
            then(app, None);
        }
        TimeoutAction::Drop
    });
    if let Err(e) = t {
        eprintln!("luneod: pointer wait timer: {e}");
    }
}

/// luneo-wm's answer: kept, and handed to everyone waiting for it.
pub fn answered(app: &mut App, p: Pointer) {
    let ready = record(&mut app.core.wm.pointer, p.clone());
    for then in ready {
        then(app, Some(p.clone()));
    }
}

/// Keeps an answer; returns the waiters it satisfies (their question was sent before it came).
fn record(st: &mut State, p: Pointer) -> Vec<Waiter> {
    st.got += 1;
    // Every question sent is answered: the open one is this one unless more went out after it.
    if st.got >= st.sent.get() {
        st.asked.set(None);
    }
    st.last = Some((Instant::now(), p));
    let got = st.got;
    let (ready, wait): (Vec<_>, Vec<_>) = std::mem::take(&mut st.waiters).into_iter().partition(|w| w.1 <= got);
    st.waiters = wait;
    ready.into_iter().map(|w| w.2).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_closes_the_question() {
        let mut st = State::default();
        st.asked.set(Some(Instant::now()));
        st.sent.set(1);
        assert!(record(&mut st, Pointer { x: 3, y: 4, ..Default::default() }).is_empty());
        assert_eq!(st.asked.get(), None);
        assert_eq!(st.last.as_ref().map(|l| (l.1.x, l.1.y)), Some((3, 4)));
    }

    /// A waiter for question 2 isn't served by the answer to question 1 (older than its question).
    #[test]
    fn only_a_newer_answer_serves_a_waiter() {
        let mut st = State::default();
        st.sent.set(2);
        st.asked.set(Some(Instant::now()));
        st.waiters.push((1, 2, Box::new(|_, _| {})));
        assert!(record(&mut st, Pointer { x: 1, ..Default::default() }).is_empty(), "answer 1 predates question 2");
        assert!(st.asked.get().is_some(), "question 2 still open");
        assert_eq!(record(&mut st, Pointer { x: 2, ..Default::default() }).len(), 1);
        assert!(st.waiters.is_empty());
        assert_eq!(st.asked.get(), None);
    }
}
