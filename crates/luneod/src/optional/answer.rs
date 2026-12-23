//! Actions that answer (`answers = true` in app.toml) with what they did, data for the caller and how to undo it: a
//! program that runs once gets the parameters as JSON on stdin and prints one line, the service says it in its reply.
//! It may take seconds: who waits for it hears it later.

use std::cell::RefCell;
use std::io::Write;
use std::process::Stdio;
use std::rc::Rc;
use std::time::Duration;

use luneo_proto::{Call, Class, Error, RunResult, apps as shared, code};
use serde::Deserialize;
use serde_json::Value as Json;

use super::{Action, Manifest, Params, action, complain};
use crate::app::App;

/// The longest a service may take (a search on the internet).
const WAIT: Duration = Duration::from_secs(60);

#[derive(Deserialize, Default)]
#[serde(default)]
struct Answer {
    ok: bool,
    error: String,
    effect: String,
    state: Json,
    undo: Option<Undo>,
}

/// One of the app's actions, and what makes several changes one step.
#[derive(Deserialize)]
struct Undo {
    action: String,
    params: Json,
    #[serde(default)]
    key: String,
}

type Later = Box<dyn FnOnce(&mut App, Result<RunResult, Error>)>;

thread_local! {
    /// Who waits for the answer of the action that is being started.
    static WAITS: RefCell<Option<Later>> = const { RefCell::new(None) };
}

/// Whether action `name` answers through its program.
pub fn answers(name: &str) -> bool {
    action(name).is_some_and(|(_, _, a)| a.answers)
}

/// `actions::run` for somebody who waits: None when `later` gets the result.
pub fn run_for(
    app: &mut App,
    c: Call,
    dry: bool,
    confirm: bool,
    later: impl FnOnce(&mut App, Result<RunResult, Error>) + 'static,
) -> Option<Result<RunResult, Error>> {
    WAITS.with(|w| *w.borrow_mut() = Some(Box::new(later)));
    let r = crate::actions::run(app, c, dry, confirm, true);
    // Taken: the program runs and will answer.
    WAITS.with(|w| w.borrow_mut().take()).map(|_| r)
}

/// Starts the action's program. Without somebody who waits an error becomes a notification.
pub(super) fn start(app: &mut App, m: &'static Manifest, a: &'static Action, params: Params) -> Result<(), Error> {
    let failed = |e: String| Error::new(code::FAILED, e);
    let input = Json::Object(params);
    let call = Call { name: format!("{}.{}", m.id, a.name), params: input.clone() };
    // An undo isn't a new step.
    let journal = a.class == Class::Reversible && !crate::actions::undoing();
    let origin = app.core.journal.origin().map(String::from);
    let later: Rc<RefCell<Option<Later>>> = Rc::default();
    let waits = later.clone();
    let mut call = Some(call);
    let (tx, rx) = calloop::channel::channel::<Result<Answer, String>>();
    let src = app.handle().insert_source(rx, move |ev, _, app: &mut App| {
        let calloop::channel::Event::Msg(r) = ev else { return };
        let Some(action) = call.take() else { return };
        let r = r.map(|a| {
            let inverse = a.undo.map(|u| (Call { name: format!("{}.{}", m.id, u.action), params: u.params }, format!("{}.{}", m.id, u.key)));
            if journal && let Some((inv, key)) = inverse.clone() {
                let before = app.core.journal.origin().map(String::from);
                app.core.journal.set_origin(origin.clone());
                app.core.journal.record(action.clone(), inv, key);
                app.core.journal.set_origin(before);
            }
            RunResult { action, dry_run: false, effect: a.effect, inverse: inverse.map(|i| i.0), state: a.state }
        });
        let waiting = waits.borrow_mut().take();
        match (waiting, r) {
            (Some(f), r) => f(app, r.map_err(|e| Error::new(code::FAILED, e))),
            (None, Err(e)) => complain(app, m, &e),
            (None, Ok(_)) => {}
        }
    });
    src.map_err(|e| failed(e.to_string()))?;
    let command = a.send.as_ref().and_then(|c| Some(super::command(c, input.as_object()?)));
    let work = move || {
        let r = match (command, m.program(), &a.run) {
            (Some(c), ..) => super::ask_service(m, &c, WAIT).and_then(|v| serde_json::from_value(v).map_err(|e| e.to_string())),
            (None, Some(p), Some(args)) => ask(p, args, &input),
            _ => Err("no program".into()),
        };
        let _ = tx.send(r);
    };
    std::thread::Builder::new().name("app-ask".into()).spawn(work).map_err(|e| failed(e.to_string()))?;
    // The answer comes through the loop, so not before this.
    *later.borrow_mut() = WAITS.with(|w| w.borrow_mut().take());
    Ok(())
}

fn ask(program: &str, args: &[String], input: &Json) -> Result<Answer, String> {
    let e = |e: std::io::Error| format!("{program}: {e}");
    let mut c = crate::spawn::command(shared::program(program));
    let mut child = c.args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit()).spawn().map_err(e)?;
    if let Some(mut i) = child.stdin.take() {
        // One that doesn't read its parameters may be gone already.
        let _ = writeln!(i, "{input}");
    }
    let out = child.wait_with_output().map_err(e)?;
    let line = out.stdout.split(|b| *b == b'\n').find(|l| !l.is_empty()).ok_or_else(|| format!("{program} gave no answer"))?;
    let a: Answer = serde_json::from_slice(line).map_err(|e| format!("{program}: {e}"))?;
    if a.ok { Ok(a) } else { Err(if a.error.is_empty() { "it failed".into() } else { a.error }) }
}
