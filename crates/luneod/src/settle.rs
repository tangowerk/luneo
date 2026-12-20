//! Waits for luneo-wm to show what a stage op asked for (app:show, app:dual, app:swap, app:ratio):
//! their MCP tools and `luneo run` answer then, so the next call sees the result (Take 9 #74).
//! Checked on every batch of luneo-wm events, not by polling; a timer ends a wait that runs out.

use std::cell::RefCell;
use std::time::Duration;

use serde_json::Value as Json;

use crate::app::App;

/// How long an answer waits for luneo-wm at most.
const LIMIT: Duration = Duration::from_millis(800);

type Done = Box<dyn FnOnce(&mut App, bool)>;

struct Wait {
    id: u64,
    timer: calloop::RegistrationToken,
    name: String,
    state: Json,
    done: Done,
}

thread_local! {
    static WAITS: RefCell<(u64, Vec<Wait>)> = const { RefCell::new((0, Vec::new())) };
}

/// Calls `done(app, true)` once [`crate::actions::stands`] holds for `name`/`state`, or
/// `done(app, false)` after [`LIMIT`]. False: it holds already (or no timer), nothing was queued.
pub fn wait(app: &mut App, name: &str, state: &Json, done: Done) -> bool {
    if crate::actions::stands(app, name, state) {
        return false;
    }
    let id = WAITS.with_borrow_mut(|w| {
        w.0 += 1;
        w.0
    });
    let timer = calloop::timer::Timer::from_duration(LIMIT);
    let ok = app.handle().insert_source(timer, move |_, _, app: &mut App| {
        if let Some(w) = take(|w| w.id == id).into_iter().next() {
            (w.done)(app, false);
        }
        calloop::timer::TimeoutAction::Drop
    });
    let Ok(timer) = ok else { return false };
    WAITS.with_borrow_mut(|w| w.1.push(Wait { id, timer, name: name.to_string(), state: state.clone(), done }));
    true
}

/// luneo-wm's views changed: answers whose result shows now.
pub fn wm_changed(app: &mut App) {
    if WAITS.with_borrow(|w| w.1.is_empty()) {
        return;
    }
    let ready: Vec<u64> =
        WAITS.with_borrow(|w| w.1.iter().filter(|x| crate::actions::stands(app, &x.name, &x.state)).map(|x| x.id).collect());
    for w in take(|w| ready.contains(&w.id)) {
        app.handle().remove(w.timer);
        (w.done)(app, true);
    }
}

fn take(pick: impl Fn(&Wait) -> bool) -> Vec<Wait> {
    WAITS.with_borrow_mut(|w| {
        let (out, keep): (Vec<Wait>, Vec<Wait>) = std::mem::take(&mut w.1).into_iter().partition(|x| pick(x));
        w.1 = keep;
        out
    })
}
