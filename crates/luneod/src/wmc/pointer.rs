//! Where the pointer is on luneo-wm (luneo_wm_v1 v7 query_pointer). luneo-wm has no stream of
//! pointer positions: luneod asks on its main connection and the answer comes as an event through
//! the event loop. So nothing ever waits for it: [`cursor`] returns the last answer and asks for a
//! fresh one (at most one question open at a time), and an agent's pointer tool asks again when
//! it is done, so the next tool starts from where it left the pointer. Older luneo-wm: no answer,
//! nothing asked.

use std::time::{Duration, Instant};

use wayland_client::Proxy;

use crate::app::App;

/// A question older than this counts as lost (luneo-wm answers at once): ask again.
const LOST: Duration = Duration::from_millis(200);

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

#[derive(Default)]
pub struct State {
    /// The last answer and when it came.
    pub last: Option<(Instant, Pointer)>,
    /// When the open question went out.
    asked: std::cell::Cell<Option<Instant>>,
}

/// Asks luneo-wm where the pointer is, unless a question is open already (the answer arrives
/// with the event loop). False before v7.
pub fn ask(app: &App) -> bool {
    let Some(wm) = app.core.wm.wm.as_ref().filter(|w| w.version() >= 7) else { return false };
    let st = &app.core.wm.pointer;
    if st.asked.get().is_some_and(|t| t.elapsed() < LOST) {
        return true;
    }
    st.asked.set(Some(Instant::now()));
    wm.query_pointer();
    app.flush_wayland();
    true
}

/// Asks again even with a question open: luneod just moved the pointer (a zoom pan), and the open
/// question's answer may predate the move. False before v7.
pub fn refresh(app: &App) -> bool {
    app.core.wm.pointer.asked.set(None);
    ask(app)
}

/// The pointer as luneo-wm last reported it (screen layout), asking again for next time. None
/// before the first answer or before v7.
pub fn cursor(app: &App) -> Option<(i64, i64)> {
    if !ask(app) {
        return None;
    }
    app.core.wm.pointer.last.as_ref().map(|(_, p)| (p.x as i64, p.y as i64))
}

/// luneo-wm's answer.
pub fn answered(st: &mut State, p: Pointer) {
    st.asked.set(None);
    st.last = Some((Instant::now(), p));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_closes_the_question() {
        let mut st = State::default();
        st.asked.set(Some(Instant::now()));
        answered(&mut st, Pointer { x: 3, y: 4, ..Default::default() });
        assert_eq!(st.asked.get(), None);
        assert_eq!(st.last.as_ref().map(|l| (l.1.x, l.1.y)), Some((3, 4)));
    }
}
